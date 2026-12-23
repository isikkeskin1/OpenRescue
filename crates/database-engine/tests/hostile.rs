//! Damaged and hostile files: no panic, bounded work, no invented certainty.
mod common;
use common::*;
use database_engine::*;
use proptest::prelude::*;
use rescue_core::{Error, Job, MemorySource, Source};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

fn sample(size: usize, extra: &str) -> Fixture {
    let f = Fixture::new(&format!("PRAGMA page_size={size}; {extra}"));
    f.sql(ITEMS);
    fill(&f, "items", 1..1001, 77, 8);
    f
}

fn found(r: &Recovery, truth: &Rows) -> usize {
    truth
        .iter()
        .filter(|(id, v)| {
            r.rows.iter().any(|r| {
                r.rowid == Some(**id) && r.values.get(1) == v.get(1) && r.values.get(4) == v.get(4)
            })
        })
        .count()
}

#[test]
fn zeroed_table_root() {
    let f = sample(1024, "");
    let truth = f.rows("items");
    let root: isize = f
        .con
        .query_row("SELECT rootpage FROM sqlite_schema", [], |r| r.get(0))
        .unwrap();
    let root = root as usize;
    let (mut db, _) = f.files();
    db[(root - 1) * 1024..root * 1024].fill(0);
    let r = run(db, None);
    assert_eq!(r.analysis.damaged_pages[0].page as usize, root);
    assert_eq!(found(&r, &truth), truth.len());
    let rows: Vec<_> = r
        .rows
        .iter()
        .filter(|r| r.table.as_deref() == Some("items"))
        .collect();
    assert!(rows.iter().all(|r| r.state == RowState::Unknown
        && r.found_in == FoundIn::OrphanPage
        && r.attribution == Attribution::Inferred));
}

#[test]
fn zeroed_first_page() {
    for (size, enc) in [(1024, "UTF-8"), (4096, "UTF-16le"), (512, "UTF-16be")] {
        let f = sample(size, &format!("PRAGMA encoding='{enc}'"));
        let truth = f.rows("items");
        let (mut db, _) = f.files();
        db[..size].fill(0);
        let r = run(db, None);
        assert!(!r.analysis.header_valid);
        assert_eq!(r.analysis.page_size as usize, size);
        assert_eq!(found(&r, &truth), truth.len(), "{enc}");
        assert!(r.rows.iter().all(|r| r.state == RowState::Unknown));
        assert!(r.rows.iter().all(|r| r.table.is_none()));
    }
}

#[test]
fn truncated_files() {
    let f = sample(1024, "");
    let truth = f.rows("items");
    let (db, _) = f.files();
    for keep in [db.len() / 2, db.len() / 2 + 300, db.len() - 1] {
        let r = run(db[..keep].to_vec(), None);
        assert!(!r.analysis.damaged_pages.is_empty());
        assert!(!r.analysis.warnings.is_empty());
        let n = found(&r, &truth);
        println!(
            "truncated to {keep} of {}: {n} of {} rows",
            db.len(),
            truth.len()
        );
        assert!(n as f64 >= truth.len() as f64 * (keep as f64 / db.len() as f64 - 0.05));
        // Every row given as live really is.
        for row in r.rows.iter().filter(|r| r.state == RowState::Live) {
            if row.table.as_deref() == Some("items") {
                assert_eq!(truth.get(&row.rowid.unwrap()), Some(&row.values));
            }
        }
    }
}

#[test]
fn not_a_database() {
    for junk in [vec![], vec![0; 5000], b"hello".to_vec(), vec![0xff; 70_000]] {
        let e = analyze(&MemorySource(junk), Sidecars::default(), &Job::new());
        assert!(matches!(e, Err(Error::Invalid { .. })));
    }
}

#[test]
fn cancellation_and_limits() {
    let f = sample(1024, "");
    let (db, _) = f.files();
    let db = MemorySource(db);
    let job = Job::new();
    job.cancel();
    let o = RecoverOptions::default();
    assert!(matches!(
        recover(&db, Sidecars::default(), &o, &job),
        Err(Error::Cancelled)
    ));

    // A limit on returned rows must not turn live rows into deleted ones.
    for o in [
        RecoverOptions {
            max_rows: 50,
            ..o.clone()
        },
        RecoverOptions {
            max_bytes: 9000,
            ..o.clone()
        },
        RecoverOptions {
            include_live: false,
            ..o.clone()
        },
    ] {
        let r = recover(&db, Sidecars::default(), &o, &Job::new()).unwrap();
        assert!(r.rows.len() <= 50);
        assert_eq!(r.truncated, o.include_live);
        assert!(r.rows.iter().all(|r| r.state == RowState::Live));
    }

    let job = Job::new();
    recover(&db, Sidecars::default(), &o, &job).unwrap();
    let p = job.progress();
    assert!(p.done > 0 && p.done <= p.total.unwrap());
}

/// A bad sector should cost its own page only.
struct BadSector(Vec<u8>, std::ops::Range<u64>);
impl Source for BadSector {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> rescue_core::Result<usize> {
        if offset < self.1.end && offset + buf.len() as u64 > self.1.start {
            return Err(std::io::Error::other("bad sector").into());
        }
        MemorySource(self.0[offset as usize..].to_vec()).read_at(0, buf)
    }
}

#[test]
fn unreadable_sector() {
    let f = sample(1024, "");
    let truth = f.rows("items");
    let src = BadSector(f.files().0, 10 * 1024..11 * 1024);
    let r = recover(
        &src,
        Sidecars::default(),
        &RecoverOptions::default(),
        &Job::new(),
    )
    .unwrap();
    assert!(r.analysis.damaged_pages.iter().any(|d| d.page == 11));
    let n = found(&r, &truth);
    assert!(n < truth.len() && n > truth.len() - 40, "{n}");
}

#[test]
fn pointer_bombs_stay_small() {
    // Every cell pointer on every page aims at the same cell.
    let f = sample(65536, "");
    let (mut db, _) = f.files();
    for p in 1..db.len() / 65536 {
        let page = &mut db[p * 65536..(p + 1) * 65536];
        let target = [page[8], page[9]];
        page[3..5].copy_from_slice(&30_000u16.to_be_bytes());
        page[5..7].copy_from_slice(&60_100u16.to_be_bytes());
        for i in 0..30_000 {
            page[8 + 2 * i..10 + 2 * i].copy_from_slice(&target);
        }
    }
    let t = Instant::now();
    let r = run(db, None);
    assert!(r.rows.len() < 100_000);
    assert!(t.elapsed() < Duration::from_secs(20));

    // The header claims four billion pages and a looping freelist.
    let f = sample(512, "PRAGMA auto_vacuum=FULL");
    let (mut db, _) = f.files();
    db[28..32].fill(0xff);
    db[32..36].copy_from_slice(&3u32.to_be_bytes());
    db[1024..1028].copy_from_slice(&3u32.to_be_bytes());
    let t = Instant::now();
    run(db, None);
    assert!(t.elapsed() < Duration::from_secs(20));
}

#[test]
fn csv_is_safe_and_reversible() {
    let f = Fixture::new("");
    f.sql("CREATE TABLE n(id INTEGER PRIMARY KEY, \"=cmd\" TEXT, amount INT)");
    let texts = [
        "=1+1",
        "+a",
        "-a",
        "@x",
        "'quoted",
        "x'00'",
        "\tz",
        "plain",
        "a,\"b\"\n",
        "",
        "＝1",
    ];
    for t in texts {
        f.con
            .execute("INSERT INTO n(\"=cmd\", amount) VALUES(?, -5)", [t])
            .unwrap();
    }
    f.sql("INSERT INTO n(\"=cmd\") VALUES(x'3d31')");
    let r = f.recover();
    let mut out = Vec::new();
    assert_eq!(write_csv(&r, Some("n"), &mut out).unwrap(), 12);
    let csv = String::from_utf8(out).unwrap();
    assert!(csv.lines().next().unwrap().ends_with(",id,'=cmd,amount"));
    // Undo CSV quoting, then the guard.
    let fields = |line: &str| {
        let (mut out, mut cur, mut q) = (vec![], String::new(), false);
        let mut it = line.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '"' if q && it.peek() == Some(&'"') => {
                    it.next();
                    cur.push('"');
                }
                '"' => q = !q,
                ',' if !q => out.push(std::mem::take(&mut cur)),
                c => cur.push(c),
            }
        }
        out.push(cur);
        out
    };
    let lines: Vec<_> = csv.split("\r\n").skip(1).collect();
    for (t, line) in texts.iter().zip(&lines) {
        let v = fields(line);
        assert!(
            !v[9].starts_with(['=', '+', '-', '@', '\t', '＝']),
            "{line}"
        );
        assert_eq!(unguard_csv(&v[9]), *t);
        assert_eq!(v[10], "-5");
    }
    assert_eq!(fields(lines[11])[9], "x'3d31'");

    let mut out = Vec::new();
    let n = write_json_lines(&r, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count() as u64, n);
    assert!(text.contains("\"blob_hex\":\"3d31\""));
}

type Files = (Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>);
static SEEDS: LazyLock<Vec<Files>> = LazyLock::new(|| {
    let mut v = Vec::new();
    for (size, extra) in [
        (512, "PRAGMA auto_vacuum=FULL"),
        (1024, "PRAGMA encoding='UTF-16le'"),
        (1024, "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0"),
        (4096, ""),
    ] {
        let f = Fixture::new(&format!("PRAGMA page_size={size}; {extra}"));
        f.sql(ITEMS);
        f.sql("CREATE TABLE kv(k TEXT PRIMARY KEY, v BLOB) WITHOUT ROWID; CREATE INDEX q ON items(qty)");
        fill(&f, "items", 1..301, 5, 20);
        f.sql("INSERT INTO kv SELECT name, zeroblob(id * 7) FROM items");
        f.sql("DELETE FROM items WHERE id % 3 = 0");
        f.sql("DELETE FROM kv WHERE length(v) > 1200; DROP INDEX q");
        let (db, wal) = f.files();
        v.push((db, wal, None));
    }
    let f = Fixture::new("PRAGMA page_size=1024; PRAGMA cache_size=5; PRAGMA cache_spill=1");
    f.sql(ITEMS);
    fill(&f, "items", 1..301, 5, 20);
    f.sql("BEGIN; UPDATE items SET name = name || ' changed'");
    let journal = std::fs::read(f.dir.path().join("f.db-journal")).unwrap();
    v.push((f.files().0, None, Some(journal)));
    v
});

proptest! {
    #![proptest_config(ProptestConfig { cases: std::env::var("FUZZ_CASES").map_or(250, |n| n.parse().unwrap()), failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mutated_databases_never_panic(
        which in 0usize..5,
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>(), 0usize..4), 1..40),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let (mut db, mut wal, mut journal) = SEEDS[which].clone();
        for (at, b, mode) in &edits {
            // Aim half of the edits at headers, where they do most harm.
            let size = [512, 1024, 1024, 4096, 1024][which];
            let target = match (wal.as_mut().or(journal.as_mut()), mode) {
                (Some(w), 1 | 3) => w,
                _ => &mut db,
            };
            let mut i = at.index(target.len());
            if *mode < 2 {
                i = i / size * size + i % 16;
            }
            target[i] = *b;
        }
        if let Some(c) = cut {
            let n = c.index(db.len());
            db.truncate(n);
        }
        let t = Instant::now();
        let wal = wal.map(MemorySource);
        let journal = journal.map(MemorySource);
        let sidecars = Sidecars { wal: wal.as_ref().map(|w| w as _), journal: journal.as_ref().map(|j| j as _) };
        let _ = recover(&MemorySource(db), sidecars, &RecoverOptions::default(), &Job::new());
        prop_assert!(t.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn large_defaults_count_towards_the_limit() {
    let f = Fixture::new("");
    f.sql("CREATE TABLE t(a); WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000) INSERT INTO t SELECT i FROM n");
    f.sql(&format!(
        "ALTER TABLE t ADD COLUMN b TEXT DEFAULT '{}'",
        "x".repeat(100_000)
    ));
    let o = RecoverOptions {
        max_bytes: 8 << 20,
        ..RecoverOptions::default()
    };
    let db = MemorySource(f.files().0);
    let r = recover(&db, Sidecars::default(), &o, &Job::new()).unwrap();
    assert!(r.truncated);
    let held: usize = r
        .rows
        .iter()
        .flat_map(|r| &r.values)
        .map(|v| if let Value::Text(s) = v { s.len() } else { 0 })
        .sum();
    assert!(held > 1 << 20 && held <= 8 << 20, "{held}");
    assert!(r.rows.iter().all(|r| r.state == RowState::Live));
}

#[test]
fn long_key_lists_parse_quickly() {
    // 30,000 columns, each named in the key and most of them named again.
    let names: Vec<String> = (0..30_000).map(|i| format!("c{i}")).collect();
    let list = names.join(",");
    let sql = format!("CREATE TABLE wide({list}, PRIMARY KEY({list},{list},{list}))");
    let f = Fixture::new("");
    f.sql("CREATE TABLE wide(a); PRAGMA writable_schema=ON");
    f.con
        .execute("UPDATE sqlite_schema SET sql=? WHERE name='wide'", [&sql])
        .unwrap();
    let t = Instant::now();
    let a = analyze(&MemorySource(f.files().0), Sidecars::default(), &Job::new()).unwrap();
    println!("long key list: {:?}", t.elapsed());
    assert_eq!(a.tables[1].columns.len(), 30_000);
    assert!(t.elapsed() < Duration::from_secs(5));
}
