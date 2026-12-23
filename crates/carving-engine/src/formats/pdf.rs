use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::Confidence;

const MAX: u64 = 1 << 30;
/// Longest run without an object end that still counts as the same file.
const GAP: u64 = 1 << 20;

pub(super) fn parse(r: &mut Reader, start: u64) -> Option<Found> {
    let h = r.array::<9>(start)?;
    if !matches!(h[5], b'1' | b'2')
        || h[6] != b'.'
        || !h[7].is_ascii_digit()
        || !h[8].is_ascii_whitespace() && h[8] != b'%'
    {
        return None;
    }
    let mut at = start + 9;
    let mut end = None;
    while let Some(eof) = r.find(at, b"%%EOF") {
        if eof - start > MAX {
            break;
        }
        at = eof + 5;
        if !xref_is_ours(r, start, eof) {
            continue;
        }
        let mut stop = eof + 5;
        if r.u8(stop) == Some(b'\r') {
            stop += 1;
        }
        if r.u8(stop) == Some(b'\n') {
            stop += 1;
        }
        end = Some(stop);
        // An incremental update appends further objects after the marker.
        if !continues(r, stop) {
            break;
        }
    }
    if let Some(end) = end {
        return Some(Found::whole(Kind::Pdf, end - start, Confidence::High));
    }
    // No trailer: keep the run of complete objects, stopping before the next PDF.
    let limit = r.find(start + 5, b"%PDF-").unwrap_or(r.len);
    let mut last = None;
    let mut at = start + 9;
    while let Some(obj) = r.find(at, b"endobj") {
        if obj >= limit || obj - at > GAP || obj - start > MAX {
            break;
        }
        at = obj + 6;
        last = Some(at);
    }
    let len = last? - start;
    Some(Found::cut(Kind::Pdf, len, len))
}

/// The trailer before `eof` must point at a cross-reference section of this
/// file, which rules out another file's end marker.
fn xref_is_ours(r: &mut Reader, start: u64, eof: u64) -> bool {
    let from = eof.saturating_sub(64).max(start);
    let Some(tail) = r.get(from, (eof - from) as usize) else {
        return false;
    };
    let Some(word) = tail.windows(9).rposition(|w| w == b"startxref") else {
        return false;
    };
    let Ok(digits) = std::str::from_utf8(&tail[word + 9..]) else {
        return false;
    };
    let Ok(offset) = digits.trim().parse::<u64>() else {
        return false;
    };
    offset > 0 && offset < eof - start && section_at(r, start + offset)
}

/// Is there an `xref` table or an object header here?
fn section_at(r: &mut Reader, at: u64) -> bool {
    let n = r.len.saturating_sub(at).min(32) as usize;
    let Some(bytes) = r.get(at, n) else {
        return false;
    };
    let text = bytes.trim_ascii_start();
    if text.starts_with(b"xref") {
        return true;
    }
    let mut words = text
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty());
    let number = |w: Option<&[u8]>| w.is_some_and(|w| w.iter().all(u8::is_ascii_digit));
    number(words.next())
        && number(words.next())
        && words.next().is_some_and(|w| w.starts_with(b"obj"))
}

fn continues(r: &mut Reader, mut at: u64) -> bool {
    for _ in 0..32 {
        match r.u8(at) {
            Some(b) if b.is_ascii_whitespace() => at += 1,
            _ => break,
        }
    }
    section_at(r, at)
}
