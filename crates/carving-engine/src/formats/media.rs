//! RIFF containers (WAV, AVI, WebP) and MP3.

use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::{Confidence, Integrity};

pub(super) fn riff(r: &mut Reader, start: u64) -> Option<Found> {
    let head = r.array::<12>(start)?;
    let size = u64::from(u32::from_le_bytes(head[4..8].try_into().ok()?));
    let kind = match &head[8..12] {
        b"WAVE" => Kind::Wav,
        b"AVI " => Kind::Avi,
        b"WEBP" => Kind::Webp,
        _ => return None,
    };
    let end = start + 8 + size;
    let mut pos = start + 12;
    // The first required chunk, then the one that carries the content.
    let (mut described, mut content) = (false, false);
    let mut intact = true;
    while pos < end {
        let Some(chunk) = r.array::<8>(pos) else {
            intact = false;
            break;
        };
        let tag = &chunk[..4];
        let n = u64::from(u32::from_le_bytes(chunk[4..].try_into().ok()?));
        if !tag.iter().all(|b| (0x20..0x7f).contains(b)) || pos + 8 + n > end {
            intact = false;
            break;
        }
        let list = (tag == b"LIST").then(|| r.array::<4>(pos + 8)).flatten();
        match kind {
            Kind::Wav => {
                if tag == b"fmt " {
                    let channels = r.le16(pos + 10)?;
                    described = n >= 16 && (1..=64).contains(&channels) && r.le32(pos + 12)? > 0;
                }
                content |= tag == b"data";
            }
            Kind::Avi => {
                described |= list == Some(*b"hdrl");
                content |= list == Some(*b"movi");
            }
            _ => {
                if matches!(tag, b"VP8 " | b"VP8L" | b"VP8X") {
                    described = true;
                }
                content |= matches!(tag, b"VP8 " | b"VP8L" | b"ANMF");
            }
        }
        if pos + 8 + n > r.len {
            intact = false;
            break;
        }
        pos += 8 + n + (n & 1);
    }
    if !described {
        return None;
    }
    if !intact || !content || end > r.len {
        let len = end.min(r.len) - start;
        return Some(Found::cut(kind, len, pos.min(end).min(r.len) - start));
    }
    let mut end = end + (size & 1).min(r.len - end);
    // Large AVI files continue in further RIFF blocks.
    while let Some(next) = (kind == Kind::Avi).then(|| r.array::<12>(end)).flatten() {
        let n = u64::from(u32::from_le_bytes(next[4..8].try_into().ok()?));
        if &next[..4] != b"RIFF" || &next[8..] != b"AVIX" || end + 8 + n > r.len {
            break;
        }
        end += 8 + n + (n & 1);
    }
    Some(
        Found::whole(kind, end.min(r.len) - start, Confidence::Medium)
            .note("Chunk layout was checked; the media data has no checksum."),
    )
}

/// Length of a layer III frame, and the properties that stay constant.
fn frame(h: [u8; 4]) -> Option<(u64, u8)> {
    const V1: [u32; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let version = (h[1] >> 3) & 3;
    let rate_index = usize::from((h[2] >> 2) & 3);
    let bitrate_index = usize::from(h[2] >> 4);
    if h[0] != 0xff || h[1] & 0xe0 != 0xe0 || version == 1 || (h[1] >> 1) & 3 != 1 || h[3] & 3 == 2
    {
        return None;
    }
    let (table, divisor, factor) = match version {
        3 => (&V1, 1, 144_000),
        2 => (&V2, 2, 72_000),
        _ => (&V2, 4, 72_000),
    };
    let rate = [44_100u32, 48_000, 32_000].get(rate_index)? / divisor;
    let bitrate = *table.get(bitrate_index.checked_sub(1)?)?;
    let len = factor * bitrate / rate + u32::from((h[2] >> 1) & 1);
    Some((u64::from(len), (version << 2) | rate_index as u8))
}

pub(super) fn mp3(r: &mut Reader, start: u64) -> Option<Found> {
    let head = r.array::<10>(start)?;
    let mut pos = start;
    let tagged = &head[..3] == b"ID3";
    if tagged {
        if !(2..=4).contains(&head[3]) || head[4] == 0xff || head[6..].iter().any(|&b| b >= 0x80) {
            return None;
        }
        let size = head[6..].iter().fold(0u64, |n, &b| (n << 7) | u64::from(b));
        pos += 10 + size + if head[5] & 0x10 != 0 { 10 } else { 0 };
        let mut padding = 0;
        while padding < 4096 && r.u8(pos) == Some(0) {
            pos += 1;
            padding += 1;
        }
    }
    let (mut frames, mut stream, mut cut) = (0u32, None, false);
    while let Some(h) = r.array::<4>(pos) {
        let Some((len, id)) = frame(h) else {
            break;
        };
        if *stream.get_or_insert(id) != id {
            break;
        }
        if pos + len > r.len {
            pos = r.len;
            cut = true;
            break;
        }
        pos += len;
        frames += 1;
    }
    // Two sync bytes are weak evidence, so an untagged stream needs a long run.
    if frames < if tagged { 4 } else { 32 } {
        return None;
    }
    if r.array::<3>(pos) == Some(*b"TAG") && pos + 128 <= r.len {
        pos += 128;
    }
    let len = pos - start;
    if cut {
        return Some(Found::cut(Kind::Mp3, len, len));
    }
    Some(Found {
        integrity: Integrity::Unchecked,
        ..Found::whole(Kind::Mp3, len, Confidence::Medium)
            .note("MP3 does not record its length, so a shortened file cannot be detected.")
    })
}
