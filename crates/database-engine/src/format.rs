//! Byte-level pieces of the SQLite format. Nothing here trusts its input.

use crate::{Encoding, Value};

pub fn be16(b: &[u8], at: usize) -> Option<usize> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_be_bytes([s[0], s[1]])))
}

pub fn be32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

pub fn varint(b: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for i in 0..9 {
        let x = *b.get(at.checked_add(i)?)?;
        if i == 8 {
            return Some((v << 8 | u64::from(x), 9));
        }
        v = v << 7 | u64::from(x & 0x7f);
        if x < 0x80 {
            return Some((v, i + 1));
        }
    }
    None
}

pub fn varint_len(v: u64) -> usize {
    (1..9).find(|n| v >> (7 * n) == 0).unwrap_or(9)
}

/// SQLite always writes the shortest form, so a longer one marks a false hit.
pub fn canonical(b: &[u8], at: usize) -> Option<(u64, usize)> {
    varint(b, at).filter(|&(v, n)| varint_len(v) == n)
}

pub fn serial_len(t: u64) -> Option<u64> {
    Some(match t {
        0 | 8 | 9 => 0,
        1..=4 => t,
        5 => 6,
        6 | 7 => 8,
        10 | 11 => return None,
        _ => (t - 12) / 2,
    })
}

#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub page: usize,
    pub usable: usize,
    pub encoding: Encoding,
    /// Schema format 4 stores 0 and 1 in the serial type itself.
    pub compact_bools: bool,
}

impl Geometry {
    /// Bytes of a payload kept on the b-tree page, and whether it overflows.
    pub fn local(&self, payload: u64, table_leaf: bool) -> (usize, bool) {
        let u = self.usable as u64;
        let x = if table_leaf {
            u - 35
        } else {
            (u - 12) * 64 / 255 - 23
        };
        if payload <= x {
            return (payload as usize, false);
        }
        let m = (u - 12) * 32 / 255 - 23;
        let k = m + (payload - m) % (u - 4);
        (if k <= x { k } else { m } as usize, true)
    }
}

pub const INDEX_INTERIOR: u8 = 2;
pub const TABLE_INTERIOR: u8 = 5;
pub const INDEX_LEAF: u8 = 10;
pub const TABLE_LEAF: u8 = 13;

#[derive(Debug, Clone, Copy)]
pub struct PageHeader {
    pub kind: u8,
    pub cells: usize,
    pub first_free: usize,
    pub content: usize,
    pub right: u32,
    pub pointers: usize,
}

impl PageHeader {
    pub fn parse(img: &[u8], page: u32, usable: usize) -> Option<Self> {
        let at = if page == 1 { 100 } else { 0 };
        let kind = *img.get(at)?;
        let interior = match kind {
            INDEX_INTERIOR | TABLE_INTERIOR => true,
            INDEX_LEAF | TABLE_LEAF => false,
            _ => return None,
        };
        let content = match be16(img, at + 5)? {
            0 => 65536,
            n => n,
        };
        let h = Self {
            kind,
            first_free: be16(img, at + 1)?,
            cells: be16(img, at + 3)?,
            content,
            right: if interior { be32(img, at + 8)? } else { 0 },
            pointers: at + if interior { 12 } else { 8 },
        };
        (h.pointers_end() <= content && content <= usable).then_some(h)
    }

    pub fn pointers_end(&self) -> usize {
        self.pointers + 2 * self.cells
    }

    pub fn is_index(&self) -> bool {
        matches!(self.kind, INDEX_INTERIOR | INDEX_LEAF)
    }

    pub fn is_interior(&self) -> bool {
        matches!(self.kind, INDEX_INTERIOR | TABLE_INTERIOR)
    }

    /// The chain is stored in ascending order, so requiring that also rules
    /// out cycles.
    pub fn freeblocks(&self, img: &[u8], usable: usize) -> (Vec<(usize, usize)>, bool) {
        let mut out = Vec::new();
        let mut at = self.first_free;
        let mut floor = self.content;
        while at != 0 {
            let (Some(next), Some(size)) = (be16(img, at), be16(img, at + 2)) else {
                return (out, false);
            };
            if at < floor || size < 4 || at + size > usable {
                return (out, false);
            }
            out.push((at, at + size));
            floor = at + size;
            at = next;
        }
        (out, true)
    }
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub start: usize,
    pub end: usize,
    pub payload_at: usize,
    pub local: usize,
    pub payload: u64,
    pub rowid: Option<i64>,
    pub overflow: Option<u32>,
}

/// Reads a cell that carries a payload. `at` is after any left-child pointer.
pub fn cell(img: &[u8], at: usize, limit: usize, table: bool, g: &Geometry) -> Option<Cell> {
    let (payload, n) = varint(img, at)?;
    let mut p = at + n;
    let mut rowid = None;
    if table {
        let (r, n) = varint(img, p)?;
        rowid = Some(r as i64);
        p += n;
    }
    let (local, spills) = g.local(payload, table);
    let mut end = p.checked_add(local)?;
    let mut overflow = None;
    if spills {
        overflow = Some(be32(img, end)?);
        end += 4;
    }
    // A cell never takes less than four bytes, so that a freeblock fits.
    end = end.max(at + 4);
    (end <= limit && end <= img.len()).then_some(Cell {
        start: at,
        end,
        payload_at: p,
        local,
        payload,
        rowid,
        overflow,
    })
}

/// Record header: serial types and header length.
pub fn record_header(b: &[u8]) -> Option<(Vec<u64>, usize)> {
    let (len, n) = varint(b, 0)?;
    let len = usize::try_from(len).ok()?;
    if len < n || len > b.len() {
        return None;
    }
    let mut at = n;
    let mut out = Vec::new();
    while at < len {
        let (t, n) = varint(b, at)?;
        serial_len(t)?;
        at += n;
        out.push(t);
        if out.len() > 32_767 {
            return None;
        }
    }
    (at == len).then_some((out, len))
}

#[derive(Debug, Default)]
pub struct Decoded {
    pub values: Vec<Value>,
    /// Positions cut short or holding text that is not valid in the encoding.
    pub uncertain: Vec<usize>,
    /// Something SQLite itself would not have written.
    pub irregular: bool,
    pub cut_short: bool,
}

/// Decodes a record body that may end early.
pub fn decode(serials: &[u64], body: &[u8], g: &Geometry) -> Option<Decoded> {
    let mut out = Decoded::default();
    let mut at = 0usize;
    for (i, &t) in serials.iter().enumerate() {
        let len = usize::try_from(serial_len(t)?).ok()?;
        let end = at.checked_add(len)?;
        let have = &body[at.min(body.len())..end.min(body.len())];
        let whole = have.len() == len;
        if !whole {
            out.uncertain.push(i);
            out.cut_short = true;
        }
        out.values.push(match t {
            0 => Value::Null,
            8 | 9 => {
                out.irregular |= !g.compact_bools;
                Value::Int(t as i64 - 8)
            }
            1..=6 if whole => {
                let neg = have[0] & 0x80 != 0;
                let v = have
                    .iter()
                    .fold(if neg { -1i64 } else { 0 }, |v, b| v << 8 | i64::from(*b));
                out.irregular |= int_len(v) != len || g.compact_bools && (v == 0 || v == 1);
                Value::Int(v)
            }
            7 if whole => {
                let v = f64::from_bits(have.iter().fold(0, |v, b| v << 8 | u64::from(*b)));
                out.irregular |= v.is_nan();
                Value::Real(v)
            }
            1..=7 => Value::Null,
            _ if t % 2 == 0 => Value::Blob(have.to_vec()),
            _ => {
                let (s, ok) = text(have, g.encoding);
                if !ok {
                    out.irregular = true;
                    if whole {
                        out.uncertain.push(i);
                    }
                }
                Value::Text(s)
            }
        });
        at = end;
    }
    Some(out)
}

/// Control characters in recovered text usually mean something overwrote it.
pub fn has_control(v: &Value) -> bool {
    matches!(v, Value::Text(s) if s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
}

fn int_len(v: i64) -> usize {
    [1usize, 2, 3, 4, 6]
        .into_iter()
        .find(|n| {
            let top = v >> (8 * n - 1);
            top == 0 || top == -1
        })
        .unwrap_or(8)
}

fn text(b: &[u8], e: Encoding) -> (String, bool) {
    if e == Encoding::Utf8 {
        return match std::str::from_utf8(b) {
            Ok(s) => (s.to_string(), true),
            Err(_) => (String::from_utf8_lossy(b).into_owned(), false),
        };
    }
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| match e {
            Encoding::Utf16Be => u16::from_be_bytes(*c),
            _ => u16::from_le_bytes(*c),
        })
        .collect();
    match String::from_utf16(&units) {
        Ok(s) => (s, b.len().is_multiple_of(2)),
        Err(_) => (String::from_utf16_lossy(&units), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn varints_match_documented_boundaries() {
        assert_eq!(varint(&[0x7f], 0), Some((127, 1)));
        assert_eq!(varint(&[0x81, 0], 0), Some((128, 2)));
        assert_eq!(varint(&[0xff; 9], 0), Some((u64::MAX, 9)));
        assert_eq!(varint(&[0xff; 8], 0), None);
        assert_eq!(canonical(&[0x80, 1], 0), None);
        assert_eq!(varint_len(u64::MAX), 9);
        assert_eq!(varint_len(1 << 56), 9);
        assert_eq!(varint_len((1 << 56) - 1), 8);
    }

    #[test]
    fn integers_use_the_shortest_width() {
        for (v, n) in [
            (127, 1),
            (128, 2),
            (-128, 1),
            (-129, 2),
            (32768, 3),
            (1 << 23, 4),
            (1 << 31, 6),
            (1 << 47, 8),
            (i64::MIN, 8),
        ] {
            assert_eq!(int_len(v), n, "{v}");
        }
    }

    proptest! {
        #[test]
        fn arbitrary_records_never_panic(b in prop::collection::vec(any::<u8>(), 0..200)) {
            let g = Geometry { page: 512, usable: 512, encoding: Encoding::Utf16Le, compact_bools: true };
            if let Some((s, n)) = record_header(&b) {
                let _ = decode(&s, &b[n..], &g);
            }
            let _ = cell(&b, 0, b.len(), true, &g);
            if let Some(h) = PageHeader::parse(&b, 2, b.len()) {
                let _ = h.freeblocks(&b, b.len());
            }
        }
    }
}
