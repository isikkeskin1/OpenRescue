use crate::boot::NtfsGeometry;
use crate::cluster::{BLANK_NOTE, SHORT_SOURCE, flag_conflicts};
use crate::util::*;
use crate::{Context, Judged};
use rescue_core::{
    Artifact, Confidence, Content, Extent, Integrity, Result, ScanReport, Source, State,
};
use std::collections::{HashMap, HashSet};

const ROOT: u64 = 5;
/// Records below this describe the filesystem itself.
const FIRST_USER_RECORD: u64 = 24;
const MAX_DEPTH: usize = 512;
/// Keeps every byte count below 2^63, with clusters of up to 2 MiB.
const MAX_VCN: u64 = 1 << 41;
/// Windows limits an attribute list to 256 KiB.
const MAX_LIST: u64 = 1 << 20;
/// A sparse file may be larger than its volume. Past this many times the size
/// of the source, a hole is taken for damage, as exporting it would only fill
/// the destination with zeros.
const MAX_HOLES: u64 = 64;
const COMPRESSED: u16 = 0x00FF;
const ENCRYPTED: u16 = 0x4000;

/// A run of clusters. `lcn: None` is a hole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    lcn: Option<u64>,
    len: u64,
}

/// Record number and sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Ref {
    record: u64,
    seq: u16,
}

impl Ref {
    fn parse(b: &[u8], o: usize) -> Option<Self> {
        let v = u64_at(b, o)?;
        Some(Self {
            record: v & 0xFFFF_FFFF_FFFF,
            seq: (v >> 48) as u16,
        })
    }
    /// Freeing a record advances its sequence number, so a reference made
    /// while a now deleted record was in use is one behind.
    fn matches(self, seq: u16, in_use: bool) -> bool {
        let next = match self.seq.wrapping_add(1) {
            0 => 1,
            n => n,
        };
        self.seq == seq || (!in_use && next == seq)
    }
}

/// A record with its fix-ups applied.
struct Record {
    data: Vec<u8>,
    seq: u16,
    in_use: bool,
    is_dir: bool,
    base: Ref,
}

/// Restores the last two bytes of each 512-byte stride, which NTFS replaces to
/// detect torn writes. Returns `None` if a stride does not match.
fn open_record(mut b: Vec<u8>) -> Option<Record> {
    if !b.starts_with(b"FILE") {
        return None;
    }
    let (at, count) = (usize::from(u16_at(&b, 4)?), usize::from(u16_at(&b, 6)?));
    if count != b.len() / 512 + 1 || at + count * 2 > 510 {
        return None;
    }
    let mark = [b[at], b[at + 1]];
    for i in 1..count {
        let end = i * 512 - 2;
        if b[end..end + 2] != mark {
            return None;
        }
        let fix = at + i * 2;
        (b[end], b[end + 1]) = (b[fix], b[fix + 1]);
    }
    let flags = u16_at(&b, 22)?;
    Some(Record {
        seq: u16_at(&b, 16)?,
        in_use: flags & 1 != 0,
        is_dir: flags & 2 != 0,
        base: Ref::parse(&b, 32)?,
        data: b,
    })
}

struct Attr<'a> {
    kind: u32,
    named: bool,
    name: &'a [u8],
    flags: u16,
    body: Body<'a>,
}

enum Body<'a> {
    Resident(&'a [u8]),
    Runs {
        vcn: u64,
        last: u64,
        runs: &'a [u8],
        size: u64,
        init: u64,
    },
}

/// Attributes up to the first malformed one, and whether all were sound.
fn attrs(r: &Record) -> (Vec<Attr<'_>>, bool) {
    let mut out = Vec::new();
    let used = u32_at(&r.data, 24).map_or(0, |u| (u as usize).min(r.data.len()));
    let mut at = usize::from(u16_at(&r.data, 20).unwrap_or(0));
    loop {
        let Some(rest) = r.data.get(at..used) else {
            return (out, false);
        };
        if u32_at(rest, 0) == Some(u32::MAX) {
            return (out, true);
        }
        let Some((attr, len)) = attr(rest) else {
            return (out, false);
        };
        out.push(attr);
        at += len;
    }
}

fn attr(b: &[u8]) -> Option<(Attr<'_>, usize)> {
    let len = u32_at(b, 4)? as usize;
    if len < 24 {
        return None;
    }
    let b = b.get(..len)?;
    let name_len = usize::from(b[9]) * 2;
    let name_at = usize::from(u16_at(b, 10)?);
    let body = if b[8] == 0 {
        let at = usize::from(u16_at(b, 20)?);
        Body::Resident(b.get(at..at.checked_add(u32_at(b, 16)? as usize)?)?)
    } else {
        let vcn = u64_at(b, 16)?;
        // Only the first segment of a split attribute carries its sizes.
        let (size, init) = (u64_at(b, 48)?, u64_at(b, 56)?);
        Body::Runs {
            vcn,
            last: u64_at(b, 24)?,
            runs: b.get(usize::from(u16_at(b, 32)?)..)?,
            size,
            init,
        }
    };
    let attr = Attr {
        kind: u32_at(b, 0)?,
        named: name_len > 0,
        name: b.get(name_at..name_at + name_len).unwrap_or(&[]),
        flags: u16_at(b, 12)?,
        body,
    };
    Some((attr, len))
}

/// Decodes a mapping-pairs list. The flag is false when it is malformed or
/// points outside the volume; runs before that point are kept.
fn decode_runs(b: &[u8], clusters: u64) -> (Vec<Run>, bool) {
    let mut out = Vec::new();
    let (mut at, mut lcn, mut total) = (0usize, 0i64, 0u64);
    loop {
        let Some(&head) = b.get(at) else {
            return (out, false);
        };
        if head == 0 {
            return (out, true);
        }
        let (n, m) = (usize::from(head & 15), usize::from(head >> 4));
        let run = (|| {
            if n == 0 || n > 8 || m > 8 {
                return None;
            }
            let len = signed(b.get(at + 1..at + 1 + n)?);
            let len = u64::try_from(len).ok().filter(|l| *l > 0)?;
            total = total.checked_add(len).filter(|t| *t <= MAX_VCN)?;
            if m == 0 {
                return Some(Run { lcn: None, len });
            }
            lcn = lcn.checked_add(signed(b.get(at + 1 + n..at + 1 + n + m)?))?;
            let start = u64::try_from(lcn).ok()?;
            (start.checked_add(len)? <= clusters).then_some(Run {
                lcn: Some(start),
                len,
            })
        })();
        let Some(run) = run else {
            return (out, false);
        };
        out.push(run);
        at += 1 + n + m;
    }
}

fn signed(b: &[u8]) -> i64 {
    let mut v = [if b.last().is_some_and(|x| x & 0x80 != 0) {
        0xFF
    } else {
        0
    }; 8];
    v[..b.len()].copy_from_slice(b);
    i64::from_le_bytes(v)
}

#[derive(Default)]
struct Parts {
    /// Parent, name, modified time, and rank (lower is preferred).
    names: Vec<(Ref, String, Option<i64>, u8)>,
    modified: Option<i64>,
    resident: Option<Vec<u8>>,
    /// First cluster number, last cluster number and runs of each segment.
    segments: Vec<(u64, u64, Vec<Run>)>,
    size: Option<(u64, u64)>,
    data_flags: u16,
    /// Plain reason why the unnamed stream is not the real content.
    special: Option<&'static str>,
    streams: u32,
    list: Option<Vec<Ref>>,
    damaged: bool,
}

/// A stream located by its runs.
#[derive(Default)]
struct Stream {
    /// Offset in the stream and place in the source.
    runs: Vec<(u64, Extent)>,
    size: u64,
}

impl Stream {
    fn new(extents: &[Extent], size: u64) -> Self {
        let mut s = Self::default();
        for e in extents {
            s.append(*e);
        }
        s.size = size.min(extents.iter().map(|e| e.len).sum());
        s
    }
    fn append(&mut self, e: Extent) {
        let at = self.runs.last().map_or(0, |(at, e)| at + e.len);
        self.runs.push((at, e));
    }
    fn read(&self, src: &dyn Source, mut at: u64, len: usize) -> Option<Vec<u8>> {
        // Checked before allocating, as `len` may come from the volume.
        if at.checked_add(len as u64)? > self.size || len as u64 > src.len() {
            return None;
        }
        let mut buf = vec![0; len];
        let mut done = 0;
        while done < len {
            let i = self
                .runs
                .partition_point(|(s, _)| *s <= at)
                .checked_sub(1)?;
            let (start, e) = self.runs[i];
            let skip = at - start;
            let n = (e.len.checked_sub(skip)?).min((len - done) as u64) as usize;
            if n == 0 {
                return None;
            }
            if let Some(o) = e.offset {
                src.read_exact_at(o.checked_add(skip)?, &mut buf[done..done + n])
                    .ok()?;
            }
            done += n;
            at += n as u64;
        }
        Some(buf)
    }
}

struct Ntfs<'a> {
    src: &'a dyn Source,
    g: &'a NtfsGeometry,
    mft: Stream,
    /// Remaining attribute-list bytes and extension records to read. Sound
    /// volumes stay far below both; hostile ones could otherwise make every
    /// record refer to the same large list.
    list_budget: u64,
    ext_budget: u64,
}

struct Folder {
    name: String,
    parent: Ref,
    seq: u16,
    in_use: bool,
}

impl Ntfs<'_> {
    fn extents(&self, runs: &[Run]) -> Vec<Extent> {
        let mut out = Vec::new();
        for r in runs {
            let e = Extent {
                offset: r.lcn.map(|l| l * self.g.cluster),
                len: r.len * self.g.cluster,
            };
            push(&mut out, e);
        }
        out
    }

    fn record(&self, n: u64) -> Option<Record> {
        let at = n.checked_mul(self.g.record as u64)?;
        open_record(self.mft.read(self.src, at, self.g.record)?)
    }

    fn collect(&mut self, r: &Record, p: &mut Parts) {
        let (list, sound) = attrs(r);
        p.damaged |= !sound;
        for a in list {
            match (a.kind, a.body) {
                (0x10, Body::Resident(b)) => p.modified = u64_at(b, 8).and_then(filetime),
                (0x20, body) => {
                    let bytes = match body {
                        Body::Resident(b) => Some(b.to_vec()),
                        Body::Runs {
                            runs, size, vcn: 0, ..
                        } if size <= self.list_budget.min(MAX_LIST) => {
                            self.list_budget -= size;
                            let (runs, _) = decode_runs(runs, self.g.clusters);
                            Stream::new(&self.extents(&runs), size).read(self.src, 0, size as usize)
                        }
                        Body::Runs { .. } => None,
                    };
                    match bytes {
                        Some(b) => p.list = Some(parse_list(&b)),
                        None => p.damaged = true,
                    }
                }
                (0x30, Body::Resident(b)) => {
                    if let Some(n) = file_name(b) {
                        p.names.push(n);
                    }
                }
                (0x80, _) if a.named => {
                    p.streams += 1;
                    let wof: Vec<u8> = "WofCompressedData"
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .collect();
                    if a.name == wof {
                        p.special = Some("Windows stored this file in compact (WOF) form");
                    }
                }
                (0x80, Body::Resident(b)) => {
                    p.resident = Some(b.to_vec());
                    p.data_flags |= a.flags & ENCRYPTED;
                }
                (
                    0x80,
                    Body::Runs {
                        vcn,
                        last,
                        runs,
                        size,
                        init,
                    },
                ) => {
                    let (runs, sound) = decode_runs(runs, self.g.clusters);
                    p.damaged |= !sound;
                    if vcn == 0 {
                        p.size = Some((size, init));
                    }
                    p.data_flags |= a.flags;
                    p.segments.push((vcn, last, runs));
                }
                (0xC0, Body::Resident(b)) => match u32_at(b, 0) {
                    Some(0x8000_0013) => {
                        p.special = Some("Windows Server stored this file deduplicated");
                    }
                    Some(t) if t & 0xFFFF_0FFF == 0x9000_001A => {
                        p.special =
                            Some("this is a cloud placeholder and may never have held data");
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    /// Reads the extension records named by the attribute list.
    fn extend(&mut self, me: Ref, in_use: bool, p: &mut Parts) {
        let Some(list) = p.list.take() else { return };
        let mut seen = HashSet::from([me.record]);
        for r in list {
            if !seen.insert(r.record) {
                continue;
            }
            if self.ext_budget == 0 {
                p.damaged = true;
                return;
            }
            self.ext_budget -= 1;
            // The extension must point back here, or it was reused.
            let ext = self.record(r.record).filter(|x| {
                x.base.record == me.record
                    && x.base.matches(me.seq, in_use)
                    && r.matches(x.seq, x.in_use)
            });
            match ext {
                Some(x) => self.collect(&x, p),
                None => p.damaged = true,
            }
        }
    }

    /// Runs in file order up to the first gap, and whether they are complete.
    fn layout(&self, p: &mut Parts) -> (Vec<Run>, bool) {
        p.segments.sort_by_key(|s| s.0);
        let mut next = 0u64;
        let mut out = Vec::new();
        for (vcn, last, runs) in &p.segments {
            let len: u64 = runs.iter().map(|r| r.len).sum();
            if *vcn != next || next + len > MAX_VCN {
                return (out, false);
            }
            out.extend(runs);
            next += len;
            // `last` is -1 for an empty stream.
            if last.wrapping_add(1) != next {
                return (out, false);
            }
        }
        (out, true)
    }

    fn load_mft(&mut self) -> Option<()> {
        let g = self.g;
        let first = [g.mft, g.mirror]
            .iter()
            .find_map(|at| open_record(self.src.read_vec(*at, g.record).ok()?))?;
        let mut p = Parts::default();
        self.collect(&first, &mut p);
        let list = p.list.take().unwrap_or_default();
        let me = Ref {
            record: 0,
            seq: first.seq,
        };
        // A split table lists its own pieces in order, each reachable through
        // the pieces before it.
        let mut next = 0;
        self.grow_mft(&mut p, &mut next);
        for r in list {
            if r.record != 0 {
                p.list = Some(vec![r]);
                self.extend(me, true, &mut p);
                self.grow_mft(&mut p, &mut next);
            }
        }
        (self.mft.size >= g.record as u64).then_some(())
    }

    fn grow_mft(&mut self, p: &mut Parts, next: &mut u64) {
        p.segments.sort_by_key(|s| s.0);
        for (vcn, _, runs) in p.segments.drain(..) {
            if vcn != *next {
                continue;
            }
            for r in runs {
                if r.len > MAX_VCN - *next {
                    break;
                }
                *next += r.len;
                self.mft.append(Extent {
                    offset: r.lcn.map(|l| l * self.g.cluster),
                    len: r.len * self.g.cluster,
                });
            }
        }
        self.mft.size = p.size.map_or(0, |s| s.0).min(*next * self.g.cluster);
    }

    fn load_bitmap(&mut self, held: u64) -> Option<Bitmap> {
        let r = self.record(6).filter(|r| r.in_use)?;
        let mut p = Parts::default();
        self.collect(&r, &mut p);
        let me = Ref {
            record: 6,
            seq: r.seq,
        };
        self.extend(me, true, &mut p);
        let mut out = Bitmap::new(held);
        let mut bit = 0;
        let mut fill = |data: &[u8]| {
            for byte in data {
                for i in 0..8 {
                    if byte >> i & 1 == 1 {
                        out.set(bit + i);
                    }
                }
                bit += 8;
            }
        };
        let need = held.div_ceil(8);
        if let Some(b) = &p.resident {
            fill(b.get(..need as usize)?);
        } else {
            let (runs, _) = self.layout(&mut p);
            let s = Stream::new(&self.extents(&runs), p.size?.0);
            let mut at = 0;
            while at < need {
                let n = (need - at).min(1 << 20);
                fill(&s.read(self.src, at, n as usize)?);
                at += n;
            }
        }
        out.index();
        Some(out)
    }
}

fn parse_list(b: &[u8]) -> Vec<Ref> {
    let mut out: Vec<Ref> = Vec::new();
    let mut at = 0;
    while let Some(rest) = b.get(at..) {
        let (Some(len), Some(r)) = (u16_at(rest, 4), Ref::parse(rest, 16)) else {
            break;
        };
        if len < 26 {
            break;
        }
        if out.last() != Some(&r) {
            out.push(r);
        }
        at += usize::from(len);
    }
    out
}

fn file_name(b: &[u8]) -> Option<(Ref, String, Option<i64>, u8)> {
    let len = usize::from(u8_at(b, 64)?) * 2;
    let units: Vec<u16> = b
        .get(66..66 + len)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    if units.is_empty() {
        return None;
    }
    let rank = match u8_at(b, 65)? {
        1 | 3 => 0,
        0 => 1,
        _ => 2,
    };
    Some((
        Ref::parse(b, 0)?,
        String::from_utf16_lossy(&units),
        u64_at(b, 16).and_then(filetime),
        rank,
    ))
}

fn filetime(t: u64) -> Option<i64> {
    (t > 0 && t <= i64::MAX as u64).then(|| (t / 10_000_000) as i64 - 11_644_473_600)
}

pub fn scan(cx: &Context, g: &NtfsGeometry) -> Result<ScanReport> {
    let src = cx.src;
    let mut warnings = Vec::new();
    let mut fs = Ntfs {
        src,
        g,
        mft: Stream::default(),
        list_budget: src.len(),
        ext_budget: src.len() / g.record as u64,
    };
    if fs.load_mft().is_none() {
        return Err(rescue_core::Error::invalid(
            "NTFS volume",
            "the master file table cannot be read; search by content instead",
        ));
    }
    let held = g.clusters.min(src.len().div_ceil(g.cluster));
    if held < g.clusters {
        warnings.push(SHORT_SOURCE.into());
    }
    let bitmap = fs.load_bitmap(held);
    if bitmap.is_none() {
        warnings.push(
            "The record of used space could not be read, so overwritten files cannot be told \
             apart from intact ones."
                .into(),
        );
    }

    let rec = g.record as u64;
    // Holes read as zeros and need no source space, so the table's own size
    // field is not a bound on the work.
    let total = (fs.mft.size / rec).min(src.len() / rec);
    cx.job.set_total(total);
    let per_chunk = (1 << 20) / rec;
    let mut folders: HashMap<u64, Folder> = HashMap::new();
    let mut items: Vec<Artifact> = Vec::new();
    let mut parents: Vec<Option<Ref>> = Vec::new();
    let mut runs = Vec::new();
    let (mut torn, mut unread, mut empty) = (0u64, 0u64, 0u64);

    let mut n = 0;
    while n < total {
        cx.job.check()?;
        cx.job.set_done(n);
        let count = per_chunk.min(total - n);
        let chunk = fs.mft.read(src, n * rec, (count * rec) as usize);
        for i in 0..count {
            let single;
            let raw = match &chunk {
                Some(c) => &c[(i * rec) as usize..((i + 1) * rec) as usize],
                None => match fs.mft.read(src, (n + i) * rec, g.record) {
                    Some(r) => {
                        single = r;
                        &single[..]
                    }
                    None => {
                        unread += 1;
                        continue;
                    }
                },
            };
            if raw[..4] == [0; 4] {
                continue;
            }
            let Some(r) = open_record(raw.to_vec()) else {
                torn += 1;
                continue;
            };
            if r.base.record != 0 || r.base.seq != 0 {
                continue;
            }
            let me = Ref {
                record: n + i,
                seq: r.seq,
            };
            let mut p = Parts::default();
            fs.collect(&r, &mut p);
            fs.extend(me, r.in_use, &mut p);
            p.names.sort_by_key(|x| x.3);
            if r.is_dir {
                if let Some((parent, name, _, _)) = p.names.into_iter().next() {
                    let f = Folder {
                        name,
                        parent,
                        seq: r.seq,
                        in_use: r.in_use,
                    };
                    folders.insert(me.record, f);
                }
                continue;
            }
            if me.record < FIRST_USER_RECORD || (r.in_use && !cx.include_existing) {
                continue;
            }
            match fs.judge(cx, me, &r, p, bitmap.as_ref(), items.len(), &mut runs) {
                Some((a, parent)) => {
                    items.push(a);
                    parents.push(parent);
                }
                None if !r.in_use => empty += 1,
                None => {}
            }
        }
        n += count;
    }
    cx.job.set_done(total);

    let owners: Vec<usize> = (0..items.len()).collect();
    flag_conflicts(&mut items, runs, &owners);
    let mut budget = PathBudget::new();
    let mut keep = Vec::with_capacity(items.len());
    for (mut a, parent) in items.into_iter().zip(parents) {
        cx.job.check()?;
        if let Some(parent) = parent {
            let folder = folder_path(&folders, parent);
            if folder == "$Extend" || folder.starts_with("$Extend/") {
                continue;
            }
            if folder.split('/').next() == Some(UNKNOWN_FOLDER) {
                a.provenance.notes.push(
                    "The folder it was in is gone or was reused; the unknown part of the path is \
                     shown as ?."
                        .into(),
                );
            }
            a.provenance.original_path = budget.join(&folder, &a.name);
        }
        a.id = keep.len() as u64 + 1;
        keep.push(a);
    }

    if torn > 0 {
        warnings.push(format!("{torn} file records are damaged and were skipped."));
    }
    if unread > 0 {
        warnings.push(format!("{unread} file records could not be read."));
    }
    if empty > 0 {
        warnings.push(format!(
            "{empty} deleted records no longer describe any content and were left out."
        ));
    }
    Ok(ScanReport {
        artifacts: keep,
        warnings,
    })
}

/// Path of a folder from the root, starting with `?` where it is unknown.
fn folder_path(folders: &HashMap<u64, Folder>, mut at: Ref) -> String {
    let mut parts: Vec<&str> = Vec::new();
    while at.record != ROOT {
        let folder = folders
            .get(&at.record)
            .filter(|f| at.matches(f.seq, f.in_use));
        // The depth limit also ends loops between folders.
        match folder {
            Some(f) if parts.len() < MAX_DEPTH => {
                parts.push(&f.name);
                at = f.parent;
            }
            Some(_) => {
                parts = vec![UNKNOWN_FOLDER];
                break;
            }
            None => {
                parts.push(UNKNOWN_FOLDER);
                break;
            }
        }
    }
    parts.reverse();
    parts.join("/")
}

impl Ntfs<'_> {
    #[allow(clippy::too_many_arguments)]
    fn judge(
        &self,
        cx: &Context,
        me: Ref,
        r: &Record,
        mut p: Parts,
        bitmap: Option<&Bitmap>,
        owner: usize,
        claims: &mut Vec<(u64, u64, usize)>,
    ) -> Option<(Artifact, Option<Ref>)> {
        let deleted = !r.in_use;
        let mut j = Judged {
            state: if deleted {
                State::Deleted
            } else {
                State::Existing
            },
            integrity: Integrity::Unchecked,
            confidence: Confidence::High,
            notes: Vec::new(),
        };
        let links = p
            .names
            .iter()
            .filter(|n| n.3 < 2)
            .map(|n| (n.0, &n.1))
            .collect::<HashSet<_>>()
            .len();
        let (name, parent, name_time) = match p.names.first() {
            Some((parent, name, time, _)) => (name.clone(), Some(*parent), *time),
            None => {
                j.notes
                    .push("Its name is lost; the number of its file record is shown.".into());
                (format!("record_{}", me.record), None, None)
            }
        };
        if links > 1 {
            j.notes
                .push(format!("The file had {links} names; one is shown."));
        }
        if p.streams > 0 && p.special.is_none() {
            j.notes.push(format!(
                "It also has {} named data streams, which are not recovered.",
                p.streams
            ));
        }

        let compressed = p.data_flags & COMPRESSED != 0;
        if p.data_flags & ENCRYPTED != 0 {
            p.special =
                Some("Windows encrypted this file (EFS), and only its owner's key opens it");
        } else if compressed {
            p.special = Some("Windows stored this file compressed");
        }
        let stored = p.resident.is_none();
        let (size, content);
        if let Some(why) = p.special {
            size = p
                .size
                .map(|s| s.0)
                .or(p.resident.as_ref().map(|b| b.len() as u64))
                .unwrap_or(0);
            // With no extents, an export fails instead of writing bytes that
            // are not the file.
            content = Content::Extents(Vec::new());
            j.confidence = Confidence::Low;
            j.notes.push(format!(
                "Found but not recoverable here: {why}, so its stored bytes are not its content."
            ));
        } else if let Some(b) = p.resident.take() {
            size = b.len() as u64;
            content = Content::Inline(b);
            if deleted && size > 0 {
                j.notes
                    .push("The whole content was kept inside the file record.".into());
            }
        } else {
            let (full, init) = p.size?;
            let (runs, whole) = self.layout(&mut p);
            let init = init.min(full);
            if deleted && full > 0 && runs.is_empty() {
                return None;
            }
            let (extents, got) = fit(self.extents(&runs), init, full, self.src.len());
            // Sizes past the recorded runs are damage, not a zero tail.
            let mapped: u64 = runs.iter().map(|r| r.len * self.g.cluster).sum();
            let (extents, got) = if got > mapped {
                fit(extents, mapped.min(got), mapped.min(got), self.src.len())
            } else {
                (extents, got)
            };
            let limit = self.src.len().saturating_mul(MAX_HOLES);
            let (extents, kept) = limit_holes(extents, limit);
            if kept < got {
                j.notes.push(
                    "It claims a gap far larger than this source, which is probably damage; the \
                     file is cut off there."
                        .into(),
                );
            }
            let got = kept;
            let only_holes = full > 0 && runs.iter().all(|r| r.lcn.is_none());
            if init < full {
                j.notes.push(format!(
                    "Only the first {init} bytes were ever written; the rest reads as zeros."
                ));
            }
            let holes: u64 = extents
                .iter()
                .filter(|e| e.offset.is_none())
                .map(|e| e.len)
                .sum();
            if holes > 0 && init == full {
                j.notes.push(format!(
                    "The file has gaps: {holes} of {full} bytes were never stored and read as \
                     zeros."
                ));
            }
            if deleted {
                // The layout is known exactly, but nothing proves the space
                // was not used and freed again in between.
                j.confidence = j.confidence.min(Confidence::Medium);
                let (mut need, mut used) = (0, 0);
                for e in &extents {
                    let Some(o) = e.offset else { continue };
                    claims.push((o, o + e.len, owner));
                    let n = e.len.div_ceil(self.g.cluster);
                    need += n;
                    used += bitmap.map_or(0, |b| b.count(o / self.g.cluster, n));
                }
                if used > 0 {
                    j.confidence = Confidence::Low;
                    j.integrity = if used == need {
                        Integrity::Corrupt
                    } else {
                        Integrity::Partial
                    };
                    j.notes.push(format!(
                        "{used} of the {need} clusters it needs now belong to other files, so \
                         that part of the content is not the original."
                    ));
                }
                if bitmap.is_none() {
                    j.confidence = Confidence::Low;
                } else if used == 0 && need > 0 {
                    j.notes.push(
                        "Its exact location is recorded and that space is not in use now. It \
                         could still have been reused for a while in between."
                            .into(),
                    );
                }
                if starts_blank(self.src, &extents) {
                    j.confidence = Confidence::Low;
                    j.notes.push(BLANK_NOTE.into());
                }
            }
            if got < full || !whole {
                j.confidence = Confidence::Low;
                if j.integrity != Integrity::Corrupt {
                    j.integrity = if got == 0 {
                        Integrity::Corrupt
                    } else {
                        Integrity::Partial
                    };
                }
                j.notes
                    .push(format!("Only {got} of {full} bytes could be located."));
            }
            if only_holes {
                j.confidence = Confidence::Low;
                j.integrity = Integrity::Partial;
                j.notes
                    .push("None of its content was ever stored; it would be only zeros.".into());
            }
            size = if got == 0 { full } else { got };
            content = if size == 0 {
                Content::Inline(Vec::new())
            } else {
                Content::Extents(extents)
            };
        }
        if p.damaged {
            j.confidence = Confidence::Low;
            if stored && j.integrity == Integrity::Unchecked {
                j.integrity = Integrity::Partial;
            }
            j.notes
                .push("Its file record is partly damaged, so details may be missing.".into());
        }
        let artifact = Artifact {
            id: 0,
            name,
            size,
            modified: p.modified.or(name_time),
            content,
            provenance: cx.provenance("NTFS file record", None, j),
        };
        Some((artifact, parent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_with_holes_and_negative_steps() {
        // Example list: 0x18 clusters at 0x5634, a hole of 4, then a step back.
        let b = [0x21, 0x18, 0x34, 0x56, 0x01, 0x04, 0x11, 0x02, 0xF0, 0x00];
        let (runs, ok) = decode_runs(&b, 1 << 20);
        assert!(ok);
        let run = |lcn, len| Run { lcn, len };
        assert_eq!(
            runs,
            [run(Some(0x5634), 0x18), run(None, 4), run(Some(0x5624), 2)]
        );
        assert!(!decode_runs(&b, 100).1, "outside the volume");
        assert!(!decode_runs(&b[..3], 1 << 20).1, "cut off");
        assert!(!decode_runs(&[0x11, 1, 0xF0, 0], 1 << 20).1, "before start");
        assert!(!decode_runs(&[0xFF; 20], 1 << 20).1);
    }

    #[test]
    fn deleted_records_match_references_made_before() {
        let r = |seq| Ref { record: 9, seq };
        assert!(r(4).matches(4, true) && r(4).matches(5, false));
        assert!(!r(4).matches(5, true) && !r(4).matches(6, false));
        assert!(r(u16::MAX).matches(1, false));
    }
}
