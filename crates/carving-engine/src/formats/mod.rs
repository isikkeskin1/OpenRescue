//! One parser per format. Each walks the format's structure from `start` and
//! reports how far it got; `None` means this is not a file.

mod bmff;
mod images;
mod jpeg;
mod media;
mod pdf;
mod sqlite;
mod zip;

use crate::Kind;
use crate::reader::Reader;
use rescue_core::{Confidence, Integrity};

pub(crate) struct Found {
    pub kind: Kind,
    pub len: u64,
    /// How much was verified. The scan resumes after it, so that files lying
    /// inside an unverified tail are still found.
    pub skip: u64,
    pub integrity: Integrity,
    pub confidence: Confidence,
    pub note: Option<&'static str>,
}

impl Found {
    /// Complete by its structure. Nothing has confirmed the content itself.
    fn whole(kind: Kind, len: u64) -> Self {
        Self {
            kind,
            len,
            skip: len,
            integrity: Integrity::Unchecked,
            confidence: Confidence::Medium,
            note: None,
        }
    }
    /// Checksums in the file match its content.
    fn proven(mut self, confidence: Confidence) -> Self {
        self.integrity = Integrity::Valid;
        self.confidence = confidence;
        self
    }
    /// Only the first `n` bytes were looked at, so search the rest as well.
    fn checked(mut self, n: u64) -> Self {
        self.skip = n.min(self.len);
        self
    }
    fn cut(kind: Kind, len: u64, skip: u64) -> Self {
        Self {
            kind,
            len,
            skip: skip.min(len),
            integrity: Integrity::Partial,
            confidence: Confidence::Low,
            note: None,
        }
    }
    fn note(mut self, note: &'static str) -> Self {
        self.note = Some(note);
        self
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Riff,
    Bmff,
    Pdf,
    Zip,
    Sqlite,
    Mp3,
}

pub(crate) fn identify(head: &[u8]) -> Option<Format> {
    Some(match head {
        [0xff, 0xd8, 0xff, ..] => Format::Jpeg,
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Format::Png,
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Format::Gif,
        [b'B', b'M', ..] => Format::Bmp,
        [b'R', b'I', b'F', b'F', ..] => Format::Riff,
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Format::Bmff,
        [b'%', b'P', b'D', b'F', b'-', ..] => Format::Pdf,
        [b'P', b'K', 3, 4, ..] => Format::Zip,
        _ if head.starts_with(b"SQLite format 3\0") => Format::Sqlite,
        [b'I', b'D', b'3', ..] => Format::Mp3,
        [0xff, b, ..] if b & 0xe6 == 0xe2 => Format::Mp3,
        _ => return None,
    })
}

pub(crate) fn parse(format: Format, r: &mut Reader, start: u64) -> Option<Found> {
    match format {
        Format::Jpeg => jpeg::parse(r, start),
        Format::Png => images::png(r, start),
        Format::Gif => images::gif(r, start),
        Format::Bmp => images::bmp(r, start),
        Format::Riff => media::riff(r, start),
        Format::Bmff => bmff::parse(r, start),
        Format::Pdf => pdf::parse(r, start),
        Format::Zip => zip::parse(r, start),
        Format::Sqlite => sqlite::parse(r, start),
        Format::Mp3 => media::mp3(r, start),
    }
}
