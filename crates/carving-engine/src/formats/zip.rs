use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::{Confidence, Integrity};

const MAX: u64 = 1 << 36;

pub(super) fn parse(r: &mut Reader, start: u64) -> Option<Found> {
    let h = r.array::<30>(start)?;
    let version = u16::from_le_bytes([h[4], h[5]]);
    let method = u16::from_le_bytes([h[8], h[9]]);
    let name = u16::from_le_bytes([h[26], h[27]]);
    if version > 63
        || !matches!(method, 0 | 8 | 9 | 12 | 14 | 93 | 95 | 98 | 99)
        || !(1..=4096).contains(&name)
    {
        return None;
    }
    let mut at = start + 30;
    while let Some(eocd) = r.find(at, b"PK\x05\x06") {
        if eocd - start > MAX {
            break;
        }
        if let Some(dir) = directory(r, start, eocd) {
            return Some(check(r, start, dir));
        }
        // Belongs to an archive stored inside this one, or to another file.
        at = eocd + 4;
    }
    truncated(r, start)
}

struct Directory {
    at: u64,
    size: u64,
    entries: u64,
    end: u64,
}

/// Accepts an end record only if its offsets are consistent with `start`.
fn directory(r: &mut Reader, start: u64, eocd: u64) -> Option<Directory> {
    let h = r.array::<22>(eocd)?;
    let mut entries = u64::from(u16::from_le_bytes([h[10], h[11]]));
    let mut size = u64::from(u32::from_le_bytes([h[12], h[13], h[14], h[15]]));
    let mut offset = u64::from(u32::from_le_bytes([h[16], h[17], h[18], h[19]]));
    let comment = u64::from(u16::from_le_bytes([h[20], h[21]]));
    let mut directory_end = eocd;
    if entries == 0xffff || size == 0xffff_ffff || offset == 0xffff_ffff {
        let locator = eocd.checked_sub(20)?;
        if r.array::<4>(locator)? != *b"PK\x06\x07" {
            return None;
        }
        directory_end = start.checked_add(r.le64(locator + 8)?)?;
        if r.array::<4>(directory_end)? != *b"PK\x06\x06" {
            return None;
        }
        entries = r.le64(directory_end + 32)?;
        size = r.le64(directory_end + 40)?;
        offset = r.le64(directory_end + 48)?;
    }
    let at = start.checked_add(offset)?;
    let end = eocd + 22 + comment;
    (at.checked_add(size) == Some(directory_end) && end <= r.len && entries <= size / 46).then_some(
        Directory {
            at,
            size,
            entries,
            end,
        },
    )
}

#[derive(Default)]
struct Contents {
    word: bool,
    excel: bool,
    slides: bool,
    types: bool,
    compressed: bool,
    damaged: bool,
}

fn check(r: &mut Reader, start: u64, dir: Directory) -> Found {
    let mut c = Contents::default();
    if entries(r, start, &dir, &mut c).is_none() {
        c.damaged = true;
    }
    let kind = match (c.types, c.word, c.excel, c.slides) {
        (true, true, ..) => Kind::Docx,
        (true, _, true, _) => Kind::Xlsx,
        (true, _, _, true) => Kind::Pptx,
        _ => Kind::Zip,
    };
    let len = dir.end - start;
    let found = Found::whole(kind, len);
    if c.damaged {
        Found {
            integrity: Integrity::Corrupt,
            confidence: Confidence::Low,
            ..found
        }
        .note("The archive index is present but some entries do not match it.")
    } else if c.compressed {
        found.note("Entry layout was checked; compressed entries were not unpacked.")
    } else {
        found
            .proven(Confidence::High)
            .note("The checksum of every stored entry matches.")
    }
}

fn entries(r: &mut Reader, start: u64, dir: &Directory, c: &mut Contents) -> Option<()> {
    let mut pos = dir.at;
    // Entries cannot overlap, so together they are no longer than the archive.
    let mut room = dir.at - start;
    let stop = dir.at + dir.size;
    for _ in 0..dir.entries {
        let h = r.array::<46>(pos)?;
        if h[..4] != *b"PK\x01\x02" {
            return None;
        }
        let le16 = |i: usize| u64::from(u16::from_le_bytes([h[i], h[i + 1]]));
        let le32 = |i: usize| u64::from(u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]));
        let (flags, method, crc) = (le16(8), le16(10), le32(16));
        let (mut packed, plain) = (le32(20), le32(24));
        let (name_len, extra_len, comment_len) = (le16(28), le16(30), le16(32));
        let mut local = le32(42);
        let name = r.get(pos + 46, name_len as usize)?;
        c.word |= name == b"word/document.xml";
        c.excel |= name == b"xl/workbook.xml";
        c.slides |= name == b"ppt/presentation.xml";
        c.types |= name == b"[Content_Types].xml";
        if packed == 0xffff_ffff || local == 0xffff_ffff {
            let extra = r.get(pos + 46 + name_len, extra_len as usize)?;
            (packed, local) = zip64(extra, plain, packed, local)?;
        }
        pos += 46 + name_len + extra_len + comment_len;
        if pos > stop {
            return None;
        }
        let at = start.checked_add(local)?;
        let l = r.array::<30>(at)?;
        if l[..4] != *b"PK\x03\x04" {
            return None;
        }
        let data = at
            + 30
            + u64::from(u16::from_le_bytes([l[26], l[27]]))
            + u64::from(u16::from_le_bytes([l[28], l[29]]));
        if data.checked_add(packed)? > dir.at {
            return None;
        }
        room = room.checked_sub(packed)?;
        if method == 0 && flags & 1 == 0 {
            let mut hash = crc32fast::Hasher::new();
            r.stream(data, packed, |b| hash.update(b))?;
            c.damaged |= u64::from(hash.finalize()) != crc;
        } else {
            c.compressed = true;
        }
    }
    (pos == stop).then_some(())
}

/// The zip64 extra field lists only the values that overflowed, in order.
fn zip64(mut extra: &[u8], plain: u64, mut packed: u64, mut local: u64) -> Option<(u64, u64)> {
    while extra.len() >= 4 {
        let id = u16::from_le_bytes([extra[0], extra[1]]);
        let n = usize::from(u16::from_le_bytes([extra[2], extra[3]]));
        let mut body = extra.get(4..4 + n)?;
        if id == 1 {
            let mut take = || {
                let value = u64::from_le_bytes(body.get(..8)?.try_into().ok()?);
                body = &body[8..];
                Some(value)
            };
            if plain == 0xffff_ffff {
                take()?;
            }
            if packed == 0xffff_ffff {
                packed = take()?;
            }
            if local == 0xffff_ffff {
                local = take()?;
            }
            return Some((packed, local));
        }
        extra = &extra[4 + n..];
    }
    None
}

/// Without an end record, keep the leading entries whose sizes are declared.
fn truncated(r: &mut Reader, start: u64) -> Option<Found> {
    let mut pos = start;
    while let Some(h) = r.array::<30>(pos) {
        let packed = u32::from_le_bytes([h[18], h[19], h[20], h[21]]);
        // Bit 3: sizes follow the data, so the entry cannot be measured.
        if h[..4] != *b"PK\x03\x04" || h[6] & 8 != 0 || packed == u32::MAX {
            break;
        }
        let end = pos
            + 30
            + u64::from(u16::from_le_bytes([h[26], h[27]]))
            + u64::from(u16::from_le_bytes([h[28], h[29]]))
            + u64::from(packed);
        if end > r.len {
            break;
        }
        pos = end;
    }
    let len = pos - start;
    (len > 0).then(|| Found::cut(Kind::Zip, len, len).note("The archive index is missing."))
}
