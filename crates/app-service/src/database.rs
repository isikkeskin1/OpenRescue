//! Damaged or edited `SQLite` files as sessions.

use crate::query::confidence_key;
use crate::table::{Record, TableSession};
use crate::{Ctx, Item, Outcome, Result};
use database_engine::{
    Attribution, FoundIn, RecoverOptions, RecoveredRow, RowState, Sidecars, Value, recover,
};
use rescue_core::{FileSource, Source};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) const LIMITS: RecoverOptions = RecoverOptions {
    include_live: true,
    max_rows: 1_000_000,
    max_bytes: 256 << 20,
};

pub fn open(path: &Path, ctx: &Ctx) -> Result<Outcome> {
    let db = FileSource::open(path)?;
    let wal = beside(path, "-wal")?;
    let journal = beside(path, "-journal")?;
    let job = ctx.stage("Reading the database", false);
    let found = recover(
        &db,
        Sidecars {
            wal: wal.as_ref().map(|f| f as &dyn Source),
            journal: journal.as_ref().map(|f| f as &dyn Source),
        },
        &LIMITS,
        &job,
    )?;

    let columns: HashMap<&str, Vec<String>> = found
        .analysis
        .tables
        .iter()
        .map(|t| {
            (
                t.name.as_str(),
                unique(t.columns.iter().map(|c| c.name.clone())),
            )
        })
        .collect();
    let (mut items, mut records) = (Vec::new(), Vec::new());
    for row in &found.rows {
        // Table definitions are not the user's data. Deleted ones can still
        // tell that a table existed.
        if row.state == RowState::Live && row.table.as_deref() == Some("sqlite_schema") {
            continue;
        }
        let names = row.table.as_deref().and_then(|t| columns.get(t));
        let mut fields: Vec<(String, String)> = Vec::with_capacity(row.values.len() + 1);
        if let Some(id) = row.rowid {
            fields.push(("rowid".into(), id.to_string()));
        }
        for (i, v) in row.values.iter().enumerate() {
            let name = names
                .and_then(|n| n.get(i).cloned())
                .unwrap_or_else(|| format!("column {}", i + 1));
            // An alias of the row id would show the same number twice.
            if name.eq_ignore_ascii_case("rowid") {
                continue;
            }
            fields.push((name, text(v)));
        }
        let table = row.table.clone().unwrap_or_else(|| "Unknown table".into());
        items.push(item(items.len(), row, &table));
        records.push(Record { table, fields });
    }

    let mut warnings = found.analysis.warnings;
    warnings.extend(found.warnings);
    if !found.analysis.damaged_pages.is_empty() {
        warnings.push(format!(
            "{} pages of the file are damaged.",
            found.analysis.damaged_pages.len()
        ));
    }
    if found.analysis.outlook.looks_securely_deleted {
        warnings.push(
            "Free space in this file is all zeros. Deleted rows were probably wiped by the app \
             that wrote it."
                .into(),
        );
    }
    if found.truncated {
        warnings.push("The file holds more rows than can be shown. The list is cut short.".into());
    }
    Ok(Outcome {
        session: Some(Arc::new(TableSession::new(items, records))),
        warnings,
        ..Default::default()
    })
}

/// A file that `SQLite` keeps next to the database, if there is one.
fn beside(path: &Path, suffix: &str) -> Result<Option<FileSource>> {
    let mut name = OsString::from(path);
    name.push(suffix);
    let path = PathBuf::from(name);
    Ok(if path.is_file() {
        Some(FileSource::open(&path)?)
    } else {
        None
    })
}

fn unique(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen: HashMap<String, u32> = HashMap::new();
    names
        .map(|n| {
            let count = seen.entry(n.to_ascii_lowercase()).or_default();
            *count += 1;
            if *count == 1 {
                n
            } else {
                format!("{n} ({count})")
            }
        })
        .collect()
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Int(n) => n.to_string(),
        Value::Real(n) => n.to_string(),
        Value::Text(s) => s.clone(),
        Value::Blob(b) => {
            use std::fmt::Write;
            let mut out = String::with_capacity(b.len() * 2 + 3);
            out.push_str("x'");
            for byte in b {
                let _ = write!(out, "{byte:02x}");
            }
            out.push('\'');
            out
        }
    }
}

pub(crate) fn uncertain(row: &RecoveredRow) -> Option<String> {
    let n = row.uncertain_columns.len();
    (n > 0).then(|| format!("{n} of its values are missing or uncertain."))
}

/// Where a row was found, in words.
pub(crate) fn place(found: FoundIn) -> &'static str {
    match found {
        FoundIn::BTree => "table",
        FoundIn::OrphanPage => "page no table uses",
        FoundIn::DamagedPage => "damaged page",
        FoundIn::FreelistPage => "freed page",
        FoundIn::Freeblock | FoundIn::Unallocated => "free space inside a page",
        FoundIn::BeyondEnd => "after the end of the database",
        FoundIn::ReplacedPage => "older copy of a page",
        FoundIn::UncommittedPage => "change that was never finished",
        FoundIn::WalFrame { .. } => "write-ahead log",
    }
}

fn item(id: usize, row: &RecoveredRow, table: &str) -> Item {
    // The first readable text says more about a row than its number.
    let name = row
        .values
        .iter()
        .find_map(|v| match v {
            Value::Text(s) if !s.trim().is_empty() => Some(s.trim().chars().take(120).collect()),
            _ => None,
        })
        .or_else(|| row.rowid.map(|r| format!("Row {r}")))
        .unwrap_or_else(|| "Row without text".into());
    let mut notes = row.notes.clone();
    if row.attribution == Attribution::Inferred {
        notes.push("The table was worked out from the shape of the row.".into());
    }
    notes.extend(uncertain(row));
    Item {
        id: id.to_string(),
        name,
        path: None,
        size: None,
        modified: None,
        category: table.into(),
        state: match row.state {
            RowState::Live => "existing",
            RowState::Deleted => "deleted",
            RowState::Superseded => "superseded",
            RowState::Unknown => "unknown",
        },
        integrity: if row.uncertain_columns.is_empty() {
            "unchecked"
        } else {
            "partial"
        },
        confidence: confidence_key(row.confidence),
        method: place(row.found_in).into(),
        notes,
        exportable: true,
    }
}
