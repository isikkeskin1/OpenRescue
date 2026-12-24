//! iPhone and iPad backups as sessions.

use crate::deleted::Failure;
use crate::query::{confidence_key, state_key};
use crate::session::export_each;
use crate::storage::{PREVIEW_LIMIT, doubt, none, preview_bytes};
use crate::table::Record;
use crate::{
    Ctx, ExportSummary, Fault, Item, Outcome, Preview, Result, Session, table::TableSession,
};
pub use backup_engine::remove_stale_copies;
use backup_engine::{
    Backup, BackupError, Category, Chat, ContactValueKind, FileFilter, UnnamedFile, WhatsappKind,
    extract_unnamed, reconstruct,
};
use rescue_core::{Confidence, State};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::Zeroizing;

/// Wiped from memory when dropped. Has no `Debug`, so it cannot reach a log.
pub struct Password(Zeroizing<String>);

impl Password {
    pub fn new(text: String) -> Self {
        Self(Zeroizing::new(text))
    }
}

impl From<BackupError> for Fault {
    fn from(e: BackupError) -> Self {
        let code = match e {
            BackupError::PasswordRequired => "password_required",
            BackupError::WrongPassword => "wrong_password",
            BackupError::Unsupported(_) => "unsupported",
            BackupError::Core(e) => return e.into(),
            _ => "failed",
        };
        Self::new(code, e.to_string())
    }
}

#[derive(Debug, Serialize)]
pub struct BackupView {
    pub path: PathBuf,
    pub device_name: Option<String>,
    pub product_type: Option<String>,
    pub os_version: Option<String>,
    pub last_backup: Option<i64>,
    /// `None` when the backup does not say.
    pub encrypted: Option<bool>,
    pub complete: Option<bool>,
    pub problems: Vec<String>,
}

pub fn discover(extra: Option<PathBuf>) -> Vec<BackupView> {
    let extra: Vec<_> = extra.into_iter().collect();
    backup_engine::discover(&extra)
        .into_iter()
        .map(|b| BackupView {
            path: b.path,
            device_name: b.device_name,
            product_type: b.product_type,
            os_version: b.ios_version,
            last_backup: b.last_backup,
            encrypted: b.encrypted,
            complete: b.complete,
            problems: b.problems,
        })
        .collect()
}

fn category(c: Category) -> &'static str {
    match c {
        Category::Photos => "Photos",
        Category::Videos => "Videos",
        Category::Messages => "Messages",
        Category::Contacts => "Contacts",
        Category::CallHistory => "Calls",
        Category::Notes => "Notes",
        Category::Calendar => "Calendar",
        Category::VoiceMemos => "Voice memos",
        Category::Safari => "Safari",
        Category::Whatsapp => "WhatsApp",
        Category::Documents => "Documents",
        Category::AppData => "App data",
        Category::Other => "Other",
    }
}

fn item(id: usize, name: String, category: String, confidence: Confidence, method: &str) -> Item {
    Item {
        id: id.to_string(),
        name,
        path: None,
        size: None,
        modified: None,
        category,
        state: state_key(State::BackupCopy),
        integrity: "unchecked",
        confidence: confidence_key(confidence),
        method: method.into(),
        notes: vec![],
        exportable: true,
    }
}

/// Opens a backup. If its index is lost or damaged, lists the files without it.
pub fn open(path: &Path, password: Option<Password>, ctx: &Ctx) -> Result<Outcome> {
    let job = ctx.stage("Opening the backup", false);
    let text = password.as_ref().map(|p| p.0.as_str());
    let backup = match Backup::open(path, text, &job) {
        Ok(b) => b,
        Err(BackupError::Damaged(why)) => return without_index(path, &why, ctx),
        Err(e) => return Err(e.into()),
    };
    drop(password);
    let job = ctx.stage("Listing files", false);
    job.set_total(backup.file_count());
    let (mut items, mut ids) = (Vec::new(), Vec::new());
    let scan = backup.for_each_file(&FileFilter::default(), &job.child(), |f| {
        let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
        let sure = if f.present_on_disk {
            // Nothing has opened the file yet.
            Confidence::Medium
        } else {
            Confidence::Low
        };
        let mut it = item(
            ids.len(),
            name,
            category(f.category).into(),
            sure,
            "backup index",
        );
        it.path = Some(format!("{}/{}", f.domain, f.path));
        it.size = f.size;
        it.modified = f.modified;
        it.exportable = f.present_on_disk;
        if !f.present_on_disk {
            it.integrity = "corrupt";
            it.notes
                .push("Listed in the backup, but its data is missing from the folder.".into());
        }
        items.push(it);
        ids.push(f.id);
        job.set_done(ids.len() as u64);
        ControlFlow::Continue(())
    })?;
    let mut warnings = backup.info().problems.clone();
    if scan.invalid_rows > 0 {
        warnings.push(format!(
            "{} entries of the index are damaged and are not shown.",
            scan.invalid_rows
        ));
    }
    if !backup.is_encrypted() {
        warnings.push(
            "This backup is not encrypted. Apple leaves call history, passwords and health data \
             out of such backups."
                .into(),
        );
    }
    Ok(Outcome {
        session: Some(Arc::new(BackupSession {
            backup,
            root: path.to_path_buf(),
            items,
            ids,
        })),
        warnings,
        ..Default::default()
    })
}

fn without_index(path: &Path, why: &str, ctx: &Ctx) -> Result<Outcome> {
    let job = ctx.stage(
        "The index is damaged. Looking at the files themselves",
        false,
    );
    let report = reconstruct(path, &job)?;
    if report.encrypted || report.files.is_empty() {
        let mut text = format!("The backup is damaged: {why}.");
        for n in report.notes.iter().skip(1) {
            text.push(' ');
            text.push_str(n);
        }
        return Err(Fault::new("failed", text));
    }
    let items = report
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let name = match (&f.known, f.kind) {
                (Some(k), _) => k.path.rsplit('/').next().unwrap_or(&k.path).to_string(),
                (None, Some(kind)) => format!("{}.{}", f.id, kind.extension()),
                (None, None) => f.id.clone(),
            };
            let sure = if f.kind.is_some() {
                Confidence::Medium
            } else {
                Confidence::Low
            };
            let mut it = item(
                i,
                name,
                category(f.category).into(),
                sure,
                "found in the folder without the index",
            );
            it.path = f.known.as_ref().map(|k| format!("{}/{}", k.domain, k.path));
            it.size = Some(f.size);
            it
        })
        .collect();
    let mut warnings = vec![format!("The index of this backup is damaged: {why}.")];
    warnings.extend(report.notes);
    if report.unreadable > 0 {
        warnings.push(format!("{} files could not be read.", report.unreadable));
    }
    Ok(Outcome {
        session: Some(Arc::new(LooseSession {
            root: path.to_path_buf(),
            files: report.files,
            items,
        })),
        warnings,
        ..Default::default()
    })
}

struct BackupSession {
    backup: Backup,
    root: PathBuf,
    items: Vec<Item>,
    ids: Vec<String>,
}

impl Session for BackupSession {
    fn items(&self) -> &[Item] {
        &self.items
    }
    fn preview(&self, i: usize) -> Result<Preview> {
        let item = &self.items[i];
        if !item.exportable {
            return Ok(none("The data of this file is missing from the backup."));
        }
        if item.size.is_none_or(|s| s > PREVIEW_LIMIT) {
            return Ok(none(
                "This file is too large to preview. It can still be saved.",
            ));
        }
        let (data, _) = self
            .backup
            .read_file(&self.ids[i], &rescue_core::Job::new())?;
        let size = data.len() as u64;
        Ok(preview_bytes(&item.name, data, size))
    }
    fn export(&self, picks: &[usize], dest: &Path, ctx: &Ctx) -> Result<ExportSummary> {
        // The backup folder counts as the source, so nothing is saved into it.
        let source = [self.root.clone()];
        export_each(picks, &self.items, dest, &source, ctx, |i, to, job| {
            let (_, p) = self.backup.extract(&self.ids[i], to, job)?;
            Ok(doubt(&p))
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

struct LooseSession {
    root: PathBuf,
    files: Vec<UnnamedFile>,
    items: Vec<Item>,
}

impl Session for LooseSession {
    fn items(&self) -> &[Item] {
        &self.items
    }
    fn preview(&self, _: usize) -> Result<Preview> {
        Ok(none("Save this file to see its content."))
    }
    fn export(&self, picks: &[usize], dest: &Path, ctx: &Ctx) -> Result<ExportSummary> {
        let source = [self.root.clone()];
        export_each(picks, &self.items, dest, &source, ctx, |i, to, job| {
            extract_unnamed(&self.root, &self.files[i].id, to, job)?;
            Ok(None)
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn opened(s: &dyn Session) -> Result<&BackupSession> {
    s.as_any().downcast_ref().ok_or_else(|| {
        Fault::new(
            "unsupported",
            "This needs the backup's index, which is damaged or missing.",
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Messages,
    Contacts,
    Calls,
    Notes,
    Whatsapp,
    /// Messages and WhatsApp together.
    DeletedMessages,
}

#[derive(Default)]
pub(crate) struct Rows {
    items: Vec<Item>,
    records: Vec<Record>,
}

impl Rows {
    /// The item added last.
    pub(crate) fn last(&mut self) -> &mut Item {
        self.items.last_mut().expect("called after add")
    }

    /// Empty fields are dropped.
    pub(crate) fn add(
        &mut self,
        table: &str,
        category: String,
        name: String,
        modified: Option<i64>,
        notes: Vec<String>,
        fields: Vec<(&str, String)>,
    ) {
        let method = "read from the backup's database";
        let mut it = item(self.items.len(), name, category, Confidence::High, method);
        it.modified = modified;
        it.notes = notes;
        self.items.push(it);
        self.records.push(Record {
            table: table.into(),
            fields: fields
                .into_iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        });
    }
}

/// UTC, so that a saved table means the same on every computer.
pub(crate) fn utc(seconds: Option<i64>) -> String {
    let Some(s) = seconds else {
        return String::new();
    };
    let (days, secs) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // Civil-from-days: years start in March, so the leap day comes last.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

fn joined<'a>(parts: impl IntoIterator<Item = &'a Option<String>>, by: &str) -> String {
    let parts: Vec<&str> = parts
        .into_iter()
        .filter_map(|p| p.as_deref())
        .filter(|p| !p.is_empty())
        .collect();
    parts.join(by)
}

fn chat_name(c: &Chat) -> String {
    match &c.display_name {
        Some(n) if !n.is_empty() => n.clone(),
        _ if !c.participants.is_empty() => c.participants.join(", "),
        _ => c.identifier.clone().unwrap_or_default(),
    }
}

pub fn records(s: &dyn Session, kind: RecordKind, ctx: &Ctx) -> Result<Outcome> {
    let s = opened(s)?;
    let b = &s.backup;
    let mut rows = Rows::default();
    let absent = |e: BackupError| match (&e, kind) {
        (BackupError::NotInManifest, RecordKind::Calls) if !b.is_encrypted() => Fault::new(
            "failed",
            "Apple includes the call history only in encrypted backups.",
        ),
        (BackupError::NotInManifest, RecordKind::Whatsapp) => Fault::new(
            "failed",
            "This backup does not contain WhatsApp. Its own copy in iCloud can only be restored in \
             WhatsApp itself.",
        ),
        (BackupError::NotInManifest, _) => {
            Fault::new("failed", "This backup does not contain these records.")
        }
        _ => e.into(),
    };
    let warnings = match kind {
        RecordKind::Messages => {
            let found = b
                .messages(&ctx.stage("Reading messages", false))
                .map_err(absent)?;
            let chats: HashMap<i64, String> = found
                .chats
                .iter()
                .map(|c| (c.rowid, chat_name(c)))
                .collect();
            for m in found.messages {
                let reaction = m.associated_type.is_some_and(|t| (2000..4000).contains(&t));
                let event = m.item_type.is_some_and(|t| t != 0);
                let text = m.text.unwrap_or_default().replace('\u{fffc}', "");
                let text = text.trim();
                let files: Vec<String> = m
                    .attachments
                    .iter()
                    .map(|a| {
                        let name = a.transfer_name.as_ref().or(a.filename.as_ref());
                        name.cloned().unwrap_or_else(|| "unnamed file".into())
                    })
                    .collect();
                let name = match (text, files.first()) {
                    ("", Some(f)) => format!("Attachment: {f}"),
                    ("", None) if event => "Group event".into(),
                    ("", None) => "Message without readable text".into(),
                    (t, _) => t.chars().take(120).collect(),
                };
                let chat = m
                    .chat
                    .and_then(|c| chats.get(&c).cloned())
                    .filter(|c| !c.is_empty())
                    .or_else(|| m.handle.clone())
                    .unwrap_or_else(|| "Unknown conversation".into());
                let mut notes = Vec::new();
                if m.text_source == backup_engine::TextSource::AttributedBody {
                    notes.push("The text was taken from a formatted copy.".into());
                }
                if m.recently_deleted {
                    notes.push("In Recently Deleted on the device.".into());
                }
                rows.add(
                    "messages",
                    chat.clone(),
                    name,
                    m.date,
                    notes,
                    vec![
                        ("date", utc(m.date)),
                        ("conversation", chat),
                        (
                            "from",
                            if m.from_me {
                                "Me".into()
                            } else {
                                m.handle.unwrap_or_default()
                            },
                        ),
                        ("text", text.to_string()),
                        ("subject", m.subject.unwrap_or_default()),
                        ("attachments", files.join("; ")),
                        ("service", m.service.unwrap_or_default()),
                        (
                            "type",
                            match (reaction, event) {
                                (true, _) => "reaction",
                                (_, true) => "event",
                                _ => "message",
                            }
                            .into(),
                        ),
                        (
                            "recently deleted",
                            if m.recently_deleted {
                                "yes".into()
                            } else {
                                String::new()
                            },
                        ),
                    ],
                );
            }
            found.warnings
        }
        RecordKind::Contacts => {
            let found = b
                .contacts(&ctx.stage("Reading contacts", false))
                .map_err(absent)?;
            for c in found.items {
                let of = |want: ContactValueKind| {
                    let list: Vec<String> = c
                        .values
                        .iter()
                        .filter(|v| v.kind == want)
                        .map(|v| match &v.value {
                            Some(t) if !t.is_empty() => t.clone(),
                            _ => {
                                let parts: Vec<_> =
                                    v.parts.iter().map(|(_, t)| t.as_str()).collect();
                                parts.join(", ")
                            }
                        })
                        .filter(|v| !v.is_empty())
                        .collect();
                    list.join("; ")
                };
                let full = joined([&c.first, &c.middle, &c.last], " ");
                let phones = of(ContactValueKind::Phone);
                let name = [&full, c.organization.as_ref().unwrap_or(&full), &phones]
                    .into_iter()
                    .find(|n| !n.is_empty())
                    .cloned()
                    .unwrap_or_else(|| "Unnamed contact".into());
                rows.add(
                    "contacts",
                    "Contacts".into(),
                    name,
                    c.modified,
                    vec![],
                    vec![
                        ("first name", c.first.clone().unwrap_or_default()),
                        ("middle name", c.middle.clone().unwrap_or_default()),
                        ("last name", c.last.clone().unwrap_or_default()),
                        ("nickname", c.nickname.clone().unwrap_or_default()),
                        ("organization", c.organization.clone().unwrap_or_default()),
                        ("job title", c.job_title.clone().unwrap_or_default()),
                        ("phone", phones),
                        ("email", of(ContactValueKind::Email)),
                        ("address", of(ContactValueKind::Address)),
                        ("url", of(ContactValueKind::Url)),
                        ("other", of(ContactValueKind::Other)),
                        ("note", c.note.clone().unwrap_or_default()),
                    ],
                );
            }
            found.warnings
        }
        RecordKind::Calls => {
            let found = b
                .calls(&ctx.stage("Reading calls", false))
                .map_err(absent)?;
            for c in found.items {
                let who = joined([&c.name], "");
                let number = c.address.unwrap_or_default();
                let name = [&who, &number]
                    .into_iter()
                    .find(|n| !n.is_empty())
                    .cloned()
                    .unwrap_or_else(|| "Unknown caller".into());
                let direction = match (c.outgoing, c.answered) {
                    (Some(true), _) => "Outgoing",
                    (Some(false), Some(false)) => "Missed",
                    (Some(false), _) => "Incoming",
                    (None, _) => "Unknown direction",
                };
                rows.add(
                    "calls",
                    direction.into(),
                    name,
                    c.date,
                    vec![],
                    vec![
                        ("date", utc(c.date)),
                        ("name", who),
                        ("number", number),
                        ("direction", direction.into()),
                        (
                            "seconds",
                            c.duration_seconds
                                .map_or(String::new(), |d| format!("{d:.0}")),
                        ),
                        ("service", c.service.unwrap_or_default()),
                    ],
                );
            }
            found.warnings
        }
        RecordKind::Notes => {
            let found = b
                .notes(&ctx.stage("Reading notes", false))
                .map_err(absent)?;
            for n in found.items {
                let mut notes = Vec::new();
                if n.locked {
                    notes.push("Locked with its own password. The text cannot be read.".into());
                }
                if n.marked_for_deletion {
                    notes.push("Marked as deleted on the device.".into());
                }
                let title = joined([&n.title], "");
                rows.add(
                    "notes",
                    "Notes".into(),
                    if title.is_empty() {
                        "Untitled note".into()
                    } else {
                        title.clone()
                    },
                    n.modified,
                    notes,
                    vec![
                        ("title", title),
                        ("text", n.text.or(n.snippet).unwrap_or_default()),
                        ("created", utc(n.created)),
                        ("modified", utc(n.modified)),
                        (
                            "locked",
                            if n.locked {
                                "yes".into()
                            } else {
                                String::new()
                            },
                        ),
                    ],
                );
            }
            found.warnings
        }
        RecordKind::Whatsapp => {
            let found = b
                .whatsapp(&ctx.stage("Reading WhatsApp chats", false))
                .map_err(absent)?;
            for m in found.messages {
                let chat = m.chat.unwrap_or_else(|| "Unknown conversation".into());
                let text = joined([&m.text, &m.caption], "\n");
                let file = m.media.as_deref().and_then(|p| p.rsplit('/').next());
                let name = match (m.kind, text.trim(), file) {
                    (WhatsappKind::Event, ..) => "Group or system event".into(),
                    (WhatsappKind::Removed, ..) => "Removed by its sender".into(),
                    (WhatsappKind::Sticker, "", _) => "Sticker".into(),
                    (WhatsappKind::Poll, "", _) => "Poll".into(),
                    (_, "", Some(f)) => format!("Attachment: {f}"),
                    (_, "", None) => "Message without readable text".into(),
                    (_, t, _) => t.chars().take(120).collect(),
                };
                rows.add(
                    "whatsapp",
                    chat.clone(),
                    name,
                    m.date,
                    vec![],
                    vec![
                        ("date", utc(m.date)),
                        ("conversation", chat),
                        (
                            "from",
                            if m.from_me {
                                "Me".into()
                            } else {
                                m.sender.unwrap_or_default()
                            },
                        ),
                        ("text", text),
                        ("attachment", m.media.unwrap_or_default()),
                        (
                            "type",
                            match m.kind {
                                WhatsappKind::Message => "message",
                                WhatsappKind::Event => "event",
                                WhatsappKind::Removed => "removed by sender",
                                WhatsappKind::Sticker => "sticker",
                                WhatsappKind::Poll => "poll",
                            }
                            .into(),
                        ),
                    ],
                );
            }
            found.warnings
        }
        RecordKind::DeletedMessages => {
            crate::deleted::messages(b, &mut rows, ctx).map_err(|e| match e {
                Failure::Backup(e) => absent(e),
                Failure::Other(e) => e,
            })?
        }
    };
    Ok(Outcome {
        session: Some(Arc::new(
            TableSession::new(rows.items, rows.records).protect(vec![s.root.clone()]),
        )),
        warnings,
        ..Default::default()
    })
}

/// Reports problems as warnings. None means that names and sizes all match.
pub fn verify(s: &dyn Session, ctx: &Ctx) -> Result<Outcome> {
    let r = opened(s)?
        .backup
        .verify(&ctx.stage("Checking the backup", false))?;
    let mut warnings = Vec::new();
    let mut say = |n: u64, text: &str| {
        if n > 0 {
            warnings.push(format!("{n} {text}"));
        }
    };
    say(r.missing_count, "listed files are missing from the folder.");
    say(
        r.size_mismatch_count,
        "files differ in size from the index. Databases that were in use often do, which alone does not mean damage.",
    );
    say(r.invalid_rows, "entries of the index are damaged.");
    say(
        r.inconsistent_ids,
        "entries have an ID that does not fit their path.",
    );
    say(
        r.orphan_count,
        "files in the folder are not listed in the index.",
    );
    let examples = r.missing.iter().chain(&r.size_mismatches).take(20);
    warnings.extend(examples.map(|f| {
        format!(
            "{}/{}",
            f.domain.as_deref().unwrap_or("?"),
            f.path.as_deref().unwrap_or("?")
        )
    }));
    Ok(Outcome {
        warnings,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::utc;

    #[test]
    fn dates_are_written_in_utc() {
        assert_eq!(utc(Some(0)), "1970-01-01T00:00:00Z");
        assert_eq!(utc(Some(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(utc(Some(-1)), "1969-12-31T23:59:59Z");
        assert_eq!(utc(Some(1_798_064_471)), "2026-12-23T22:21:11Z");
        assert_eq!(utc(None), "");
    }
}
