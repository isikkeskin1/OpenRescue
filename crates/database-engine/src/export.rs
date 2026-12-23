use crate::{Attribution, FoundIn, RecoveredRow, Recovery, Value};
use rescue_core::Result;
use serde_json::{Map, Value as Json, json};
use std::io::Write;

/// Characters that make a spreadsheet treat a cell as a formula, including the
/// full-width forms some locales accept.
const RISKY: [char; 12] = [
    '=', '+', '-', '@', '\t', '\r', '\n', '\'', '＝', '＋', '－', '＠',
];

/// Text that could run as a formula gets one leading apostrophe. Text that
/// already starts with an apostrophe, or that looks like our blob notation,
/// gets one too, so removing a single apostrophe always restores the original.
fn guard_csv(s: &str) -> String {
    let blob_like = s.starts_with("x'");
    if blob_like || s.starts_with(RISKY) {
        format!("'{s}")
    } else {
        s.to_string()
    }
}

/// Undoes the protection that [`write_csv`] adds to text.
pub fn unguard_csv(field: &str) -> &str {
    field.strip_prefix('\'').unwrap_or(field)
}

fn quote(s: &str) -> String {
    if s.is_empty() || s.contains(['"', ',', ';', '\t', '\r', '\n']) || s.trim() != s {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn remark(parts: &[String]) -> String {
    if parts.is_empty() {
        String::new()
    } else {
        quote(&guard_csv(&parts.join(" ")))
    }
}

fn field(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Int(n) => n.to_string(),
        Value::Real(f) => format!("{f:?}"),
        Value::Text(s) => quote(&guard_csv(s)),
        Value::Blob(b) => format!("x'{}'", hex(b)),
    }
}

fn label<T: serde::Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(Json::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

fn place(f: &FoundIn) -> String {
    match f {
        FoundIn::WalFrame { frame, status } => format!("wal_frame {frame} {}", label(status)),
        other => label(other),
    }
}

/// Writes one table (or, with `None`, the rows no table could be named for).
///
/// Columns starting with `_` describe the recovery. NULL is an empty field and
/// empty text is `""`. Blobs are `x'hex'`. Text that a spreadsheet might run as
/// a formula is prefixed with one apostrophe; [`unguard_csv`] removes it. A
/// number and the same digits stored as text look alike here; use
/// [`write_json_lines`] when types matter.
pub fn write_csv(recovery: &Recovery, table: Option<&str>, out: &mut impl Write) -> Result<u64> {
    let rows = || recovery.rows.iter().filter(|r| r.table.as_deref() == table);
    let info = table.and_then(|n| recovery.analysis.tables.iter().find(|t| t.name == n));
    let known = info.map_or(0, |t| t.columns.len());
    let width = rows().map(|r| r.values.len()).max().unwrap_or(0).max(known);
    let mut head: Vec<String> = [
        "_state",
        "_confidence",
        "_attribution",
        "_found_in",
        "_page",
        "_rowid",
        "_uncertain_columns",
        "_notes",
    ]
    .map(String::from)
    .to_vec();
    let name = |i: usize| match info.and_then(|t| t.columns.get(i)) {
        Some(c) => c.name.clone(),
        None => format!("column_{}", i + 1),
    };
    head.extend((0..width).map(|i| quote(&guard_csv(&name(i)))));
    write!(out, "{}\r\n", head.join(","))?;
    let mut n = 0;
    for r in rows() {
        let doubt: Vec<String> = r.uncertain_columns.iter().map(|&i| name(i)).collect();
        let mut line = vec![
            label(&r.state),
            label(&r.confidence),
            label(&r.attribution),
            place(&r.found_in),
            r.page.to_string(),
            r.rowid.map(|i| i.to_string()).unwrap_or_default(),
            remark(&doubt),
            remark(&r.notes),
        ];
        line.extend(r.values.iter().map(field));
        line.resize(head.len(), String::new());
        write!(out, "{}\r\n", line.join(","))?;
        n += 1;
    }
    Ok(n)
}

fn json_value(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Int(n) => json!(n),
        Value::Real(f) if f.is_finite() => json!(f),
        // JSON has no infinity.
        Value::Real(f) => json!({ "real": f.to_string() }),
        Value::Text(s) => json!(s),
        Value::Blob(b) => json!({ "blob_hex": hex(b) }),
    }
}

/// Writes one JSON object per row. `values` follows `columns`, and is a list so
/// that repeated column names lose nothing. Blobs are `{"blob_hex": "…"}`.
pub fn write_json_lines(recovery: &Recovery, out: &mut impl Write) -> Result<u64> {
    let mut n = 0;
    for r in &recovery.rows {
        writeln!(out, "{}", Json::Object(object(recovery, r)))?;
        n += 1;
    }
    Ok(n)
}

fn object(recovery: &Recovery, r: &RecoveredRow) -> Map<String, Json> {
    let columns = r.table.as_ref().and_then(|n| {
        let t = recovery.analysis.tables.iter().find(|t| &t.name == n)?;
        Some(t.columns.iter().map(|c| &c.name).collect::<Vec<_>>())
    });
    let mut m = Map::new();
    let mut put = |k: &str, v: Json| m.insert(k.to_string(), v);
    put("table", json!(r.table));
    put(
        "table_inferred",
        json!(r.attribution == Attribution::Inferred),
    );
    put("attribution", json!(r.attribution));
    put("rowid", json!(r.rowid));
    put("state", json!(r.state));
    put("found_in", json!(r.found_in));
    put("page", json!(r.page));
    put("confidence", json!(r.confidence));
    put("columns", json!(columns));
    put(
        "values",
        Json::Array(r.values.iter().map(json_value).collect()),
    );
    put("uncertain_columns", json!(r.uncertain_columns));
    put("notes", json!(r.notes));
    m
}
