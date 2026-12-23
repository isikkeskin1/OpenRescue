//! Fixtures written by the real SQLite library, with known deleted rows.
#![allow(dead_code)]

use database_engine::*;
use rescue_core::{Job, MemorySource};
use rusqlite::{Connection, types::ValueRef};
use std::collections::BTreeMap;

pub type Rows = BTreeMap<i64, Vec<Value>>;

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub con: Connection,
}

impl Fixture {
    pub fn new(pragmas: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let con = Connection::open(dir.path().join("f.db")).unwrap();
        // The bundled build may default to secure_delete, so always state it.
        con.execute_batch(&format!("PRAGMA secure_delete=OFF; {pragmas}"))
            .unwrap();
        Self { dir, con }
    }
    pub fn sql(&self, s: &str) {
        self.con.execute_batch(s).unwrap();
    }
    pub fn files(&self) -> (Vec<u8>, Option<Vec<u8>>) {
        let read = |n: &str| std::fs::read(self.dir.path().join(n)).ok();
        (read("f.db").unwrap(), read("f.db-wal"))
    }
    /// What SQLite itself says the table holds.
    pub fn rows(&self, table: &str) -> Rows {
        let mut q = self
            .con
            .prepare(&format!("SELECT rowid, * FROM {table}"))
            .unwrap();
        let n = q.column_count();
        q.query_map([], |r| {
            let v = (1..n).map(|i| value(r.get_ref(i).unwrap())).collect();
            Ok((r.get(0)?, v))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
    pub fn recover(&self) -> Recovery {
        let (db, wal) = self.files();
        run(db, wal)
    }
}

pub fn value(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::Int(n),
        ValueRef::Real(f) => Value::Real(f),
        ValueRef::Text(t) => Value::Text(String::from_utf8(t.to_vec()).unwrap()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    }
}

pub fn run(db: Vec<u8>, wal: Option<Vec<u8>>) -> Recovery {
    let wal = wal.map(MemorySource);
    recover(
        &MemorySource(db),
        Sidecars {
            wal: wal.as_ref().map(|w| w as _),
            journal: None,
        },
        &RecoverOptions::default(),
        &Job::new(),
    )
    .unwrap()
}

/// Deterministic pseudo-random numbers, so every fixture is reproducible.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
    pub fn text(&mut self, words: u64) -> String {
        const W: [&str; 12] = [
            "river",
            "ağaç",
            "stone",
            "mavi",
            "cloud",
            "日本",
            "paper",
            "lamp",
            "север",
            "salt",
            "ok",
            "winter",
        ];
        let n = 1 + self.next(words);
        let v: Vec<_> = (0..n).map(|_| W[self.next(12) as usize]).collect();
        v.join(" ")
    }
}

pub const ITEMS: &str = "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL, qty INTEGER, price REAL, note TEXT)";

/// Fills an (id, name, qty, price, note) table in one transaction.
pub fn fill(f: &Fixture, table: &str, ids: std::ops::Range<i64>, seed: u64, words: u64) {
    let mut r = Rng(seed);
    f.sql("BEGIN");
    for id in ids {
        let note = (r.next(5) != 0).then(|| r.text(words));
        f.con
            .execute(
                &format!("INSERT INTO {table}(rowid, name, qty, price, note) VALUES(?,?,?,?,?)"),
                rusqlite::params![
                    id,
                    format!("{} {id}", r.text(3)),
                    r.next(100_000) as i64 - 500,
                    r.next(4000) as f64 / 4.0,
                    note
                ],
            )
            .unwrap();
    }
    f.sql("COMMIT");
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Score {
    pub truth: usize,
    pub reported: usize,
    pub correct: usize,
    pub found: usize,
    /// Deleted rows whose stored bytes are all still in the files. No method
    /// can fully recover the others.
    pub surviving: usize,
    /// Reported rows whose table was left open.
    pub unattributed: usize,
}

impl Score {
    pub fn precision(&self) -> f64 {
        if self.reported == 0 {
            1.0
        } else {
            self.correct as f64 / self.reported as f64
        }
    }
    pub fn recall(&self) -> f64 {
        if self.truth == 0 {
            1.0
        } else {
            self.found as f64 / self.truth as f64
        }
    }
    pub fn recall_of_surviving(&self) -> f64 {
        if self.surviving == 0 {
            1.0
        } else {
            self.found as f64 / self.surviving as f64
        }
    }
    pub fn show(&self, name: &str) {
        // Only measurable when a row's bytes are contiguous and in table order.
        let left = if self.found > self.surviving {
            "n/a".to_string()
        } else {
            format!("{} ({:.4})", self.surviving, self.recall_of_surviving())
        };
        println!(
            "SCORE {name:<32} truth {:>5} reported {:>5} precision {:.4} recall {:.4} of surviving {left}; unattributed {}",
            self.truth,
            self.reported,
            self.precision(),
            self.recall(),
            self.unattributed
        );
    }
}

/// Compares every reported non-live row of `table` with the rows that existed
/// once and are gone now. A row without a row id must match on all columns it
/// does not mark uncertain.
pub fn score(f: &Fixture, r: &Recovery, table: &str, gone: &[(i64, Vec<Value>)]) -> Score {
    let mut hit = vec![false; gone.len()];
    let mut s = Score {
        truth: gone.len(),
        reported: 0,
        correct: 0,
        found: 0,
        unattributed: 0,
        surviving: 0,
    };
    for row in &r.rows {
        if row.state == RowState::Live {
            continue;
        }
        if row.table.is_none() {
            s.unattributed += 1;
        }
        if row.table.as_deref() != Some(table) {
            continue;
        }
        s.reported += 1;
        let same = |(id, v): &(i64, Vec<Value>)| {
            row.rowid.is_none_or(|x| x == *id)
                && v.len() == row.values.len()
                && (0..v.len()).all(|i| row.uncertain_columns.contains(&i) || v[i] == row.values[i])
        };
        let mut any = false;
        let mut claimed = false;
        for (i, g) in gone.iter().enumerate() {
            if same(g) {
                any = true;
                if !hit[i] && !claimed {
                    hit[i] = true;
                    claimed = true;
                }
            }
        }
        if !any && std::env::var_os("SHOW_WRONG").is_some() {
            println!("WRONG {row:?}");
        }
        s.correct += usize::from(any);
    }
    let encoding: String = f
        .con
        .query_row("PRAGMA encoding", [], |r| r.get(0))
        .unwrap();
    let (db, wal) = f.files();
    for g in gone {
        let b = body(&g.1, &encoding);
        let has = |d: &[u8]| memchr::memmem::find(d, &b).is_some();
        let here = has(&db) || wal.as_deref().is_some_and(has);
        s.surviving += usize::from(here);
    }
    s.found = hit.iter().filter(|h| **h).count();
    s
}

/// The first 200 bytes a row's columns take in the file, without the
/// first column, which may be a row id alias that is not stored.
fn body(v: &[Value], encoding: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for v in &v[1..] {
        match v {
            Value::Null | Value::Int(0 | 1) => {}
            Value::Int(n) => int(&mut out, *n),
            Value::Real(x) if x.fract() == 0.0 => {
                if *x != 0.0 && *x != 1.0 {
                    int(&mut out, *x as i64);
                }
            }
            Value::Real(x) => out.extend(x.to_be_bytes()),
            Value::Text(s) if encoding == "UTF-8" => out.extend(s.as_bytes()),
            Value::Text(s) if encoding == "UTF-16le" => {
                out.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
            }
            Value::Text(s) => out.extend(s.encode_utf16().flat_map(u16::to_be_bytes)),
            Value::Blob(b) => out.extend(b),
        }
    }
    out.truncate(200);
    out
}

fn int(out: &mut Vec<u8>, n: i64) {
    let width = [1usize, 2, 3, 4, 6, 8]
        .into_iter()
        .find(|w| *w == 8 || (-(1i64 << (8 * w - 1))..1i64 << (8 * w - 1)).contains(&n))
        .unwrap();
    out.extend(&n.to_be_bytes()[8 - width..]);
}

pub fn assert_live(f: &Fixture, r: &Recovery, table: &str) {
    let truth = f.rows(table);
    let mut got = Rows::new();
    for row in &r.rows {
        if row.state == RowState::Live && row.table.as_deref() == Some(table) {
            assert!(row.uncertain_columns.is_empty(), "{row:?}");
            assert!(got.insert(row.rowid.unwrap(), row.values.clone()).is_none());
        }
    }
    assert_eq!(got.len(), truth.len(), "live row count of {table}");
    assert!(got == truth, "live rows of {table} differ from SQLite");
}

pub fn removed(before: &Rows, after: &Rows) -> Vec<(i64, Vec<Value>)> {
    before
        .iter()
        .filter(|(id, v)| after.get(id) != Some(v))
        .map(|(id, v)| (*id, v.clone()))
        .collect()
}
