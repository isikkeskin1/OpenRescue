//! ISO base media: MP4, MOV, M4A, HEIC.

use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::Confidence;

const TOP_LEVEL: [&[u8; 4]; 18] = [
    b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"meta", b"mfra", b"moof", b"pdin",
    b"udta", b"styp", b"sidx", b"ssix", b"prft", b"emsg", b"pnot", b"PICT",
];

/// (header length, total length, type) of the box at `pos`.
fn header(r: &mut Reader, pos: u64) -> Option<(u64, u64, [u8; 4])> {
    let h = r.array::<8>(pos)?;
    let tag = [h[4], h[5], h[6], h[7]];
    match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
        1 => {
            let size = r.be64(pos + 8)?;
            (size >= 16).then_some((16, size, tag))
        }
        size if size >= 8 => Some((8, u64::from(size), tag)),
        _ => None,
    }
}

/// True if boxes tile `from..to` exactly and one of them is `wanted`.
fn contains(r: &mut Reader, from: u64, to: u64, wanted: &[u8; 4]) -> bool {
    let mut pos = from;
    let mut seen = false;
    while pos < to {
        match header(r, pos) {
            Some((_, size, tag)) if size <= to - pos => {
                seen |= &tag == wanted;
                pos += size;
            }
            _ => return false,
        }
    }
    seen
}

pub(super) fn parse(r: &mut Reader, start: u64) -> Option<Found> {
    let ftyp = u64::from(r.be32(start)?);
    let brand = r.array::<4>(start + 8)?;
    if !(12..=4096).contains(&ftyp)
        || !ftyp.is_multiple_of(4)
        || !brand.iter().all(|b| (0x20..0x7f).contains(b))
    {
        return None;
    }
    let kind = match &brand {
        b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1" | b"avif" => Kind::Heic,
        b"qt  " => Kind::Mov,
        b"M4A " | b"M4B " => Kind::M4a,
        _ => Kind::Mp4,
    };
    let mut pos = start + ftyp;
    if pos > r.len {
        return None;
    }
    let (mut index, mut data, mut truncated) = (false, false, false);
    let mut boxes = 0u32;
    while let Some((head, size, tag)) = header(r, pos) {
        if !TOP_LEVEL.contains(&&tag) {
            break;
        }
        boxes += 1;
        if size > r.len - pos {
            truncated = true;
            data |= &tag == b"mdat";
            break;
        }
        let end = pos + size;
        match &tag {
            b"moov" => index |= contains(r, pos + head, end, b"mvhd"),
            // `meta` carries four bytes of version and flags before its boxes.
            b"meta" if size >= head + 4 => index |= contains(r, pos + head + 4, end, b"hdlr"),
            b"mdat" => data = true,
            _ => {}
        }
        pos = end;
    }
    if boxes == 0 {
        return None;
    }
    let verified = pos - start;
    if truncated {
        return Some(Found::cut(kind, r.len - start, verified));
    }
    if index && data {
        Some(
            Found::whole(kind, verified, Confidence::Medium)
                .note("Box layout was checked; the media data has no checksum."),
        )
    } else {
        (index || data).then(|| Found::cut(kind, verified, verified))
    }
}
