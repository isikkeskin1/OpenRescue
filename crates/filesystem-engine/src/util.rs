use rescue_core::{Extent, Source};

fn arr<const N: usize>(b: &[u8], o: usize) -> Option<[u8; N]> {
    b.get(o..o.checked_add(N)?)?.try_into().ok()
}
pub fn u8_at(b: &[u8], o: usize) -> Option<u8> {
    b.get(o).copied()
}
pub fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    arr(b, o).map(u16::from_le_bytes)
}
pub fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    arr(b, o).map(u32::from_le_bytes)
}
pub fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    arr(b, o).map(u64::from_le_bytes)
}

/// Bits with constant-time range counts, so that a hostile volume with many
/// huge files cannot make overlap checks quadratic.
pub struct Bitmap {
    words: Vec<u64>,
    ranks: Vec<u64>,
    len: u64,
}

const RANK_STEP: usize = 8;

impl Bitmap {
    /// The caller bounds `len` by the size of the source.
    pub fn new(len: u64) -> Self {
        Self {
            words: vec![0; len.div_ceil(64) as usize],
            ranks: Vec::new(),
            len,
        }
    }
    pub fn set(&mut self, i: u64) {
        if i < self.len {
            self.words[(i / 64) as usize] |= 1 << (i % 64);
        }
    }
    pub fn get(&self, i: u64) -> bool {
        i < self.len && self.words[(i / 64) as usize] >> (i % 64) & 1 == 1
    }
    /// Must be called after the last `set` and before `count`.
    pub fn index(&mut self) {
        let mut sum = 0;
        self.ranks = self
            .words
            .chunks(RANK_STEP)
            .map(|c| {
                let before = sum;
                sum += c.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
                before
            })
            .collect();
    }
    fn rank(&self, i: u64) -> u64 {
        let i = i.min(self.len);
        let word = (i / 64) as usize;
        let block = word / RANK_STEP;
        let Some(base) = self.ranks.get(block) else {
            // Only reached when `i` is the very end of a full last block.
            return self.words.iter().map(|w| u64::from(w.count_ones())).sum();
        };
        let full: u64 = self.words[block * RANK_STEP..word]
            .iter()
            .map(|w| u64::from(w.count_ones()))
            .sum();
        let part = match i % 64 {
            0 => 0,
            n => u64::from((self.words[word] & ((1 << n) - 1)).count_ones()),
        };
        base + full + part
    }
    /// Set bits in `start..start + len`.
    pub fn count(&self, start: u64, len: u64) -> u64 {
        self.rank(start.saturating_add(len))
            .saturating_sub(self.rank(start))
    }
}

/// Marks every owner with a run `(start, end, owner)` that intersects another.
pub fn overlapping(mut runs: Vec<(u64, u64, usize)>, owners: usize) -> Vec<bool> {
    let mut marked = vec![false; owners];
    runs.sort_unstable();
    // The run reaching furthest so far. Any run it hides starts inside it and
    // was marked when it was seen.
    let mut widest: Option<(u64, usize)> = None;
    for (start, end, owner) in runs {
        if let Some((reach, holder)) = widest
            && start < reach
        {
            marked[owner] = true;
            marked[holder] = true;
        }
        if widest.is_none_or(|(reach, _)| end > reach) {
            widest = Some((end, owner));
        }
    }
    marked
}

/// Cuts `extents` to `valid` bytes that the source can deliver, then adds the
/// zero tail up to `size`. Returns the extents and the number of bytes they
/// really cover, which is `size` when nothing is missing.
pub fn fit(extents: Vec<Extent>, valid: u64, size: u64, src_len: u64) -> (Vec<Extent>, u64) {
    let mut out: Vec<Extent> = Vec::new();
    let mut got = 0u64;
    for e in extents {
        if got >= valid {
            break;
        }
        let want = e.len.min(valid - got);
        let len = match e.offset {
            Some(o) => want.min(src_len.saturating_sub(o)),
            None => want,
        };
        if len > 0 {
            got += len;
            push(&mut out, Extent { len, ..e });
        }
        if len < want {
            break;
        }
    }
    if got == valid && size > valid {
        push(
            &mut out,
            Extent {
                offset: None,
                len: size - valid,
            },
        );
        got = size;
    }
    (out, got)
}

/// Cuts `extents` before the hole that brings the unstored bytes above
/// `limit`. Returns what is left and its length.
pub fn limit_holes(mut extents: Vec<Extent>, limit: u64) -> (Vec<Extent>, u64) {
    let (mut holes, mut got) = (0u64, 0u64);
    let keep = extents
        .iter()
        .take_while(|e| {
            if e.offset.is_none() {
                holes = holes.saturating_add(e.len);
            }
            let ok = holes <= limit;
            if ok {
                got += e.len;
            }
            ok
        })
        .count();
    extents.truncate(keep);
    (extents, got)
}

/// Appends a run, joining it to the previous one when they are adjacent.
pub fn push(list: &mut Vec<Extent>, e: Extent) {
    if let Some(last) = list.last_mut() {
        let joins = match (last.offset, e.offset) {
            (Some(a), Some(b)) => a.checked_add(last.len) == Some(b),
            (None, None) => true,
            _ => false,
        };
        if joins && let Some(len) = last.len.checked_add(e.len) {
            last.len = len;
            return;
        }
    }
    list.push(e);
}

/// True when the start of the content is only zeros. For a deleted file that
/// usually means the drive has already erased (trimmed) the space.
pub fn starts_blank(src: &dyn Source, extents: &[Extent]) -> bool {
    let Some(Extent {
        offset: Some(o),
        len,
    }) = extents.first()
    else {
        return false;
    };
    src.read_vec(*o, (*len).min(4096) as usize)
        .is_ok_and(|b| b.iter().all(|x| *x == 0))
}

/// Seconds since the Unix epoch for a FAT/exFAT date and time.
pub fn dos_time(date: u16, time: u16) -> Option<i64> {
    let (y, m, d) = (
        1980 + i64::from(date >> 9),
        i64::from(date >> 5 & 15),
        i64::from(date & 31),
    );
    let (h, min, s) = (
        i64::from(time >> 11),
        i64::from(time >> 5 & 63),
        i64::from(time & 31) * 2,
    );
    if !(1..=12).contains(&m) || d == 0 || h > 23 || min > 59 || s > 59 {
        return None;
    }
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_len = match m {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if d > month_len {
        return None;
    }
    // Days from civil date, with years starting in March.
    let y = if m <= 2 { y - 1 } else { y };
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = y * 365 + y / 4 - y / 100 + y / 400 + doy - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + s)
}

/// Joins path parts with `/`. An unknown folder is shown as `?`, which no
/// Windows filesystem allows in a real name.
pub fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

pub const UNKNOWN_FOLDER: &str = "?";

/// Limits the memory that hostile, deeply nested folders can take.
pub struct PathBudget(pub usize);

impl PathBudget {
    pub fn new() -> Self {
        Self(256 << 20)
    }
    pub fn join(&mut self, parent: &str, name: &str) -> Option<String> {
        self.0 = self.0.checked_sub(parent.len() + name.len() + 1)?;
        Some(join(parent, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_counts_match_a_plain_loop() {
        for len in [1u64, 63, 64, 512, 1000, 1024] {
            let mut b = Bitmap::new(len);
            for i in (0..len).filter(|i| i % 7 == 0 || i % 11 == 3) {
                b.set(i);
            }
            b.index();
            for start in (0..=len).step_by(5) {
                for n in [0, 1, 64, 65, 600, 5000] {
                    let want = (start..(start + n).min(len)).filter(|i| b.get(*i)).count();
                    assert_eq!(b.count(start, n), want as u64, "{len} {start} {n}");
                }
            }
        }
    }

    #[test]
    fn overlaps_mark_both_sides() {
        let runs = vec![
            (0, 10, 0),
            (0, 10, 1),
            (20, 100, 2),
            (30, 40, 3),
            (50, 60, 4),
            (100, 110, 5),
        ];
        assert_eq!(overlapping(runs, 6), [true, true, true, true, true, false]);
        assert_eq!(
            overlapping(vec![(0, 10, 0), (10, 20, 1), (15, 30, 2)], 3),
            [false, true, true]
        );
    }

    #[test]
    fn dates() {
        assert_eq!(dos_time(0x21, 0), Some(315_532_800));
        // 2024-02-29 12:34:56
        assert_eq!(
            dos_time(44 << 9 | 2 << 5 | 29, 12 << 11 | 34 << 5 | 28),
            Some(1_709_210_096)
        );
        assert_eq!(dos_time(43 << 9 | 2 << 5 | 29, 0), None);
        assert_eq!(dos_time(0, 0), None);
    }
}
