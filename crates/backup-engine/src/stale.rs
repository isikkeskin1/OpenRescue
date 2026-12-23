//! Private copies of databases, and cleaning up those a crash left behind.

use crate::error::Result;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const PREFIX: &str = "openrescue-";
const MIN_AGE: Duration = Duration::from_secs(60 * 60);

/// Everything that is ever created in a private folder, by us or by SQLite.
/// Databases come first, see [`remove`].
const NAMES: [&str; 8] = [
    "Manifest.db",
    "copy.db",
    "Manifest.db-wal",
    "Manifest.db-shm",
    "Manifest.db-journal",
    "copy.db-wal",
    "copy.db-shm",
    "copy.db-journal",
];

pub(crate) fn private_dir() -> Result<TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix(PREFIX);
    // Windows temporary folders are private to the user already.
    #[cfg(unix)]
    b.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    Ok(b.tempdir()?)
}

/// Deletes decrypted databases that an earlier run left in the temporary
/// folder because it crashed or was ended. Call it when the program starts.
///
/// Copies younger than an hour are kept, as are those another running instance
/// has open on Windows. Other systems allow deleting open files, so there a
/// copy that has been in use for longer than an hour is not protected.
pub fn remove_stale_copies() {
    remove_stale_in(&std::env::temp_dir(), SystemTime::now());
}

fn remove_stale_in(temp: &Path, now: SystemTime) {
    for entry in fs::read_dir(temp).into_iter().flatten().flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(PREFIX));
        if ours && is_stale(&entry.path(), now) {
            // Whatever cannot be removed now is tried again next time.
            let _ = remove(&entry.path());
        }
    }
}

/// True for a real folder that holds only our own files, all of them old.
fn is_stale(dir: &Path, now: SystemTime) -> bool {
    let old = |m: &fs::Metadata| {
        m.modified()
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > MIN_AGE))
    };
    // Metadata of the path itself, so links and junctions are not folders here.
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir() && old(&m)) {
        return false;
    }
    let Ok(mut entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.all(|e| {
        e.is_ok_and(|e| {
            e.file_name().to_str().is_some_and(|n| NAMES.contains(&n))
                && e.path()
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && old(&m))
        })
    })
}

/// A database that is in use cannot be deleted on Windows. It goes first, so
/// that a running instance keeps the files next to it as well.
fn remove(dir: &Path) -> std::io::Result<()> {
    for name in NAMES {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    fs::remove_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Fixture, PASSWORD, link_dir};
    use rescue_core::Job;

    #[test]
    fn only_old_folders_of_our_own_are_removed() {
        let temp = tempfile::tempdir().unwrap();
        let make = |dir: &str, files: &[&str]| {
            let dir = temp.path().join(dir);
            fs::create_dir(&dir).unwrap();
            for f in files {
                fs::write(dir.join(f), b"x").unwrap();
            }
            dir
        };
        let ours = ["Manifest.db", "Manifest.db-wal", "Manifest.db-shm"];
        let left = make("openrescue-left", &ours);
        let staged = make("openrescue-staged", &["copy.db", "copy.db-wal"]);
        let empty = make("openrescue-empty", &[]);
        let foreign = make("openrescue-foreign", &["Manifest.db", "thesis.docx"]);
        let nested = make("openrescue-nested", &["Manifest.db"]);
        fs::create_dir(nested.join("copy.db")).unwrap();
        let other = make("other", &ours);
        let victim = make("victim", &ours);
        let link = temp.path().join("openrescue-link");
        link_dir(&victim, &link);
        let file = temp.path().join("openrescue-file");
        fs::write(&file, b"x").unwrap();

        let now = SystemTime::now();
        remove_stale_in(temp.path(), now);
        remove_stale_in(temp.path(), now - 5 * MIN_AGE);
        assert!(left.exists() && staged.exists(), "too recent to be stale");

        remove_stale_in(temp.path(), now + 2 * MIN_AGE);
        for gone in [left, staged, empty] {
            assert!(!gone.exists(), "{gone:?}");
        }
        for kept in [
            foreign.join("Manifest.db"),
            foreign.join("thesis.docx"),
            nested.join("Manifest.db"),
            other.join("Manifest.db"),
            victim.join("Manifest.db"),
            link.join("Manifest.db-shm"),
            file,
        ] {
            assert!(kept.exists(), "{kept:?}");
        }
        remove_stale_in(&temp.path().join("missing"), now);
    }

    /// Moves the copy of a real open backup aside, as an ended process would
    /// leave it, and checks that every file in it is one we recognise.
    #[test]
    fn the_copy_of_an_ended_process_is_removed() {
        let f = Fixture::encrypted();
        let b = crate::Backup::open(&f.root, Some(PASSWORD), &Job::new()).unwrap();
        b.files(&crate::FileFilter::default()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("openrescue-x");
        fs::create_dir(&left).unwrap();
        for e in fs::read_dir(b.index_path().parent().unwrap()).unwrap() {
            let e = e.unwrap();
            fs::copy(e.path(), left.join(e.file_name())).unwrap();
        }
        assert!(left.join("Manifest.db").exists());
        remove_stale_in(temp.path(), SystemTime::now() + 2 * MIN_AGE);
        assert!(!left.exists());
    }

    #[test]
    #[cfg(windows)]
    fn a_copy_in_use_is_left_whole() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("openrescue-busy");
        fs::create_dir(&dir).unwrap();
        let make = rusqlite::Connection::open(dir.join("Manifest.db")).unwrap();
        make.execute_batch("CREATE TABLE t (x)").unwrap();
        make.close().unwrap();
        fs::write(dir.join("Manifest.db-wal"), b"").unwrap();
        let db = crate::sql::open_copy(&dir.join("Manifest.db")).unwrap();
        let later = SystemTime::now() + 2 * MIN_AGE;
        remove_stale_in(temp.path(), later);
        assert!(dir.join("Manifest.db").exists() && dir.join("Manifest.db-wal").exists());
        drop(db);
        remove_stale_in(temp.path(), later);
        assert!(!dir.exists());
    }
}
