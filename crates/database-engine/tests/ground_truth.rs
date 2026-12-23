//! Databases made by SQLite, with precision and recall against known deletes.
mod common;
use common::*;
use database_engine::*;
use rescue_core::Confidence;

const SMALL: &str = "DELETE FROM items WHERE id % 10 = 3";
const BIG: &str = "DELETE FROM items WHERE id BETWEEN 200 AND 1400";

/// Precision and recall of one delete on a fresh 2000-row table.
fn delete_case(name: &str, pragmas: &str, delete: &str) -> (Score, Recovery) {
    let f = Fixture::new(pragmas);
    f.sql(ITEMS);
    fill(&f, "items", 1..2001, 42, 8);
    let before = f.rows("items");
    f.sql(delete);
    let gone = removed(&before, &f.rows("items"));
    let r = f.recover();
    assert_live(&f, &r, "items");
    assert!(
        r.analysis.damaged_pages.is_empty(),
        "{:?}",
        r.analysis.damaged_pages
    );
    let s = score(&f, &r, "items", &gone);
    s.show(name);
    (s, r)
}

#[test]
fn page_sizes_and_delete_sizes() {
    // Large pages keep less after a big delete: SQLite clears or rewrites most
    // of a page when it compacts it. The floors sit just under what we measured.
    for (size, small, big) in [
        (512, 0.99, 0.97),
        (1024, 0.99, 0.96),
        (2048, 0.99, 0.95),
        (4096, 0.96, 0.94),
        (8192, 0.90, 0.83),
        (16384, 0.91, 0.81),
        (32768, 0.99, 0.67),
        (65536, 0.99, 0.31),
    ] {
        for (kind, sql, floor) in [("small", SMALL, small), ("big", BIG, big)] {
            let (s, r) = delete_case(
                &format!("{kind} {size}"),
                &format!("PRAGMA page_size={size}"),
                sql,
            );
            assert_eq!(r.analysis.page_size, size);
            assert!(s.precision() >= 0.99, "{s:?}");
            assert!(s.recall() >= floor, "{s:?}");
            assert!(s.recall_of_surviving() >= 0.98, "{s:?}");
            assert!(!r.analysis.outlook.looks_securely_deleted);
        }
    }
}

#[test]
fn encodings() {
    for (name, want) in [
        ("UTF-8", Encoding::Utf8),
        ("UTF-16le", Encoding::Utf16Le),
        ("UTF-16be", Encoding::Utf16Be),
    ] {
        for (kind, sql) in [("small", SMALL), ("big", BIG)] {
            let (s, r) = delete_case(
                &format!("{kind} {name}"),
                &format!("PRAGMA encoding='{name}'"),
                sql,
            );
            assert_eq!(r.analysis.encoding, want);
            assert!(s.precision() >= 0.99 && s.recall() >= 0.90, "{s:?}");
        }
    }
}

#[test]
fn secure_delete_yields_nothing() {
    for size in [512, 4096, 65536] {
        for (kind, sql) in [("small", SMALL), ("big", BIG)] {
            let p = format!("PRAGMA page_size={size}; PRAGMA secure_delete=ON");
            let (s, r) = delete_case(&format!("{kind} {size} secure_delete"), &p, sql);
            assert_eq!(s.reported + s.unattributed, 0, "{s:?}");
            assert!(r.analysis.outlook.looks_securely_deleted);
            assert_ne!(r.analysis.outlook.deleted_rows, Likelihood::Likely);
        }
    }
}

#[test]
fn auto_vacuum_modes() {
    let (s, r) = delete_case("small auto_vacuum=full", "PRAGMA auto_vacuum=FULL", SMALL);
    assert_eq!(r.analysis.auto_vacuum, AutoVacuum::Full);
    assert!(s.precision() >= 0.99 && s.recall() >= 0.90, "{s:?}");
    let (s, r) = delete_case("big auto_vacuum=full", "PRAGMA auto_vacuum=FULL", BIG);
    assert_eq!(r.analysis.freelist_pages, 0);
    // Freed pages left the file, so little can come back. Nothing is invented.
    assert!(s.precision() >= 0.99, "{s:?}");
    let (s, r) = delete_case(
        "big auto_vacuum=incremental",
        "PRAGMA auto_vacuum=INCREMENTAL",
        BIG,
    );
    assert_eq!(r.analysis.auto_vacuum, AutoVacuum::Incremental);
    assert!(s.precision() >= 0.99 && s.recall() >= 0.90, "{s:?}");
}

#[test]
fn delete_everything_and_drop() {
    let (s, _) = delete_case("delete all", "", "DELETE FROM items");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.90, "{s:?}");

    let f = Fixture::new("");
    f.sql(ITEMS);
    f.sql("CREATE TABLE other(a TEXT, b BLOB)");
    fill(&f, "items", 1..2001, 7, 8);
    let gone: Vec<_> = f.rows("items").into_iter().collect();
    f.sql("DROP TABLE items");
    let r = f.recover();
    let t = r
        .analysis
        .tables
        .iter()
        .find(|t| t.name == "items")
        .unwrap();
    assert!(t.dropped);
    let s = score(&f, &r, "items", &gone);
    s.show("drop table");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.90, "{s:?}");
    assert!(
        r.rows
            .iter()
            .filter(|r| r.table.as_deref() == Some("items"))
            .all(|r| r.attribution == Attribution::Inferred)
    );
}

#[test]
fn wal_modes() {
    // Not checkpointed: the main file and older frames keep the rows.
    let f = Fixture::new("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0");
    f.sql(ITEMS);
    fill(&f, "items", 1..2001, 42, 8);
    let before = f.rows("items");
    f.sql(SMALL);
    f.sql(BIG);
    f.sql("UPDATE items SET note = 'changed ' || id WHERE id % 50 = 1");
    let gone = removed(&before, &f.rows("items"));
    let r = f.recover();
    assert_live(&f, &r, "items");
    let w = r.analysis.wal.clone().unwrap();
    assert!(w.header_valid && w.committed_frames > 0 && w.stale_frames == 0);
    let s = score(&f, &r, "items", &gone);
    s.show("wal, not checkpointed");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.99, "{s:?}");
    assert!(r.rows.iter().any(|r| r.state == RowState::Superseded
        && r.confidence == Confidence::Verified
        && matches!(
            r.found_in,
            FoundIn::WalFrame {
                status: WalStatus::Committed,
                ..
            }
        )));

    // Restarted: the log is reused from the start, so the rest is stale.
    f.sql("PRAGMA wal_checkpoint(RESTART)");
    f.sql("INSERT INTO items(name) VALUES('after restart')");
    let gone = removed(&before, &f.rows("items"));
    let r = f.recover();
    assert_live(&f, &r, "items");
    let w = r.analysis.wal.clone().unwrap();
    assert!(w.stale_frames > w.committed_frames);
    let s = score(&f, &r, "items", &gone);
    s.show("wal, stale frames");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.99, "{s:?}");
    for row in &r.rows {
        if let FoundIn::WalFrame { status, .. } = row.found_in {
            assert_eq!(status, WalStatus::Stale);
            assert!(row.confidence <= Confidence::Medium);
        }
    }

    // A flipped byte ends the valid part of the log at that frame, as it would
    // for SQLite, and must not make earlier data worse.
    let (db, wal) = f.files();
    let mut wal = wal.unwrap();
    wal[32 + 24 + 100] ^= 1;
    let r = run(db, Some(wal));
    assert_eq!(r.analysis.wal.unwrap().committed_frames, 0);
}

#[test]
fn uncommitted_frames_are_not_called_deleted() {
    let f = Fixture::new(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA cache_size=5; PRAGMA cache_spill=5",
    );
    f.sql(ITEMS);
    fill(&f, "items", 1..101, 1, 8);
    f.sql("BEGIN");
    for i in 1000..3000 {
        f.sql(&format!(
            "INSERT INTO items(id,name) VALUES({i},'never committed {i}')"
        ));
    }
    let (db, wal) = f.files();
    f.sql("ROLLBACK");
    let r = run(db, wal);
    assert!(r.analysis.wal.as_ref().unwrap().uncommitted_frames > 0);
    let ghosts: Vec<_> = r
        .rows
        .iter()
        .filter(|r| r.rowid.is_some_and(|i| i >= 1000) && r.table.as_deref() == Some("items"))
        .collect();
    assert!(!ghosts.is_empty());
    assert!(ghosts.iter().all(|g| g.state == RowState::Unknown));
}

#[test]
fn updates_are_superseded() {
    let f = Fixture::new("");
    f.sql(ITEMS);
    fill(&f, "items", 1..2001, 9, 4);
    let before = f.rows("items");
    f.sql("UPDATE items SET name = 'a much longer name than there was before ' || id WHERE id % 20 = 5");
    let gone = removed(&before, &f.rows("items"));
    let r = f.recover();
    assert_live(&f, &r, "items");
    let s = score(&f, &r, "items", &gone);
    s.show("updates");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.4, "{s:?}");
    assert!(
        r.rows
            .iter()
            .filter(|r| r.state == RowState::Deleted && r.table.as_deref() == Some("items"))
            .all(|r| r.rowid.is_none()),
        "a row id in use must be reported as superseded"
    );
}

#[test]
fn overflow_values() {
    for size in [512, 4096] {
        for enc in ["UTF-8", "UTF-16le"] {
            let f = Fixture::new(&format!("PRAGMA page_size={size}; PRAGMA encoding='{enc}'"));
            f.sql("CREATE TABLE docs(id INTEGER PRIMARY KEY, title TEXT, body TEXT, raw BLOB)");
            let mut r = Rng(5);
            for id in 1..121i64 {
                let raw: Vec<u8> = (0..r.next(9000)).map(|_| r.next(256) as u8).collect();
                f.con
                    .execute(
                        "INSERT INTO docs VALUES(?,?,?,?)",
                        rusqlite::params![id, format!("doc {id}"), r.text(900), raw],
                    )
                    .unwrap();
            }
            let before = f.rows("docs");
            f.sql("DELETE FROM docs WHERE id % 4 = 1");
            let gone = removed(&before, &f.rows("docs"));
            let r = f.recover();
            assert_live(&f, &r, "docs");
            assert!(r.analysis.damaged_pages.is_empty());
            let s = score(&f, &r, "docs", &gone);
            s.show(&format!("overflow {size} {enc}"));
            assert!(s.precision() >= 0.99 && s.recall() >= 0.25, "{s:?}");
            // Rows with a damaged value must say so.
            for row in r.rows.iter().filter(|r| r.state != RowState::Live) {
                // The id itself is expected to be missing when the row id is.
                let doubt = row
                    .uncertain_columns
                    .iter()
                    .any(|&c| c > 0 || row.rowid.is_some());
                assert!(!doubt || row.confidence == Confidence::Low, "{row:?}");
            }
        }
    }
}

#[test]
fn first_column_without_row_id_alias() {
    let f = Fixture::new("");
    f.sql("CREATE TABLE log(who TEXT, at INTEGER, what TEXT)");
    let mut r = Rng(11);
    f.sql("BEGIN");
    for i in 0..1500i64 {
        f.con
            .execute(
                "INSERT INTO log VALUES(?,?,?)",
                rusqlite::params![
                    format!("user{}", r.next(5000)),
                    1_700_000_000 + i,
                    r.text(12)
                ],
            )
            .unwrap();
    }
    f.sql("COMMIT");
    let before = f.rows("log");
    f.sql("DELETE FROM log WHERE rowid % 9 = 2");
    let gone = removed(&before, &f.rows("log"));
    let r = f.recover();
    assert_live(&f, &r, "log");
    let s = score(&f, &r, "log", &gone);
    s.show("no INTEGER PRIMARY KEY");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.9, "{s:?}");
}

#[test]
fn tables_of_the_same_shape_are_not_guessed_between() {
    let f = Fixture::new("");
    f.sql(ITEMS);
    f.sql(&ITEMS.replace("items", "twins"));
    fill(&f, "items", 1..1001, 3, 8);
    fill(&f, "twins", 1..1001, 4, 8);
    let before = f.rows("items");
    f.sql("DELETE FROM items WHERE id > 100");
    let gone = removed(&before, &f.rows("items"));
    let r = f.recover();
    assert_live(&f, &r, "items");
    assert_live(&f, &r, "twins");
    assert_eq!(score(&f, &r, "twins", &[]).reported, 0);
    let s = score(&f, &r, "items", &gone);
    s.show("same-shaped tables (attributed)");
    assert!(s.precision() >= 0.99 && s.unattributed > 0, "{s:?}");
    let open: Vec<_> = r.rows.iter().filter(|r| r.table.is_none()).collect();
    assert!(open.iter().all(|r| r.attribution == Attribution::Unknown));
    // Raw values: the row id alias is stored as NULL.
    let right = open.iter().filter(|r| {
        gone.iter()
            .any(|(id, v)| Some(*id) == r.rowid && v[1] == r.values[1] && v[4] == r.values[4])
    });
    assert_eq!(right.count(), open.len());
}

#[test]
fn without_rowid_tables() {
    let f = Fixture::new("PRAGMA page_size=1024");
    f.sql("CREATE TABLE kv(v TEXT, a INT, k TEXT, PRIMARY KEY(k, a)) WITHOUT ROWID");
    let mut r = Rng(21);
    f.sql("BEGIN");
    for i in 0..800i64 {
        f.con
            .execute(
                "INSERT INTO kv VALUES(?,?,?)",
                rusqlite::params![r.text(9), i, format!("key{i:04}")],
            )
            .unwrap();
    }
    f.sql("COMMIT");
    let all = |f: &Fixture| -> Vec<Vec<Value>> {
        let mut q = f.con.prepare("SELECT * FROM kv").unwrap();
        q.query_map([], |r| {
            Ok((0..3).map(|i| value(r.get_ref(i).unwrap())).collect())
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    let before = all(&f);
    f.sql("DELETE FROM kv WHERE a BETWEEN 100 AND 500");
    let after = all(&f);
    let r = f.recover();
    let live: Vec<_> = r
        .rows
        .iter()
        .filter(|r| r.state == RowState::Live && r.table.as_deref() == Some("kv"))
        .collect();
    assert_eq!(live.len(), after.len());
    assert!(live.iter().all(|r| after.contains(&r.values)));
    let gone: Vec<_> = before
        .iter()
        .filter(|v| !after.contains(v))
        .map(|v| (0, v.clone()))
        .collect();
    let s = score(&f, &r, "kv", &gone);
    s.show("WITHOUT ROWID");
    assert!(s.precision() >= 0.99 && s.recall() >= 0.8, "{s:?}");
}

#[test]
fn unusual_columns_read_as_sqlite_reads_them() {
    let f = Fixture::new("PRAGMA page_size=512");
    f.sql("CREATE TABLE odd(a, b REAL, c DATETIME, d BLOB)");
    f.sql("INSERT INTO odd VALUES(1, 3, '2020-01-01', x'00ff'), ('t', -0.5, 7, NULL), (0, 1e300, 1.5, 'txt'), (NULL, NULL, NULL, NULL)");
    f.sql("INSERT INTO odd VALUES(9223372036854775807, 140737488355328, -129, ''), (-9223372036854775808, 32768, 2147483648, x'')");
    f.sql("ALTER TABLE odd ADD COLUMN e TEXT DEFAULT 'later'; ALTER TABLE odd ADD COLUMN f REAL DEFAULT 2");
    f.sql("INSERT INTO odd VALUES(1,2,3,4,5,6)");
    f.sql("CREATE INDEX i ON odd(a); CREATE VIEW v AS SELECT 1; CREATE TABLE auto(x TEXT UNIQUE, y INTEGER PRIMARY KEY AUTOINCREMENT)");
    f.sql("INSERT INTO auto(x) VALUES('one'),('two')");
    let r = f.recover();
    for t in ["odd", "auto"] {
        assert_live(&f, &r, t);
    }
    assert!(r.analysis.damaged_pages.is_empty());
    assert_eq!(score(&f, &r, "odd", &[]).reported, 0);
}

#[test]
fn wide_records_and_reserved_free_database() {
    let f = Fixture::new("PRAGMA page_size=512");
    let cols: Vec<String> = (0..600).map(|i| format!("c{i} TEXT")).collect();
    f.sql(&format!("CREATE TABLE wide({})", cols.join(",")));
    let vals: Vec<String> = (0..600).map(|i| format!("'value {i}'")).collect();
    // The record header alone is longer than a page.
    f.sql(&format!("INSERT INTO wide VALUES({})", vals.join(",")));
    let r = f.recover();
    assert_live(&f, &r, "wide");
    assert_eq!(r.analysis.reserved_bytes, 0);
    assert_eq!(r.analysis.outlook.deleted_rows, Likelihood::Unlikely);
}

#[test]
fn analysis_agrees_with_sqlite() {
    let f = Fixture::new("PRAGMA page_size=1024; PRAGMA auto_vacuum=INCREMENTAL");
    f.sql(ITEMS);
    fill(&f, "items", 1..3001, 8, 8);
    f.sql(BIG);
    let (db, _) = f.files();
    let a = analyze(
        &rescue_core::MemorySource(db),
        Sidecars::default(),
        &rescue_core::Job::new(),
    )
    .unwrap();
    let ask = |p: &str| -> u32 {
        f.con
            .query_row(&format!("PRAGMA {p}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(a.page_count, ask("page_count"));
    assert_eq!(a.freelist_pages, ask("freelist_count"));
    assert_eq!(a.freelist_pages_declared, a.freelist_pages);
    assert_eq!(a.outlook.deleted_rows, Likelihood::Likely);
    assert_eq!(f.recover().analysis, a);
}

/// Random inserts, updates and deletes over tables unlike the ones above. The
/// truth is every row version that ever existed and is not current. Labels in `tags`
/// repeat often, and a lost row equal to a live one is dropped on purpose, so
/// that table is counted apart.
#[test]
fn long_mixed_history() {
    let schemas = [
        (
            "contacts",
            "CREATE TABLE contacts(_id INTEGER PRIMARY KEY AUTOINCREMENT, phone TEXT, starred INTEGER NOT NULL DEFAULT 0, photo BLOB, seen DATETIME)",
        ),
        (
            "sms",
            "CREATE TABLE sms(thread INTEGER, address TEXT, date INTEGER, body TEXT NOT NULL)",
        ),
        (
            "tags",
            "CREATE TABLE tags(id INTEGER PRIMARY KEY, label TEXT)",
        ),
    ];
    let one = |f: &Fixture, table: &str, id: i64| -> Option<(i64, Vec<Value>)> {
        let mut q = f
            .con
            .prepare_cached(&format!("SELECT * FROM {table} WHERE rowid=?"))
            .unwrap();
        let n = q.column_count();
        q.query_row([id], |r| {
            Ok((0..n).map(|i| value(r.get_ref(i).unwrap())).collect())
        })
        .ok()
        .map(|v| (id, v))
    };
    let mut totals = [Score::default(); 2];
    for seed in 1..=6u64 {
        let size = [1024, 4096, 8192][seed as usize % 3];
        let f = Fixture::new(&format!("PRAGMA page_size={size}"));
        let mut r = Rng(seed * 7919);
        for (_, sql) in schemas {
            f.sql(sql);
        }
        f.sql("CREATE INDEX by_date ON sms(date)");
        let mut history: Vec<Vec<(i64, Vec<Value>)>> = vec![Vec::new(); 3];
        for round in 0..12 {
            f.sql("BEGIN");
            for _ in 0..150 {
                let t = r.next(3) as usize;
                let name = schemas[t].0;
                let id = r.next(900) as i64;
                match r.next(if round < 5 { 6 } else { 14 }) {
                    0..=3 => {
                        let (a, b) = (r.text(4), r.text(14));
                        let blob: Vec<u8> = (0..r.next(60)).map(|_| r.next(256) as u8).collect();
                        let n = 1_600_000_000 + r.next(100_000_000) as i64;
                        match t {
                            0 => f.con.execute(
                                "INSERT INTO contacts(phone,starred,photo,seen) VALUES(?,?,?,?)",
                                rusqlite::params![
                                    a,
                                    n % 2,
                                    blob,
                                    format!("2024-01-{:02} 10:00", n % 28 + 1)
                                ],
                            ),
                            1 => f.con.execute(
                                "INSERT INTO sms VALUES(?,?,?,?)",
                                rusqlite::params![n % 40, a, n, b],
                            ),
                            _ => f.con.execute("INSERT INTO tags(label) VALUES(?)", [a]),
                        }
                        .unwrap();
                        let id = f.con.last_insert_rowid();
                        history[t].extend(one(&f, name, id));
                    }
                    4 => {
                        let col = ["phone", "body", "label"][t];
                        f.con
                            .execute(
                                &format!("UPDATE {name} SET {col}=? WHERE rowid=?"),
                                rusqlite::params![r.text(9), id],
                            )
                            .unwrap();
                        history[t].extend(one(&f, name, id));
                    }
                    _ => {
                        f.con
                            .execute(&format!("DELETE FROM {name} WHERE rowid=?"), [id])
                            .unwrap();
                    }
                }
            }
            f.sql("COMMIT");
        }
        let rec = f.recover();
        for (t, h) in history.iter().enumerate() {
            let name = schemas[t].0;
            assert_live(&f, &rec, name);
            let now = f.rows(name);
            let mut gone: Vec<(i64, Vec<Value>)> = Vec::new();
            for g in h {
                if now.get(&g.0) != Some(&g.1) && !gone.contains(g) {
                    gone.push(g.clone());
                }
            }
            let s = score(&f, &rec, name, &gone);
            s.show(&format!("history {seed} {size} {name}"));
            let all = &mut totals[usize::from(name == "tags")];
            all.truth += s.truth;
            all.reported += s.reported;
            all.correct += s.correct;
            all.found += s.found;
            all.surviving += s.surviving;
        }
    }
    let [distinct, repeated] = totals;
    distinct.show("history, distinct rows");
    repeated.show("history, repeated labels");
    assert!(distinct.precision() >= 0.99 && repeated.precision() >= 0.99);
    assert!(distinct.recall_of_surviving() >= 0.95, "{distinct:?}");
}

/// Run with `--release -- --ignored --nocapture`.
#[test]
#[ignore = "measures speed, needs a release build"]
fn throughput() {
    let f = Fixture::new("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF");
    f.sql(ITEMS);
    fill(&f, "items", 1..1_000_001, 1, 12);
    f.sql("DELETE FROM items WHERE id % 4 = 0; DELETE FROM items WHERE id > 700000");
    let (db, _) = f.files();
    let mib = db.len() as f64 / 1048576.0;
    let db = rescue_core::MemorySource(db);
    let t = std::time::Instant::now();
    analyze(&db, Sidecars::default(), &rescue_core::Job::new()).unwrap();
    println!(
        "analyze: {mib:.0} MiB, {:.0} MiB/s",
        mib / t.elapsed().as_secs_f64()
    );
    let t = std::time::Instant::now();
    let r = recover(
        &db,
        Sidecars::default(),
        &RecoverOptions::default(),
        &rescue_core::Job::new(),
    )
    .unwrap();
    println!(
        "recover: {} rows, {:.0} MiB/s",
        r.rows.len(),
        mib / t.elapsed().as_secs_f64()
    );
}

/// Copies a database and its journal while a transaction is still open.
fn interrupted(f: &Fixture) -> (Vec<u8>, Vec<u8>) {
    let journal = std::fs::read(f.dir.path().join("f.db-journal")).unwrap();
    (f.files().0, journal)
}

fn with_journal(db: &[u8], journal: &[u8]) -> Recovery {
    let journal = rescue_core::MemorySource(journal.to_vec());
    let db = rescue_core::MemorySource(db.to_vec());
    let sidecars = Sidecars {
        wal: None,
        journal: Some(&journal),
    };
    let job = rescue_core::Job::new();
    let r = recover(&db, sidecars, &RecoverOptions::default(), &job).unwrap();
    assert_eq!(analyze(&db, sidecars, &job).unwrap(), r.analysis);
    r
}

#[test]
fn hot_journal_is_rolled_back_as_sqlite_does() {
    for size in [512, 4096, 65536] {
        let f = Fixture::new(&format!(
            "PRAGMA page_size={size}; PRAGMA journal_mode=DELETE; PRAGMA cache_size=5; PRAGMA cache_spill=1"
        ));
        f.sql(ITEMS);
        fill(&f, "items", 1..2001, 42, 8);
        f.sql("DELETE FROM items WHERE id > 1800");
        let before = f.rows("items");
        f.sql(
            "BEGIN; UPDATE items SET name = 'rolled back ' || id; DELETE FROM items WHERE id < 50",
        );
        f.sql("WITH RECURSIVE n(i) AS (SELECT 5000 UNION ALL SELECT i+1 FROM n WHERE i<9000) INSERT INTO items SELECT i, 'rolled back', 1, 2, 'new' FROM n");
        let (db, journal) = interrupted(&f);
        f.sql("ROLLBACK");

        // SQLite's own answer, from the same two files.
        let copy = Fixture::new("");
        let path = copy.dir.path().join("copy.db");
        std::fs::write(&path, &db).unwrap();
        std::fs::write(copy.dir.path().join("copy.db-journal"), &journal).unwrap();
        let sqlite = Fixture {
            con: rusqlite::Connection::open(&path).unwrap(),
            dir: copy.dir,
        };
        assert!(sqlite.rows("items") == before);

        let r = with_journal(&db, &journal);
        assert_live(&sqlite, &r, "items");
        let info = r.analysis.journal.clone().unwrap();
        assert!(info.rolled_back && info.reliable && info.pages_restored > 0);
        assert!(!r.analysis.warnings.is_empty());
        assert!(r.analysis.damaged_pages.is_empty(), "{:?}", r.analysis);
        let ghosts: Vec<_> = r
            .rows
            .iter()
            .filter(|r| {
                r.values
                    .iter()
                    .any(|v| matches!(v, Value::Text(s) if s.starts_with("rolled back")))
            })
            .collect();
        assert!(ghosts.len() > 1000);
        assert!(ghosts.iter().all(|r| r.state == RowState::Unknown));

        // Damage in the journal must be admitted, not hidden.
        let mut bad = journal.clone();
        let middle = bad.len() / 2 / size * size;
        for i in 0..size {
            bad[middle + i] ^= 0x55;
        }
        let r = with_journal(&db, &bad);
        assert!(!r.analysis.journal.unwrap().reliable);
        let live = |r: &&RecoveredRow| r.state == RowState::Live;
        assert!(
            r.rows
                .iter()
                .filter(live)
                .all(|r| r.confidence <= Confidence::Medium)
        );
        bad[..8].fill(0xaa);
        let r = with_journal(&db, &bad);
        let info = r.analysis.journal.unwrap();
        assert!(!info.reliable && !info.rolled_back);
        assert!(
            r.rows
                .iter()
                .filter(live)
                .all(|r| r.confidence <= Confidence::Medium)
        );

        // A cleared or empty journal means the transaction finished.
        bad[..28].fill(0);
        for done in [bad, Vec::new()] {
            assert_eq!(with_journal(&db, &done).analysis.journal, None);
        }
    }
}

#[test]
fn journal_of_the_first_transaction_leaves_nothing_live() {
    let f = Fixture::new("PRAGMA journal_mode=DELETE; PRAGMA cache_size=5; PRAGMA cache_spill=1");
    f.sql("BEGIN");
    f.sql(ITEMS);
    f.sql("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<3000) INSERT INTO items SELECT i, 'never', 1, 2, 'new' FROM n");
    let (db, journal) = interrupted(&f);
    assert!(!db.is_empty());
    let r = with_journal(&db, &journal);
    assert!(r.analysis.journal.unwrap().rolled_back);
    assert!(!r.rows.is_empty());
    assert!(r.rows.iter().all(|r| r.state == RowState::Unknown));
}
