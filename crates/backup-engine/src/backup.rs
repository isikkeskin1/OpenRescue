use crate::crypto::{CbcSource, padding};
use crate::discover::{BackupInfo, inspect, is_shard, looks_like_backup, read_plist};
use crate::error::{BackupError, Result};
use crate::keybag::{ClassKeys, Keybag};
use crate::manifest::{Category, FileId, MAX_RECORD, Record};
use crate::parsers::{
    Call, Contact, Messages, Note, Parsed, parse_calls, parse_contacts, parse_messages, parse_notes,
};
use crate::sniff::{HEAD, sniff};
use crate::sql;
use crate::stale::private_dir;
use crate::whatsapp::{self, Whatsapp};
use plist::Value;
use rescue_core::{
    Confidence, ExportOutcome, Exporter, FileSource, Integrity, Job, MemorySource, Provenance,
    Source, State,
};
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use tempfile::TempDir;

/// Largest file [`Backup::read_file`] returns in memory. Larger ones need
/// [`Backup::extract`], which streams.
pub const MAX_READ: u64 = 256 << 20;

/// Entries kept in each list of a [`VerifyReport`]; the counts are exact.
const MAX_LISTED: usize = 10_000;

const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFile {
    /// 40 hex digits.
    pub id: String,
    pub domain: String,
    pub path: String,
    /// As recorded by the device. `None` when its record is unreadable.
    pub size: Option<u64>,
    /// Seconds since the Unix epoch.
    pub modified: Option<i64>,
    pub category: Category,
    pub present_on_disk: bool,
    pub encrypted: bool,
}

/// Every condition that is set must match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFilter {
    pub category: Option<Category>,
    pub domain: Option<String>,
    /// Matched without regard to ASCII case.
    pub path_contains: Option<String>,
    /// Only files after this id. Pass the last id of a page to get the next.
    pub after: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanSummary {
    pub matched: u64,
    /// Rows without a usable id, which cannot be tied to a file.
    pub invalid_rows: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIssue {
    pub id: String,
    /// `None` for files the index does not mention.
    pub domain: Option<String>,
    pub path: Option<String>,
    pub expected_size: Option<u64>,
    /// Size in the backup folder. Encrypted files are slightly larger there.
    pub size_on_disk: Option<u64>,
}

/// Compares the index with the folder. File contents are not read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub files_listed: u64,
    pub missing_count: u64,
    pub size_mismatch_count: u64,
    pub orphan_count: u64,
    /// Index rows whose id or file record could not be understood.
    pub invalid_rows: u64,
    /// Rows whose id is not the hash of their own domain and path.
    pub inconsistent_ids: u64,
    /// At most 10,000 entries each.
    pub missing: Vec<FileIssue>,
    pub size_mismatches: Vec<FileIssue>,
    pub orphans: Vec<FileIssue>,
    pub notes: Vec<String>,
}

/// An opened backup. Holds unlocked keys and a private copy of the index,
/// both of which are removed when it is dropped.
pub struct Backup {
    root: PathBuf,
    info: BackupInfo,
    keys: Option<ClassKeys>,
    file_count: u64,
    disk: OnceLock<Disk>,
    /// Declared before `_tmp`: Windows cannot delete a database that is open.
    lookup: Mutex<Connection>,
    index_path: PathBuf,
    _tmp: TempDir,
}

impl std::fmt::Debug for Backup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backup")
            .field("root", &self.root)
            .field("encrypted", &self.keys.is_some())
            .finish_non_exhaustive()
    }
}

struct Entry {
    domain: String,
    path: String,
    record: Option<Record>,
}

/// A file ready to be read, with what is known about its state.
struct Opened {
    source: Box<dyn Source>,
    size: u64,
    provenance: Provenance,
}

impl Backup {
    /// Deriving the key of an encrypted backup takes seconds; `job` reports
    /// its progress and can cancel it.
    pub fn open(path: impl AsRef<Path>, password: Option<&str>, job: &Job) -> Result<Self> {
        job.check()?;
        let root = path.as_ref();
        if !looks_like_backup(root) {
            return Err(BackupError::NotABackup);
        }
        let index = root.join("Manifest.db");
        if !is_plain_file(&index) {
            return Err(if root.join("Manifest.mbdb").is_file() {
                BackupError::Unsupported("backups made by iOS 9 or earlier".into())
            } else {
                BackupError::damaged("Manifest.db is missing, so file names are lost")
            });
        }
        let mut info = inspect(root);
        let source = FileSource::open(&index)?;
        let mut magic = [0; 16];
        let plain = source.read_exact_at(0, &mut magic).is_ok() && magic == SQLITE_MAGIC;
        let plist = read_plist(&root.join("Manifest.plist"));
        let keybag = plist.get("BackupKeyBag").and_then(Value::as_data);
        let encrypted = info.encrypted.unwrap_or(!plain && keybag.is_some());

        let tmp = private_dir()?;
        let copy = tmp.path().join("Manifest.db");
        let mut keys = None;
        if encrypted {
            let bag = keybag.ok_or_else(|| {
                BackupError::damaged("the keybag is missing, so nothing can be decrypted")
            })?;
            // Checked first: a password is of no use if the keybag is broken.
            let bag = Keybag::parse(bag)?;
            let password = password
                .filter(|p| !p.is_empty())
                .ok_or(BackupError::PasswordRequired)?;
            let unlocked = bag.unlock(password, job)?;
            if !unlocked.damaged.is_empty() {
                info.problems.push(format!(
                    "{} of the keys are damaged; files protected by them cannot be read",
                    unlocked.damaged.len()
                ));
            }
            keys = Some(unlocked);
        }
        match &keys {
            // iOS 10.0 and 10.1 encrypt files but not the index.
            Some(keys) if !plain => {
                let raw = plist.get("ManifestKey").and_then(Value::as_data);
                let key = raw
                    .and_then(|k| {
                        let (class, wrapped) = k.split_first_chunk::<4>()?;
                        keys.unwrap_file_key(u32::from_le_bytes(*class), wrapped.try_into().ok()?)
                    })
                    .ok_or_else(|| BackupError::damaged("the key of Manifest.db is unusable"))?;
                let source = CbcSource::new(source, &key);
                let end = source.len();
                let pad = source.last_block()?.and_then(|b| padding(&b)).unwrap_or(0);
                copy_to(&source, end - pad, &copy, job)?;
            }
            _ if !plain => {
                return Err(BackupError::damaged(
                    "Manifest.db is not a readable database",
                ));
            }
            _ => {
                copy_to(&source, source.len(), &copy, job)?;
                let wal = root.join("Manifest.db-wal");
                if is_plain_file(&wal) {
                    let wal = FileSource::open(wal)?;
                    copy_to(&wal, wal.len(), &tmp.path().join("Manifest.db-wal"), job)?;
                }
            }
        }

        let lookup = sql::open_copy(&copy)?;
        let columns = sql::columns(&lookup, "Files")?;
        if ["fileID", "domain", "relativePath", "flags", "file"]
            .iter()
            .any(|w| !columns.iter().any(|c| c.eq_ignore_ascii_case(w)))
        {
            return Err(BackupError::damaged("Manifest.db has no list of files"));
        }
        let file_count: i64 =
            lookup.query_row("SELECT count(*) FROM Files WHERE flags = 1", [], |r| {
                r.get(0)
            })?;
        Ok(Self {
            root: root.to_path_buf(),
            info,
            keys,
            file_count: file_count.unsigned_abs(),
            disk: OnceLock::new(),
            lookup: Mutex::new(lookup),
            index_path: copy,
            _tmp: tmp,
        })
    }

    pub fn info(&self) -> &BackupInfo {
        &self.info
    }

    #[cfg(test)]
    pub(crate) fn index_path(&self) -> &Path {
        &self.index_path
    }

    pub fn is_encrypted(&self) -> bool {
        self.keys.is_some()
    }

    /// Regular files in the index, whether or not they are on disk.
    pub fn file_count(&self) -> u64 {
        self.file_count
    }

    /// Matching files in id order. For a large backup, set `limit` and page
    /// with `after`, or use [`Backup::for_each_file`].
    pub fn files(&self, filter: &FileFilter) -> Result<Vec<BackupFile>> {
        let mut out = Vec::new();
        self.for_each_file(filter, &Job::new(), |f| {
            out.push(f);
            ControlFlow::Continue(())
        })?;
        out.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// Streams matching files without collecting them. They come in id order
    /// when `after` or `limit` is set, and in storage order otherwise, which is
    /// much faster for a large index. `each` may call other methods of this
    /// backup.
    pub fn for_each_file(
        &self,
        filter: &FileFilter,
        job: &Job,
        mut each: impl FnMut(BackupFile) -> ControlFlow<()>,
    ) -> Result<ScanSummary> {
        let mut summary = ScanSummary::default();
        let limit = filter.limit.map_or(u64::MAX, |n| n as u64);
        if limit == 0 {
            return Ok(summary);
        }
        let after = match &filter.after {
            Some(id) => FileId::parse(id).ok_or(BackupError::InvalidId)?.to_string(),
            None => String::new(),
        };
        let needle = filter
            .path_contains
            .as_ref()
            .map(|s| s.to_ascii_lowercase());
        let disk = self.disk(job)?;
        job.set_total(self.file_count);
        // A connection of its own, so `each` can use the shared one.
        let db = sql::open_copy(&self.index_path)?;
        // A leading `+` keeps SQLite from using an index on that column, which
        // would visit the table in random order.
        let (id, order) = if filter.after.is_some() || filter.limit.is_some() {
            ("fileID", "fileID")
        } else {
            ("+fileID", "rowid")
        };
        let mut stmt = db.prepare(&format!(
            "SELECT fileID, {ENTRY} FROM Files
             WHERE +flags = 1 AND {id} > ?1 AND (?2 IS NULL OR +domain = ?2) ORDER BY {order}"
        ))?;
        let mut rows = stmt.query((after, &filter.domain))?;
        let mut done = 0;
        while let Some(row) = rows.next()? {
            job.check()?;
            done += 1;
            job.set_done(done);
            let Some(id) = sql::text(row, 0).as_deref().and_then(FileId::parse) else {
                summary.invalid_rows += 1;
                continue;
            };
            let e = entry(row);
            let category = Category::of(&e.domain, &e.path);
            if filter.category.is_some_and(|c| c != category)
                || needle
                    .as_ref()
                    .is_some_and(|n| !e.path.to_ascii_lowercase().contains(n))
            {
                continue;
            }
            summary.matched += 1;
            let record = e.record.unwrap_or_default();
            let flow = each(BackupFile {
                id: id.to_string(),
                category,
                size: record.size,
                modified: record.modified,
                present_on_disk: disk.files.contains_key(&id),
                // Also when the record has lost the key.
                encrypted: record.encrypted || (self.keys.is_some() && record.size != Some(0)),
                domain: e.domain,
                path: e.path,
            });
            if flow.is_break() || summary.matched >= limit {
                break;
            }
        }
        Ok(summary)
    }

    /// Reads a whole file of up to [`MAX_READ`] bytes. The provenance says
    /// whether it is complete.
    pub fn read_file(&self, id: &str, job: &Job) -> Result<(Vec<u8>, Provenance)> {
        let id = FileId::parse(id).ok_or(BackupError::InvalidId)?;
        let file = self.open_file(id, &self.entry(id)?)?;
        if file.size > MAX_READ {
            return Err(BackupError::Unsupported(
                "the file is too large to preview; export it instead".into(),
            ));
        }
        let mut out = vec![0; file.size as usize];
        for (i, chunk) in out.chunks_mut(1 << 20).enumerate() {
            job.check()?;
            file.source.read_exact_at((i as u64) << 20, chunk)?;
        }
        Ok((out, file.provenance))
    }

    /// Streams a file to `to`, which verifies what it wrote.
    pub fn extract(
        &self,
        id: &str,
        to: &Exporter,
        job: &Job,
    ) -> Result<(ExportOutcome, Provenance)> {
        let id = FileId::parse(id).ok_or(BackupError::InvalidId)?;
        let entry = self.entry(id)?;
        let file = self.open_file(id, &entry)?;
        let name = match entry.path.rsplit('/').next() {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => id.to_string(),
        };
        let done = export(to, &name, &*file.source, file.size, job)?;
        Ok((done, file.provenance))
    }

    /// Compares the index with the files in the folder.
    pub fn verify(&self, job: &Job) -> Result<VerifyReport> {
        // Listed anew: the folder may have changed since the backup was opened.
        let disk = list_disk(&self.root, job)?;
        let mut report = VerifyReport::default();
        let mut known = HashSet::with_capacity(disk.files.len());
        let mut unreadable = 0;
        let scan = self.for_each_file(&FileFilter::default(), job, |f| {
            let Some(id) = FileId::parse(&f.id) else {
                return ControlFlow::Continue(());
            };
            known.insert(id);
            report.files_listed += 1;
            report.inconsistent_ids += u64::from(FileId::of(&f.domain, &f.path) != id);
            unreadable += u64::from(f.size.is_none());
            let mut on_disk = disk.files.get(&id).copied();
            if let (Some(real), Some(size)) = (on_disk, f.size)
                && !size_fits(real, size, f.encrypted)
            {
                // Windows can list an outdated size, so ask the file itself.
                on_disk = locate(&self.root, id)
                    .and_then(|p| p.symlink_metadata().ok())
                    .map(|m| m.len());
            }
            let (list, count) = match (on_disk, f.size) {
                (None, Some(0)) => return ControlFlow::Continue(()),
                (None, _) => (&mut report.missing, &mut report.missing_count),
                (Some(real), Some(size)) if !size_fits(real, size, f.encrypted) => {
                    (&mut report.size_mismatches, &mut report.size_mismatch_count)
                }
                _ => return ControlFlow::Continue(()),
            };
            *count += 1;
            if list.len() < MAX_LISTED {
                list.push(FileIssue {
                    id: f.id,
                    domain: Some(f.domain),
                    path: Some(f.path),
                    expected_size: f.size,
                    size_on_disk: on_disk,
                });
            }
            ControlFlow::Continue(())
        })?;
        report.invalid_rows = scan.invalid_rows + unreadable;
        let mut orphans: Vec<_> = disk
            .files
            .iter()
            .filter(|(id, _)| !known.contains(id))
            .collect();
        orphans.sort_unstable();
        report.orphan_count = orphans.len() as u64;
        report.orphans = orphans
            .into_iter()
            .take(MAX_LISTED)
            .map(|(id, size)| FileIssue {
                id: id.to_string(),
                domain: None,
                path: None,
                expected_size: None,
                size_on_disk: Some(*size),
            })
            .collect();
        report.notes.push(
            "Only names and sizes were compared. Backups hold no checksum we can check contents \
             against."
                .into(),
        );
        if disk.unreadable > 0 {
            report.notes.push(format!(
                "{} folders of the backup could not be read. Files in them are listed as missing.",
                disk.unreadable
            ));
        }
        if report.size_mismatch_count > 0 {
            report.notes.push(
                "Databases that were in use during the backup often differ in size from the \
                 index. That alone does not mean they are damaged."
                    .into(),
            );
        }
        Ok(report)
    }

    pub fn messages(&self, job: &Job) -> Result<Messages> {
        self.parse("HomeDomain", "Library/SMS/sms.db", job, parse_messages)
    }

    pub fn contacts(&self, job: &Job) -> Result<Parsed<Contact>> {
        let path = "Library/AddressBook/AddressBook.sqlitedb";
        self.parse("HomeDomain", path, job, parse_contacts)
    }

    /// Apple includes the call history only in encrypted backups.
    pub fn calls(&self, job: &Job) -> Result<Parsed<Call>> {
        let path = "Library/CallHistoryDB/CallHistory.storedata";
        self.parse("HomeDomain", path, job, parse_calls)
    }

    pub fn notes(&self, job: &Job) -> Result<Parsed<Note>> {
        let domain = "AppDomainGroup-group.com.apple.notes";
        self.parse(domain, "NoteStore.sqlite", job, parse_notes)
    }

    /// Chats of WhatsApp and of WhatsApp Business, if both are there.
    pub fn whatsapp(&self, job: &Job) -> Result<Whatsapp> {
        let mut all: Option<Whatsapp> = None;
        for domain in whatsapp::DOMAINS {
            let read = |copy: &Path, job: &Job| whatsapp::parse_whatsapp(copy, domain, job);
            match self.parse(domain, whatsapp::DATABASE, job, read) {
                Ok(mut found) => {
                    let all = all.get_or_insert_default();
                    all.messages.append(&mut found.messages);
                    all.warnings.append(&mut found.warnings);
                }
                Err(BackupError::NotInManifest) => {}
                Err(e) => return Err(e),
            }
        }
        all.ok_or(BackupError::NotInManifest)
    }

    fn parse<T>(
        &self,
        domain: &str,
        path: &str,
        job: &Job,
        read: impl Fn(&Path, &Job) -> Result<T>,
    ) -> Result<T> {
        let (_tmp, copy) = self.stage_database(domain, path, job)?;
        read(&copy, job)
    }

    /// Copies a database to a private folder together with its write-ahead
    /// log, which holds the newest entries and is a separate file in backups.
    pub(crate) fn stage_database(
        &self,
        domain: &str,
        path: &str,
        job: &Job,
    ) -> Result<(TempDir, PathBuf)> {
        let tmp = private_dir()?;
        let copy = tmp.path().join("copy.db");
        let id = FileId::of(domain, path);
        let file = self.open_file(id, &self.entry(id)?)?;
        copy_to(&*file.source, file.size, &copy, job)?;
        let wal = FileId::of(domain, &format!("{path}-wal"));
        match self.entry(wal).and_then(|e| self.open_file(wal, &e)) {
            Ok(w) => copy_to(&*w.source, w.size, &tmp.path().join("copy.db-wal"), job)?,
            Err(BackupError::NotInManifest | BackupError::MissingOnDisk) => {}
            Err(e) => return Err(e),
        }
        Ok((tmp, copy))
    }

    fn entry(&self, id: FileId) -> Result<Entry> {
        let db = self.lookup.lock().unwrap_or_else(PoisonError::into_inner);
        db.prepare_cached(&format!(
            "SELECT NULL, {ENTRY} FROM Files WHERE fileID = ?1 AND flags = 1"
        ))?
        .query_row([id.to_string()], |r| Ok(entry(r)))
        .optional()?
        .ok_or(BackupError::NotInManifest)
    }

    /// Lists the folder once. Checking half a million files one by one would
    /// be far slower than reading 256 directories.
    fn disk(&self, job: &Job) -> Result<&Disk> {
        if self.disk.get().is_none() {
            let found = list_disk(&self.root, job)?;
            let _ = self.disk.set(found);
        }
        Ok(self.disk.get().expect("just set"))
    }

    fn open_file(&self, id: FileId, entry: &Entry) -> Result<Opened> {
        let mut notes = Vec::new();
        let mut method = "listed in Manifest.db".to_string();
        let recorded = entry.record.as_ref().and_then(|r| r.size);
        let provenance = |method, integrity, confidence, notes| Provenance {
            source: self.source_name(),
            acquisition: "backup folder".into(),
            method,
            original_path: Some(format!("{}/{}", entry.domain, entry.path)),
            state: State::BackupCopy,
            integrity,
            confidence,
            notes,
        };
        let Some(path) = locate(&self.root, id) else {
            if recorded == Some(0) {
                notes.push("The file was empty on the device.".into());
                return Ok(Opened {
                    source: Box::new(MemorySource(Vec::new())),
                    size: 0,
                    provenance: provenance(method, Integrity::Unchecked, Confidence::High, notes),
                });
            }
            return Err(BackupError::MissingOnDisk);
        };
        let raw = FileSource::open(path)?;
        let mut intact = true;
        // Set when something beyond the size supports the content.
        let mut supported = false;
        let (source, size): (Box<dyn Source>, u64) = match &entry.record {
            Some(r) if r.encrypted => {
                let key = self
                    .keys
                    .as_ref()
                    .zip(r.class.zip(r.key))
                    .and_then(|(keys, (class, wrapped))| keys.unwrap_file_key(class, &wrapped))
                    .ok_or_else(|| BackupError::damaged("the key of this file is unusable"))?;
                method.push_str(", decrypted with the backup password");
                let source = CbcSource::new(raw, &key);
                let end = source.len();
                let pad = source.last_block()?.and_then(|b| padding(&b));
                if source.has_partial_block() {
                    intact = false;
                    notes.push("The encrypted file is cut off.".into());
                }
                let size = match (pad, recorded) {
                    // Sources disagree on whether iOS always adds PKCS#7
                    // padding, so data that fills its blocks is accepted too.
                    (_, Some(s)) if s == end => s,
                    (Some(p), _) => {
                        supported = true;
                        end - p
                    }
                    (None, Some(s)) if s < end && end - s < 16 => s,
                    (None, _) => {
                        intact = false;
                        notes.push(
                            "The end of the encrypted file is not as expected; it may be cut off \
                             or damaged."
                                .into(),
                        );
                        end
                    }
                };
                (Box::new(source), size)
            }
            None if self.keys.is_some() => {
                return Err(BackupError::damaged(
                    "the record holding this file's key is unreadable",
                ));
            }
            // Everything but an empty file has a key here, so without one the
            // bytes on disk are ciphertext and must not pass for content.
            Some(_) if self.keys.is_some() && (raw.len() > 0 || recorded != Some(0)) => {
                return Err(BackupError::damaged(
                    "the key of this file is missing from its record, so it cannot be decrypted",
                ));
            }
            _ => {
                let size = raw.len();
                (Box::new(raw), size)
            }
        };
        match recorded {
            Some(want) if want != size => {
                intact = false;
                notes.push(format!(
                    "The index records {want} bytes but the backup holds {size}. This is common \
                     for databases in use during the backup, and otherwise suggests damage."
                ));
            }
            Some(_) => notes.push("The size matches the index.".into()),
            None => notes.push("The index does not record a readable size for this file.".into()),
        }
        let mut head = [0; HEAD];
        let n = (size as usize).min(HEAD);
        source.read_exact_at(0, &mut head[..n])?;
        supported |= size == 0 || sniff(&head[..n]).is_some();
        let (integrity, confidence) = if !intact {
            (Integrity::Partial, Confidence::Low)
        } else if supported && recorded.is_some() {
            (Integrity::Unchecked, Confidence::High)
        } else {
            (Integrity::Unchecked, Confidence::Medium)
        };
        Ok(Opened {
            source,
            size,
            provenance: provenance(method, integrity, confidence, notes),
        })
    }

    /// The folder name is the device identifier, so it is not used here.
    fn source_name(&self) -> String {
        source_name(&self.info)
    }
}

pub(crate) fn source_name(info: &BackupInfo) -> String {
    match &info.device_name {
        Some(n) => format!("iOS backup of {n}"),
        None => "iOS backup".into(),
    }
}

/// Columns read by [`entry`], from index 1. Oversized values become NULL so
/// that they are never loaded.
const ENTRY: &str = "CASE WHEN length(domain) <= 4096 THEN domain END, \
     CASE WHEN length(relativePath) <= 32768 THEN relativePath END, \
     CASE WHEN length(file) <= 1048576 THEN file END";
const _: () = assert!(MAX_RECORD == 1_048_576);

fn entry(row: &Row) -> Entry {
    Entry {
        domain: sql::text(row, 1).unwrap_or_default(),
        path: sql::text(row, 2).unwrap_or_default(),
        record: sql::blob(row, 3).and_then(Record::parse),
    }
}

fn size_fits(on_disk: u64, size: u64, encrypted: bool) -> bool {
    if !encrypted {
        return on_disk == size;
    }
    on_disk.is_multiple_of(16)
        && (on_disk == size || on_disk.checked_sub(size).is_some_and(|d| d <= 16))
}

/// Reads the first `len` bytes of a source in order, reporting progress.
struct SourceReader<'a> {
    source: &'a dyn Source,
    at: u64,
    len: u64,
    job: &'a Job,
}

impl Read for SourceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = (buf.len() as u64).min(self.len - self.at) as usize;
        if want == 0 {
            return Ok(0);
        }
        let n = self
            .source
            .read_at(self.at, &mut buf[..want])
            .map_err(io::Error::other)?;
        if n == 0 {
            // Ending quietly here would pass off a shortened file as whole.
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.at += n as u64;
        self.job.set_done(self.at);
        Ok(n)
    }
}

pub(crate) fn export(
    to: &Exporter,
    name: &str,
    source: &dyn Source,
    len: u64,
    job: &Job,
) -> Result<ExportOutcome> {
    job.set_total(len);
    job.set_done(0);
    let mut reader = SourceReader {
        source,
        at: 0,
        len,
        job,
    };
    Ok(to.export_reader(name, &mut reader, len, job)?)
}

/// True for a regular file, not a link to one.
fn is_plain_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file())
}

fn is_plain_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Folders that hold the `xx/` directories. Some backups keep them below
/// `Snapshot`.
fn bases(root: &Path) -> impl Iterator<Item = PathBuf> {
    let snapshot = root.join("Snapshot");
    let snapshot = is_plain_dir(&snapshot).then_some(snapshot);
    std::iter::once(root.to_path_buf()).chain(snapshot)
}

/// Finds a file without following links below the backup folder.
pub(crate) fn locate(root: &Path, id: FileId) -> Option<PathBuf> {
    bases(root)
        .map(|b| b.join(id.relative_path()))
        .find(|p| p.parent().is_some_and(is_plain_dir) && is_plain_file(p))
}

/// Files in the folder that are named like backup files, with their sizes.
#[derive(Default)]
pub(crate) struct Disk {
    pub files: HashMap<FileId, u64>,
    /// Folders and entries the operating system would not let us read.
    pub unreadable: u64,
}

pub(crate) fn list_disk(root: &Path, job: &Job) -> Result<Disk> {
    let mut out = Disk::default();
    for base in bases(root) {
        for shard in fs::read_dir(base)?.flatten() {
            job.check()?;
            let name = shard.file_name();
            let Some(name) = name.to_str().filter(|n| is_shard(n)) else {
                continue;
            };
            if !is_plain_dir(&shard.path()) {
                continue;
            }
            let Ok(files) = fs::read_dir(shard.path()) else {
                out.unreadable += 1;
                continue;
            };
            for file in files {
                let Ok(file) = file else {
                    out.unreadable += 1;
                    continue;
                };
                let Some(id) = file.file_name().to_str().and_then(FileId::parse) else {
                    continue;
                };
                let Ok(meta) = file.metadata() else {
                    out.unreadable += 1;
                    continue;
                };
                if meta.is_file() && id.to_string()[..2].eq_ignore_ascii_case(name) {
                    out.files.entry(id).or_insert(meta.len());
                }
            }
        }
    }
    Ok(out)
}

fn copy_to(source: &dyn Source, len: u64, to: &Path, job: &Job) -> Result<()> {
    let mut out = fs::File::create_new(to)?;
    let mut buf = vec![0; 1 << 20];
    let mut at = 0;
    while at < len {
        job.check()?;
        let n = (buf.len() as u64).min(len - at) as usize;
        source.read_exact_at(at, &mut buf[..n])?;
        out.write_all(&buf[..n])?;
        at += n as u64;
    }
    Ok(())
}
