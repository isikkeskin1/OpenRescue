//! Recognises common file types by their first bytes.

use crate::manifest::Category;
use serde::{Deserialize, Serialize};

pub(crate) const HEAD: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Jpeg,
    Png,
    Gif,
    Heic,
    Webp,
    QuickTime,
    Mp4,
    M4a,
    Amr,
    Caf,
    Pdf,
    Zip,
    Sqlite,
    PropertyList,
}

impl FileKind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Gif => "gif",
            Self::Heic => "heic",
            Self::Webp => "webp",
            Self::QuickTime => "mov",
            Self::Mp4 => "mp4",
            Self::M4a => "m4a",
            Self::Amr => "amr",
            Self::Caf => "caf",
            Self::Pdf => "pdf",
            Self::Zip => "zip",
            Self::Sqlite => "sqlite",
            Self::PropertyList => "plist",
        }
    }

    /// Only where the content type alone settles it.
    pub fn category(self) -> Category {
        match self {
            Self::Jpeg | Self::Png | Self::Gif | Self::Heic | Self::Webp => Category::Photos,
            Self::QuickTime | Self::Mp4 => Category::Videos,
            Self::Pdf => Category::Documents,
            _ => Category::Other,
        }
    }
}

pub(crate) fn sniff(head: &[u8]) -> Option<FileKind> {
    use FileKind::*;
    let at = |i: usize, s: &[u8]| head.get(i..).is_some_and(|h| h.starts_with(s));
    Some(if at(0, b"\xff\xd8\xff") {
        Jpeg
    } else if at(0, b"\x89PNG\r\n\x1a\n") {
        Png
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        Gif
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        Webp
    } else if at(4, b"ftyp") {
        match head.get(8..12)? {
            b"heic" | b"heix" | b"hevc" | b"mif1" | b"msf1" | b"heif" => Heic,
            b"qt  " => QuickTime,
            b"M4A " | b"M4B " => M4a,
            _ => Mp4,
        }
    } else if at(4, b"wide") || at(4, b"moov") {
        QuickTime
    } else if at(0, b"#!AMR") {
        Amr
    } else if at(0, b"caff") {
        Caf
    } else if at(0, b"%PDF-") {
        Pdf
    } else if at(0, b"PK\x03\x04") {
        Zip
    } else if at(0, b"SQLite format 3\0") {
        Sqlite
    } else if at(0, b"bplist0")
        || (at(0, b"<?xml") && head.windows(6).any(|w| w == b"<plist" || w == b"PLIST "))
    {
        PropertyList
    } else {
        return None;
    })
}
