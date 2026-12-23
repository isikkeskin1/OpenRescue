//! Buffered, budgeted access to the source for format parsers.

use rescue_core::{Integrity, Job, Source};
use std::collections::HashMap;

const BUF: usize = 64 * 1024;
const CACHE: usize = 2 * BUF;
/// Bytes kept before a requested offset. More than `FLOOR`, so that candidates
/// close together do not make the cache jump back and forth.
const LOOKBEHIND: u64 = BUF as u64 / 2;
/// Smallest amount of work each candidate may always do.
const FLOOR: u64 = 16 * 1024;
/// At least one GIF sub-block, so that a budget bounds the distance walked too.
const MIN_CHARGE: u64 = 256;

pub(crate) struct Reader<'a> {
    src: &'a dyn Source,
    job: &'a Job,
    pub len: u64,
    buf: Vec<u8>,
    buf_at: u64,
    /// Work done for the current candidate, and the most it may do.
    used: u64,
    limit: u64,
    /// Work that may still be spent on candidates that lead nowhere. Without
    /// this, many headers whose walks converge on one long run would make the
    /// scan quadratic.
    spare: u64,
    ran_out: bool,
    /// The source refused a read during the current candidate.
    failed: bool,
    exhausted: bool,
    /// Last search per needle: (from, result). Answers repeat searches over the
    /// same stretch without reading it again.
    searches: HashMap<&'static [u8], (u64, Option<u64>)>,
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a dyn Source, job: &'a Job) -> Self {
        let len = src.len();
        Self {
            src,
            job,
            len,
            buf: Vec::with_capacity(CACHE),
            buf_at: 0,
            used: 0,
            limit: u64::MAX,
            spare: len.saturating_mul(4).saturating_add(64 << 20),
            ran_out: false,
            failed: false,
            exhausted: false,
            searches: HashMap::new(),
        }
    }

    pub fn budget_exhausted(&self) -> bool {
        self.exhausted
    }

    /// Runs one parser, charging its work against the budget unless it found a
    /// whole file (which the scan then skips over).
    pub fn attempt(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Option<crate::formats::Found>,
    ) -> Option<crate::formats::Found> {
        self.used = 0;
        self.ran_out = false;
        self.failed = false;
        self.limit = if self.spare == 0 { FLOOR } else { u64::MAX };
        let found = parse(self);
        if self.ran_out {
            // A result cut off by the budget would misstate the file's length.
            self.exhausted = true;
            return None;
        }
        let productive = found
            .as_ref()
            .is_some_and(|f| matches!(f.integrity, Integrity::Valid | Integrity::Unchecked));
        if !productive {
            self.spare = self.spare.saturating_sub(self.used);
        }
        found
    }

    fn charge(&mut self, n: u64) -> Option<()> {
        self.used = self.used.saturating_add(n.max(MIN_CHARGE));
        if self.used > self.limit {
            self.ran_out = true;
            return None;
        }
        Some(())
    }

    /// Loads the buffer so it holds `n` bytes from `offset`.
    fn load(&mut self, offset: u64, n: usize) -> Option<usize> {
        let end = offset.checked_add(n as u64)?;
        if n > BUF || end > self.len {
            return None;
        }
        if offset < self.buf_at || end > self.buf_at + self.buf.len() as u64 {
            self.job.check().ok()?;
            if !self.fill(offset.saturating_sub(LOOKBEHIND)) && !self.fill(offset) {
                // Something ahead is unreadable; keep what comes before it.
                self.keep_readable_prefix(offset);
                if self.buf.len() < n {
                    self.failed = true;
                    return None;
                }
            }
        }
        Some((offset - self.buf_at) as usize)
    }

    fn fill(&mut self, from: u64) -> bool {
        self.buf_at = from;
        self.buf
            .resize((self.len - from).min(CACHE as u64) as usize, 0);
        self.src.read_exact_at(from, &mut self.buf).is_ok()
    }

    fn keep_readable_prefix(&mut self, offset: u64) {
        let want = (self.len - offset).min(BUF as u64) as usize;
        self.buf_at = offset;
        self.buf.resize(want, 0);
        let mut good = 0;
        while good < want {
            // Stop at sector boundaries so that one bad sector costs no more.
            let step = (512 - (offset + good as u64) % 512) as usize;
            let next = want.min(good + step);
            if self
                .src
                .read_exact_at(offset + good as u64, &mut self.buf[good..next])
                .is_err()
            {
                break;
            }
            good = next;
        }
        self.buf.truncate(good);
    }

    /// Exactly `n` bytes, or `None` if they are not all available.
    pub fn get(&mut self, offset: u64, n: usize) -> Option<&[u8]> {
        self.charge(n as u64)?;
        let at = self.load(offset, n)?;
        self.buf.get(at..at + n)
    }

    /// Between 1 and `max` bytes from `offset`, without charging for them.
    fn window(&mut self, offset: u64, max: u64) -> Option<&[u8]> {
        if offset >= self.len || max == 0 {
            return None;
        }
        let at = self.load(offset, 1)?;
        let end = (at as u64 + max).min(self.buf.len() as u64) as usize;
        self.buf.get(at..end)
    }

    /// Feeds `len` bytes to `sink` in pieces.
    pub fn stream(&mut self, offset: u64, len: u64, mut sink: impl FnMut(&[u8])) -> Option<()> {
        let mut done = 0;
        while done < len {
            let piece = self.window(offset.checked_add(done)?, len - done)?;
            let n = piece.len() as u64;
            sink(piece);
            self.charge(n)?;
            done += n;
        }
        Some(())
    }

    /// Offset of the next occurrence of `byte` at or after `offset`, or else
    /// the offset where searching had to stop.
    pub fn next_byte(&mut self, mut offset: u64, byte: u8) -> Result<u64, u64> {
        loop {
            let Some(piece) = self.window(offset, BUF as u64) else {
                return Err(offset.min(self.len));
            };
            let n = piece.len() as u64;
            let hit = piece.iter().position(|&b| b == byte);
            if self.charge(hit.map_or(n, |i| i as u64)).is_none() {
                return Err(offset);
            }
            match hit {
                Some(i) => return Ok(offset + i as u64),
                None => offset += n,
            }
        }
    }

    /// Offset of the next occurrence of `needle` at or after `from`.
    pub fn find(&mut self, from: u64, needle: &'static [u8]) -> Option<u64> {
        if let Some(&(start, result)) = self.searches.get(needle)
            && from >= start
            && result.is_none_or(|r| from <= r)
        {
            self.charge(0)?;
            return result;
        }
        let first = *needle.first()?;
        let mut at = from;
        let result = loop {
            let Ok(hit) = self.next_byte(at, first) else {
                // Do not remember a search that was interrupted.
                if self.ran_out || self.failed || self.job.check().is_err() {
                    return None;
                }
                break None;
            };
            if self.get(hit, needle.len()) == Some(needle) {
                break Some(hit);
            }
            at = hit + 1;
        };
        self.searches.insert(needle, (from, result));
        result
    }

    pub fn array<const N: usize>(&mut self, offset: u64) -> Option<[u8; N]> {
        self.get(offset, N)?.try_into().ok()
    }
    pub fn u8(&mut self, offset: u64) -> Option<u8> {
        self.array::<1>(offset).map(|a| a[0])
    }
    pub fn be16(&mut self, offset: u64) -> Option<u16> {
        self.array(offset).map(u16::from_be_bytes)
    }
    pub fn be32(&mut self, offset: u64) -> Option<u32> {
        self.array(offset).map(u32::from_be_bytes)
    }
    pub fn be64(&mut self, offset: u64) -> Option<u64> {
        self.array(offset).map(u64::from_be_bytes)
    }
    pub fn le16(&mut self, offset: u64) -> Option<u16> {
        self.array(offset).map(u16::from_le_bytes)
    }
    pub fn le32(&mut self, offset: u64) -> Option<u32> {
        self.array(offset).map(u32::from_le_bytes)
    }
    pub fn le64(&mut self, offset: u64) -> Option<u64> {
        self.array(offset).map(u64::from_le_bytes)
    }
}
