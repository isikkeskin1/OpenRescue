//! Sessions whose items are records, saved as one CSV file per table.

use crate::{Ctx, ExportSummary, Failed, Item, Preview, Result, Session};
use rescue_core::Exporter;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Record {
    /// Output table; also the item's category.
    pub table: String,
    pub fields: Vec<(String, String)>,
}

pub struct TableSession {
    items: Vec<Item>,
    records: Vec<Record>,
    protected: Vec<PathBuf>,
}

impl TableSession {
    /// `items` and `records` run in parallel.
    pub fn new(items: Vec<Item>, records: Vec<Record>) -> Self {
        assert_eq!(items.len(), records.len());
        Self {
            items,
            records,
            protected: vec![],
        }
    }
    /// Folders that exports must never write into.
    pub fn protect(mut self, folders: Vec<PathBuf>) -> Self {
        self.protected = folders;
        self
    }
}

/// Quotes a cell. A leading `=`, `+`, `-`, `@`, tab or CR gets an apostrophe,
/// because spreadsheets would otherwise run recovered text as a formula.
/// A leading apostrophe is doubled, which keeps the change reversible.
pub fn csv_cell(s: &str) -> String {
    let numeric = s.parse::<f64>().is_ok();
    let guard = !numeric && s.starts_with(['=', '+', '-', '@', '\t', '\r', '\'']);
    let body = s.replace('"', "\"\"");
    format!("\"{}{body}\"", if guard { "'" } else { "" })
}

impl Session for TableSession {
    fn items(&self) -> &[Item] {
        &self.items
    }
    fn preview(&self, i: usize) -> Result<Preview> {
        Ok(Preview::Fields {
            fields: self.records[i].fields.clone(),
        })
    }
    fn export(&self, picks: &[usize], dest: &Path, ctx: &Ctx) -> Result<ExportSummary> {
        let exporter = Exporter::new(dest, &self.protected)?;
        let job = ctx.stage("Saving tables", false);
        job.set_total(picks.len() as u64);
        let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for &i in picks {
            groups.entry(&self.records[i].table).or_default().push(i);
        }
        let mut out = ExportSummary {
            dest: dest.display().to_string(),
            ..Default::default()
        };
        let mut done = 0;
        for (table, rows) in groups {
            // Rows of one table can differ in shape, so take every column seen.
            let mut columns: Vec<&str> = Vec::new();
            for &i in &rows {
                for (k, _) in &self.records[i].fields {
                    if !columns.contains(&k.as_str()) {
                        columns.push(k);
                    }
                }
            }
            // The byte order mark makes Excel read the file as UTF-8.
            let mut csv = String::from("\u{feff}\"status\",\"confidence\"");
            for c in &columns {
                csv.push(',');
                csv.push_str(&csv_cell(c));
            }
            csv.push_str("\r\n");
            for &i in &rows {
                if job.check().is_err() {
                    return Ok(out);
                }
                let item = &self.items[i];
                csv.push_str(&format!("\"{}\",\"{}\"", item.state, item.confidence));
                for c in &columns {
                    let v = self.records[i].fields.iter().find(|(k, _)| k == c);
                    csv.push(',');
                    csv.push_str(&csv_cell(v.map_or("", |(_, v)| v)));
                }
                csv.push_str("\r\n");
                done += 1;
                job.set_done(done);
            }
            match exporter.export_bytes(&format!("{table}.csv"), csv.as_bytes(), &job) {
                Ok(_) => out.saved += rows.len() as u64,
                Err(rescue_core::Error::Cancelled) => return Ok(out),
                Err(e) => out.failed.push(Failed {
                    name: table.to_string(),
                    reason: e.to_string(),
                }),
            }
        }
        Ok(out)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_cannot_become_formulas() {
        assert_eq!(csv_cell("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(csv_cell("-5"), "\"-5\"");
        assert_eq!(csv_cell("-5+cmd"), "\"'-5+cmd\"");
        assert_eq!(csv_cell("'a"), "\"''a\"");
    }
}
