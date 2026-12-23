//! What FAT and exFAT share: cluster links, the folder walk, and judging
//! whether a deleted file's space is still its own.

use crate::util::*;
use crate::{Context, Judged};
use rescue_core::{
    Artifact, Confidence, Content, Extent, Integrity, Job, Result, ScanReport, Source, State,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Width {
    F12,
    F16,
    F32,
    Ex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    Free,
    Next(u32),
    End,
    /// Bad cluster, out of range, or unreadable.
    Bad,
}

const FAT_BLOCK: u64 = 64 << 10;

pub struct Volume<'a> {
    pub src: &'a dyn Source,
    pub heap: u64,
    pub cluster: u64,
    /// Data clusters; valid numbers are `2..count + 2`.
    pub count: u32,
    pub fat: u64,
    pub width: Width,
    pub alloc: Bitmap,
    pub alloc_known: bool,
    cache: RefCell<(u64, Vec<u8>)>,
}

impl<'a> Volume<'a> {
    pub fn new(
        src: &'a dyn Source,
        heap: u64,
        cluster: u64,
        count: u32,
        fat: u64,
        width: Width,
    ) -> Self {
        // Every per-cluster table is sized by this, so clusters the source
        // does not hold must not count.
        let held = src.len().saturating_sub(heap).div_ceil(cluster);
        let count = u64::from(count).min(held) as u32;
        Self {
            src,
            heap,
            cluster,
            count,
            fat,
            width,
            alloc: Bitmap::new(0),
            alloc_known: true,
            cache: RefCell::new((u64::MAX, Vec::new())),
        }
    }
    pub fn valid(&self, c: u32) -> bool {
        c >= 2 && c - 2 < self.count
    }
    pub fn offset(&self, c: u32) -> u64 {
        self.heap + u64::from(c - 2) * self.cluster
    }
    pub fn is_free(&self, c: u32) -> bool {
        self.valid(c) && !self.alloc.get(c.into())
    }
    fn end(&self) -> u32 {
        self.count + 2
    }

    pub fn link(&self, c: u32) -> Link {
        let c64 = u64::from(c);
        let (at, n) = match self.width {
            Width::F12 => (c64 * 3 / 2, 2),
            Width::F16 => (c64 * 2, 2),
            _ => (c64 * 4, 4),
        };
        let mut cache = self.cache.borrow_mut();
        let block = at / FAT_BLOCK;
        if cache.0 != block {
            // Three spare bytes keep a FAT12 entry that straddles blocks whole.
            let start = self.fat + block * FAT_BLOCK;
            let len = (FAT_BLOCK + 3).min(self.src.len().saturating_sub(start));
            // A failed read is remembered as empty, so it is not repeated for
            // every entry of the block.
            let data = self.src.read_vec(start, len as usize).unwrap_or_default();
            *cache = (block, data);
        }
        let i = (at % FAT_BLOCK) as usize;
        let raw = if n == 2 {
            u16_at(&cache.1, i).map(u32::from)
        } else {
            u32_at(&cache.1, i)
        };
        let Some(raw) = raw else {
            return Link::Bad;
        };
        let (v, end) = match self.width {
            Width::F12 if c % 2 == 1 => (raw >> 4, 0xFF8),
            Width::F12 => (raw & 0xFFF, 0xFF8),
            Width::F16 => (raw, 0xFFF8),
            Width::F32 => (raw & 0x0FFF_FFFF, 0x0FFF_FFF8),
            Width::Ex => (raw, 0xFFFF_FFFF),
        };
        match v {
            0 => Link::Free,
            v if v >= end => Link::End,
            v if self.valid(v) => Link::Next(v),
            _ => Link::Bad,
        }
    }

    /// Reads one cluster, or as much of it as `limit` allows.
    pub fn read(&self, c: u32, limit: u64) -> Option<Vec<u8>> {
        let at = self.offset(c);
        let len = self
            .cluster
            .min(limit)
            .min(self.src.len().saturating_sub(at));
        (len > 0)
            .then(|| self.src.read_vec(at, len as usize).ok())
            .flatten()
    }

    fn extent(&self, first: u32, n: u64) -> Extent {
        Extent {
            offset: Some(self.offset(first)),
            len: n * self.cluster,
        }
    }

    /// Follows links for up to `need` clusters. Clusters already in `claimed`
    /// end the walk, which bounds the total work over all files and stops
    /// loops. Returns the runs and the number of clusters followed.
    fn follow(
        &self,
        first: u32,
        need: u64,
        claimed: &mut Bitmap,
        job: &Job,
    ) -> Result<(Vec<Extent>, u64, Link)> {
        let mut out = Vec::new();
        let (mut c, mut n) = (first, 0);
        while n < need && self.valid(c) && !claimed.get(c.into()) {
            if n % 65536 == 0 {
                job.check()?;
            }
            claimed.set(c.into());
            push(&mut out, self.extent(c, 1));
            n += 1;
            match self.link(c) {
                Link::Next(next) => c = next,
                other => return Ok((out, n, other)),
            }
        }
        Ok((out, n, Link::Next(c)))
    }
}

/// One entry of a folder, as stored.
#[derive(Debug, Clone)]
pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub deleted: bool,
    pub first: u32,
    pub size: u64,
    /// Bytes actually written; the rest reads as zeros (exFAT).
    pub valid: u64,
    /// Stored as one run, so the FAT holds no links for it (exFAT).
    pub contiguous: bool,
    pub modified: Option<i64>,
    pub notes: Vec<String>,
    /// The entry itself is damaged or doubtful.
    pub weak: bool,
}

/// How a format lays out folder entries.
pub trait Format {
    const NAME: &'static str;
    /// Handles one 32-byte entry; `pending` carries multi-entry state. With
    /// `lost`, the folder itself is gone and entries need stronger proof.
    /// Returns true at the end of the folder.
    fn feed(
        &self,
        pending: &mut Vec<[u8; 32]>,
        e: &[u8; 32],
        lost: bool,
        out: &mut Vec<Item>,
    ) -> bool;
    /// Whether a free cluster can be a deleted folder's `nth` cluster.
    fn accepts(&self, vol: &Volume, data: &[u8], cluster: u32, nth: u64) -> bool;
    /// Whether the start of a free cluster shows a folder nobody refers to.
    fn is_lost_folder(&self, vol: &Volume, head: &[u8], cluster: u32) -> bool;
    /// Parent cluster recorded in the folder itself; 0 is the root.
    fn parent(&self, _head: &[u8]) -> Option<u32> {
        None
    }
    /// Repairs a deleted entry's start cluster where the format loses part of
    /// it. Returns false when the start remains uncertain.
    fn locate(&self, _vol: &Volume, _item: &mut Item, _parent: u32) -> bool {
        true
    }
}

pub enum Root {
    Fixed { offset: u64, len: u64 },
    Cluster(u32),
}

struct Dir {
    first: u32,
    path: Rc<str>,
    depth: u32,
    deleted: bool,
    contiguous: bool,
    /// Folder length when recorded (exFAT).
    len: Option<u64>,
    /// Position of `first` in the folder; above 0 for a later piece that was
    /// found on its own.
    nth: u64,
}

struct Found {
    item: Item,
    folder: Rc<str>,
    sure_start: bool,
}

const MAX_DEPTH: u32 = 512;

struct Walker<'v, 'a, F> {
    vol: &'v Volume<'a>,
    format: &'v F,
    job: &'v Job,
    visited: Bitmap,
    paths: HashMap<u32, Rc<str>>,
    found: Vec<Found>,
    budget: PathBudget,
    skipped_dirs: u64,
    bad_reads: u64,
    /// Existing folders that could not be read to their end: the first few
    /// paths, and how many there are.
    broken: Vec<String>,
    broken_count: u64,
}

const MAX_NAMED_FOLDERS: usize = 10;

impl<F: Format> Walker<'_, '_, F> {
    fn note_broken(&mut self, path: &str) {
        self.broken_count += 1;
        if self.broken.len() < MAX_NAMED_FOLDERS {
            self.broken.push(if path.is_empty() {
                "the main folder".into()
            } else {
                format!("\"{}\"", path.chars().take(200).collect::<String>())
            });
        }
    }

    fn feed_all(
        &self,
        data: &[u8],
        pending: &mut Vec<[u8; 32]>,
        lost: bool,
        out: &mut Vec<Item>,
    ) -> bool {
        data.as_chunks::<32>()
            .0
            .iter()
            .any(|e| self.format.feed(pending, e, lost, out))
    }

    fn read_dir(&mut self, dir: &Dir) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        let mut pending = Vec::new();
        let mut c = dir.first;
        let limit = dir.len.unwrap_or(u64::MAX);
        let mut read = 0u64;
        let mut nth = dir.nth;
        // Stays false when the walk stops before a proper end of the folder.
        let mut complete = false;
        while read < limit && self.vol.valid(c) && !self.visited.get(c.into()) {
            self.job.check()?;
            if dir.deleted && !self.vol.is_free(c) {
                break;
            }
            let data = self.vol.read(c, limit - read);
            if dir.deleted
                && !data
                    .as_ref()
                    .is_some_and(|d| self.format.accepts(self.vol, d, c, nth))
            {
                break;
            }
            self.visited.set(c.into());
            match data {
                Some(d) => {
                    if self.feed_all(&d, &mut pending, dir.deleted, &mut out) {
                        complete = true;
                        break;
                    }
                }
                None => {
                    self.bad_reads += 1;
                    pending.clear();
                }
            }
            nth += 1;
            read = read.saturating_add(self.vol.cluster);
            c = if dir.contiguous {
                c + 1
            } else {
                match self.vol.link(c) {
                    Link::Next(n) => n,
                    // Deletion cleared the links; the next cluster is a guess
                    // that `accepts` has to confirm.
                    _ if dir.deleted => c + 1,
                    Link::End => {
                        complete = dir.len.is_none();
                        break;
                    }
                    Link::Free | Link::Bad => break,
                }
            };
        }
        if !dir.deleted && !complete && read < limit {
            self.note_broken(&dir.path);
        }
        Ok(out)
    }

    fn walk(&mut self, start: Dir) -> Result<()> {
        let mut queue = VecDeque::from([start]);
        while let Some(dir) = queue.pop_front() {
            if self.visited.get(dir.first.into()) {
                // Two folders cannot share a cluster, so one entry is wrong.
                if !dir.deleted {
                    self.note_broken(&dir.path);
                }
                continue;
            }
            let items = self.read_dir(&dir)?;
            if self.visited.get(dir.first.into()) {
                self.paths.insert(dir.first, dir.path.clone());
            }
            self.take(items, &dir, &mut queue);
        }
        Ok(())
    }

    fn take(&mut self, items: Vec<Item>, dir: &Dir, queue: &mut VecDeque<Dir>) {
        for mut item in items {
            // An entry in a lost folder that was not itself deleted is whole.
            let sure_start = !item.deleted || self.format.locate(self.vol, &mut item, dir.first);
            item.deleted |= dir.deleted;
            if !item.is_dir {
                self.found.push(Found {
                    item,
                    folder: dir.path.clone(),
                    sure_start,
                });
                continue;
            }
            if !self.vol.valid(item.first) {
                if !item.deleted {
                    self.note_broken(&join(&dir.path, &item.name));
                }
                continue;
            }
            let path = self.budget.join(&dir.path, &item.name);
            let (Some(path), true) = (path, dir.depth < MAX_DEPTH) else {
                self.skipped_dirs += 1;
                continue;
            };
            queue.push_back(Dir {
                first: item.first,
                path: path.into(),
                depth: dir.depth + 1,
                deleted: item.deleted,
                contiguous: item.contiguous,
                len: (item.size > 0).then_some(item.size),
                nth: 0,
            });
        }
    }

    /// Looks through free space for folders whose own entry is gone, which is
    /// what a quick format or a reused parent entry leaves behind.
    fn lost_folders(&mut self) -> Result<()> {
        const CHUNK: u64 = 1 << 20;
        const HEAD: u64 = 4096;
        let vol = self.vol;
        // Large clusters are sampled at their start instead of read in full.
        let step = if vol.cluster >= 32 << 10 {
            1
        } else {
            (CHUNK / vol.cluster) as u32
        };
        let head = HEAD.min(vol.cluster) as usize;
        let mut heads: Vec<u32> = Vec::new();
        let mut c = 2;
        while c < vol.end() {
            self.job.check()?;
            self.job.set_done(u64::from(c - 2));
            let n = step.min(vol.end() - c);
            if vol.alloc.count(c.into(), n.into()) < u64::from(n) {
                let at = vol.offset(c);
                let want = if n == 1 {
                    head as u64
                } else {
                    u64::from(n) * vol.cluster
                };
                let len = want.min(vol.src.len().saturating_sub(at));
                match vol.src.read_vec(at, len as usize) {
                    Ok(data) => {
                        for (i, d) in (c..c + n).zip(data.chunks(vol.cluster as usize)) {
                            let d = &d[..d.len().min(head)];
                            if vol.is_free(i)
                                && !self.visited.get(i.into())
                                && self.format.is_lost_folder(vol, d, i)
                            {
                                heads.push(i);
                            }
                        }
                    }
                    Err(_) => self.bad_reads += 1,
                }
            }
            c += n;
        }
        self.job.set_done(vol.count.into());

        // Start with folders no other lost folder lists, so that the others
        // are reached through their parent and keep their names.
        let mut children = HashSet::new();
        let mut parents = HashMap::new();
        for &h in &heads {
            self.job.check()?;
            let Some(data) = vol.read(h, u64::MAX) else {
                continue;
            };
            if let Some(p) = self.format.parent(&data) {
                parents.insert(h, p);
            }
            let mut items = Vec::new();
            self.feed_all(&data, &mut Vec::new(), true, &mut items);
            children.extend(
                items
                    .iter()
                    .filter(|i| i.is_dir && i.first != h)
                    .map(|i| i.first),
            );
        }
        let (rest, tops): (Vec<u32>, Vec<u32>) = heads.iter().partition(|h| children.contains(*h));
        for h in tops.into_iter().chain(rest) {
            let base = parents
                .get(&h)
                .and_then(|p| self.paths.get(p).cloned())
                .unwrap_or_else(|| "".into());
            self.walk(Dir {
                first: h,
                path: join(&base, UNKNOWN_FOLDER).into(),
                depth: 1,
                deleted: true,
                contiguous: false,
                len: None,
                nth: u64::from(!parents.contains_key(&h)),
            })?;
        }
        Ok(())
    }
}

pub fn scan<F: Format>(
    cx: &Context,
    vol: &Volume,
    format: &F,
    root: Root,
    mut warnings: Vec<String>,
) -> Result<ScanReport> {
    let bits = u64::from(vol.end());
    cx.job.set_total(vol.count.into());
    cx.job.set_done(0);
    let mut w = Walker {
        vol,
        format,
        job: cx.job,
        visited: Bitmap::new(bits),
        paths: HashMap::new(),
        found: Vec::new(),
        budget: PathBudget::new(),
        skipped_dirs: 0,
        bad_reads: 0,
        broken: Vec::new(),
        broken_count: 0,
    };
    let top = Dir {
        first: 0,
        path: "".into(),
        depth: 0,
        deleted: false,
        contiguous: false,
        len: None,
        nth: 0,
    };
    w.paths.insert(0, "".into());
    match root {
        Root::Cluster(first) => w.walk(Dir { first, ..top })?,
        Root::Fixed { offset, len } => {
            let len = len.min(cx.src.len().saturating_sub(offset));
            let mut items = Vec::new();
            match cx.src.read_vec(offset, len as usize) {
                Ok(d) => {
                    w.feed_all(&d, &mut Vec::new(), false, &mut items);
                }
                Err(_) => w.bad_reads += 1,
            }
            let mut queue = VecDeque::new();
            w.take(items, &top, &mut queue);
            for d in queue {
                w.walk(d)?;
            }
        }
    }
    w.lost_folders()?;

    if w.bad_reads > 0 {
        warnings.push(format!(
            "{} areas holding folders or free space could not be read; files listed there are \
             missing from the results.",
            w.bad_reads
        ));
    }
    for path in &w.broken {
        warnings.push(format!(
            "The record of where {path} is stored is damaged, so the folder could not be read to \
             its end. Files listed after that point are missing from the results."
        ));
    }
    let unnamed = w.broken_count - w.broken.len() as u64;
    if unnamed > 0 {
        warnings.push(format!(
            "{unnamed} more folders are damaged in the same way and are incomplete."
        ));
    }
    if w.skipped_dirs > 0 {
        warnings.push(format!(
            "{} folders were nested too deeply and were not opened.",
            w.skipped_dirs
        ));
    }
    if !vol.alloc_known {
        warnings.push(
            "The record of used space could not be read, so overwritten files cannot be told \
             apart from intact ones."
                .into(),
        );
    }
    let (found, budget) = (w.found, w.budget);
    judge(cx, vol, F::NAME, found, budget, warnings)
}

/// Many deleted entries can name one fragmented file, and each result holds
/// its own list of pieces. This bounds what the repeats may take.
const MAX_COPIED_EXTENTS: usize = 1 << 19;

fn judge(
    cx: &Context,
    vol: &Volume,
    format: &str,
    found: Vec<Found>,
    mut budget: PathBudget,
    mut warnings: Vec<String>,
) -> Result<ScanReport> {
    let bits = u64::from(vol.end());
    let live: HashSet<(u32, u64, Option<i64>)> = found
        .iter()
        .filter(|f| !f.item.deleted && f.item.size > 0)
        .map(|f| (f.item.first, f.item.size, f.item.modified))
        .collect();
    let (mut still_there, mut no_place) = (0u64, 0u64);
    let mut claimed_live = Bitmap::new(bits);
    let mut claimed_dead = Bitmap::new(bits);
    let mut chains: HashMap<(u32, u64), Option<Vec<Extent>>> = HashMap::new();
    let (mut copies_left, mut repeats) = (MAX_COPIED_EXTENTS, 0u64);
    let mut runs = Vec::new();
    let mut items: Vec<Artifact> = Vec::new();
    // Entries for the same content under several names, left by renames, share
    // one owner so that they do not count as overwriting each other.
    let mut owners: Vec<usize> = Vec::new();
    let mut known: HashMap<(u32, u64, Option<i64>), usize> = HashMap::new();

    for f in found {
        cx.job.check()?;
        let i = f.item;
        let need = i.valid.div_ceil(vol.cluster);
        let room = if vol.valid(i.first) {
            u64::from(vol.end() - i.first)
        } else {
            0
        };
        let mut j = Judged {
            state: if i.deleted {
                State::Deleted
            } else {
                State::Existing
            },
            integrity: Integrity::Unchecked,
            confidence: if i.deleted {
                Confidence::Medium
            } else {
                Confidence::High
            },
            notes: i.notes,
        };
        let mut extents = Vec::new();
        if !i.deleted {
            if !cx.include_existing {
                continue;
            }
            if need > 0 && i.contiguous {
                extents.push(vol.extent(i.first.max(2), need.min(room)));
            } else if need > 0 && room > 0 {
                let (list, n, stop) = vol.follow(i.first, need, &mut claimed_live, cx.job)?;
                extents = list;
                if n < need {
                    j.notes.push(match stop {
                        Link::Next(_) => {
                            "Its cluster chain runs into another file or loops.".into()
                        }
                        _ => "Its cluster chain ends too early.".into(),
                    });
                }
            }
        } else {
            if live.contains(&(i.first, i.size, i.modified)) {
                still_there += 1;
                continue;
            }
            if i.size > 0 && room == 0 {
                no_place += 1;
                continue;
            }
            if need > 0 {
                let mut chain = None;
                if vol.width == Width::Ex && !i.contiguous && need > 1 {
                    // exFAT may leave the links of a deleted fragmented file.
                    chain = match chains.get(&(i.first, need)) {
                        Some(known) => {
                            let cost = known.as_ref().map_or(0, Vec::len);
                            if cost > copies_left {
                                repeats += 1;
                                continue;
                            }
                            copies_left -= cost;
                            known.clone()
                        }
                        None => {
                            let (list, n, stop) =
                                vol.follow(i.first, need, &mut claimed_dead, cx.job)?;
                            let whole = (n == need && stop == Link::End).then_some(list);
                            chains.insert((i.first, need), whole.clone());
                            whole
                        }
                    };
                }
                match chain {
                    Some(list) => {
                        j.notes.push(
                            "The links between its pieces were still present and were followed."
                                .into(),
                        );
                        extents = list;
                    }
                    None => {
                        extents.push(vol.extent(i.first, need.min(room)));
                        if i.contiguous {
                            j.notes.push(
                                "The deleted entry says the file was stored in one piece.".into(),
                            );
                        } else if vol.width == Width::Ex && need > 1 {
                            j.confidence = Confidence::Low;
                            j.notes.push(
                                "The file was stored in several pieces and their order is lost; \
                                 the content may be wrong after the first piece."
                                    .into(),
                            );
                        } else if need > 1 {
                            j.notes.push(
                                "Recovered on the assumption that the file was stored in one \
                                 piece; deletion erases the record of any other layout."
                                    .into(),
                            );
                        }
                    }
                }
                let used: u64 = extents
                    .iter()
                    .filter_map(|e| Some(((e.offset? - vol.heap) / vol.cluster + 2, e)))
                    .map(|(c, e)| vol.alloc.count(c, e.len / vol.cluster))
                    .sum();
                if used == 0 && vol.alloc_known {
                    j.notes.push(
                        "That space is not in use now, but it could have been reused for a \
                         while in between."
                            .into(),
                    );
                }
                if used > 0 {
                    j.confidence = Confidence::Low;
                    j.integrity = if used >= need.min(room) {
                        Integrity::Corrupt
                    } else {
                        Integrity::Partial
                    };
                    j.notes.push(format!(
                        "{used} of the {need} clusters it needs now belong to other files, so \
                         that part of the content is not the original."
                    ));
                }
                if !f.sure_start {
                    j.confidence = Confidence::Low;
                    j.notes.push(
                        "Part of the start location was erased on deletion, which Windows does \
                         on FAT32; the content may belong to a different file."
                            .into(),
                    );
                }
                if !vol.alloc_known {
                    j.confidence = Confidence::Low;
                }
            }
        }
        if i.weak {
            j.confidence = Confidence::Low;
        }
        // FAT and exFAT have no holes, so a file is never larger than the
        // volume and always has a first cluster. Without both there is no
        // reason to believe in a tail of zeros.
        let held = u64::from(vol.count) * vol.cluster;
        let reach = if i.size > held || room == 0 {
            i.valid
        } else {
            i.size
        };
        if i.size > held {
            j.notes
                .push("Its recorded size is larger than the space in this source.".into());
        }
        let (extents, got) = fit(extents, i.valid, reach, cx.src.len());
        let size = if got < i.size {
            j.integrity = if got == 0 {
                Integrity::Corrupt
            } else if j.integrity == Integrity::Corrupt {
                j.integrity
            } else {
                Integrity::Partial
            };
            j.confidence = Confidence::Low;
            j.notes
                .push(format!("Only {got} of {} bytes could be located.", i.size));
            if got == 0 { i.size } else { got }
        } else {
            i.size
        };
        if i.deleted && starts_blank(cx.src, &extents) {
            j.confidence = Confidence::Low;
            j.notes.push(BLANK_NOTE.into());
        }
        if f.folder.split('/').any(|p| p == UNKNOWN_FOLDER) {
            j.notes
                .push("A folder name in its path is lost and is shown as ?.".into());
        }
        let owner = if i.deleted {
            *known
                .entry((i.first, i.size, i.modified))
                .or_insert(items.len())
        } else {
            items.len()
        };
        owners.push(owner);
        if i.deleted && owner == items.len() {
            for e in &extents {
                if let Some(o) = e.offset {
                    runs.push((o, o + e.len, owner));
                }
            }
        }
        let path = budget.join(&f.folder, &i.name);
        items.push(Artifact {
            id: items.len() as u64 + 1,
            name: i.name,
            size,
            modified: i.modified,
            content: if size == 0 {
                Content::Inline(Vec::new())
            } else {
                Content::Extents(extents)
            },
            provenance: cx.provenance(&format!("{format} folder entry"), path, j),
        });
    }
    flag_conflicts(&mut items, runs, &owners);
    if still_there > 0 {
        warnings.push(format!(
            "{still_there} deleted entries were left out because the same file still exists under \
             another name or in another folder."
        ));
    }
    if repeats > 0 {
        warnings.push(format!(
            "{repeats} deleted entries were left out because they point to the same content as \
             other results, and there were too many to list."
        ));
    }
    if no_place > 0 {
        warnings.push(format!(
            "{no_place} deleted entries were left out because they no longer say where the \
             content was."
        ));
    }
    Ok(ScanReport {
        artifacts: items,
        warnings,
    })
}

pub const SHORT_SOURCE: &str = "The source ends before the volume does. Files in the missing part \
    cannot be recovered; the image may be incomplete.";

pub const BLANK_NOTE: &str = "The start of the content is only zeros. The drive has probably \
    erased this space already, as SSDs do after deletion.";

/// Two deleted files cannot both own the same space, and nothing recorded
/// says which was written last. `owners` maps each item to the owner number
/// its runs were listed under.
pub fn flag_conflicts(items: &mut [Artifact], runs: Vec<(u64, u64, usize)>, owners: &[usize]) {
    let hits = overlapping(runs, items.len());
    for (a, owner) in items.iter_mut().zip(owners) {
        if hits[*owner] {
            a.provenance.confidence = Confidence::Low;
            a.provenance.notes.push(
                "Another deleted file used some of the same space, so one of the two was \
                 overwritten."
                    .into(),
            );
        }
    }
}
