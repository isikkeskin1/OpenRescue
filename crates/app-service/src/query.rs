//! Search, filter, sort and page over results.

use rescue_core::{Confidence, Integrity, Provenance, State};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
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

fn matching<'a>(items: &'a [Item], q: &Query) -> Vec<&'a Item> {
    let needle = q.search.trim().to_lowercase();
    items
        .iter()
        .filter(|i| q.category.as_ref().is_none_or(|c| *c == i.category))
        .filter(|i| q.state.as_ref().is_none_or(|s| s == i.state))
        .filter(|i| {
            needle.is_empty()
                || i.name.to_lowercase().contains(&needle)
                || i.path
                    .as_ref()
                    .is_some_and(|p| p.to_lowercase().contains(&needle))
        })
        .collect()
}

fn rank(c: &str) -> u8 {
    ["low", "medium", "high", "verified"]
        .iter()
        .position(|k| *k == c)
        .unwrap_or(0) as u8
}

pub fn run(items: &[Item], q: &Query) -> ResultPage {
    let mut found = matching(items, q);
    let by = |a: &&Item, b: &&Item| -> Ordering {
        let o = match q.sort {
            SortKey::Name => a.name.cmp(&b.name),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::State => a.state.cmp(b.state),
            SortKey::Confidence => rank(a.confidence).cmp(&rank(b.confidence)),
        };
        if q.desc { o.reverse() } else { o }
    };
    // Stable, so equal keys keep the order in which they were found.
    found.sort_by(by);
    let mut categories = BTreeMap::new();
    let mut states = BTreeMap::new();
    for i in items {
        *categories.entry(i.category.clone()).or_insert(0) += 1;
        *states.entry(i.state.to_string()).or_insert(0) += 1;
    }
    ResultPage {
        total: items.len(),
        matched: found.len(),
        items: found
            .into_iter()
            .skip(q.offset)
            .take(q.limit.min(MAX_PAGE))
            .cloned()
            .collect(),
        categories: categories.into_iter().collect(),
        states: states.into_iter().collect(),
    }
}

/// Ids of everything that matches and can be saved.
pub fn ids(items: &[Item], q: &Query) -> Vec<String> {
    matching(items, q)
        .into_iter()
        .filter(|i| i.exportable)
        .map(|i| i.id.clone())
        .collect()
}
