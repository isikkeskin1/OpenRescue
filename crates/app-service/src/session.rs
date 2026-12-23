//! Open result sets, addressed by number.

use crate::{Ctx, ExportSummary, Failed, Fault, Item, Preview, Result};
use rescue_core::Exporter;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

pub trait Session: Send + Sync {
    fn items(&self) -> &[Item];
    fn preview(&self, index: usize) -> Result<Preview>;
    fn export(&self, picks: &[usize], dest: &Path, ctx: &Ctx) -> Result<ExportSummary>;
    fn as_any(&self) -> &dyn std::any::Any;
}

type Open = (u64, HashMap<u64, Arc<dyn Session>>);

#[derive(Clone, Default)]
pub struct Sessions(Arc<Mutex<Open>>);

impl Sessions {
    pub fn add(&self, s: Arc<dyn Session>) -> u64 {
        let mut inner = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        inner.0 += 1;
        let id = inner.0;
        inner.1.insert(id, s);
        id
    }
    pub fn get(&self, id: u64) -> Result<Arc<dyn Session>> {
        let inner = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        inner
            .1
            .get(&id)
            .cloned()
            .ok_or_else(|| Fault::new("failed", "These results are no longer open."))
    }
    pub fn close(&self, id: u64) {
        let mut inner = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        inner.1.remove(&id);
    }
}

pub fn parse_picks(ids: &[String], len: usize) -> Result<Vec<usize>> {
    ids.iter()
        .map(|i| i.parse().ok().filter(|n| *n < len))
        .collect::<Option<_>>()
        .ok_or_else(|| Fault::new("failed", "The selection does not match these results."))
}

/// Saves items one at a time. One bad item does not stop the rest;
/// cancellation keeps what was already saved.
pub fn export_each(
    picks: &[usize],
    items: &[Item],
    dest: &Path,
    source_volumes: &[PathBuf],
    ctx: &Ctx,
    mut save: impl FnMut(usize, &Exporter, &rescue_core::Job) -> Result<()>,
) -> Result<ExportSummary> {
    let exporter = Exporter::new(dest, source_volumes)?;
    let progress = ctx.stage("Saving files", false);
    progress.set_total(picks.len() as u64);
    let mut out = ExportSummary {
        dest: dest.display().to_string(),
        ..Default::default()
    };
    for (n, &i) in picks.iter().enumerate() {
        let name = items.get(i).map_or("?", |x| x.name.as_str());
        match save(i, &exporter, &progress.child()) {
            Ok(()) => out.saved += 1,
            Err(e) if e.code == "cancelled" => return Ok(out),
            Err(e) => out.failed.push(Failed {
                name: name.to_string(),
                reason: e.message,
            }),
        }
        progress.set_done(n as u64 + 1);
    }
    Ok(out)
}
