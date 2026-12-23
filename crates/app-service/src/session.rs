//! Open result sets, addressed by number.

use crate::query::{View, ViewKey};
use crate::{Ctx, ExportSummary, Failed, Fault, Item, Preview, Query, Result, ResultPage};
use rescue_core::{Exporter, sanitize_component};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub trait Session: Send + Sync {
    fn items(&self) -> &[Item];
    fn preview(&self, index: usize) -> Result<Preview>;
    fn export(&self, picks: &[usize], dest: &Path, ctx: &Ctx) -> Result<ExportSummary>;
    /// Volumes the results were read from.
    fn volumes(&self) -> &[PathBuf] {
        &[]
    }
    fn as_any(&self) -> &dyn std::any::Any;
}

struct Open {
    session: Arc<dyn Session>,
    /// The last sorted view, since paging asks for the same one many times.
    view: Option<(ViewKey, Arc<View>)>,
}

#[derive(Clone, Default)]
pub struct Sessions(Arc<Mutex<(u64, HashMap<u64, Open>)>>);

impl Sessions {
    fn lock(&self) -> MutexGuard<'_, (u64, HashMap<u64, Open>)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn add(&self, session: Arc<dyn Session>) -> u64 {
        let mut inner = self.lock();
        inner.0 += 1;
        let id = inner.0;
        inner.1.insert(
            id,
            Open {
                session,
                view: None,
            },
        );
        id
    }
    pub fn get(&self, id: u64) -> Result<Arc<dyn Session>> {
        let inner = self.lock();
        let open = inner.1.get(&id);
        open.map(|o| o.session.clone())
            .ok_or_else(|| Fault::new("failed", "These results are no longer open."))
    }
    pub fn close(&self, id: u64) {
        // Dropped after the lock is released: closing can delete files.
        let closed = self.lock().1.remove(&id);
        drop(closed);
    }
    pub fn clear(&self) {
        let closed = std::mem::take(&mut self.lock().1);
        drop(closed);
    }
    pub fn query(&self, id: u64, q: &Query) -> Result<ResultPage> {
        let session = self.get(id)?;
        let key = q.view_key();
        let known = self.lock().1.get(&id).and_then(|o| {
            let (k, view) = o.view.as_ref()?;
            (*k == key).then(|| view.clone())
        });
        let view = known.unwrap_or_else(|| {
            // Built outside the lock: a million rows take a while to sort.
            let view = Arc::new(View::new(session.items(), q));
            if let Some(o) = self.lock().1.get_mut(&id) {
                o.view = Some((key, view.clone()));
            }
            view
        });
        Ok(view.page(session.items(), q.offset, q.limit))
    }
}

pub fn parse_picks(ids: &[String], len: usize) -> Result<Vec<usize>> {
    ids.iter()
        .map(|i| i.parse().ok().filter(|n| *n < len))
        .collect::<Option<_>>()
        .ok_or_else(|| Fault::new("failed", "The selection does not match these results."))
}

/// The folder an item came from, below `dest`, made of safe names.
fn folder_for(dest: &Path, item: &Item) -> PathBuf {
    let mut folder = dest.to_path_buf();
    let path = item.path.as_deref().unwrap_or_default();
    if let Some((parents, _)) = path.rsplit_once(['/', '\\']) {
        for part in parents.split(['/', '\\']).filter(|p| !p.is_empty()) {
            folder.push(sanitize_component(part));
        }
    }
    folder
}

/// Saves items one at a time into the folders they came from. One bad item does
/// not stop the rest; cancellation keeps what was already saved.
///
/// `save` returns what is wrong with a file that was saved all the same.
pub fn export_each(
    picks: &[usize],
    items: &[Item],
    dest: &Path,
    source_volumes: &[PathBuf],
    ctx: &Ctx,
    mut save: impl FnMut(usize, &Exporter, &rescue_core::Job) -> Result<Option<String>>,
) -> Result<ExportSummary> {
    let top = Exporter::new(dest, source_volumes)?;
    let progress = ctx.stage("Saving files", false);
    progress.set_total(picks.len() as u64);
    let mut out = ExportSummary {
        dest: dest.display().to_string(),
        ..Default::default()
    };
    // Picks from one folder usually follow each other.
    let mut last: Option<(PathBuf, Exporter)> = None;
    for (n, &i) in picks.iter().enumerate() {
        let item = &items[i];
        let folder = folder_for(dest, item);
        if last.as_ref().is_none_or(|(f, _)| *f != folder) {
            // A folder that cannot be made must not cost the file.
            last = Exporter::new(&folder, source_volumes)
                .ok()
                .map(|e| (folder, e));
        }
        let to = last.as_ref().map_or(&top, |(_, e)| e);
        let room = device_manager::volumes::free_space(dest);
        let result = if item.size.zip(room).is_some_and(|(size, room)| size > room) {
            Err(Fault::new(
                "failed",
                "There is not enough free space for this file.",
            ))
        } else {
            save(i, to, &progress.child())
        };
        let entry = |reason| Failed {
            name: item.name.clone(),
            reason,
        };
        match result {
            Ok(problem) => {
                out.saved += 1;
                out.problems.extend(problem.map(entry));
            }
            Err(e) if e.code == "cancelled" => return Ok(out),
            Err(e) => out.failed.push(entry(e.message)),
        }
        progress.set_done(n as u64 + 1);
    }
    Ok(out)
}
