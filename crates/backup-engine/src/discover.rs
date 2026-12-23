//! Finds backups and describes them without needing a password.

use crate::bplist::Doc;
use crate::manifest::FileId;
use plist::{Dictionary, Value};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// `Info.plist` can embed app icons, so tens of megabytes are possible.
const MAX_PLIST: u64 = 128 << 20;

/// What a backup folder says about itself. Serial numbers, IMEI and phone
/// numbers are present in the same files and are deliberately not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub device_name: Option<String>,
    pub product_type: Option<String>,
    pub ios_version: Option<String>,
    /// Seconds since the Unix epoch.
    pub last_backup: Option<i64>,
    /// `None` when the file that says so is missing or unreadable.
    pub encrypted: Option<bool>,
    /// Whether `Status.plist` records a finished backup. `None` if unknown.
    pub complete: Option<bool>,
    pub problems: Vec<String>,
}

/// Looks in the default Windows and macOS locations and in `extra`, whose
/// entries may be backups or folders that contain them. Newest first.
pub fn discover(extra: &[PathBuf]) -> Vec<BackupInfo> {
    let mut roots = default_roots(|k| std::env::var_os(k));
    roots.extend_from_slice(extra);
    discover_in(&roots)
}

fn default_roots(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let under = |var, rest: &str| {
        env(var)
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join(rest))
    };
    if cfg!(windows) {
        [
            under("USERPROFILE", "Apple/MobileSync/Backup"),
            under("APPDATA", "Apple Computer/MobileSync/Backup"),
        ]
        .into_iter()
        .flatten()
        .collect()
    } else {
        under("HOME", "Library/Application Support/MobileSync/Backup")
            .into_iter()
            .collect()
    }
}

/// Like [`discover`], but only in the given places.
pub fn discover_in(roots: &[PathBuf]) -> Vec<BackupInfo> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut consider = |path: PathBuf| {
        if !looks_like_backup(&path) {
            return false;
        }
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            found.push(inspect(&path));
        }
        true
    };
    for root in roots {
        if consider(root.clone()) {
            continue;
        }
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            consider(entry.path());
        }
    }
    found.sort_by(|a, b| {
        b.last_backup
            .cmp(&a.last_backup)
            .then_with(|| a.path.cmp(&b.path))
    });
    found
}

pub(crate) fn looks_like_backup(dir: &Path) -> bool {
    let has = |name| dir.join(name).is_file();
    dir.is_dir()
        && (has("Manifest.db")
            || has("Manifest.plist")
            || has("Manifest.mbdb")
            || (has("Info.plist") && has("Status.plist"))
            || has_hashed_files(dir))
}

/// Recognises a backup that lost all of its index files.
fn has_hashed_files(dir: &Path) -> bool {
    let shards = fs::read_dir(dir).into_iter().flatten().flatten();
    shards
        .filter(|e| is_shard(&e.file_name().to_string_lossy()))
        .take(4)
        .any(|shard| {
            let prefix = shard.file_name();
            fs::read_dir(shard.path())
                .into_iter()
                .flatten()
                .flatten()
                .take(4)
                .any(|f| {
                    let name = f.file_name().to_string_lossy().into_owned();
                    FileId::parse(&name).is_some() && name.starts_with(&*prefix.to_string_lossy())
                })
        })
}

pub(crate) fn is_shard(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) enum PlistFile {
    Missing,
    Broken,
    Found(Dictionary),
}

impl PlistFile {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Found(d) => d.get(key),
            _ => None,
        }
    }
}

pub(crate) fn read_plist(path: &Path) -> PlistFile {
    // Checked without following links, so a planted link is not read.
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.len() <= MAX_PLIST => {}
        Ok(_) => return PlistFile::Broken,
        Err(_) => return PlistFile::Missing,
    }
    let mut raw = Vec::new();
    let read = File::open(path).and_then(|f| f.take(MAX_PLIST).read_to_end(&mut raw));
    if read.is_err() {
        return PlistFile::Broken;
    }
    let value = if raw.starts_with(b"bplist") {
        Doc::parse(&raw).and_then(|d| d.to_value(raw.len().saturating_mul(4)))
    } else {
        Value::from_reader_xml(Cursor::new(&raw)).ok()
    };
    match value.and_then(Value::into_dictionary) {
        Some(d) => PlistFile::Found(d),
        None => PlistFile::Broken,
    }
}

pub(crate) fn inspect(dir: &Path) -> BackupInfo {
    let mut problems = Vec::new();
    let mut load = |name: &str, effect: &str| {
        let p = read_plist(&dir.join(name));
        match p {
            PlistFile::Missing => problems.push(format!("{name} is missing; {effect}")),
            PlistFile::Broken => problems.push(format!("{name} cannot be read; {effect}")),
            PlistFile::Found(_) => {}
        }
        p
    };
    let info = load("Info.plist", "some device details may be unknown");
    let status = load("Status.plist", "it is unknown whether the backup finished");
    let manifest = load(
        "Manifest.plist",
        "an encrypted backup cannot be opened without it",
    );
    let lockdown = manifest.get("Lockdown").and_then(Value::as_dictionary);
    let text = |key: &str, fallback: &str| {
        info.get(key)
            .or_else(|| lockdown?.get(fallback))
            .and_then(Value::as_string)
            .map(clean)
            .filter(|s| !s.is_empty())
    };
    let time = |v: Option<&Value>| v.and_then(Value::as_date).map(unix_time);
    let state = status.get("SnapshotState").and_then(Value::as_string);
    let complete = state.map(|s| s == "finished");
    let out = BackupInfo {
        path: dir.to_path_buf(),
        device_name: text("Device Name", "DeviceName"),
        product_type: text("Product Type", "ProductType"),
        ios_version: text("Product Version", "ProductVersion"),
        last_backup: time(info.get("Last Backup Date"))
            .or_else(|| time(status.get("Date")))
            .or_else(|| time(manifest.get("Date"))),
        encrypted: manifest.get("IsEncrypted").and_then(Value::as_boolean),
        complete,
        problems: Vec::new(),
    };
    if complete == Some(false) {
        problems.push("the backup did not finish; some files may be missing".into());
    }
    if !dir.join("Manifest.db").is_file() {
        problems.push(if dir.join("Manifest.mbdb").is_file() {
            "made by iOS 9 or earlier, which uses an older format that is not supported".into()
        } else {
            "Manifest.db is missing; file names and dates are lost".into()
        });
    }
    BackupInfo { problems, ..out }
}

/// Device names come from the backup and are shown to the user.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

fn unix_time(d: plist::Date) -> i64 {
    match SystemTime::from(d).duration_since(UNIX_EPOCH) {
        Ok(t) => t.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_locations_come_from_the_environment() {
        let roots = default_roots(|k| Some(OsString::from(format!("/{k}"))));
        assert_eq!(roots.len(), if cfg!(windows) { 2 } else { 1 });
        assert!(roots.iter().all(|r| r.ends_with("MobileSync/Backup")));
        assert!(default_roots(|_| None).is_empty());
    }
}
