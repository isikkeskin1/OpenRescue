//! WhatsApp chats of an iPhone backup.
//!
//! WhatsApp does not document this database. The tables and columns used here
//! come from two public tools, WhatsApp-Chat-Exporter and iLEAPP. Message types
//! are kept as numbers, with a name only where one of those tools gives it.

use crate::error::Result;
use crate::manifest::FileId;
use crate::parsers::{LONG, MAX_TOTAL, NAME, Reader, SHORT, Texts};
use crate::sql::{apple_time, int, real};
use rescue_core::Job;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Backup domains of WhatsApp and WhatsApp Business.
pub(crate) const DOMAINS: [&str; 2] = [
    "AppDomainGroup-group.net.whatsapp.WhatsApp.shared",
    "AppDomainGroup-group.net.whatsapp.WhatsAppSMB.shared",
];
pub(crate) const DATABASE: &str = "ChatStorage.sqlite";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Whatsapp {
    pub messages: Vec<WhatsappMessage>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsappKind {
    Message,
    /// Someone joined, the group was renamed, and so on.
    Event,
    /// Removed by its sender. WhatsApp keeps the entry without its text.
    Removed,
    Sticker,
    Poll,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhatsappMessage {
    pub rowid: i64,
    /// Name of the person or group, or the number when there is no name.
    pub chat: Option<String>,
    /// `None` when sent from this phone, or when it is not recorded.
    pub sender: Option<String>,
    pub from_me: bool,
    pub text: Option<String>,
    /// Text stored with a picture or video.
    pub caption: Option<String>,
    pub date: Option<i64>,
    pub date_raw: Option<f64>,
    pub kind: WhatsappKind,
    /// As stored.
    pub type_raw: Option<i64>,
    /// Path of the attachment inside the backup domain.
    pub media: Option<String>,
    /// Id for [`crate::Backup::extract`]. The backup may not hold the file.
    pub media_id: Option<String>,
}

/// Addresses of people are phone numbers. Groups and hidden numbers are not.
fn readable(jid: &str) -> String {
    match jid.strip_suffix("@s.whatsapp.net") {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("+{n}"),
        _ => jid.to_string(),
    }
}

/// Names of chats by row id. The address stands in for a missing name.
pub(crate) fn chat_names(db: &mut Reader, t: &mut Texts) -> Result<HashMap<i64, String>> {
    let mut names = HashMap::new();
    let cols = ["ZPARTNERNAME", "ZCONTACTJID"];
    db.each("ZWACHATSESSION", &cols, "chats", |r| {
        let name = t.read(r, 1, NAME).filter(|n| !n.trim().is_empty());
        let name = name.or_else(|| t.read(r, 2, SHORT).map(|j| readable(&j)));
        if let (Some(id), Some(name)) = (int(r, 0), name) {
            names.insert(id, name);
        }
    })?;
    Ok(names)
}

/// Reads a copy of `ChatStorage.sqlite` that came from `domain`.
pub(crate) fn parse_whatsapp(copy: &Path, domain: &str, job: &Job) -> Result<Whatsapp> {
    let mut db = Reader::open(copy, "ZWAMESSAGE", job)?;
    let mut t = Texts::new(MAX_TOTAL);
    let chats = chat_names(&mut db, &mut t)?;

    let mut known = HashMap::new();
    let cols = ["ZJID", "ZPUSHNAME"];
    db.each("ZWAPROFILEPUSHNAME", &cols, "names", |r| {
        let name = t.read(r, 2, NAME).filter(|n| !n.trim().is_empty());
        if let (Some(jid), Some(name)) = (t.read(r, 1, SHORT), name) {
            known.insert(jid, name);
        }
    })?;
    let mut members = HashMap::new();
    db.each("ZWAGROUPMEMBER", &["ZMEMBERJID"], "group members", |r| {
        if let (Some(id), Some(jid)) = (int(r, 0), t.read(r, 1, SHORT)) {
            let number = readable(&jid);
            let name = known.get(&jid).map(|n| format!("{n} ({number})"));
            members.insert(id, name.unwrap_or(number));
        }
    })?;

    let mut media: HashMap<i64, (Option<String>, Option<String>)> = HashMap::new();
    let cols = ["ZMESSAGE", "ZMEDIALOCALPATH", "ZTITLE"];
    db.each("ZWAMEDIAITEM", &cols, "attachments", |r| {
        if let Some(message) = int(r, 1) {
            let path = t.read(r, 2, NAME).filter(|p| !p.is_empty());
            let title = t.read(r, 3, LONG).filter(|c| !c.is_empty());
            media.insert(message, (path.and_then(|p| media_path(&p)), title));
        }
    })?;

    let mut messages = Vec::new();
    let cols = [
        "ZCHATSESSION",
        "ZGROUPMEMBER",
        "ZISFROMME",
        "ZTEXT",
        "ZMESSAGEDATE",
        "ZMESSAGETYPE",
    ];
    db.each("ZWAMESSAGE", &cols, "messages", |r| {
        let rowid = int(r, 0).unwrap_or_default();
        let from_me = int(r, 3) == Some(1);
        let chat = int(r, 1).and_then(|c| chats.get(&c));
        // In a chat between two people, the other one is the chat itself.
        let sender = match int(r, 2) {
            _ if from_me => None,
            Some(m) => members.get(&m),
            None => chat,
        };
        let type_raw = int(r, 6);
        let (path, caption) = media.remove(&rowid).unwrap_or_default();
        messages.push(WhatsappMessage {
            rowid,
            chat: chat.and_then(|c| t.copy(c)),
            sender: sender.and_then(|s| t.copy(s)),
            from_me,
            text: t.read(r, 4, LONG),
            caption,
            date: real(r, 5).and_then(apple_time),
            date_raw: real(r, 5),
            kind: match type_raw {
                Some(6 | 10) => WhatsappKind::Event,
                Some(14) => WhatsappKind::Removed,
                Some(15) => WhatsappKind::Sticker,
                Some(46) => WhatsappKind::Poll,
                _ => WhatsappKind::Message,
            },
            type_raw,
            media_id: path.as_deref().map(|p| FileId::of(domain, p).to_string()),
            media: path,
        });
    })?;
    let mut warnings = db.warnings;
    t.report(&mut warnings);
    Ok(Whatsapp { messages, warnings })
}

/// Stored paths are relative to the `Message` folder beside the database.
fn media_path(stored: &str) -> Option<String> {
    let path = stored.trim_start_matches('/');
    let path = path.strip_prefix("Message/").unwrap_or(path);
    let climbs = path.split('/').any(|part| part == "..");
    (!climbs && !path.is_empty()).then(|| format!("Message/{path}"))
}
