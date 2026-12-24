//! Private copies of message databases, for searching them for deleted rows.

use crate::backup::Backup;
use crate::error::{BackupError, Result};
use crate::parsers::{Reader, SHORT, Texts, attributed_text};
use crate::sql::{blob, int, text};
use crate::whatsapp::{self, chat_names};
use rescue_core::Job;
use rusqlite::Row;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use tempfile::TempDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatApp {
    Messages,
    Whatsapp,
}

impl ChatApp {
    /// The table that holds the messages.
    pub fn table(self) -> &'static str {
        match self {
            Self::Messages => "message",
            Self::Whatsapp => "ZWAMESSAGE",
        }
    }
}

/// The copy is removed when this is dropped.
pub struct ChatDatabase {
    pub app: ChatApp,
    pub path: PathBuf,
    /// The write-ahead log, if the backup has one.
    pub wal: Option<PathBuf>,
    /// Address by `handle_id`, or chat name by `ZCHATSESSION`.
    pub names: HashMap<i64, String>,
    /// Fingerprints of the texts that were not deleted, by row id.
    live: HashMap<i64, u64>,
    _dir: TempDir,
}

fn fingerprint(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

impl ChatDatabase {
    /// Whether the message with this row id still has this text.
    pub fn is_live(&self, rowid: i64, text: &str) -> bool {
        self.live.get(&rowid) == Some(&fingerprint(text))
    }
}

/// Text of an iPhone message whose text column is empty. Best effort.
pub fn formatted_text(blob: &[u8]) -> Option<String> {
    attributed_text(blob)
}

impl Backup {
    /// Copies the databases of Messages and WhatsApp to private folders.
    pub fn chat_databases(&self, job: &Job) -> Result<Vec<ChatDatabase>> {
        let mut places = vec![("HomeDomain", "Library/SMS/sms.db", ChatApp::Messages)];
        places.extend(whatsapp::DOMAINS.map(|d| (d, whatsapp::DATABASE, ChatApp::Whatsapp)));
        let mut found = Vec::new();
        for (domain, path, app) in places {
            match self.stage_database(domain, path, job) {
                Ok((dir, copy)) => found.push(prepare(app, dir, copy, job)?),
                Err(BackupError::NotInManifest) => {}
                Err(e) => return Err(e),
            }
        }
        if found.is_empty() {
            return Err(BackupError::NotInManifest);
        }
        Ok(found)
    }
}

fn prepare(app: ChatApp, dir: TempDir, copy: PathBuf, job: &Job) -> Result<ChatDatabase> {
    let wal = dir.path().join("copy.db-wal");
    // SQLite may empty or remove the log when it closes, and the log is where
    // recently deleted rows are most likely to be. So SQLite gets its own copy.
    let read = dir.path().join("read.db");
    std::fs::copy(&copy, &read)?;
    let wal = wal.is_file().then_some(wal);
    if let Some(w) = &wal {
        std::fs::copy(w, dir.path().join("read.db-wal"))?;
    }
    let (mut names, mut live) = (HashMap::new(), HashMap::new());
    // A database too damaged for SQLite can still be searched.
    if let Ok(mut db) = Reader::open(&read, app.table(), job) {
        let mut t = Texts::new(64 << 20);
        match app {
            ChatApp::Messages => {
                db.each("handle", &["id"], "addresses", |r| {
                    if let (Some(id), Some(a)) = (int(r, 0), t.read(r, 1, SHORT)) {
                        names.insert(id, a);
                    }
                })?;
                let mut keep = |r: &Row| {
                    let body = text(r, 1).filter(|s| !s.is_empty());
                    let body = body.or_else(|| attributed_text(blob(r, 2)?));
                    if let (Some(id), Some(body)) = (int(r, 0), body) {
                        live.insert(id, fingerprint(&body));
                    }
                };
                db.each(
                    "message",
                    &["text", "attributedBody"],
                    "messages",
                    &mut keep,
                )?;
            }
            ChatApp::Whatsapp => {
                names = chat_names(&mut db, &mut t)?;
                db.each("ZWAMESSAGE", &["ZTEXT"], "messages", |r| {
                    if let (Some(id), Some(body)) = (int(r, 0), text(r, 1)) {
                        live.insert(id, fingerprint(&body));
                    }
                })?;
            }
        }
    }
    Ok(ChatDatabase {
        app,
        path: copy,
        wal,
        names,
        live,
        _dir: dir,
    })
}
