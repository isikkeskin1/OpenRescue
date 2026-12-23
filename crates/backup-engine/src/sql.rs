//! Read-only access to SQLite copies whose content is not trusted.

use crate::bplist::APPLE_EPOCH;
use crate::error::{BackupError, Result};
use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Row};
use std::path::Path;

/// `path` must be a private copy: SQLite may create files next to it.
pub(crate) fn open_copy(path: &Path) -> Result<Connection> {
    // Without the URI flag, a `?` or `%` in the path has no special meaning.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.execute_batch("PRAGMA cell_size_check=ON; PRAGMA mmap_size=0;")?;
    Ok(db)
}

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Column names of an ordinary table. Empty when it does not exist. Views and
/// virtual tables are refused because they could run a query of their own.
pub(crate) fn columns(db: &Connection, table: &str) -> Result<Vec<String>> {
    let ordinary: bool = db.query_row(
        "SELECT count(*) = 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1
           AND rootpage > 0",
        [table],
        |r| r.get(0),
    )?;
    if !ordinary {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(&format!("PRAGMA table_info({})", quote(table)))?;
    let names = stmt.query_map([], |r| r.get(1))?;
    Ok(names.collect::<rusqlite::Result<_>>()?)
}

/// Builds a SELECT that yields NULL for columns this iOS version lacks.
/// `None` when the table is absent.
pub(crate) fn select(db: &Connection, table: &str, wanted: &[&str]) -> Result<Option<String>> {
    let have = columns(db, table)?;
    if have.is_empty() {
        return Ok(None);
    }
    let list: Vec<String> = wanted
        .iter()
        .map(|w| {
            if have.iter().any(|h| h.eq_ignore_ascii_case(w)) {
                quote(w)
            } else {
                "NULL".into()
            }
        })
        .collect();
    Ok(Some(format!(
        "SELECT rowid, {} FROM {}",
        list.join(", "),
        quote(table)
    )))
}

pub(crate) fn int(row: &Row, i: usize) -> Option<i64> {
    match row.get_ref(i).ok()? {
        ValueRef::Integer(n) => Some(n),
        ValueRef::Real(n) if n.is_finite() => Some(n as i64),
        _ => None,
    }
}

pub(crate) fn real(row: &Row, i: usize) -> Option<f64> {
    match row.get_ref(i).ok()? {
        ValueRef::Integer(n) => Some(n as f64),
        ValueRef::Real(n) if n.is_finite() => Some(n),
        _ => None,
    }
}

/// Text, or a blob that is stored where text belongs.
pub(crate) fn text(row: &Row, i: usize) -> Option<String> {
    match row.get_ref(i).ok()? {
        ValueRef::Text(b) | ValueRef::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(n) => Some(n.to_string()),
        ValueRef::Null => None,
    }
}

pub(crate) fn blob<'a>(row: &'a Row, i: usize) -> Option<&'a [u8]> {
    match row.get_ref(i).ok()? {
        ValueRef::Blob(b) | ValueRef::Text(b) => Some(b),
        _ => None,
    }
}

/// Runs `each` for every row. When the database turns out to be damaged part
/// way through, what was read so far is kept and a warning is added.
pub(crate) fn for_rows(
    db: &Connection,
    sql: Option<String>,
    what: &str,
    warnings: &mut Vec<String>,
    job: &rescue_core::Job,
    mut each: impl FnMut(&Row),
) -> Result<()> {
    let Some(sql) = sql else {
        return Ok(());
    };
    let mut failed = false;
    match db.prepare(&sql) {
        Err(_) => failed = true,
        Ok(mut stmt) => {
            let mut rows = stmt.query([])?;
            loop {
                job.check().map_err(BackupError::from)?;
                match rows.next() {
                    Ok(Some(row)) => each(row),
                    Ok(None) => break,
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
        }
    }
    if failed {
        warnings.push(format!(
            "The database is damaged. The list of {what} may be incomplete."
        ));
    }
    Ok(())
}

/// Converts Apple time to Unix seconds. iOS 11 changed some columns from
/// seconds to nanoseconds; the magnitude tells them apart.
pub(crate) fn apple_time(raw: f64) -> Option<i64> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let seconds = if raw > 1e12 { raw / 1e9 } else { raw };
    (seconds as i64).checked_add(APPLE_EPOCH)
}
