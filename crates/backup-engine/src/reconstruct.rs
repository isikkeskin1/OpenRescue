//! Lists what is left of a backup whose index is lost.

use crate::backup::{export, list_disk, locate, source_name};
use crate::discover::{inspect, looks_like_backup};
use crate::error::{BackupError, Result};
use crate::manifest::{Category, FileId};
use crate::sniff::{FileKind, HEAD, sniff};
use rescue_core::{
    Confidence, ExportOutcome, Exporter, FileSource, Integrity, Job, Provenance, Source, State,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Files at a fixed place on every device. The name in the backup is a hash of
/// that place, so a match identifies the file instead of guessing at it.
const KNOWN: &[(&str, &str)] = &[
    ("HomeDomain", "Library/SMS/sms.db"),
    ("HomeDomain", "Library/SMS/sms.db-wal"),
    ("HomeDomain", "Library/AddressBook/AddressBook.sqlitedb"),
    ("HomeDomain", "Library/AddressBook/AddressBook.sqlitedb-wal"),
    (
        "HomeDomain",
        "Library/AddressBook/AddressBookImages.sqlitedb",
    ),
    ("HomeDomain", "Library/CallHistoryDB/CallHistory.storedata"),
    ("HomeDomain", "Library/Calendar/Calendar.sqlitedb"),
    ("HomeDomain", "Library/Notes/notes.sqlite"),
    ("HomeDomain", "Library/Safari/Bookmarks.db"),
    ("HomeDomain", "Library/Safari/History.db"),
    ("AppDomainGroup-group.com.apple.notes", "NoteStore.sqlite"),
    (
        "AppDomainGroup-group.com.apple.notes",
        "NoteStore.sqlite-wal",
    ),
    ("CameraRollDomain", "Media/PhotoData/Photos.sqlite"),
    (
        "AppDomainGroup-group.net.whatsapp.WhatsApp.shared",
        "ChatStorage.sqlite",
    ),
    (
        "AppDomainGroup-group.net.whatsapp.WhatsAppSMB.shared",
        "ChatStorage.sqlite",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownFile {
    pub domain: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnnamedFile {
    pub id: String,
    pub size: u64,
    /// From the first bytes. `None` when they are not recognised.
    pub kind: Option<FileKind>,
    pub category: Category,
    /// Set only when the id proves which file this is.
    pub known: Option<KnownFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconstructReport {
    pub files: Vec<UnnamedFile>,
    pub unrecognised: u64,
    /// Files or folders the operating system would not let us read.
    pub unreadable: u64,
    /// The backup is, or appears to be, encrypted: contents cannot be read.
    pub encrypted: bool,
    pub notes: Vec<String>,
}

/// Lists files on disk by content, for use when `Manifest.db` is damaged.
pub fn reconstruct(path: impl AsRef<Path>, job: &Job) -> Result<ReconstructReport> {
    let root = path.as_ref();
    if !looks_like_backup(root) {
        return Err(BackupError::NotABackup);
    }
    let disk = list_disk(root, job)?;
    let mut found: Vec<_> = disk.files.into_iter().collect();
    found.sort_unstable();
    let known: Vec<_> = KNOWN.iter().map(|k| (FileId::of(k.0, k.1), k)).collect();
    let mut out = ReconstructReport {
        unreadable: disk.unreadable,
        ..ReconstructReport::default()
    };
    let mut all_blocks = true;
    job.set_total(found.len() as u64);
    for (i, (id, size)) in found.into_iter().enumerate() {
        job.check()?;
        job.set_done(i as u64 + 1);
        let Ok(head) = read_head(root, id) else {
            out.unreadable += 1;
            continue;
        };
        let kind = sniff(&head);
        let known = known.iter().find(|(k, _)| *k == id).map(|(_, k)| *k);
        out.unrecognised += u64::from(kind.is_none());
        all_blocks &= size.is_multiple_of(16);
        out.files.push(UnnamedFile {
            id: id.to_string(),
            size,
            kind,
            category: match known {
                Some((domain, path)) => Category::of(domain, path),
                None => kind.map_or(Category::Other, FileKind::category),
            },
            known: known.map(|(domain, path)| KnownFile {
                domain: domain.to_string(),
                path: path.to_string(),
            }),
        });
    }
    out.notes.push(
        "The index is not used, so original names, folders and dates are lost. Files are listed \
         by their backup id."
            .into(),
    );
    let nothing_recognised = out.files.len() >= 8 && out.unrecognised == out.files.len() as u64;
    match inspect(root).encrypted {
        Some(true) => out.encrypted = true,
        None if nothing_recognised && all_blocks => {
            out.encrypted = true;
            out.notes.push(
                "Whether the backup is encrypted is not recorded, but no file is recognisable and \
                 all sizes fit encryption."
                    .into(),
            );
        }
        _ => {}
    }
    if out.encrypted {
        out.notes.push(
            "Each file's key was stored in Manifest.db. Without it the contents cannot be \
             decrypted, even with the password."
                .into(),
        );
    }
    Ok(out)
}

fn read_head(root: &Path, id: FileId) -> Result<Vec<u8>> {
    let file = FileSource::open(locate(root, id).ok_or(BackupError::MissingOnDisk)?)?;
    let n = file.len().min(HEAD as u64) as usize;
    Ok(file.read_vec(0, n)?)
}

/// Exports a file found by [`reconstruct`], named after its id.
pub fn extract_unnamed(
    path: impl AsRef<Path>,
    id: &str,
    to: &Exporter,
    job: &Job,
) -> Result<(ExportOutcome, Provenance)> {
    let root = path.as_ref();
    let id = FileId::parse(id).ok_or(BackupError::InvalidId)?;
    let info = inspect(root);
    if info.encrypted == Some(true) {
        return Err(BackupError::Unsupported(
            "the backup is encrypted and the keys in Manifest.db are lost".into(),
        ));
    }
    let kind = sniff(&read_head(root, id)?);
    let file = FileSource::open(locate(root, id).ok_or(BackupError::MissingOnDisk)?)?;
    let name = match kind {
        Some(k) => format!("{id}.{}", k.extension()),
        None => id.to_string(),
    };
    let known = KNOWN.iter().find(|k| FileId::of(k.0, k.1) == id);
    let provenance = Provenance {
        source: source_name(&info),
        acquisition: "backup folder".into(),
        method: "found in the folder without the index".into(),
        original_path: known.map(|(domain, path)| format!("{domain}/{path}")),
        state: State::BackupCopy,
        integrity: Integrity::Unchecked,
        confidence: match kind {
            Some(_) => Confidence::Medium,
            None => Confidence::Low,
        },
        notes: vec![match known {
            Some(_) => "The original location was identified from the backup id.".into(),
            None => "The original name, folder and date are lost.".into(),
        }],
    };
    let done = export(to, &name, &file, file.len(), job)?;
    Ok((done, provenance))
}
