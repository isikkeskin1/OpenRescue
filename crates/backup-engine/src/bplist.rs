//! A lazy binary property list reader.
//!
//! Objects are looked up by index and never expanded, because a hostile
//! archive can reference one array many times at every level and grow
//! exponentially in a reader that builds a tree.

use plist::{Date, Dictionary, Value};
use std::time::{Duration, UNIX_EPOCH};

/// Seconds between 1970-01-01 and 2001-01-01, where Apple time starts.
pub(crate) const APPLE_EPOCH: i64 = 978_307_200;

const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Refs<'a> {
    raw: &'a [u8],
    size: usize,
}

impl<'a> Refs<'a> {
    pub fn len(&self) -> usize {
        self.raw.len() / self.size
    }
    pub fn get(&self, i: usize) -> Option<u64> {
        let at = i.checked_mul(self.size)?;
        self.raw.get(at..at.checked_add(self.size)?).map(be)
    }
    fn iter(self) -> impl Iterator<Item = u64> + 'a {
        self.raw.chunks_exact(self.size).map(be)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Obj<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    /// Seconds since 2001.
    Date(f64),
    Data(&'a [u8]),
    Ascii(&'a [u8]),
    Utf16(&'a [u8]),
    Uid(u64),
    Array(Refs<'a>),
    Dict(Refs<'a>, Refs<'a>),
}

impl<'a> Obj<'a> {
    pub fn int(self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(n),
            _ => None,
        }
    }
    pub fn uid(self) -> Option<u64> {
        match self {
            Self::Uid(n) => Some(n),
            _ => None,
        }
    }
    pub fn data(self) -> Option<&'a [u8]> {
        match self {
            Self::Data(d) => Some(d),
            _ => None,
        }
    }
}

pub(crate) struct Doc<'a> {
    data: &'a [u8],
    offsets: Refs<'a>,
    ref_size: usize,
    top: u64,
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, b| (n << 8) | u64::from(*b))
}

impl<'a> Doc<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if !data.starts_with(b"bplist00") {
            return None;
        }
        let trailer = data.get(data.len().checked_sub(32)?..)?;
        let (offset_size, ref_size) = (trailer[6] as usize, trailer[7] as usize);
        if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
            return None;
        }
        let count = usize::try_from(be(&trailer[8..16])).ok()?;
        let table = usize::try_from(be(&trailer[24..32])).ok()?;
        let end = table.checked_add(count.checked_mul(offset_size)?)?;
        if end > data.len() - 32 {
            return None;
        }
        Some(Self {
            data,
            offsets: Refs {
                raw: &data[table..end],
                size: offset_size,
            },
            ref_size,
            top: be(&trailer[16..24]),
        })
    }

    pub fn top(&self) -> Option<Obj<'a>> {
        self.get(self.top)
    }

    fn slice(&self, at: usize, len: usize) -> Option<&'a [u8]> {
        self.data.get(at..at.checked_add(len)?)
    }

    pub fn get(&self, index: u64) -> Option<Obj<'a>> {
        let at = usize::try_from(self.offsets.get(usize::try_from(index).ok()?)?).ok()?;
        let marker = *self.data.get(at)?;
        let (kind, low) = (marker >> 4, usize::from(marker & 15));
        let body = at + 1;
        let int_at = |at: usize, power: usize| -> Option<i64> {
            if power > 4 {
                return None;
            }
            let raw = self.slice(at, 1 << power)?;
            // 16-byte integers are used only for large unsigned 64-bit values.
            Some(be(&raw[raw.len().saturating_sub(8)..]) as i64)
        };
        let sized = |unit: usize| -> Option<&'a [u8]> {
            let (len, start) = if low < 15 {
                (low, body)
            } else {
                let m = *self.data.get(body)?;
                if m >> 4 != 1 {
                    return None;
                }
                let power = usize::from(m & 15);
                let n = usize::try_from(int_at(body + 1, power)?).ok()?;
                (n, body + 1 + (1 << power))
            };
            self.slice(start, len.checked_mul(unit)?)
        };
        let refs = |raw| Refs {
            raw,
            size: self.ref_size,
        };
        Some(match kind {
            0 => match low {
                0 => Obj::Null,
                8 => Obj::Bool(false),
                9 => Obj::Bool(true),
                _ => return None,
            },
            1 => Obj::Int(int_at(body, low)?),
            2 => Obj::Real(match low {
                2 => f32::from_be_bytes(self.slice(body, 4)?.try_into().ok()?).into(),
                3 => f64::from_be_bytes(self.slice(body, 8)?.try_into().ok()?),
                _ => return None,
            }),
            3 => Obj::Date(f64::from_be_bytes(self.slice(body, 8)?.try_into().ok()?)),
            4 => Obj::Data(sized(1)?),
            5 => Obj::Ascii(sized(1)?),
            6 => Obj::Utf16(sized(2)?),
            8 => Obj::Uid(be(self.slice(body, (low + 1).min(8))?)),
            10 | 12 => Obj::Array(refs(sized(self.ref_size)?)),
            13 => {
                let raw = sized(self.ref_size.checked_mul(2)?)?;
                let (keys, values) = raw.split_at(raw.len() / 2);
                Obj::Dict(refs(keys), refs(values))
            }
            _ => return None,
        })
    }

    /// Looks up an ASCII key. `None` if `dict` is not a dictionary.
    pub fn field(&self, dict: Obj<'a>, key: &str) -> Option<Obj<'a>> {
        let Obj::Dict(keys, values) = dict else {
            return None;
        };
        let i = (0..keys.len()).find(|&i| {
            matches!(keys.get(i).and_then(|k| self.get(k)),
                Some(Obj::Ascii(k)) if k == key.as_bytes())
        })?;
        self.get(values.get(i)?)
    }

    /// Builds a tree, spending at most `budget` units of objects and bytes.
    pub fn to_value(&self, budget: usize) -> Option<Value> {
        let mut left = budget;
        self.build(self.top()?, &mut left, 0)
    }

    fn build(&self, obj: Obj<'a>, left: &mut usize, depth: usize) -> Option<Value> {
        let cost = match obj {
            Obj::Data(d) | Obj::Ascii(d) | Obj::Utf16(d) => d.len(),
            _ => 0,
        };
        *left = left.checked_sub(cost + 1)?;
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match obj {
            // Property lists have no null value of their own.
            Obj::Null => Value::String(String::new()),
            Obj::Bool(b) => Value::Boolean(b),
            Obj::Int(n) => Value::Integer(n.into()),
            Obj::Real(n) => Value::Real(n),
            Obj::Date(s) => Value::Date(date(s)?),
            Obj::Data(d) => Value::Data(d.to_vec()),
            Obj::Ascii(_) | Obj::Utf16(_) => Value::String(text(obj)?),
            Obj::Uid(n) => Value::Uid(plist::Uid::new(n)),
            Obj::Array(items) => {
                let mut out = Vec::new();
                for r in items.iter() {
                    out.push(self.build(self.get(r)?, left, depth + 1)?);
                }
                Value::Array(out)
            }
            Obj::Dict(keys, values) => {
                let mut out = Dictionary::new();
                for (k, v) in keys.iter().zip(values.iter()) {
                    let key = text(self.get(k)?)?;
                    *left = left.checked_sub(key.len() + 1)?;
                    out.insert(key, self.build(self.get(v)?, left, depth + 1)?);
                }
                Value::Dictionary(out)
            }
        })
    }
}

fn text(obj: Obj) -> Option<String> {
    match obj {
        Obj::Ascii(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Obj::Utf16(b) => Some(
            char::decode_utf16(b.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)))
                .map(|c| c.unwrap_or('\u{fffd}'))
                .collect(),
        ),
        _ => None,
    }
}

fn date(apple_seconds: f64) -> Option<Date> {
    let unix = apple_seconds + APPLE_EPOCH as f64;
    // Outside this range the platform's time type may overflow.
    if !(-1e10..1e11).contains(&unix) {
        return None;
    }
    let span = Duration::from_secs_f64(unix.abs());
    let time = if unix < 0.0 {
        UNIX_EPOCH.checked_sub(span)
    } else {
        UNIX_EPOCH.checked_add(span)
    }?;
    Some(time.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample() -> Value {
        let mut d = Dictionary::new();
        d.insert("int".into(), Value::Integer(300.into()));
        d.insert("neg".into(), Value::Integer((-5).into()));
        d.insert("text".into(), Value::String("çay 茶 🍵".into()));
        d.insert("data".into(), Value::Data((0..200).collect()));
        d.insert("real".into(), Value::Real(1.5));
        d.insert("flag".into(), Value::Boolean(true));
        d.insert("uid".into(), Value::Uid(plist::Uid::new(70_000)));
        d.insert(
            "list".into(),
            Value::Array(vec![Value::Date(date(7e8).unwrap()), Value::Real(0.0)]),
        );
        Value::Dictionary(d)
    }

    fn bytes(v: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        v.to_writer_binary(&mut out).unwrap();
        out
    }

    #[test]
    fn agrees_with_the_plist_crate() {
        let raw = bytes(&sample());
        assert_eq!(
            Doc::parse(&raw).unwrap().to_value(10_000).unwrap(),
            sample()
        );
    }

    #[test]
    fn exponential_expansion_stops_at_the_budget() {
        // 30 arrays, each holding the next one eight times.
        let mut raw = b"bplist00".to_vec();
        let mut offsets = Vec::new();
        for i in 0..30u8 {
            offsets.push(raw.len() as u16);
            raw.push(0xa8);
            raw.extend([i + 1; 8]);
        }
        offsets.push(raw.len() as u16);
        raw.push(0x09);
        let table = raw.len() as u64;
        for o in offsets {
            raw.extend(o.to_be_bytes());
        }
        raw.extend([0, 0, 0, 0, 0, 0, 2, 1]);
        raw.extend(31u64.to_be_bytes());
        raw.extend(0u64.to_be_bytes());
        raw.extend(table.to_be_bytes());
        let doc = Doc::parse(&raw).unwrap();
        assert!(matches!(doc.top(), Some(Obj::Array(r)) if r.len() == 8));
        assert!(doc.to_value(100_000).is_none());
    }

    proptest! {
        #[test]
        fn mutated_lists_never_panic(at in any::<prop::sample::Index>(), b: u8, cut in any::<prop::sample::Index>()) {
            let mut raw = bytes(&sample());
            let i = at.index(raw.len());
            raw[i] = b;
            if let Some(d) = Doc::parse(&raw) { let _ = d.to_value(10_000); }
            raw.truncate(cut.index(raw.len()));
            if let Some(d) = Doc::parse(&raw) { let _ = d.to_value(10_000); }
        }
    }
}
