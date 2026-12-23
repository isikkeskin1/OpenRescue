//! Search, filter, sort and page over results.

use rescue_core::{Confidence, Integrity, Provenance, State};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// Index into the session, as text so that JavaScript keeps it exact.
    pub id: String,
    pub name: String,
    pub path: Option<String>,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub category: String,
    pub state: &'static str,
    pub integrity: &'static str,
    pub confidence: &'static str,
    pub method: String,
    pub notes: Vec<String>,
    pub exportable: bool,
}

pub fn state_key(s: State) -> &'static str {
    match s {
        State::Existing => "existing",
        State::Deleted => "deleted",
        State::BackupCopy => "backup_copy",
        State::Cached => "cached",
        State::Carved => "carved",
    }
}
pub fn integrity_key(i: Integrity) -> &'static str {
    match i {
        Integrity::Unchecked => "unchecked",
        Integrity::Valid => "valid",
        Integrity::Partial => "partial",
        Integrity::Corrupt => "corrupt",
    }
}
pub fn confidence_key(c: Confidence) -> &'static str {
    match c {
        Confidence::Low => "low",
        Confidence::Medium => "medium",
        Confidence::High => "high",
        Confidence::Verified => "verified",
    }
}

impl Item {
    pub fn new(id: usize, name: String, category: String, p: &Provenance) -> Self {
        Self {
            id: id.to_string(),
            name,
            path: p.original_path.clone(),
            size: None,
            modified: None,
            category,
            state: state_key(p.state),
            integrity: integrity_key(p.integrity),
            confidence: confidence_key(p.confidence),
            method: p.method.clone(),
            notes: p.notes.clone(),
            exportable: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    Name,
    Size,
    Modified,
    State,
    Confidence,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Query {
    pub search: String,
    pub category: Option<String>,
    pub state: Option<String>,
    pub sort: SortKey,
    pub desc: bool,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResultPage {
    pub total: usize,
    pub matched: usize,
    pub items: Vec<Item>,
    pub categories: Vec<(String, usize)>,
    pub states: Vec<(String, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Preview {
    Image { mime: &'static str, data: String },
    Text { text: String },
    Fields { fields: Vec<(String, String)> },
    None { reason: String },
}

const MAX_PAGE: usize = 1000;

fn matching(items: &[Item], q: &Query) -> Vec<usize> {
    let needle = q.search.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, i)| q.category.as_ref().is_none_or(|c| *c == i.category))
        .filter(|(_, i)| q.state.as_ref().is_none_or(|s| s == i.state))
        .filter(|(_, i)| {
            needle.is_empty()
                || i.name.to_lowercase().contains(&needle)
                || i.path
                    .as_ref()
                    .is_some_and(|p| p.to_lowercase().contains(&needle))
        })
        .map(|(n, _)| n)
        .collect()
}

fn rank(c: &str) -> u8 {
    ["low", "medium", "high", "verified"]
        .iter()
        .position(|k| *k == c)
        .unwrap_or(0) as u8
}

/// Everything in a query that decides which items match, and their order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewKey(String, Option<String>, Option<String>, SortKey, bool);

impl Query {
    pub fn view_key(&self) -> ViewKey {
        ViewKey(
            self.search.clone(),
            self.category.clone(),
            self.state.clone(),
            self.sort,
            self.desc,
        )
    }
}

/// The matching items of a session in order, ready to be read page by page.
pub struct View {
    order: Vec<usize>,
    categories: Vec<(String, usize)>,
    states: Vec<(String, usize)>,
}

impl View {
    pub fn new(items: &[Item], q: &Query) -> Self {
        let mut order = matching(items, q);
        // Stable, so equal keys keep the order in which they were found.
        order.sort_by(|&a, &b| {
            let (a, b) = (&items[a], &items[b]);
            let o = match q.sort {
                SortKey::Name => a.name.cmp(&b.name),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Modified => a.modified.cmp(&b.modified),
                SortKey::State => a.state.cmp(b.state),
                SortKey::Confidence => rank(a.confidence).cmp(&rank(b.confidence)),
            };
            if q.desc { o.reverse() } else { o }
        });
        let mut categories: BTreeMap<&str, usize> = BTreeMap::new();
        let mut states: BTreeMap<&str, usize> = BTreeMap::new();
        for i in items {
            *categories.entry(&i.category).or_insert(0) += 1;
            *states.entry(i.state).or_insert(0) += 1;
        }
        let owned = |m: BTreeMap<&str, usize>| m.into_iter().map(|(k, n)| (k.into(), n)).collect();
        Self {
            order,
            categories: owned(categories),
            states: owned(states),
        }
    }

    /// `items` must be the ones the view was made from.
    pub fn page(&self, items: &[Item], offset: usize, limit: usize) -> ResultPage {
        ResultPage {
            total: items.len(),
            matched: self.order.len(),
            items: self
                .order
                .iter()
                .skip(offset)
                .take(limit.min(MAX_PAGE))
                .map(|&i| items[i].clone())
                .collect(),
            categories: self.categories.clone(),
            states: self.states.clone(),
        }
    }
}

/// Ids of everything that matches and can be saved.
pub fn ids(items: &[Item], q: &Query) -> Vec<String> {
    matching(items, q)
        .into_iter()
        .map(|i| &items[i])
        .filter(|i| i.exportable)
        .map(|i| i.id.clone())
        .collect()
}
