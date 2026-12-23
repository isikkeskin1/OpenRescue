//! Entries of `Manifest.db`: the per-file record and what kind of file it is.

use crate::bplist::Doc;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};

/// Real records are a few kilobytes.
pub(crate) const MAX_RECORD: usize = 1 << 20;

/// The SHA-1 name of a file in the backup. Holding one proves the text was 40
/// hex digits, so it cannot carry a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FileId([u8; 20]);

impl FileId {
    pub fn parse(text: &str) -> Option<Self> {
        let raw = text.as_bytes();
        if raw.len() != 40 {
            return None;
        }
        let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
        let mut out = [0; 20];
        for (o, pair) in out.iter_mut().zip(raw.as_chunks::<2>().0) {
            *o = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Some(Self(out))
    }

    /// How iOS names the file that holds `path` of `domain`.
    pub fn of(domain: &str, path: &str) -> Self {
        let mut h = Sha1::new();
        h.update(domain);
        h.update("-");
        h.update(path);
        Self(h.finalize().into())
    }

    pub fn relative_path(&self) -> PathBuf {
        let name = self.to_string();
        Path::new(&name[..2]).join(&name)
    }
}

impl std::fmt::Display for FileId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// The fields we need from the archived `MBFile` object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Record {
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub class: Option<u32>,
    pub key: Option<[u8; 40]>,
    /// The record says there is a key, whether or not it was usable.
    pub encrypted: bool,
}

impl Record {
    /// `None` when the blob is not an archive we can follow.
    pub fn parse(blob: &[u8]) -> Option<Self> {
        if blob.len() > MAX_RECORD {
            return None;
        }
        let doc = Doc::parse(blob)?;
        let top = doc.top()?;
        let crate::bplist::Obj::Array(objects) = doc.field(top, "$objects")? else {
            return None;
        };
        let follow = |uid: u64| doc.get(objects.get(usize::try_from(uid).ok()?)?);
        let root = follow(doc.field(doc.field(top, "$top")?, "root")?.uid()?)?;
        let int = |key| doc.field(root, key).and_then(|v| v.int());
        let key = doc.field(root, "EncryptionKey").and_then(|v| {
            let v = v.uid().and_then(follow).unwrap_or(v);
            v.data()
                .or_else(|| doc.field(v, "NS.data").and_then(|d| d.data()))
        });
        Some(Self {
            size: int("Size").and_then(|n| n.try_into().ok()),
            modified: int("LastModified"),
            class: int("ProtectionClass").and_then(|n| n.try_into().ok()),
            encrypted: key.is_some(),
            // Four bytes of protection class, then the wrapped key.
            key: key.and_then(|k| k.get(4..)?.try_into().ok()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Photos,
    Videos,
    Messages,
    Contacts,
    CallHistory,
    Notes,
    Calendar,
    VoiceMemos,
    Safari,
    Whatsapp,
    Documents,
    AppData,
    Other,
}

impl Category {
    /// Decided from the domain and path alone, never from content.
    pub fn of(domain: &str, path: &str) -> Self {
        let under = |dir: &str| path.starts_with(dir);
        let ext = path
            .rsplit('/')
            .next()
            .and_then(|n| n.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        let app = domain.starts_with("AppDomain");
        if domain.contains("net.whatsapp.") {
            Self::Whatsapp
        } else if under("Library/SMS/") {
            Self::Messages
        } else if domain.contains("com.apple.VoiceMemos") || under("Media/Recordings/") {
            Self::VoiceMemos
        } else if domain.contains("com.apple.mobilesafari") {
            Self::Safari
        } else if domain.contains("group.com.apple.notes") {
            Self::Notes
        } else if domain.contains("com.apple.FileProvider.LocalStorage") {
            Self::Documents
        } else if domain == "HomeDomain" && under("Library/AddressBook/") {
            Self::Contacts
        } else if domain == "HomeDomain" && under("Library/CallHistory") {
            Self::CallHistory
        } else if domain == "HomeDomain" && under("Library/Notes/") {
            Self::Notes
        } else if domain == "HomeDomain" && under("Library/Calendar/") {
            Self::Calendar
        } else if domain == "HomeDomain" && under("Library/Safari/") {
            Self::Safari
        } else if domain == "MediaDomain" && under("Library/Recordings/") {
            Self::VoiceMemos
        } else if domain == "CameraRollDomain" {
            match ext.as_str() {
                "jpg" | "jpeg" | "heic" | "heif" | "png" | "gif" | "tif" | "tiff" | "dng"
                | "webp" | "avif" | "bmp" => Self::Photos,
                "mov" | "mp4" | "m4v" | "3gp" | "avi" => Self::Videos,
                _ => Self::AppData,
            }
        } else if (app && under("Documents/") || under("Library/Mobile Documents/"))
            && matches!(
                ext.as_str(),
                "pdf"
                    | "doc"
                    | "docx"
                    | "xls"
                    | "xlsx"
                    | "ppt"
                    | "pptx"
                    | "txt"
                    | "rtf"
                    | "md"
                    | "csv"
                    | "odt"
                    | "ods"
                    | "odp"
                    | "epub"
                    | "pages"
                    | "numbers"
                    | "key"
                    | "zip"
            )
        {
            Self::Documents
        } else if app {
            Self::AppData
        } else {
            Self::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::record;
    use proptest::prelude::*;

    #[test]
    fn ids_follow_the_published_naming_rule() {
        // These values are listed in public forensic references.
        for (id, domain, path) in [
            (
                "3d0d7e5fb2ce288813306e4d4636395e047a3d28",
                "HomeDomain",
                "Library/SMS/sms.db",
            ),
            (
                "cd47480f213dba9bc38ee792775d17e3f5a73a59",
                "HomeDomain",
                "Library/SMS/sms.db-wal",
            ),
            (
                "31bb7ba8914766d4ba40d6dfb6113c8b614be442",
                "HomeDomain",
                "Library/AddressBook/AddressBook.sqlitedb",
            ),
        ] {
            assert_eq!(FileId::of(domain, path).to_string(), id);
            assert_eq!(FileId::parse(id), Some(FileId::of(domain, path)));
        }
    }

    #[test]
    fn ids_that_could_become_paths_are_refused() {
        let ok = "3d0d7e5fb2ce288813306e4d4636395e047a3d28";
        for bad in [
            "",
            "3d",
            "../../../../../../../../../../Windows/win",
            "..\\..\\..\\..\\..\\..\\..\\..\\..\\..\\..\\..\\..\\x",
            "3d0d7e5fb2ce288813306e4d4636395e047a3d2g",
            "3d0d7e5fb2ce288813306e4d4636395e047a3d2\0",
            "3d0d7e5fb2ce288813306e4d4636395e047a3d2é",
            &format!("{ok}0"),
            &format!("+{}", &ok[1..]),
        ] {
            assert_eq!(FileId::parse(bad), None, "{bad:?}");
        }
        assert_eq!(FileId::parse(&ok.to_uppercase()).unwrap().to_string(), ok);
    }

    #[test]
    fn categories() {
        use Category::*;
        for (domain, path, want) in [
            ("CameraRollDomain", "Media/DCIM/100APPLE/IMG_1.HEIC", Photos),
            ("CameraRollDomain", "Media/DCIM/100APPLE/IMG_2.MOV", Videos),
            ("CameraRollDomain", "Media/PhotoData/Photos.sqlite", AppData),
            ("HomeDomain", "Library/SMS/sms.db", Messages),
            ("MediaDomain", "Library/SMS/Attachments/a/IMG.jpg", Messages),
            (
                "HomeDomain",
                "Library/AddressBook/AddressBook.sqlitedb",
                Contacts,
            ),
            (
                "HomeDomain",
                "Library/CallHistoryDB/CallHistory.storedata",
                CallHistory,
            ),
            (
                "AppDomainGroup-group.com.apple.notes",
                "NoteStore.sqlite",
                Notes,
            ),
            ("HomeDomain", "Library/Calendar/Calendar.sqlitedb", Calendar),
            ("HomeDomain", "Library/Safari/History.db", Safari),
            ("MediaDomain", "Library/Recordings/1.m4a", VoiceMemos),
            (
                "AppDomainGroup-group.net.whatsapp.WhatsApp.shared",
                "Message/Media/a.jpg",
                Whatsapp,
            ),
            ("AppDomain-com.example", "Documents/cv.PDF", Documents),
            ("AppDomain-com.example", "Library/x.db", AppData),
            ("HomeDomain", "Library/Preferences/x.plist", Other),
        ] {
            assert_eq!(Category::of(domain, path), want, "{domain} {path}");
        }
    }

    #[test]
    fn record_round_trip() {
        let key = [7; 40];
        let r = Record::parse(&record(12_345, 1_700_000_000, Some((3, key)))).unwrap();
        assert_eq!(r.size, Some(12_345));
        assert_eq!(r.modified, Some(1_700_000_000));
        assert_eq!((r.class, r.key), (Some(3), Some(key)));
        let r = Record::parse(&record(0, 0, None)).unwrap();
        assert!(!r.encrypted && r.key.is_none());
    }

    proptest! {
        #[test]
        fn random_records_never_panic(blob: Vec<u8>) {
            let _ = Record::parse(&blob);
        }

        #[test]
        fn mutated_records_never_panic(at in any::<prop::sample::Index>(), b: u8, cut in any::<prop::sample::Index>()) {
            let mut blob = record(99, 5, Some((1, [1; 40])));
            let i = at.index(blob.len());
            blob[i] = b;
            let _ = Record::parse(&blob);
            blob.truncate(cut.index(blob.len()));
            let _ = Record::parse(&blob);
        }
    }
}
