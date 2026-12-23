//! Readers for the databases people care about most.
//!
//! Each takes the path of a private copy, never a file inside a backup.
//! Raw column values are kept beside converted ones, and a column that an iOS
//! version lacks reads as `None`.

use crate::error::{BackupError, Result};
use crate::manifest::FileId;
use crate::sql::{self, apple_time, blob, columns, for_rows, int, quote, real, select, text};
use flate2::read::GzDecoder;
use rescue_core::Job;
use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

/// Limit for a decompressed note, against decompression bombs.
const MAX_NOTE: u64 = 32 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parsed<T> {
    pub items: Vec<T>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSource {
    /// The plain text column.
    Column,
    /// Taken out of the `attributedBody` blob. Best effort.
    AttributedBody,
    /// There is such a blob, but no text could be taken from it.
    Unreadable,
    None,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Messages {
    pub chats: Vec<Chat>,
    pub messages: Vec<Message>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    pub rowid: i64,
    pub guid: Option<String>,
    pub identifier: Option<String>,
    pub display_name: Option<String>,
    pub service: Option<String>,
    /// Phone numbers or email addresses.
    pub participants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub rowid: i64,
    pub guid: Option<String>,
    pub chat: Option<i64>,
    /// The other person's address. `None` on some outgoing messages.
    pub handle: Option<String>,
    pub from_me: bool,
    pub service: Option<String>,
    /// U+FFFC marks the place of an attachment.
    pub text: Option<String>,
    pub text_source: TextSource,
    pub subject: Option<String>,
    /// Seconds since the Unix epoch, converted from `date_raw`.
    pub date: Option<i64>,
    pub date_raw: Option<i64>,
    pub date_read_raw: Option<i64>,
    pub date_edited_raw: Option<i64>,
    pub date_retracted_raw: Option<i64>,
    /// Zero for messages; other values are events such as a group rename.
    pub item_type: Option<i64>,
    /// 2000 to 3999 marks a reaction to `associated_guid`.
    pub associated_type: Option<i64>,
    pub associated_guid: Option<String>,
    /// In the "Recently Deleted" list (iOS 16 and later).
    pub recently_deleted: bool,
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub rowid: i64,
    /// Location on the device.
    pub filename: Option<String>,
    pub transfer_name: Option<String>,
    pub mime_type: Option<String>,
    pub total_bytes: Option<i64>,
    /// Id for [`crate::Backup::extract`]. The backup may not hold the file.
    pub backup_id: Option<String>,
}

/// One database being read, with the problems met so far.
struct Reader<'a> {
    db: Connection,
    warnings: Vec<String>,
    job: &'a Job,
}

impl<'a> Reader<'a> {
    fn open(path: &Path, table: &str, job: &'a Job) -> Result<Self> {
        let db = sql::open_copy(path)?;
        if columns(&db, table)?.is_empty() {
            return Err(BackupError::Unsupported(format!(
                "this database has no table named {table}; its iOS version may differ"
            )));
        }
        Ok(Self {
            db,
            warnings: Vec::new(),
            job,
        })
    }

    /// Column 0 is the row id and `cols` follow. A missing table has no rows.
    fn each(&mut self, table: &str, cols: &[&str], what: &str, f: impl FnMut(&Row)) -> Result<()> {
        let query = select(&self.db, table, cols)?;
        for_rows(&self.db, query, what, &mut self.warnings, self.job, f)
    }
}

/// Reads a copy of `sms.db`.
pub fn parse_messages(copy: &Path, job: &Job) -> Result<Messages> {
    let mut db = Reader::open(copy, "message", job)?;

    let mut handles = HashMap::new();
    db.each("handle", &["id"], "addresses", |r| {
        if let (Some(id), Some(address)) = (int(r, 0), text(r, 1)) {
            handles.insert(id, address);
        }
    })?;

    let mut chats: Vec<Chat> = Vec::new();
    let cols = ["guid", "chat_identifier", "display_name", "service_name"];
    db.each("chat", &cols, "chats", |r| {
        chats.push(Chat {
            rowid: int(r, 0).unwrap_or_default(),
            guid: text(r, 1),
            identifier: text(r, 2),
            display_name: text(r, 3).filter(|s| !s.is_empty()),
            service: text(r, 4),
            participants: Vec::new(),
        });
    })?;
    let position: HashMap<i64, usize> = chats
        .iter()
        .enumerate()
        .map(|(i, c)| (c.rowid, i))
        .collect();
    let cols = ["chat_id", "handle_id"];
    db.each("chat_handle_join", &cols, "chat members", |r| {
        let chat = int(r, 1).and_then(|c| position.get(&c));
        let handle = int(r, 2).and_then(|h| handles.get(&h));
        if let (Some(&i), Some(h)) = (chat, handle) {
            chats[i].participants.push(h.clone());
        }
    })?;

    let mut chat_of = HashMap::new();
    let cols = ["chat_id", "message_id"];
    db.each("chat_message_join", &cols, "chat links", |r| {
        if let (Some(c), Some(m)) = (int(r, 1), int(r, 2)) {
            chat_of.entry(m).or_insert(c);
        }
    })?;
    let mut deleted = HashSet::new();
    let table = "chat_recoverable_message_join";
    db.each(table, &cols, "recently deleted messages", |r| {
        if let (Some(c), Some(m)) = (int(r, 1), int(r, 2)) {
            chat_of.entry(m).or_insert(c);
            deleted.insert(m);
        }
    })?;

    let mut files = HashMap::new();
    let cols = ["filename", "transfer_name", "mime_type", "total_bytes"];
    db.each("attachment", &cols, "attachments", |r| {
        let rowid = int(r, 0).unwrap_or_default();
        let filename = text(r, 1);
        let a = Attachment {
            rowid,
            backup_id: filename.as_deref().and_then(attachment_id),
            filename,
            transfer_name: text(r, 2),
            mime_type: text(r, 3),
            total_bytes: int(r, 4),
        };
        files.insert(rowid, a);
    })?;
    let mut attached: HashMap<i64, Vec<i64>> = HashMap::new();
    let cols = ["message_id", "attachment_id"];
    db.each("message_attachment_join", &cols, "attachment links", |r| {
        if let (Some(m), Some(a)) = (int(r, 1), int(r, 2)) {
            attached.entry(m).or_default().push(a);
        }
    })?;

    let mut messages = Vec::new();
    let mut unreadable = 0;
    let cols = [
        "guid",
        "text",
        "attributedBody",
        "handle_id",
        "is_from_me",
        "service",
        "subject",
        "date",
        "date_read",
        "date_edited",
        "date_retracted",
        "item_type",
        "associated_message_type",
        "associated_message_guid",
    ];
    db.each("message", &cols, "messages", |r| {
        let rowid = int(r, 0).unwrap_or_default();
        let (body, text_source) = match (text(r, 2).filter(|t| !t.is_empty()), blob(r, 3)) {
            (Some(t), _) => (Some(t), TextSource::Column),
            (None, Some(b)) if !b.is_empty() => match attributed_text(b) {
                Some(t) => (Some(t), TextSource::AttributedBody),
                None => {
                    unreadable += 1;
                    (None, TextSource::Unreadable)
                }
            },
            _ => (None, TextSource::None),
        };
        messages.push(Message {
            rowid,
            guid: text(r, 1),
            chat: chat_of.get(&rowid).copied(),
            handle: int(r, 4).and_then(|h| handles.get(&h)).cloned(),
            from_me: int(r, 5) == Some(1),
            service: text(r, 6),
            text: body,
            text_source,
            subject: text(r, 7),
            date: real(r, 8).and_then(apple_time),
            date_raw: int(r, 8),
            date_read_raw: int(r, 9),
            date_edited_raw: int(r, 10),
            date_retracted_raw: int(r, 11),
            item_type: int(r, 12),
            associated_type: int(r, 13),
            associated_guid: text(r, 14),
            recently_deleted: deleted.contains(&rowid),
            attachments: attached
                .get(&rowid)
                .into_iter()
                .flatten()
                .filter_map(|a| files.get(a).cloned())
                .collect(),
        });
    })?;
    let mut warnings = db.warnings;
    if unreadable > 0 {
        warnings.push(format!(
            "The text of {unreadable} messages is stored in a form that could not be read."
        ));
    }
    Ok(Messages {
        chats,
        messages,
        warnings,
    })
}

/// Attachments are stored in `MediaDomain`, unlike the database naming them.
fn attachment_id(filename: &str) -> Option<String> {
    let path = filename
        .strip_prefix("~/")
        .or_else(|| filename.strip_prefix("/var/mobile/"))?;
    Some(FileId::of("MediaDomain", path).to_string())
}

/// Finds the string of an `NSAttributedString` in Apple's typedstream format
/// without decoding the rest: the class name, a few bytes, `+`, a length and
/// UTF-8 text.
fn attributed_text(blob: &[u8]) -> Option<String> {
    const CLASS: &[u8] = b"NSString";
    let mut rest = blob;
    while let Some(at) = rest.windows(CLASS.len()).position(|w| w == CLASS) {
        rest = &rest[at + CLASS.len()..];
        if let Some(plus) = rest.iter().take(8).position(|b| *b == b'+')
            && let Some(s) = counted_text(&rest[plus + 1..])
        {
            return Some(s);
        }
    }
    None
}

fn counted_text(b: &[u8]) -> Option<String> {
    let (len, start) = match *b.first()? {
        0x81 => (u16::from_le_bytes(b.get(1..3)?.try_into().ok()?).into(), 3),
        0x82 => (
            u32::from_le_bytes(b.get(1..5)?.try_into().ok()?) as usize,
            5,
        ),
        n if n < 0x80 => (n.into(), 1),
        _ => return None,
    };
    let raw = b.get(start..)?.get(..len)?;
    if raw.is_empty() {
        return None;
    }
    String::from_utf8(raw.to_vec()).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub rowid: i64,
    pub first: Option<String>,
    pub middle: Option<String>,
    pub last: Option<String>,
    pub nickname: Option<String>,
    pub organization: Option<String>,
    pub department: Option<String>,
    pub job_title: Option<String>,
    pub note: Option<String>,
    /// As stored: usually seconds since 2001 in text form.
    pub birthday_raw: Option<String>,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    pub values: Vec<ContactValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactValueKind {
    Phone,
    Email,
    Address,
    Url,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactValue {
    pub kind: ContactValueKind,
    /// The number iOS uses for the kind of value.
    pub property: Option<i64>,
    /// As stored. Built-in labels look like `_$!<Home>!$_`.
    pub label: Option<String>,
    pub value: Option<String>,
    /// Named parts, such as the street and city of an address.
    pub parts: Vec<(String, String)>,
}

/// Reads a copy of `AddressBook.sqlitedb`.
pub fn parse_contacts(copy: &Path, job: &Job) -> Result<Parsed<Contact>> {
    let mut db = Reader::open(copy, "ABPerson", job)?;
    let mut labels = HashMap::new();
    db.each("ABMultiValueLabel", &["value"], "labels", |r| {
        labels.insert(int(r, 0), text(r, 1));
    })?;
    let mut keys = HashMap::new();
    db.each("ABMultiValueEntryKey", &["value"], "address parts", |r| {
        keys.insert(int(r, 0), text(r, 1));
    })?;
    let mut parts: HashMap<Option<i64>, Vec<(String, String)>> = HashMap::new();
    let cols = ["parent_id", "key", "value"];
    db.each("ABMultiValueEntry", &cols, "addresses", |r| {
        if let Some(value) = text(r, 3) {
            let key = keys.get(&int(r, 2)).cloned().flatten().unwrap_or_default();
            parts.entry(int(r, 1)).or_default().push((key, value));
        }
    })?;
    let mut values: HashMap<Option<i64>, Vec<ContactValue>> = HashMap::new();
    let cols = ["UID", "record_id", "property", "label", "value"];
    db.each("ABMultiValue", &cols, "phone numbers and emails", |r| {
        let property = int(r, 3);
        values.entry(int(r, 2)).or_default().push(ContactValue {
            kind: match property {
                Some(3) => ContactValueKind::Phone,
                Some(4) => ContactValueKind::Email,
                Some(5) => ContactValueKind::Address,
                Some(22) => ContactValueKind::Url,
                _ => ContactValueKind::Other,
            },
            property,
            label: labels.get(&int(r, 4)).cloned().flatten(),
            value: text(r, 5),
            parts: parts.remove(&int(r, 1)).unwrap_or_default(),
        });
    })?;
    let cols = [
        "First",
        "Middle",
        "Last",
        "Nickname",
        "Organization",
        "Department",
        "JobTitle",
        "Note",
        "Birthday",
        "CreationDate",
        "ModificationDate",
    ];
    let mut items = Vec::new();
    db.each("ABPerson", &cols, "contacts", |r| {
        items.push(Contact {
            rowid: int(r, 0).unwrap_or_default(),
            first: text(r, 1),
            middle: text(r, 2),
            last: text(r, 3),
            nickname: text(r, 4),
            organization: text(r, 5),
            department: text(r, 6),
            job_title: text(r, 7),
            note: text(r, 8),
            birthday_raw: text(r, 9),
            created: real(r, 10).and_then(apple_time),
            modified: real(r, 11).and_then(apple_time),
            values: values.remove(&int(r, 0)).unwrap_or_default(),
        });
    })?;
    Ok(Parsed {
        items,
        warnings: db.warnings,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub rowid: i64,
    pub address: Option<String>,
    pub name: Option<String>,
    /// Seconds since the Unix epoch.
    pub date: Option<i64>,
    pub date_raw: Option<f64>,
    pub duration_seconds: Option<f64>,
    pub outgoing: Option<bool>,
    pub answered: Option<bool>,
    /// As stored; its values are not documented by Apple.
    pub call_type: Option<i64>,
    pub service: Option<String>,
    pub country_code: Option<String>,
}

/// Reads a copy of `CallHistory.storedata`.
pub fn parse_calls(copy: &Path, job: &Job) -> Result<Parsed<Call>> {
    let mut db = Reader::open(copy, "ZCALLRECORD", job)?;
    let cols = [
        "ZADDRESS",
        "ZNAME",
        "ZDATE",
        "ZDURATION",
        "ZORIGINATED",
        "ZANSWERED",
        "ZCALLTYPE",
        "ZSERVICE_PROVIDER",
        "ZISO_COUNTRY_CODE",
    ];
    let mut items = Vec::new();
    db.each("ZCALLRECORD", &cols, "calls", |r| {
        items.push(Call {
            rowid: int(r, 0).unwrap_or_default(),
            address: text(r, 1),
            name: text(r, 2),
            date: real(r, 3).and_then(apple_time),
            date_raw: real(r, 3),
            duration_seconds: real(r, 4),
            outgoing: int(r, 5).map(|n| n != 0),
            answered: int(r, 6).map(|n| n != 0),
            call_type: int(r, 7),
            service: text(r, 8),
            country_code: text(r, 9),
        });
    })?;
    Ok(Parsed {
        items,
        warnings: db.warnings,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub rowid: i64,
    pub title: Option<String>,
    pub snippet: Option<String>,
    /// Plain text without formatting, drawings or tables.
    pub text: Option<String>,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    /// Locked with its own password. Its text is not decrypted.
    pub locked: bool,
    pub marked_for_deletion: bool,
}

/// Reads a copy of `NoteStore.sqlite`.
pub fn parse_notes(copy: &Path, job: &Job) -> Result<Parsed<Note>> {
    const OBJECTS: &str = "ZICCLOUDSYNCINGOBJECT";
    let mut db = Reader::open(copy, OBJECTS, job)?;
    let have = columns(&db.db, OBJECTS)?;
    if !have.iter().any(|c| c == "ZNOTEDATA") {
        return Err(BackupError::Unsupported(
            "this version of the Notes database".into(),
        ));
    }
    // Core Data numbers some columns, differently from version to version.
    let first_of = |base: &str| {
        let list: Vec<_> = have
            .iter()
            .filter(|c| {
                c.strip_prefix(base)
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(|c| quote(c))
            .collect();
        // The extra NULLs keep coalesce valid for zero or one column.
        format!(
            "coalesce({}NULL, NULL)",
            list.join(", ") + if list.is_empty() { "" } else { ", " }
        )
    };
    let one = |name: &str| match have.iter().any(|c| c == name) {
        true => quote(name),
        false => "NULL".into(),
    };
    let query = format!(
        "SELECT rowid, {}, {}, ZNOTEDATA, {}, {}, {}, {} FROM {OBJECTS}
         WHERE ZNOTEDATA IS NOT NULL",
        first_of("ZTITLE"),
        one("ZSNIPPET"),
        first_of("ZCREATIONDATE"),
        first_of("ZMODIFICATIONDATE"),
        one("ZISPASSWORDPROTECTED"),
        one("ZMARKEDFORDELETION"),
    );
    let mut bodies = HashMap::new();
    db.each("ZICNOTEDATA", &["ZDATA"], "note texts", |r| {
        if let (Some(id), Some(data)) = (int(r, 0), blob(r, 1)) {
            bodies.insert(id, note_text(data));
        }
    })?;
    let mut unreadable = 0;
    let mut items = Vec::new();
    for_rows(&db.db, Some(query), "notes", &mut db.warnings, job, |r| {
        let locked = int(r, 6) == Some(1);
        let body = int(r, 3).and_then(|id| bodies.remove(&id)).flatten();
        unreadable += u64::from(body.is_none() && !locked);
        items.push(Note {
            rowid: int(r, 0).unwrap_or_default(),
            title: text(r, 1),
            snippet: text(r, 2),
            text: body.filter(|_| !locked),
            created: real(r, 4).and_then(apple_time),
            modified: real(r, 5).and_then(apple_time),
            locked,
            marked_for_deletion: int(r, 7) == Some(1),
        });
    })?;
    if unreadable > 0 {
        db.warnings
            .push(format!("The text of {unreadable} notes could not be read."));
    }
    Ok(Parsed {
        items,
        warnings: db.warnings,
    })
}

/// A note body is gzip over a protocol buffer: document (field 2), note
/// (field 3), text (field 2).
fn note_text(data: &[u8]) -> Option<String> {
    let mut raw = Vec::new();
    GzDecoder::new(data)
        .take(MAX_NOTE)
        .read_to_end(&mut raw)
        .ok()?;
    let text = field(field(field(&raw, 2)?, 3)?, 2)?;
    String::from_utf8(text.to_vec()).ok()
}

/// The first length-delimited protobuf field with this number.
fn field(mut b: &[u8], wanted: u64) -> Option<&[u8]> {
    while !b.is_empty() {
        let tag = varint(&mut b)?;
        let skip = match tag & 7 {
            0 => {
                varint(&mut b)?;
                0
            }
            1 => 8,
            2 => usize::try_from(varint(&mut b)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (value, rest) = b.split_at_checked(skip)?;
        if tag == (wanted << 3) | 2 {
            return Some(value);
        }
        b = rest;
    }
    None
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut out = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = b.split_first()?;
        *b = rest;
        out |= u64::from(first & 0x7f) << shift;
        if first & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::typedstream;
    use proptest::prelude::*;

    #[test]
    fn attributed_text_of_every_length_form() {
        for s in [
            "hi".to_string(),
            "çok güzel 🎉".into(),
            "x".repeat(127),
            "y".repeat(128),
            "z".repeat(70_000),
        ] {
            assert_eq!(attributed_text(&typedstream(&s)), Some(s));
        }
        assert_eq!(attributed_text(b"NSString"), None);
        assert_eq!(attributed_text(b"NSString\x01\x94\x84\x01+\x7fshort"), None);
    }

    #[test]
    fn apple_time_units() {
        // The worked example published with the schema notes.
        assert_eq!(apple_time(707_521_234e9), Some(1_685_828_434));
        assert_eq!(apple_time(707_521_234.0), Some(1_685_828_434));
        assert_eq!(apple_time(0.0), None);
        assert_eq!(apple_time(-1.0), None);
        assert_eq!(apple_time(f64::NAN), None);
        assert_eq!(apple_time(f64::MAX), None);
    }

    proptest! {
        #[test]
        fn blobs_never_panic(b: Vec<u8>) {
            let _ = attributed_text(&b);
            let _ = field(&b, 2);
            let _ = note_text(&b);
            let mut marked = b"NSString\x01+".to_vec();
            marked.extend(&b);
            let _ = attributed_text(&marked);
        }
    }
}
