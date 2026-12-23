//! Finds cells in bytes that no cell pointer refers to any more.
//!
//! When SQLite frees a cell it writes a four-byte freeblock header over its
//! start, unless the cell lies directly after another freeblock or at the edge
//! of the content area. Adjacent freeblocks merge, which leaves the older
//! headers inside the merged block. So a region holds a mix of untouched cells
//! and cells whose first four bytes are a stale freeblock header, and that
//! header still states where the cell ends.

use crate::format::{Cell, Geometry, be16, canonical, decode, has_control, serial_len, varint_len};
use crate::schema::fits;
use crate::{Affinity, TableInfo, Value};
use std::cell::Cell as Counter;

#[derive(Debug, Clone)]
pub struct Found {
    pub cell: Cell,
    pub serials: Vec<u64>,
    pub body_at: usize,
    /// Tables whose shape fits, best guess first.
    pub tables: Vec<usize>,
    pub damage: Option<Damage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Damage {
    /// The first column's stored type was destroyed and several types fit.
    pub first_unknown: bool,
    /// The first column's stored type was destroyed and worked out from size.
    pub first_inferred: bool,
    /// The record header length survived and agrees with the column count.
    pub header_intact: bool,
    /// The cell ends exactly where the freed block or the next cell says.
    pub anchored: bool,
}

pub struct Scanner<'a> {
    pub tables: &'a [TableInfo],
    pub g: Geometry,
    /// Work left for the current page. Real pages use a few steps per byte.
    pub budget: Counter<u64>,
}

/// A freeblock header may leave up to three stray bytes beside a cell.
const SLACK: usize = 3;

impl Scanner<'_> {
    pub fn refill(&self) {
        self.budget.set(self.g.page as u64 * 256);
    }

    fn spend(&self, n: u64) -> bool {
        let left = self.budget.get();
        self.budget.set(left.saturating_sub(n));
        left > n
    }

    /// Searches `[from, to)`. `owner` is preferred when several tables fit.
    /// `rebuild` lists the tables whose damaged cells may be reconstructed.
    pub fn region(
        &self,
        img: &[u8],
        (from, to): (usize, usize),
        owner: Option<usize>,
        rebuild: &[usize],
        table_cells: bool,
        freeblock: bool,
    ) -> Vec<Found> {
        let to = to.min(img.len());
        let mut out: Vec<Found> = Vec::new();
        for p in (from..to).rev() {
            if !self.spend(1) {
                break;
            }
            let at_header = freeblock && p == from;
            if !at_header && let Some(f) = self.intact(img, p, to, owner, table_cells) {
                // Two intact cells that overlap cannot both be whole. If the
                // inner one starts in the outer one's body, it was written
                // later; if it starts in the outer one's header, it is an echo.
                let mut keep = true;
                while let Some(last) = out.last() {
                    if last.cell.start >= f.cell.end {
                        break;
                    }
                    if last.damage.is_some() || last.cell.start < f.body_at {
                        out.pop();
                    } else {
                        keep = false;
                        break;
                    }
                }
                if keep {
                    out.push(f);
                }
                continue;
            }
            if !table_cells || rebuild.is_empty() {
                continue;
            }
            let (Some(next), Some(size)) = (be16(img, p), be16(img, p + 2)) else {
                continue;
            };
            let block_end = p + size;
            if size < 4 || block_end > self.g.usable {
                continue;
            }
            // SQLite sometimes moves whole runs of cells, stale headers and
            // all, so only the size can be trusted; `next` need not lie ahead.
            if next + 4 > self.g.usable {
                continue;
            }
            let limit = out.last().map_or(to, |l| l.cell.start.min(to));
            // A real stale block ends at a boundary. Text that merely looks
            // like a block header almost never does.
            let boundary = at_header
                || block_end == to
                || out
                    .binary_search_by(|f| block_end.cmp(&f.cell.start))
                    .is_ok();
            if let Some(f) = self.damaged(img, p, limit, block_end, boundary, rebuild) {
                out.push(f);
            }
        }
        out.reverse();
        out
    }

    fn intact(
        &self,
        img: &[u8],
        p: usize,
        limit: usize,
        owner: Option<usize>,
        table: bool,
    ) -> Option<Found> {
        let (payload, _) = canonical(img, p)?;
        if payload < 2 {
            return None;
        }
        if table {
            canonical(img, p + varint_len(payload))?;
        }
        let c = crate::format::cell(img, p, limit, table, &self.g)?;
        let (hlen, n) = canonical(img, c.payload_at)?;
        if hlen < 2 || hlen > payload || hlen > c.local as u64 {
            return None;
        }
        let body_at = c.payload_at + hlen as usize;
        let (mut at, mut sum) = (c.payload_at + n, hlen);
        let mut serials = Vec::new();
        while at < body_at {
            if !self.spend(1) {
                return None;
            }
            let (t, n) = canonical(img, at)?;
            sum = sum.checked_add(serial_len(t)?)?;
            if sum > payload {
                return None;
            }
            serials.push(t);
            at += n;
        }
        if at != body_at || sum != payload {
            return None;
        }
        let body = &img[body_at..c.payload_at + c.local];
        let d = decode(&serials, body, &self.g)?;
        // Text cut at the page edge can end inside a character.
        if d.irregular && !d.cut_short {
            return None;
        }
        // Without a row id there is less structure to confirm a match.
        if !table && d.values.iter().any(has_control) {
            return None;
        }
        let solid = d.values.iter().filter(|v| **v != Value::Null).count();
        if solid == 0 {
            return None;
        }
        let ok = |t: usize, short| {
            let t = &self.tables[t];
            t.without_rowid != table && fits(t, &d.values, true, short)
        };
        let tables = match owner {
            // A row older than the newest columns is shorter, but a very short
            // match is too easy to meet by chance.
            Some(t) if ok(t, solid >= 2 && serials.len() >= 3) => vec![t],
            _ => (0..self.tables.len())
                .take_while(|_| self.spend(1))
                .filter(|&t| ok(t, false))
                .collect(),
        };
        (!tables.is_empty()).then_some(Found {
            cell: c,
            serials,
            body_at,
            tables,
            damage: None,
        })
    }

    /// Rebuilds a cell whose first four bytes were replaced by a freeblock
    /// header, using the table definition to supply what those bytes said.
    #[allow(clippy::too_many_arguments)]
    fn damaged(
        &self,
        img: &[u8],
        p: usize,
        limit: usize,
        block_end: usize,
        boundary: bool,
        tables: &[usize],
    ) -> Option<Found> {
        let mut best: Vec<(u32, Found, Vec<Value>)> = Vec::new();
        for &ti in tables {
            let t = &self.tables[ti];
            let want = t.storage_order.len();
            if t.without_rowid || t.columns.is_empty() || want == 0 {
                continue;
            }
            // `lead` is the size of the payload-length and row-id varints.
            for lead in 2..=12usize {
                let head = p + lead;
                let tail_ok = (p + 4..head).all(|i| {
                    img.get(i)
                        .is_some_and(|&b| (b & 0x80 == 0) == (i + 1 == head))
                });
                if head >= limit || !tail_ok || !self.spend(1) {
                    continue;
                }
                let read = |mut at: usize, n: usize| {
                    let mut v = Vec::with_capacity(n);
                    for _ in 0..n {
                        let (s, len) = canonical(img, at).filter(|_| self.spend(1))?;
                        serial_len(s)?;
                        v.push(s);
                        at += len;
                    }
                    Some((v, at))
                };
                let mut tries: Vec<(Vec<u64>, usize, bool)> = Vec::new();
                match lead {
                    2 => {
                        let first = &t.columns[t.storage_order[0]];
                        if let Some((rest, at)) = read(p + 4, want - 1) {
                            for s in first_types(first.affinity, first.rowid_alias) {
                                let mut v = vec![s];
                                v.extend(&rest);
                                tries.push((v, at, false));
                            }
                        }
                        // A two-byte type in a payload under 128 bytes can only
                        // start with 0x81, so its lost byte is known.
                        if let Some(&b) = img.get(p + 4)
                            && b < 0x80
                            && !first.rowid_alias
                            && let Some((rest, at)) = read(p + 5, want - 1)
                        {
                            let mut v = vec![128 + u64::from(b)];
                            v.extend(rest);
                            tries.push((v, at, false));
                        }
                    }
                    3 => {
                        if let Some((v, at)) = read(p + 4, want) {
                            tries.push((v, at, false));
                        }
                    }
                    _ => {
                        if let Some((hlen, n)) = canonical(img, head)
                            && let Some((v, at)) = read(head + n, want)
                            && (at - head) as u64 == hlen
                        {
                            tries.push((v, at, true));
                        }
                    }
                }
                for (serials, body_at, header_intact) in tries {
                    self.try_build(
                        img,
                        (p, lead, body_at),
                        limit,
                        block_end,
                        boundary,
                        serials,
                        header_intact,
                        ti,
                        &mut best,
                    );
                }
            }
        }
        let top = best.iter().map(|b| b.0).max()?;
        best.retain(|b| b.0 == top);
        let (_, mut first, values) = best.remove(0);
        for (_, other, v) in best {
            let same_layout = other.cell.payload_at == first.cell.payload_at
                && other.body_at == first.body_at
                && other.cell.end == first.cell.end
                && other.serials[1..] == first.serials[1..]
                && v[1..] == values[1..];
            // Two readings that disagree beyond the first column are a guess.
            if !same_layout {
                return None;
            }
            if v[0] != values[0]
                && let Some(d) = &mut first.damage
            {
                d.first_unknown = true;
            }
            if !first.tables.contains(&other.tables[0]) {
                first.tables.push(other.tables[0]);
            }
        }
        Some(first)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_build(
        &self,
        img: &[u8],
        (p, lead, body_at): (usize, usize, usize),
        limit: usize,
        block_end: usize,
        boundary: bool,
        serials: Vec<u64>,
        header_intact: bool,
        table: usize,
        best: &mut Vec<(u32, Found, Vec<Value>)>,
    ) {
        // The header length byte is lost for short leads and counts itself.
        let hlen = if header_intact {
            body_at - (p + lead)
        } else if lead == 2 {
            2 + (body_at - (p + 4))
        } else {
            1 + (body_at - (p + 4))
        };
        if !header_intact && hlen > 127 {
            return;
        }
        let Some(payload) = serials
            .iter()
            .try_fold(hlen as u64, |s, &t| s.checked_add(serial_len(t)?))
        else {
            return;
        };
        let size_len = varint_len(payload);
        if !(1..=9).contains(&lead.saturating_sub(size_len)) {
            return;
        }
        let (local, spills) = self.g.local(payload, true);
        if local < hlen || payload == hlen as u64 {
            return;
        }
        let mut end = p + lead + local;
        let overflow = if spills {
            end += 4;
            crate::format::be32(img, end - 4)
        } else {
            None
        };
        end = end.max(p + 4);
        if end > limit || end > img.len() || spills && overflow.is_none() {
            return;
        }
        let near = |stop: usize| stop >= end && stop - end <= SLACK;
        // Freed neighbours merge, so the next stale header, if it was part of
        // the same block, states the same block end.
        let chained =
            be16(img, end + 2).is_some_and(|n| n >= 4 && end + n == block_end && end < block_end);
        let exact = chained || boundary && (end == block_end || end == limit);
        let anchored = chained || boundary && (near(block_end) || near(limit));
        if !anchored && !(header_intact && serials.len() >= 3) {
            return;
        }
        let Some(d) = decode(&serials, &img[body_at..p + lead + local], &self.g) else {
            return;
        };
        // With so little left to check, a blob in a text column or a control
        // character is far more likely to be a misreading.
        let info = &self.tables[table];
        let plausible = d.values.iter().zip(&info.storage_order).all(|(v, &c)| {
            !has_control(v)
                && !(matches!(v, Value::Blob(_)) && info.columns[c].affinity == Affinity::Text)
        });
        if d.irregular && !d.cut_short
            || !plausible
            || !fits(&self.tables[table], &d.values, true, false)
        {
            return;
        }
        let first = &info.columns[info.storage_order[0]];
        let score = u32::from(exact) * 4 + u32::from(anchored) * 2 + u32::from(header_intact);
        best.push((
            score,
            Found {
                cell: Cell {
                    start: p,
                    end,
                    payload_at: p + lead,
                    local,
                    payload,
                    rowid: None,
                    overflow,
                },
                serials,
                body_at,
                tables: vec![table],
                damage: Some(Damage {
                    first_unknown: false,
                    first_inferred: lead == 2 && !first.rowid_alias,
                    header_intact,
                    anchored,
                }),
            },
            d.values,
        ));
    }
}

/// One-byte serial types a first column could have had.
fn first_types(a: Affinity, alias: bool) -> Vec<u64> {
    if alias {
        return vec![0];
    }
    (0..128)
        .filter(|&t| match t {
            10 | 11 => false,
            0 => true,
            1..=9 => a != Affinity::Text,
            _ if t % 2 == 0 => a == Affinity::Blob,
            _ => matches!(a, Affinity::Text | Affinity::Numeric | Affinity::Blob),
        })
        .collect()
}
