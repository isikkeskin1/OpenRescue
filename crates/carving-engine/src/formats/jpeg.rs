use super::Found;
use crate::Kind;
use crate::reader::Reader;
use rescue_core::Confidence;

#[derive(Default)]
struct Seen {
    frame: bool,
    tables: bool,
    lossless: bool,
    /// Offset, from the start, where the first scan's data begins.
    data: Option<u64>,
}

pub(super) fn parse(r: &mut Reader, start: u64) -> Option<Found> {
    let mut seen = Seen::default();
    let mut pos = start + 2;
    if walk(r, start, &mut pos, &mut seen) {
        return Some(
            Found::whole(Kind::Jpeg, pos - start, Confidence::High)
                .note("Markers and segments were checked; the picture data was not decoded."),
        );
    }
    let header = seen.data?;
    // Without any picture data there is nothing worth recovering.
    (pos - start > header).then(|| Found::cut(Kind::Jpeg, pos - start, header))
}

/// Advances `pos` through the file. True once the end marker is reached.
fn walk(r: &mut Reader, start: u64, pos: &mut u64, seen: &mut Seen) -> bool {
    loop {
        let Some([0xff, code]) = r.array::<2>(*pos) else {
            return false;
        };
        match code {
            // Fill byte before a marker.
            0xff => {
                *pos += 1;
                continue;
            }
            0xd9 if seen.data.is_some() => {
                *pos += 2;
                return true;
            }
            0xc0..=0xc7 | 0xc9..=0xcf | 0xda..=0xdd | 0xe0..=0xfe => {}
            _ => return false,
        }
        let Some(len) = r.be16(*pos + 2) else {
            return false;
        };
        if len < 2 {
            return false;
        }
        let end = *pos + 2 + u64::from(len);
        if end > r.len {
            *pos = r.len;
            return false;
        }
        match code {
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                let Some(h) = r.array::<6>(*pos + 4) else {
                    return false;
                };
                let width = u16::from_be_bytes([h[3], h[4]]);
                let components = u16::from(h[5]);
                if !matches!(h[0], 2..=16)
                    || width == 0
                    || !(1..=4).contains(&components)
                    || len != 8 + 3 * components
                {
                    return false;
                }
                seen.frame = true;
                seen.lossless = matches!(code, 0xc3 | 0xc7 | 0xcb | 0xcf);
            }
            0xdb => seen.tables = true,
            0xda => {
                let Some(n) = r.u8(*pos + 4) else {
                    return false;
                };
                if !seen.frame
                    || !(seen.tables || seen.lossless)
                    || !(1..=4).contains(&n)
                    || len != 6 + 2 * u16::from(n)
                {
                    return false;
                }
                seen.data.get_or_insert(end - start);
                *pos = end;
                if !entropy(r, pos) {
                    return false;
                }
                continue;
            }
            _ => {}
        }
        *pos = end;
    }
}

/// Skips compressed picture data, leaving `pos` on the next real marker.
fn entropy(r: &mut Reader, pos: &mut u64) -> bool {
    loop {
        let at = match r.next_byte(*pos, 0xff) {
            Ok(at) => at,
            Err(stopped) => {
                *pos = stopped;
                return false;
            }
        };
        match r.u8(at + 1) {
            Some(0x00 | 0xd0..=0xd7) => *pos = at + 2,
            Some(0xff) => *pos = at + 1,
            // A new picture starting here means this one was cut off.
            Some(0xd8) => {
                *pos = at;
                return false;
            }
            Some(_) => {
                *pos = at;
                return true;
            }
            None => {
                *pos = (at + 1).min(r.len);
                return false;
            }
        }
    }
}
