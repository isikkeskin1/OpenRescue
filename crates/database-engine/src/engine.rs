//! Walks what SQLite can still see, then searches everything it cannot.

use crate::format::*;
use crate::journal::{self, Opened};
use crate::pager::{Image, Pager, View, Wal, valid_page_size, wal_page_size};
use crate::scan::{Damage, Scanner};
use crate::schema::{fits, parse_table};
use crate::*;
use rescue_core::{Confidence, Error, Job, Result, Source};
use std::cell::Cell as Counter;
use std::collections::hash_map::{Entry, RandomState};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};

const MAGIC: &[u8; 16] = b"SQLite format 3\0";
/// Values above this are reported, not loaded.
const MAX_PAYLOAD: u64 = 256 << 20;
const MAX_NOTED: usize = 10_000;
const SCHEMA: usize = 0;

/// What a page is used for in the current database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Table(usize),
    Index,
    Overflow,
    Trunk,
    Free,
    /// Reachable from this table, but unusable.
    Broken(Option<usize>),
    /// Pointer map and lock-byte pages hold no rows.
    System,
}

struct LiveRow {
    rowid: Option<i64>,
    record: Decoded,
    serials: Vec<u64>,
    page: u32,
    spilled: bool,
    note: Option<String>,
}

struct Payload {
    serials: Vec<u64>,
    record: Decoded,
    chain: Vec<u32>,
    problem: Option<&'static str>,
}

struct Candidate {
    table: Option<usize>,
    attribution: Attribution,
    rowid: Option<i64>,
    serials: Vec<u64>,
    record: Decoded,
    spilled: bool,
    damage: Option<Damage>,
    hint: Option<RowState>,
    found_in: FoundIn,
    page: u32,
    confidence: Confidence,
    notes: Vec<String>,
}

/// Where a page image being searched came from.
struct Place {
    base: FoundIn,
    owner: Option<usize>,
    /// The page is in use: its listed cells are live and already collected.
    live: bool,
    hint: Option<RowState>,
    view: View,
    /// First byte that can hold cells when the page header is gone.
    from: usize,
}

#[derive(Default)]
struct Evidence {
    free_pages: u64,
    free_pages_with_data: u64,
    freeblock_bytes: u64,
    freeblock_data: u64,
    unallocated_data: u64,
}

struct Engine<'a> {
    pager: Pager<'a>,
    g: Geometry,
    job: &'a Job,
    header: Option<Vec<u8>>,
    pages: u32,
    roles: HashMap<u32, Role>,
    tables: Vec<TableInfo>,
    /// Column counts of ordinary indexes; `None` for one we could not learn.
    index_shapes: Vec<Option<usize>>,
    damaged: Vec<DamagedPage>,
    damaged_tables: HashSet<usize>,
    warnings: Vec<String>,
    declared_free: u32,
    journal: Option<JournalInfo>,
    chain_budget: Counter<u64>,
    visited: u64,
}

/// Describes a database without returning rows. Pass the files found beside it
/// in `sidecars`, or the result may show uncommitted or outdated content.
pub fn analyze(db: &dyn Source, sidecars: Sidecars, job: &Job) -> Result<Analysis> {
    let mut e = Engine::open(db, sidecars, job)?;
    e.load(&mut |_, _| {})?;
    let mut ev = Evidence::default();
    let base = e.visited;
    for (i, page) in e.all_pages().into_iter().enumerate() {
        job.check()?;
        if let Some(img) = e.pager.read(page, View::Current) {
            e.weigh(page, &img, &mut ev);
        }
        job.set_done(base + i as u64 + 1);
    }
    Ok(e.into_analysis(&ev))
}

/// Returns live rows and everything recoverable beyond them. Pass the files
/// found beside the database in `sidecars`.
pub fn recover(
    db: &dyn Source,
    sidecars: Sidecars,
    options: &RecoverOptions,
    job: &Job,
) -> Result<Recovery> {
    let mut e = Engine::open(db, sidecars, job)?;
    let mut c = Collector::new(options);
    e.load(&mut |table, row| c.live(table, row))?;
    let mut ev = Evidence::default();
    let mut done = e.visited;
    for page in e.all_pages() {
        job.check()?;
        done += 1;
        job.set_done(done);
        let Some(img) = e.pager.read(page, View::Current) else {
            continue;
        };
        e.weigh(page, &img, &mut ev);
        if let Some(place) = e.place(page, &img) {
            for x in e.search(page, &img, &place) {
                c.add(x, &e);
            }
        }
        // The main file may still hold an older copy of a page in the WAL.
        let replaced = e
            .pager
            .wal
            .as_ref()
            .is_some_and(|w| w.current.contains_key(&page));
        if replaced
            && let Some(old) = e.pager.read(page, View::File)
            && old.data != img.data
        {
            let place = Place {
                base: FoundIn::ReplacedPage,
                owner: e.owner(page),
                live: false,
                hint: None,
                view: View::File,
                from: if page == 1 { 100 } else { 0 },
            };
            for x in e.search(page, &old, &place) {
                c.add(x, &e);
            }
        }
    }
    // What the unfinished transaction wrote comes after everything committed, so
    // that only rows it changed are blamed on it.
    let mut undone: Vec<u32> = e
        .pager
        .journal
        .iter()
        .flat_map(|j| j.originals.keys().copied())
        .collect();
    if let Some(j) = &e.pager.journal {
        undone.extend(j.pages.saturating_add(1)..=e.pager.file_pages());
    }
    undone.sort_unstable();
    for page in undone {
        job.check()?;
        let Some(raw) = e.pager.read(page, View::Raw) else {
            continue;
        };
        let old = e.pager.read(page, View::File);
        if old.is_some_and(|old| old.data == raw.data) {
            continue;
        }
        let place = Place {
            base: FoundIn::UncommittedPage,
            owner: e.owner(page),
            live: false,
            hint: Some(RowState::Unknown),
            view: View::Raw,
            from: if page == 1 { 100 } else { 0 },
        };
        for x in e.search(page, &raw, &place) {
            c.add(x, &e);
        }
    }
    let frames = e.pager.wal.as_ref().map_or(0, |w| w.frames.len());
    for i in 0..frames {
        job.check()?;
        done += 1;
        job.set_done(done);
        let Some(w) = &e.pager.wal else { break };
        let (page, status) = (w.frames[i].page, w.frames[i].status);
        if w.current.get(&page) == Some(&i) {
            continue;
        }
        let Some(img) = e.pager.frame(i) else {
            continue;
        };
        let place = Place {
            base: FoundIn::WalFrame {
                frame: i as u64,
                status,
            },
            owner: e.owner(page),
            live: false,
            hint: (status == WalStatus::Uncommitted).then_some(RowState::Unknown),
            view: View::Frame(i),
            from: if page == 1 { 100 } else { 0 },
        };
        for x in e.search(page, &img, &place) {
            c.add(x, &e);
        }
    }
    c.settle(&e);
    if e.chain_budget.get() == 0 {
        c.warnings.push(
            "The limit on following overflow pages was reached, so some long values are incomplete."
                .into(),
        );
    }
    let sum = |f: fn(&TableInfo) -> bool| e.tables.iter().filter(|t| f(t)).count();
    let unknown = sum(|t| t.columns.is_empty() && t.root_page != 0);
    if unknown > 0 {
        c.warnings.push(format!(
            "{unknown} table definitions could not be understood. Their live rows are listed, but deleted rows cannot be matched to them."
        ));
    }
    if sum(|t| t.without_rowid) > 0 {
        c.warnings.push(
            "In WITHOUT ROWID tables, deleted rows whose first bytes were overwritten are skipped because too little survives to rebuild them."
                .into(),
        );
    }
    Ok(Recovery {
        analysis: e.into_analysis(&ev),
        rows: c.rows,
        duplicates_removed: c.duplicates,
        truncated: c.truncated,
        warnings: c.warnings,
    })
}

fn usable_header(b: &[u8]) -> Option<(usize, usize)> {
    let page = match be16(b, 16)? {
        1 => 65536,
        n => n,
    };
    let usable = page.checked_sub(usize::from(*b.get(20)?))?;
    (b.starts_with(MAGIC) && valid_page_size(page) && usable >= 480).then_some((page, usable))
}

/// Works out the page size from how many b-tree pages line up with it.
fn guess_page_size(db: &dyn Source) -> Option<usize> {
    let mut buf = vec![0; db.len().min(4 << 20) as usize];
    let mut have = 0;
    while have < buf.len() {
        match db.read_at(have as u64, &mut buf[have..]) {
            Ok(n) if n > 0 => have += n.min(buf.len() - have),
            _ => break,
        }
    }
    let mut best = (0, 0);
    for shift in 9..=16 {
        let size = 1usize << shift;
        let hits = buf[..have]
            .chunks_exact(size)
            .skip(1)
            .filter(|p| {
                PageHeader::parse(p, 2, size).is_some_and(|h| {
                    h.cells > 0
                        && (0..h.cells).all(|i| {
                            be16(p, h.pointers + 2 * i)
                                .is_some_and(|c| c >= h.content && c + 4 <= size)
                        })
                })
            })
            .count();
        if hits > 0 && hits >= best.0 {
            best = (hits, size);
        }
    }
    (best.0 > 0).then_some(best.1)
}

/// Reads the journal and explains what it means for the rows.
fn undo<'a>(
    db: &dyn Source,
    src: Option<&'a dyn Source>,
    warnings: &mut Vec<String>,
    job: &Job,
) -> Result<(Option<journal::Journal<'a>>, Option<JournalInfo>)> {
    // SQLite discards a journal beside an empty database.
    let Some(src) = src.filter(|_| !db.is_empty()) else {
        return Ok((None, None));
    };
    let mut info = JournalInfo {
        rolled_back: false,
        pages_restored: 0,
        reliable: false,
    };
    match journal::open(src, job)? {
        Opened::Finished => Ok((None, None)),
        Opened::Unusable(why) => {
            warnings.push(format!(
                "A rollback journal is present, so a transaction may have been unfinished, but {why}. Rows given as live may include changes that were never committed."
            ));
            Ok((None, Some(info)))
        }
        Opened::Hot(j) => {
            info.rolled_back = true;
            info.pages_restored = j.originals.len() as u64;
            info.reliable = !j.cut_short;
            warnings.push(format!(
                "A transaction was unfinished when this database was copied. {} pages were restored from the rollback journal, so live rows are those from before it.",
                info.pages_restored
            ));
            if j.cut_short {
                warnings.push(
                    "The rollback journal is damaged part of the way through. Rows given as live may include changes that were never committed.".into(),
                );
            }
            Ok((Some(j), Some(info)))
        }
    }
}

fn nonzero(b: &[u8]) -> bool {
    b.iter().any(|&x| x != 0)
}

impl<'a> Engine<'a> {
    fn open(db: &'a dyn Source, sidecars: Sidecars<'a>, job: &'a Job) -> Result<Self> {
        let wal = sidecars.wal;
        let mut warnings = Vec::new();
        let (journal, journal_info) = undo(db, sidecars.journal, &mut warnings, job)?;
        let head = db.read_vec(0, 100).unwrap_or_default();
        let page_size = journal
            .as_ref()
            .map(|j| j.page_size)
            .or_else(|| usable_header(&head).map(|h| h.0))
            .or_else(|| wal.and_then(wal_page_size))
            .or_else(|| guess_page_size(db))
            .ok_or_else(|| {
                Error::invalid(
                    "SQLite database",
                    "no header and no recognisable pages; the file may be encrypted or something else",
                )
            })?;
        let wal = match wal {
            Some(w) => Wal::open(w, page_size, job)?,
            None => None,
        };
        if wal.as_ref().is_some_and(|w| !w.header_valid) {
            warnings.push(
                "The WAL header is damaged or belongs to another database, so its frames are treated as leftovers.".into(),
            );
        }
        let pager = Pager {
            db,
            wal,
            journal,
            page_size,
        };
        let first = pager.read(1, View::Current).map(|i| i.data);
        let header = first.filter(|b| usable_header(b).is_some_and(|h| h.0 == page_size));
        let field = |at| header.as_ref().and_then(|h| be32(h, at)).unwrap_or(0);
        let encoding = match field(56) {
            2 => Encoding::Utf16Le,
            3 => Encoding::Utf16Be,
            _ => Encoding::Utf8,
        };
        let in_header = (field(28) != 0 && field(24) == field(92)).then(|| field(28));
        let pages = pager
            .wal
            .as_ref()
            .and_then(|w| w.pages)
            .or(pager.journal.as_ref().map(|j| j.pages))
            .or(in_header)
            .unwrap_or_else(|| pager.file_pages());
        let usable = header
            .as_ref()
            .and_then(|h| usable_header(h))
            .map_or(page_size, |h| h.1);
        let frames = pager.wal.as_ref().map_or(0, |w| w.frames.len() as u64);
        let work = u64::from(pager.file_pages()) + frames;
        let mut e = Self {
            g: Geometry {
                page: page_size,
                usable,
                encoding,
                compact_bools: header.is_none() || field(44) >= 4,
            },
            job,
            pages,
            roles: HashMap::new(),
            tables: Vec::new(),
            index_shapes: Vec::new(),
            damaged: Vec::new(),
            damaged_tables: HashSet::new(),
            warnings,
            declared_free: field(36),
            chain_budget: Counter::new(work.saturating_mul(8).saturating_add(10_000)),
            visited: 0,
            header,
            pager,
            journal: journal_info,
        };
        let created = e.pager.journal.as_ref().is_some_and(|j| j.pages == 0);
        if created {
            e.warnings.push(
                "The unfinished transaction was the first one, so the database was empty before it.".into(),
            );
            e.g.encoding = match be32(&head, 56) {
                Some(2) => Encoding::Utf16Le,
                Some(3) => Encoding::Utf16Be,
                _ => Encoding::Utf8,
            };
        } else if e.header.is_none() {
            e.warnings.push(
                "The first page is unusable. Page size and text encoding were worked out from the remaining pages, and table names are lost."
                    .into(),
            );
            e.damaged_tables.insert(SCHEMA);
            e.damage(1, "the database header is missing or invalid");
            e.g.encoding = e.guess_encoding();
        }
        let short = u64::from(e.pages) * page_size as u64 > db.len();
        if short && e.pager.wal.as_ref().is_none_or(|w| w.pages.is_none()) {
            e.warnings.push(format!(
                "The header describes {} pages of {page_size} bytes but the file holds {} bytes. The file is cut short.",
                e.pages,
                db.len()
            ));
        }
        // Reachable pages are visited once, and every page is searched once.
        job.set_total(e.all_pages().len() as u64 * 2 + frames);
        Ok(e)
    }

    fn field(&self, at: usize) -> u32 {
        self.header.as_ref().and_then(|h| be32(h, at)).unwrap_or(0)
    }

    fn damage(&mut self, page: u32, reason: impl Into<String>) {
        if self.damaged.len() < MAX_NOTED {
            self.damaged.push(DamagedPage {
                page,
                reason: reason.into(),
            });
        }
    }

    /// Latin text in UTF-16 has a zero in every other byte.
    fn guess_encoding(&self) -> Encoding {
        let (mut even, mut odd, mut total) = (0u64, 0u64, 0u64);
        for page in 2..=self.pager.file_pages().min(200) {
            let Some(img) = self.pager.read(page, View::Current) else {
                continue;
            };
            let Some(h) = PageHeader::parse(&img.data, page, self.g.usable) else {
                continue;
            };
            if h.kind != TABLE_LEAF {
                continue;
            }
            for i in 0..h.cells {
                let Some(p) = be16(&img.data, h.pointers + 2 * i)
                    .and_then(|at| cell(&img.data, at, self.g.usable, true, &self.g))
                else {
                    continue;
                };
                let local = &img.data[p.payload_at..p.payload_at + p.local];
                let Some((serials, mut at)) = record_header(local) else {
                    continue;
                };
                for t in serials {
                    let n = serial_len(t).unwrap_or(0) as usize;
                    if t >= 13 && t % 2 == 1 {
                        for (k, b) in local.iter().skip(at).take(n).enumerate() {
                            total += 1;
                            if *b == 0 {
                                *(if k % 2 == 0 { &mut even } else { &mut odd }) += 1;
                            }
                        }
                    }
                    at = at.saturating_add(n);
                }
            }
        }
        if odd * 4 > total {
            Encoding::Utf16Le
        } else if even * 4 > total {
            Encoding::Utf16Be
        } else {
            Encoding::Utf8
        }
    }

    /// Pages that exist somewhere, in order.
    fn all_pages(&self) -> Vec<u32> {
        let n = self.pager.file_pages();
        let mut v: Vec<u32> = (1..=n).collect();
        let wal = self.pager.wal.iter().flat_map(|w| w.current.keys());
        let journal = self.pager.journal.iter().flat_map(|j| j.originals.keys());
        let extra: BTreeSet<u32> = wal.chain(journal).copied().filter(|&p| p > n).collect();
        v.extend(extra);
        v
    }

    fn owner(&self, page: u32) -> Option<usize> {
        match self.roles.get(&page) {
            Some(Role::Table(t)) => Some(*t),
            Some(Role::Broken(t)) => *t,
            _ => None,
        }
    }

    fn load(&mut self, sink: &mut dyn FnMut(usize, LiveRow)) -> Result<()> {
        self.mark_system_pages();
        let mut schema = parse_table(
            "sqlite_schema",
            1,
            "CREATE TABLE sqlite_schema(type TEXT, name TEXT, tbl_name TEXT, rootpage INTEGER, sql TEXT)",
        )
        .ok_or_else(|| Error::invalid("schema", "built-in definition"))?;
        schema.sql.clear();
        self.tables.push(schema);
        if self.header.is_none() {
            return Ok(());
        }
        let mut entries = Vec::new();
        self.walk(1, Some(SCHEMA), &mut |row| {
            entries.push(row.record.values.clone());
            sink(SCHEMA, row);
        })?;
        let mut roots = Vec::new();
        for v in &entries {
            let [Value::Text(kind), Value::Text(name), _, root, sql] = &v[..] else {
                continue;
            };
            let root = match root {
                Value::Int(n) => u32::try_from(*n).unwrap_or(0),
                _ => 0,
            };
            let sql = match sql {
                Value::Text(s) => s.as_str(),
                _ => "",
            };
            if kind == "index" && root != 0 {
                roots.push((root, None));
            } else if kind == "table" {
                if root == 0 {
                    self.warnings.push(format!(
                        "{name} is a virtual table. Its content is in the companion tables that its module created."
                    ));
                }
                let info = parse_table(name, root, sql).unwrap_or_else(|| TableInfo {
                    name: name.clone(),
                    root_page: root,
                    sql: sql.to_string(),
                    columns: Vec::new(),
                    without_rowid: false,
                    dropped: false,
                    storage_order: Vec::new(),
                    key_columns: 0,
                });
                self.tables.push(info);
                if root != 0 {
                    roots.push((root, Some(self.tables.len() - 1)));
                }
            }
        }
        self.walk_freelist()?;
        for (root, table) in roots {
            match table {
                Some(t) => self.walk(root, table, &mut |row| sink(t, row))?,
                None => {
                    let mut shape = None;
                    self.walk(root, None, &mut |row| {
                        shape.get_or_insert(row.record.values.len());
                    })?;
                    self.index_shapes.push(shape);
                }
            }
        }
        self.find_dropped_tables();
        Ok(())
    }

    /// A dropped table's definition often survives in the schema's own pages.
    fn find_dropped_tables(&mut self) {
        let pages: Vec<u32> = self
            .roles
            .iter()
            .filter(|(_, r)| **r == Role::Table(SCHEMA))
            .map(|(p, _)| *p)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut found: Vec<TableInfo> = Vec::new();
        let mut known: HashSet<String> = self
            .tables
            .iter()
            .map(|t| t.name.to_ascii_lowercase())
            .collect();
        let mut take = |old: Vec<Candidate>| {
            for c in old {
                let [
                    Value::Text(kind),
                    Value::Text(name),
                    _,
                    Value::Int(root),
                    Value::Text(sql),
                ] = &c.record.values[..]
                else {
                    continue;
                };
                let folded = name.to_ascii_lowercase();
                if kind != "table"
                    || c.table != Some(SCHEMA)
                    || !c.record.uncertain.is_empty()
                    || known.contains(&folded)
                    || found.len() >= 1000
                {
                    continue;
                }
                let root = u32::try_from(*root).unwrap_or(0);
                if let Some(mut t) = parse_table(name, root, sql) {
                    t.dropped = true;
                    known.insert(folded);
                    found.push(t);
                }
            }
        };
        for page in pages {
            let Some(img) = self.pager.read(page, View::Current) else {
                continue;
            };
            if let Some(place) = self.place(page, &img) {
                take(self.search(page, &img, &place));
            }
            let place = |base, view| Place {
                base,
                owner: Some(SCHEMA),
                live: false,
                hint: None,
                view,
                from: if page == 1 { 100 } else { 0 },
            };
            if let Some(w) = &self.pager.wal {
                if let Some(old) = self.pager.read(page, View::File) {
                    let place = place(FoundIn::ReplacedPage, View::File);
                    take(self.search(page, &old, &place));
                }
                for &i in w.versions(page).iter().rev().take(1000) {
                    if let Some(old) = self.pager.frame(i) {
                        let place = place(FoundIn::ReplacedPage, View::Frame(i));
                        take(self.search(page, &old, &place));
                    }
                }
            }
        }
        self.tables.extend(found);
    }

    fn mark_system_pages(&mut self) {
        // The header's page count is only a claim, so it cannot set the work.
        let frames = self.pager.wal.as_ref().map_or(0, |w| w.frames.len() as u32);
        let file = self.pager.file_pages();
        let last = file.max(self.pages.min(file.saturating_add(frames)));
        let lock = (1u64 << 30) / self.g.page as u64 + 1;
        if u64::from(last) >= lock {
            self.roles.insert(lock as u32, Role::System);
        }
        if self.field(52) != 0 {
            let step = (self.g.usable / 5 + 1) as u64;
            let mut p = 2u64;
            while p <= u64::from(last) {
                let at = if p == lock { p + 1 } else { p };
                self.roles.insert(at as u32, Role::System);
                p += step;
            }
        }
    }

    fn walk_freelist(&mut self) -> Result<()> {
        let mut trunk = self.field(32);
        while trunk != 0 {
            self.job.check()?;
            if self.roles.contains_key(&trunk) {
                self.damage(trunk, "the freelist refers to a page already in use");
                break;
            }
            let Some(img) = self.pager.read(trunk, View::Current) else {
                self.damage(trunk, "a freelist page is beyond the end of the file");
                break;
            };
            self.roles.insert(trunk, Role::Trunk);
            let n = be32(&img.data, 4).unwrap_or(0) as usize;
            if n > self.g.usable / 4 - 2 {
                self.damage(trunk, "a freelist page lists more entries than fit");
                break;
            }
            for i in 0..n {
                let leaf = be32(&img.data, 8 + 4 * i).unwrap_or(0);
                match self.roles.entry(leaf) {
                    Entry::Vacant(v) if leaf != 0 && leaf <= self.pages => {
                        v.insert(Role::Free);
                    }
                    _ => self.damage(trunk, format!("bad freelist entry for page {leaf}")),
                }
            }
            trunk = be32(&img.data, 0).unwrap_or(0);
        }
        Ok(())
    }

    /// Visits a b-tree in key order. Each page can be claimed once, which
    /// bounds the walk whatever the pointers say.
    fn walk(
        &mut self,
        root: u32,
        table: Option<usize>,
        sink: &mut dyn FnMut(LiveRow),
    ) -> Result<()> {
        let mut stack = vec![root];
        let mut index = None;
        while let Some(page) = stack.pop() {
            self.job.check()?;
            let broken = |e: &mut Self, reason: &str| {
                e.damage(page, reason);
                if let Some(t) = table {
                    e.damaged_tables.insert(t);
                }
            };
            if page == 0 || self.roles.contains_key(&page) {
                broken(self, "a b-tree refers to a page that is already in use");
                continue;
            }
            let Some(Image { data: img, valid }) = self.pager.read(page, View::Current) else {
                broken(self, "missing or unreadable");
                continue;
            };
            self.visited += 1;
            self.job.set_done(self.visited);
            if valid < img.len() {
                broken(self, "only part of the page could be read");
            }
            let header = PageHeader::parse(&img, page, self.g.usable)
                .filter(|h| index.is_none_or(|i| i == h.is_index()));
            let Some(h) = header else {
                let reason = if nonzero(&img) {
                    "not a valid b-tree page"
                } else {
                    "the page is all zeros"
                };
                broken(self, reason);
                self.roles.insert(page, Role::Broken(table));
                continue;
            };
            index = Some(h.is_index());
            if let (Some(t), true) = (table, page == root) {
                self.tables[t].without_rowid = h.is_index();
            }
            self.roles
                .insert(page, table.map_or(Role::Index, Role::Table));
            if h.kind == TABLE_LEAF || h.is_index() {
                let (_, whole) = h.freeblocks(&img, self.g.usable);
                if !whole {
                    broken(self, "the freeblock list is damaged");
                }
            }
            let mut children = Vec::new();
            let mut used = 0;
            let mut bad = 0u32;
            for i in 0..h.cells {
                let Some(mut at) = be16(&img, h.pointers + 2 * i) else {
                    break;
                };
                if at < h.content || at + 4 > self.g.usable.min(valid) {
                    bad += 1;
                    continue;
                }
                let start = at;
                if h.is_interior() {
                    children.push(be32(&img, at).unwrap_or(0));
                    at += 4;
                    if h.kind == TABLE_INTERIOR {
                        continue;
                    }
                }
                let limit = self.g.usable.min(valid);
                let Some(c) = cell(&img, at, limit, h.kind == TABLE_LEAF, &self.g) else {
                    bad += 1;
                    continue;
                };
                // Honest cells do not overlap. Without this check, thousands
                // of pointers to one large cell would multiply its size.
                used += c.end - start;
                if used > self.g.usable {
                    bad += 1;
                    break;
                }
                let Some(p) = self.payload(&img, &c, View::Current, true) else {
                    bad += 1;
                    continue;
                };
                for o in &p.chain {
                    self.roles.insert(*o, Role::Overflow);
                }
                if let Some(problem) = p.problem {
                    broken(self, problem);
                }
                sink(LiveRow {
                    rowid: c.rowid,
                    record: p.record,
                    serials: p.serials,
                    page,
                    spilled: c.overflow.is_some(),
                    note: p.problem.map(str::to_string),
                });
            }
            if bad > 0 {
                broken(self, &format!("{bad} cells are damaged"));
            }
            if h.is_interior() {
                children.push(h.right);
                stack.extend(children.into_iter().rev());
            }
        }
        Ok(())
    }

    /// Reads and decodes a cell's record, following overflow pages. `None`
    /// means the record header itself makes no sense.
    fn payload(&self, img: &[u8], c: &Cell, view: View, live: bool) -> Option<Payload> {
        let local = img.get(c.payload_at..c.payload_at + c.local)?;
        let mut problem = None;
        let mut chain = Vec::new();
        let joined;
        let bytes = match c.overflow {
            None => local,
            Some(_) if c.payload > MAX_PAYLOAD => {
                problem = Some("a value is too large to load, so only its start is given");
                local
            }
            Some(first) => {
                let mut all = local.to_vec();
                problem = self.follow(first, c.payload, view, live, &mut all, &mut chain);
                joined = all;
                &joined[..]
            }
        };
        let (serials, at) = record_header(bytes)?;
        let record = decode(&serials, &bytes[at..], &self.g)?;
        if record.cut_short && problem.is_none() {
            c.overflow?;
            problem = Some("the record is shorter than its header says");
        }
        Some(Payload {
            serials,
            record,
            chain,
            problem,
        })
    }

    fn follow(
        &self,
        first: u32,
        want: u64,
        view: View,
        live: bool,
        out: &mut Vec<u8>,
        chain: &mut Vec<u32>,
    ) -> Option<&'static str> {
        let mut next = first;
        let mut seen = HashSet::new();
        while (out.len() as u64) < want {
            let left = self.chain_budget.get();
            if left == 0 {
                return Some("the limit on following overflow pages was reached");
            }
            self.chain_budget.set(left - 1);
            if next == 0 {
                return Some("the overflow chain ends too early");
            }
            if !seen.insert(next) {
                return Some("the overflow chain loops");
            }
            // A page in use again, or rewritten as a freelist trunk, no longer
            // holds this value. Older views are read as they were then.
            let reused = match self.roles.get(&next) {
                None => false,
                Some(Role::Free) => live,
                Some(_) => live || view == View::Current,
            };
            if reused {
                return Some("part of a long value was overwritten");
            }
            let Some(img) = self.pager.read(next, view) else {
                return Some("an overflow page is missing");
            };
            if img.valid < self.g.usable {
                return Some("an overflow page could not be read in full");
            }
            let n = (want - out.len() as u64).min(self.g.usable as u64 - 4) as usize;
            out.extend_from_slice(&img.data[4..4 + n]);
            chain.push(next);
            next = be32(&img.data, 0).unwrap_or(0);
        }
        (next != 0).then_some("the overflow chain is longer than the value")
    }

    /// How to search a page as it stands now, or `None` if it holds no rows.
    fn place(&self, page: u32, img: &Image) -> Option<Place> {
        let first = if page == 1 { 100 } else { 0 };
        let mut p = Place {
            base: FoundIn::FreelistPage,
            owner: self.owner(page),
            live: false,
            hint: None,
            view: View::Current,
            from: first,
        };
        match self.roles.get(&page) {
            Some(Role::Table(_) | Role::Index) => p.live = true,
            Some(Role::Overflow | Role::System) => return None,
            // SQLite does not journal free pages before reusing them, so the
            // unfinished transaction may have written this one.
            Some(Role::Free) => {
                let undone = self.pager.journal.as_ref();
                if undone.is_some_and(|j| !j.originals.contains_key(&page)) {
                    p.hint = Some(RowState::Unknown);
                }
            }
            Some(Role::Trunk) => {
                let n = be32(&img.data, 4).unwrap_or(0) as usize;
                p.from = n.saturating_mul(4).saturating_add(8).min(self.g.usable);
            }
            Some(Role::Broken(_)) => {
                p.base = FoundIn::DamagedPage;
                p.hint = Some(RowState::Unknown);
            }
            None if page > self.pages => p.base = FoundIn::BeyondEnd,
            None => {
                p.base = FoundIn::OrphanPage;
                p.hint = Some(RowState::Unknown);
            }
        }
        Some(p)
    }

    /// Finds rows on a page image that the current database does not show.
    fn search(&self, page: u32, img: &Image, place: &Place) -> Vec<Candidate> {
        let mut out = Vec::new();
        let limit = self.g.usable.min(img.valid);
        let data = &img.data[..];
        let scanner = Scanner {
            tables: &self.tables,
            g: self.g,
            budget: Counter::new(0),
        };
        scanner.refill();
        // A trunk's first bytes are freelist data, whatever they look like.
        let trunk = self.roles.get(&page) == Some(&Role::Trunk) && place.view == View::Current;
        let header = PageHeader::parse(data, page, self.g.usable).filter(|_| !trunk);
        let Some(h) = header else {
            // Most pages without a b-tree header held overflow content. User
            // text can pass for a damaged cell, so only intact ones count here.
            let range = (place.from, limit);
            for f in scanner.region(data, range, place.owner, &[], true, false) {
                self.residue(page, data, f, place, FoundIn::Unallocated, &mut out);
            }
            return out;
        };

        let table_cells = !h.is_index();
        let mut suspects: Vec<usize> = place.owner.into_iter().collect();
        if !place.live && !(h.kind == TABLE_INTERIOR) {
            suspects = self.listed(page, data, &h, limit, place, &mut out);
        }
        let blocks = h.freeblocks(data, limit).0;
        for (a, b) in blocks {
            if h.kind == TABLE_INTERIOR || h.is_index() && suspects.is_empty() {
                break;
            }
            let owner = suspects.first().copied().filter(|_| suspects.len() == 1);
            for f in scanner.region(data, (a, b), owner, &suspects, table_cells, true) {
                self.residue(page, data, f, place, FoundIn::Freeblock, &mut out);
            }
        }
        // A page keeps old bytes when it gets a new use, so this gap can hold
        // cells of either kind and of any table.
        let gap = (h.pointers_end(), h.content.min(limit));
        let owner = place.owner.or(suspects.first().copied());
        for f in scanner.region(data, gap, owner, &suspects, true, false) {
            self.residue(page, data, f, place, FoundIn::Unallocated, &mut out);
        }
        if owner.is_some_and(|t| self.tables[t].without_rowid) {
            for f in scanner.region(data, gap, owner, &[], false, false) {
                if f.tables.first() == owner.as_ref() {
                    self.residue(page, data, f, place, FoundIn::Unallocated, &mut out);
                }
            }
        }
        out
    }

    /// Cells an old page image still lists. Returns the tables they fit.
    fn listed(
        &self,
        page: u32,
        data: &[u8],
        h: &PageHeader,
        limit: usize,
        place: &Place,
        out: &mut Vec<Candidate>,
    ) -> Vec<usize> {
        let mut cells = Vec::new();
        let mut used = 0;
        for i in 0..h.cells {
            let Some(at) = be16(data, h.pointers + 2 * i) else {
                break;
            };
            if at < h.content {
                continue;
            }
            let at = at + if h.is_interior() { 4 } else { 0 };
            let Some(c) = cell(data, at, limit, !h.is_index(), &self.g) else {
                continue;
            };
            used += c.end - c.start;
            if used > self.g.usable {
                break;
            }
            if let Some(p) = self.payload(data, &c, place.view, false) {
                cells.push((c, p));
            }
        }
        // Every cell on a b-tree page belongs to one table, so a table has to
        // fit all of them. Text and blobs keep
        // their type when cut short; other damaged values say nothing.
        let whole: Vec<&Payload> = cells
            .iter()
            .map(|(_, p)| p)
            .filter(|p| {
                let v = &p.record.values;
                let typed = |&i: &usize| matches!(v[i], Value::Text(_) | Value::Blob(_));
                p.record.uncertain.iter().all(typed)
            })
            .collect();
        let matching = |strict, short| -> Vec<usize> {
            (0..self.tables.len())
                .filter(|&t| self.tables[t].without_rowid == h.is_index())
                .filter(|&t| {
                    !whole.is_empty()
                        && whole
                            .iter()
                            .all(|p| fits(&self.tables[t], &p.record.values, strict, short))
                })
                .collect()
        };
        let mut tables = Vec::new();
        for (strict, short) in [(true, false), (false, false), (true, true)] {
            tables = matching(strict, short);
            if !tables.is_empty() {
                break;
            }
        }
        if h.is_index() {
            // Index entries look like rows of a WITHOUT ROWID table. Unless
            // the widths rule that out, say nothing.
            let width = whole.first().map_or(0, |p| p.record.values.len());
            let ambiguous = self
                .index_shapes
                .iter()
                .any(|s| s.is_none_or(|n| n == width));
            let owned = place.owner.filter(|t| tables.contains(t));
            if owned.is_none() && (ambiguous || tables.is_empty()) {
                return Vec::new();
            }
        }
        if let Some(&t) = tables
            .iter()
            .find(|&&t| Some(t) == place.owner)
            .or_else(|| tables.iter().find(|&&t| self.tables[t].root_page == page))
        {
            tables = vec![t];
        }
        for (c, p) in cells {
            let table = (tables.len() == 1).then(|| tables[0]);
            let mut notes = Vec::new();
            let attribution = match table {
                Some(t) if Some(t) == place.owner => Attribution::Page,
                Some(_) => Attribution::Inferred,
                None => Attribution::Unknown,
            };
            self.explain(attribution, &tables, &mut notes);
            let sound = p.problem.is_none() && p.record.uncertain.is_empty();
            let checksum = matches!(
                place.base,
                FoundIn::WalFrame { status, .. } if status != WalStatus::Stale
            );
            let confidence = if !sound {
                Confidence::Low
            } else if checksum && attribution == Attribution::Page && c.overflow.is_none() {
                Confidence::Verified
            } else if attribution == Attribution::Page
                && !matches!(
                    place.base,
                    FoundIn::WalFrame { .. } | FoundIn::UncommittedPage
                )
                && c.overflow.is_none()
            {
                Confidence::High
            } else {
                Confidence::Medium
            };
            notes.extend(p.problem.map(str::to_string));
            self.frame_note(place, &mut notes);
            out.push(Candidate {
                table,
                attribution,
                rowid: c.rowid,
                serials: p.serials,
                record: p.record,
                spilled: c.overflow.is_some(),
                damage: None,
                hint: place.hint,
                found_in: place.base,
                page,
                confidence,
                notes,
            });
        }
        tables
    }

    fn frame_note(&self, place: &Place, notes: &mut Vec<String>) {
        if let (FoundIn::WalFrame { frame, status }, Some(w)) = (place.base, &self.pager.wal)
            && status == WalStatus::Stale
        {
            let checked = w.frames.get(frame as usize).is_some_and(|f| f.checked);
            notes.push(
                if checked {
                    "From an old WAL generation. Its checksum follows from the frame before it."
                } else {
                    "From an old or damaged WAL frame whose checksum cannot be confirmed."
                }
                .into(),
            );
        }
    }

    fn explain(&self, a: Attribution, tables: &[usize], notes: &mut Vec<String>) {
        if a == Attribution::Inferred {
            notes.push("The table was inferred from the number and types of columns.".into());
        } else if a == Attribution::Unknown && tables.len() > 1 {
            let names: Vec<&str> = tables
                .iter()
                .take(5)
                .map(|&t| self.tables[t].name.as_str())
                .collect();
            notes.push(format!("Fits more than one table: {}.", names.join(", ")));
        }
    }

    /// Turns a cell found without a pointer into a candidate row.
    fn residue(
        &self,
        page: u32,
        data: &[u8],
        f: crate::scan::Found,
        place: &Place,
        spot: FoundIn,
        out: &mut Vec<Candidate>,
    ) {
        let c = &f.cell;
        let mut body = data[f.body_at..c.payload_at + c.local].to_vec();
        let mut problem = None;
        if let Some(first) = c.overflow {
            if c.payload > MAX_PAYLOAD {
                problem = Some("a value is too large to load, so only its start is given");
            } else {
                let want = c.payload - (f.body_at - c.payload_at) as u64;
                problem = self.follow(first, want, place.view, false, &mut body, &mut Vec::new());
            }
        }
        let Some(mut record) = decode(&f.serials, &body, &self.g) else {
            return;
        };
        if record.irregular && !record.cut_short {
            problem = Some("a long value was partly overwritten");
        }
        let garbled: Vec<usize> = (0..record.values.len())
            .filter(|i| has_control(&record.values[*i]) && !record.uncertain.contains(i))
            .collect();
        let table = (f.tables.len() == 1).then(|| f.tables[0]);
        let attribution = match table {
            // A freeblock was once a cell of the page's present owner. The
            // unallocated gap can predate that owner.
            Some(t) if Some(t) == place.owner => {
                if spot == FoundIn::Freeblock && place.live {
                    Attribution::Tree
                } else {
                    Attribution::Page
                }
            }
            Some(_) => Attribution::Inferred,
            None => Attribution::Unknown,
        };
        let mut notes = Vec::new();
        self.explain(attribution, &f.tables, &mut notes);
        let mut confidence = match attribution {
            Attribution::Tree => Confidence::High,
            _ => Confidence::Medium,
        };
        if c.overflow.is_some() {
            confidence = Confidence::Medium;
        }
        if let Some(d) = f.damage {
            confidence = if d.header_intact && d.anchored {
                Confidence::Medium
            } else {
                Confidence::Low
            };
            notes.push(
                "SQLite overwrote the first four bytes, including the row id. The rest was read using the table definition, so this may also be an earlier version of a row that still exists.".into(),
            );
            if d.first_unknown {
                record.values[0] = Value::Null;
                record.uncertain.insert(0, 0);
                notes.push("The first column's value is unknown.".into());
            } else if d.first_inferred {
                notes.push("The first column's type was worked out from its size.".into());
            }
        }
        if !garbled.is_empty() {
            record.uncertain.extend(garbled);
            record.uncertain.sort_unstable();
            notes.push(
                "Text contains control characters, so part of it may have been overwritten.".into(),
            );
        }
        if let Some(p) = problem {
            confidence = Confidence::Low;
            notes.push(p.into());
        }
        if !record.uncertain.is_empty() {
            confidence = Confidence::Low;
        }
        self.frame_note(place, &mut notes);
        out.push(Candidate {
            table,
            attribution,
            rowid: c.rowid,
            serials: f.serials,
            spilled: c.overflow.is_some(),
            record,
            damage: f.damage,
            hint: place.hint,
            found_in: if place.live { spot } else { place.base },
            page,
            confidence,
            notes,
        });
    }

    fn weigh(&self, page: u32, img: &Image, ev: &mut Evidence) {
        match self.roles.get(&page) {
            Some(Role::Free) => {
                ev.free_pages += 1;
                ev.free_pages_with_data += u64::from(nonzero(&img.data));
            }
            Some(Role::Trunk) => {
                let n = be32(&img.data, 4).unwrap_or(0) as usize;
                let from = n.saturating_mul(4).saturating_add(8).min(img.data.len());
                ev.free_pages += 1;
                ev.free_pages_with_data += u64::from(nonzero(&img.data[from..]));
            }
            Some(Role::Table(_)) => {
                let Some(h) = PageHeader::parse(&img.data, page, self.g.usable) else {
                    return;
                };
                for (a, b) in h.freeblocks(&img.data, self.g.usable).0 {
                    ev.freeblock_bytes += (b - a - 4) as u64;
                    ev.freeblock_data +=
                        img.data[a + 4..b].iter().filter(|&&x| x != 0).count() as u64;
                }
                let gap = &img.data[h.pointers_end()..h.content];
                ev.unallocated_data += gap.iter().filter(|&&x| x != 0).count() as u64;
            }
            _ => {}
        }
    }

    fn into_analysis(self, ev: &Evidence) -> Analysis {
        let mut evidence = Vec::new();
        let space = ev.free_pages + ev.freeblock_bytes;
        let data = ev.free_pages_with_data + ev.freeblock_data;
        if ev.free_pages > 0 {
            evidence.push(format!(
                "{} of {} free pages still hold data.",
                ev.free_pages_with_data, ev.free_pages
            ));
        }
        if ev.freeblock_bytes > 0 {
            evidence.push(format!(
                "{} of {} freed bytes inside table pages are not zero.",
                ev.freeblock_data, ev.freeblock_bytes
            ));
        }
        if ev.unallocated_data > 0 {
            evidence.push(format!(
                "{} bytes of old data lie in unused parts of table pages. They may be copies of current rows.",
                ev.unallocated_data
            ));
        }
        let mut history = 0;
        let wal = self.pager.wal.as_ref().map(|w| {
            let count = |s| w.frames.iter().filter(|f| f.status == s).count() as u64;
            history = w.frames.len() - w.current.len();
            WalInfo {
                header_valid: w.header_valid,
                committed_frames: count(WalStatus::Committed),
                uncommitted_frames: count(WalStatus::Uncommitted),
                stale_frames: count(WalStatus::Stale),
            }
        });
        if history > 0 {
            evidence.push(format!(
                "The WAL holds {history} older or unused page versions."
            ));
        }
        let looks_securely_deleted = space > 0 && data == 0;
        if looks_securely_deleted {
            evidence.push(
                "All freed space is zero, which suggests secure_delete was on. This cannot be proved."
                    .into(),
            );
        }
        if evidence.is_empty() {
            evidence.push("There is no freed space, so there is nothing to search.".into());
        }
        let deleted_rows = if data > 0 {
            Likelihood::Likely
        } else if ev.unallocated_data > 0 || history > 0 {
            Likelihood::Possible
        } else {
            Likelihood::Unlikely
        };
        let free = |r: &&Role| matches!(r, Role::Free | Role::Trunk);
        Analysis {
            header_valid: self.header.is_some(),
            page_size: self.g.page as u32,
            reserved_bytes: self.header.as_ref().map_or(0, |h| h[20]),
            encoding: self.g.encoding,
            page_count: self.pages,
            file_pages: self.pager.file_pages(),
            freelist_pages: self.roles.values().filter(free).count() as u32,
            freelist_pages_declared: self.declared_free,
            auto_vacuum: match (self.field(52), self.field(64)) {
                (0, _) => AutoVacuum::None,
                (_, 0) => AutoVacuum::Full,
                _ => AutoVacuum::Incremental,
            },
            tables: self.tables,
            damaged_pages: self.damaged,
            wal,
            journal: self.journal,
            outlook: Outlook {
                deleted_rows,
                looks_securely_deleted,
                evidence,
            },
            warnings: self.warnings,
        }
    }
}

/// Gathers rows, removes copies and decides each row's state.
struct Collector<'o> {
    options: &'o RecoverOptions,
    /// Live rows wait here until the table definitions are complete.
    waiting: Vec<(usize, LiveRow)>,
    hasher: RandomState,
    seen: HashSet<u64>,
    live_ids: HashSet<u64>,
    later: Vec<Candidate>,
    rows: Vec<RecoveredRow>,
    bytes: u64,
    duplicates: u64,
    truncated: bool,
    /// The byte limit was passed while completing a row; nothing more is added.
    full: bool,
    warnings: Vec<String>,
}

/// Kinds of key held in [`Collector::seen`].
#[derive(Hash, Clone, Copy)]
enum Key {
    InTable(usize),
    AnyTable,
    /// Without the row id, for cells that lost it.
    Content(usize),
    /// Also without the first column.
    Tail(usize),
    /// Row id and stored types, for values that are incomplete.
    Shape(usize),
    /// Stored types after the first, for incomplete values without a row id.
    TailShape(usize),
}

fn value_weight(v: &Value) -> u64 {
    40 + match v {
        Value::Text(s) => s.len() as u64,
        Value::Blob(b) => b.len() as u64,
        _ => 0,
    }
}

fn weight(values: &[Value]) -> u64 {
    values.iter().map(value_weight).sum::<u64>() + 256
}

fn notes_weight(notes: &[String]) -> u64 {
    notes.iter().map(|n| n.len() as u64 + 24).sum()
}

/// What [`present`] adds to a stored record. Columns added later take their
/// default from the definition, which can be far larger than the row.
fn added_weight(t: &TableInfo, stored: usize) -> u64 {
    let later = t.storage_order.iter().skip(stored);
    let defaults: u64 = later
        .filter_map(|&c| t.columns[c].default.as_ref())
        .map(value_weight)
        .sum();
    defaults + 40 * t.columns.len().saturating_sub(stored) as u64 + 100
}

impl<'o> Collector<'o> {
    fn new(options: &'o RecoverOptions) -> Self {
        Self {
            options,
            waiting: Vec::new(),
            hasher: RandomState::new(),
            seen: HashSet::new(),
            live_ids: HashSet::new(),
            later: Vec::new(),
            rows: Vec::new(),
            bytes: 0,
            duplicates: 0,
            truncated: false,
            full: false,
            warnings: Vec::new(),
        }
    }

    fn key(&self, kind: Key, rowid: Option<i64>, values: &[Value]) -> u64 {
        let mut h = self.hasher.build_hasher();
        (kind, rowid, values.len()).hash(&mut h);
        for v in values {
            std::mem::discriminant(v).hash(&mut h);
            match v {
                Value::Null => {}
                Value::Int(n) => n.hash(&mut h),
                Value::Real(n) => n.to_bits().hash(&mut h),
                Value::Text(s) => s.hash(&mut h),
                Value::Blob(b) => b.hash(&mut h),
            }
        }
        h.finish()
    }

    fn shape(&self, table: usize, rowid: Option<i64>, serials: &[u64]) -> u64 {
        self.hasher.hash_one((Key::Shape(table), rowid, serials))
    }

    fn tail_shape(&self, table: usize, serials: &[u64]) -> u64 {
        let tail = serials.get(1..).unwrap_or_default();
        self.hasher.hash_one((Key::TailShape(table), tail))
    }

    fn remember(&mut self, t: usize, rowid: Option<i64>, v: &[Value], s: &[u64], spilled: bool) {
        let tail = v.get(1..).unwrap_or_default();
        for k in [
            self.key(Key::InTable(t), rowid, v),
            self.key(Key::AnyTable, rowid, v),
            self.key(Key::Content(t), None, v),
            self.key(Key::Tail(t), None, tail),
        ] {
            self.seen.insert(k);
        }
        self.seen.insert(self.shape(t, rowid, s));
        if spilled {
            self.seen.insert(self.tail_shape(t, s));
        }
    }

    /// Accounts for a row, or refuses it when a limit is reached.
    fn room(&mut self, values: &[Value]) -> bool {
        let w = weight(values);
        let held = self.rows.len() + self.waiting.len() + self.later.len();
        if held >= self.options.max_rows || self.bytes.saturating_add(w) > self.options.max_bytes {
            self.truncated = true;
            return false;
        }
        self.bytes += w;
        true
    }

    fn live(&mut self, table: usize, row: LiveRow) {
        // Copies are recognised even when the row itself is not returned;
        // otherwise a limit would turn live rows into deleted ones.
        let v = &row.record.values;
        self.remember(table, row.rowid, v, &row.serials, row.spilled);
        if let Some(id) = row.rowid {
            let k = self.hasher.hash_one((table, id));
            self.live_ids.insert(k);
        }
        if table == SCHEMA || self.options.include_live {
            if self.room(&row.record.values) {
                self.waiting.push((table, row));
            }
        } else if row.rowid.is_none() && self.room(&[]) {
            // Only the key is needed, to recognise older versions.
            let mut row = row;
            row.record.values.truncate(64);
            self.waiting.push((table, row));
        }
    }

    fn flush_live(&mut self, e: &Engine) {
        for (t, row) in std::mem::take(&mut self.waiting) {
            let info = &e.tables[t];
            if info.without_rowid
                && let Some(k) = self.row_key(info, t, &row.record.values)
            {
                self.live_ids.insert(k);
            }
            if !self.options.include_live {
                continue;
            }
            let sound = row.note.is_none() && row.record.uncertain.is_empty();
            let c = Candidate {
                table: Some(t),
                attribution: Attribution::Tree,
                rowid: row.rowid,
                serials: row.serials,
                record: row.record,
                spilled: row.spilled,
                damage: None,
                hint: Some(RowState::Live),
                found_in: FoundIn::BTree,
                page: row.page,
                confidence: if sound && e.journal.as_ref().is_some_and(|j| !j.reliable) {
                    Confidence::Medium
                } else if sound {
                    Confidence::High
                } else {
                    Confidence::Low
                },
                notes: row.note.into_iter().collect(),
            };
            self.emit(c, e);
        }
    }

    fn row_key(&self, info: &TableInfo, t: usize, values: &[Value]) -> Option<u64> {
        let key = values.get(..info.key_columns).filter(|k| !k.is_empty())?;
        Some(self.key(Key::InTable(t), None, key))
    }

    fn add(&mut self, c: Candidate, e: &Engine) {
        if !self.waiting.is_empty() {
            self.flush_live(e);
        }
        let ready = c.table.is_some()
            && c.damage.is_none()
            && c.record.uncertain.is_empty()
            && !c.record.cut_short;
        if ready {
            self.accept(c, e);
        } else if !self.known(&c) && self.room(&c.record.values) {
            // Weaker finds wait until every better copy has been seen.
            self.bytes = self.bytes.saturating_add(notes_weight(&c.notes));
            self.later.push(c);
        }
    }

    fn known(&mut self, c: &Candidate) -> bool {
        let v = &c.record.values;
        let hit = match c.table {
            _ if c.record.cut_short || c.damage.is_none() && !c.record.uncertain.is_empty() => c
                .table
                .map(|t| match c.damage {
                    Some(_) => self.tail_shape(t, &c.serials),
                    None => self.shape(t, c.rowid, &c.serials),
                })
                .is_some_and(|k| self.seen.contains(&k)),
            None => self.seen.contains(&self.key(Key::AnyTable, c.rowid, v)),
            Some(t) => match c.damage {
                Some(d) if d.first_unknown => {
                    let tail = v.get(1..).unwrap_or_default();
                    self.seen.contains(&self.key(Key::Tail(t), None, tail))
                }
                Some(_) => self.seen.contains(&self.key(Key::Content(t), None, v)),
                None => {
                    self.seen.contains(&self.key(Key::InTable(t), c.rowid, v))
                        || c.attribution == Attribution::Inferred
                            && self.seen.contains(&self.key(Key::AnyTable, c.rowid, v))
                }
            },
        };
        self.duplicates += u64::from(hit);
        hit
    }

    fn accept(&mut self, c: Candidate, e: &Engine) {
        if self.known(&c) || !self.room(&c.record.values) {
            return;
        }
        self.publish(c, e);
    }

    fn publish(&mut self, c: Candidate, e: &Engine) {
        let v = &c.record.values;
        match c.table {
            Some(t) => self.remember(t, c.rowid, v, &c.serials, c.spilled),
            None => {
                let k = self.key(Key::AnyTable, c.rowid, v);
                self.seen.insert(k);
            }
        }
        self.emit(c, e);
    }

    fn settle(&mut self, e: &Engine) {
        self.flush_live(e);
        let mut later = std::mem::take(&mut self.later);
        later.sort_by_key(|c| std::cmp::Reverse((c.table.is_some(), c.confidence)));
        for c in later {
            if !self.known(&c) {
                self.publish(c, e);
            }
        }
    }

    fn state(&self, c: &Candidate, e: &Engine) -> RowState {
        if let Some(s) = c.hint {
            return s;
        }
        let in_use = c.table.is_some_and(|t| {
            let k = match c.rowid {
                Some(id) => Some(self.hasher.hash_one((t, id))),
                None if c.damage.is_none() => self.row_key(&e.tables[t], t, &c.record.values),
                None => None,
            };
            k.is_some_and(|k| self.live_ids.contains(&k))
        });
        if in_use {
            return RowState::Superseded;
        }
        // If live pages are missing, absence from the live rows proves nothing.
        let certain = match c.table {
            _ if e.damaged_tables.contains(&SCHEMA) => false,
            Some(t) => !e.damaged_tables.contains(&t),
            None => e.damaged_tables.is_empty(),
        };
        if certain {
            RowState::Deleted
        } else {
            RowState::Unknown
        }
    }

    fn emit(&mut self, c: Candidate, e: &Engine) {
        if self.full {
            return;
        }
        let state = self.state(&c, e);
        let mut notes = c.notes;
        if state == RowState::Unknown && c.found_in != FoundIn::BTree {
            notes.push(
                match c.found_in {
                    FoundIn::WalFrame {
                        status: WalStatus::Uncommitted,
                        ..
                    } => "Written by a transaction that was never committed.",
                    FoundIn::UncommittedPage => {
                        "Found in a page as an unfinished transaction left it, so the row may never have been committed."
                    }
                    FoundIn::FreelistPage if e.pager.journal.is_some() => {
                        "An unfinished transaction may have written this page, so the row may never have been committed."
                    }
                    _ => "The database is damaged here, so this row may not have been deleted.",
                }
                .into(),
            );
        }
        let info = c.table.map(|t| &e.tables[t]);
        let added = notes_weight(&notes)
            + info.map_or(0, |t| {
                t.name.len() as u64 + added_weight(t, c.record.values.len())
            });
        self.bytes = self.bytes.saturating_add(added);
        if self.bytes > self.options.max_bytes {
            self.truncated = true;
            self.full = true;
            return;
        }
        let (values, uncertain_columns) = match info {
            Some(t) if !t.columns.is_empty() => {
                present(t, c.rowid, c.record.values, &c.record.uncertain, &mut notes)
            }
            _ => (c.record.values, c.record.uncertain),
        };
        self.rows.push(RecoveredRow {
            table: info.map(|t| t.name.clone()),
            attribution: c.attribution,
            rowid: c.rowid,
            values,
            uncertain_columns,
            state,
            found_in: c.found_in,
            page: c.page,
            confidence: c.confidence,
            notes,
        });
    }
}

/// Converts a stored record to what a query would show.
fn present(
    t: &TableInfo,
    rowid: Option<i64>,
    values: Vec<Value>,
    uncertain: &[usize],
    notes: &mut Vec<String>,
) -> (Vec<Value>, Vec<usize>) {
    let mut out = vec![Value::Null; t.columns.len()];
    let mut doubt = BTreeSet::new();
    let stored = values.len();
    for (i, v) in values.into_iter().enumerate() {
        let Some(&col) = t.storage_order.get(i) else {
            out.push(v);
            doubt.insert(out.len() - 1);
            continue;
        };
        let c = &t.columns[col];
        out[col] = match (v, rowid) {
            (Value::Null, Some(id)) if c.rowid_alias => Value::Int(id),
            // SQLite stores whole numbers in REAL columns as integers.
            (Value::Int(n), _) if c.affinity == Affinity::Real => Value::Real(n as f64),
            (v, _) => v,
        };
        if uncertain.contains(&i) || c.rowid_alias && rowid.is_none() {
            doubt.insert(col);
        }
    }
    if out.len() > t.columns.len() {
        notes.push("The record has more values than the table has columns.".into());
    }
    for &col in t.storage_order.iter().skip(stored) {
        match (&t.columns[col].default, t.columns[col].affinity) {
            (Some(Value::Int(n)), Affinity::Real) => out[col] = Value::Real(*n as f64),
            (Some(v), _) => out[col] = v.clone(),
            (None, _) => {
                doubt.insert(col);
            }
        }
    }
    if stored < t.storage_order.len() {
        notes.push("The row is older than some columns, which show their default.".into());
    }
    for (i, c) in t.columns.iter().enumerate() {
        if c.virtual_generated {
            doubt.insert(i);
        }
    }
    (out, doubt.into_iter().collect())
}
