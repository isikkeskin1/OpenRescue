//! PNG, GIF and BMP.

use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::{Confidence, Integrity};

pub(super) fn png(r: &mut Reader, start: u64) -> Option<Found> {
    let ihdr = r.array::<25>(start + 8)?;
    let width = u32::from_be_bytes(ihdr[8..12].try_into().ok()?);
    let height = u32::from_be_bytes(ihdr[12..16].try_into().ok()?);
    if ihdr[..8] != *b"\0\0\0\x0dIHDR"
        || width == 0
        || height == 0
        || !matches!(ihdr[16], 1 | 2 | 4 | 8 | 16)
        || !matches!(ihdr[17], 0 | 2 | 3 | 4 | 6)
        || crc32fast::hash(&ihdr[4..21]).to_be_bytes() != ihdr[21..25]
    {
        return None;
    }
    let mut pos = start + 33;
    let mut has_data = false;
    let mut first_bad = None;
    while let Some(head) = r.array::<8>(pos) {
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let tag = &head[4..8];
        if size > i32::MAX as u32 || !tag.iter().all(u8::is_ascii_alphabetic) {
            break;
        }
        has_data |= tag == b"IDAT";
        let end = pos + 12 + u64::from(size);
        if end > r.len {
            pos = r.len;
            break;
        }
        let mut crc = crc32fast::Hasher::new();
        crc.update(tag);
        if r.stream(pos + 8, u64::from(size), |b| crc.update(b))
            .is_none()
        {
            break;
        }
        if r.be32(end - 4) != Some(crc.finalize()) {
            first_bad.get_or_insert(pos - start);
        }
        pos = end;
        if tag == b"IEND" {
            if size != 0 || !has_data {
                return None;
            }
            let len = pos - start;
            return Some(match first_bad {
                None => Found::whole(Kind::Png, len)
                    .proven(Confidence::Verified)
                    .note("Every chunk checksum matches."),
                Some(skip) => Found {
                    integrity: Integrity::Corrupt,
                    ..Found::cut(Kind::Png, len, skip)
                }
                .note("A chunk checksum does not match."),
            });
        }
    }
    let len = pos - start;
    has_data.then(|| Found::cut(Kind::Png, len, first_bad.unwrap_or(len.min(33))))
}

pub(super) fn gif(r: &mut Reader, start: u64) -> Option<Found> {
    let head = r.array::<13>(start)?;
    if u16::from_le_bytes([head[6], head[7]]) == 0 || u16::from_le_bytes([head[8], head[9]]) == 0 {
        return None;
    }
    let mut pos = start + 13 + color_table(head[10]);
    let mut frames = 0u32;
    // End of the last complete block.
    let mut good = pos;
    loop {
        match r.u8(pos) {
            Some(0x3b) if frames > 0 => {
                return Some(Found::whole(Kind::Gif, pos + 1 - start));
            }
            Some(0x21) => {
                if !matches!(r.u8(pos + 1), Some(0x01 | 0xf9 | 0xfe | 0xff)) {
                    break;
                }
                pos += 2;
            }
            Some(0x2c) => {
                let Some(d) = r.array::<10>(pos) else {
                    break;
                };
                pos += 10 + color_table(d[9]);
                if !matches!(r.u8(pos), Some(1..=11)) {
                    break;
                }
                pos += 1;
                frames += 1;
            }
            _ => break,
        }
        if !sub_blocks(r, &mut pos) {
            break;
        }
        good = pos;
    }
    let len = pos.min(r.len) - start;
    (frames > 0).then(|| Found::cut(Kind::Gif, len, good - start))
}

fn color_table(flags: u8) -> u64 {
    if flags & 0x80 == 0 {
        0
    } else {
        3 << ((flags & 7) + 1)
    }
}

fn sub_blocks(r: &mut Reader, pos: &mut u64) -> bool {
    loop {
        match r.u8(*pos) {
            Some(0) => {
                *pos += 1;
                return true;
            }
            Some(n) if *pos + 1 + u64::from(n) <= r.len => *pos += 1 + u64::from(n),
            Some(_) => {
                // The block is declared to run past the end of the source.
                *pos = r.len;
                return false;
            }
            None => return false,
        }
    }
}

pub(super) fn bmp(r: &mut Reader, start: u64) -> Option<Found> {
    let size = u64::from(r.le32(start + 2)?);
    let reserved = r.le32(start + 6)?;
    let data = u64::from(r.le32(start + 10)?);
    let dib = r.le32(start + 14)?;
    let (width, height, planes, bits, compression) = match dib {
        12 => (
            i64::from(r.le16(start + 18)?),
            i64::from(r.le16(start + 20)?),
            r.le16(start + 22)?,
            r.le16(start + 24)?,
            0,
        ),
        40 | 52 | 56 | 64 | 108 | 124 => (
            i64::from(r.le32(start + 18)? as i32),
            i64::from(r.le32(start + 22)? as i32),
            r.le16(start + 26)?,
            r.le16(start + 28)?,
            r.le32(start + 30)?,
        ),
        _ => return None,
    };
    let height = height.unsigned_abs();
    if reserved != 0
        || planes != 1
        || !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32)
        || compression > 6
        || width <= 0
        || height == 0
        || data < 14 + u64::from(dib)
        || data >= size
    {
        return None;
    }
    if matches!(compression, 0 | 3) {
        let row = (width as u64 * u64::from(bits)).div_ceil(32) * 4;
        let pixels = row.checked_mul(height)?;
        // Room for a trailing colour profile and padding, but not much more.
        let least = data.checked_add(pixels)?;
        if size < least || size > least.saturating_add(1 << 20) {
            return None;
        }
    }
    if size > r.len - start {
        let len = r.len - start;
        return (len > data).then(|| Found::cut(Kind::Bmp, len, data));
    }
    Some(
        Found::whole(Kind::Bmp, size)
            .checked(data)
            .note("The length comes from the header; pixel data has no checksum."),
    )
}
