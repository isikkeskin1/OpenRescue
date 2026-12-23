//! Page images from the main file and from the write-ahead log.

use crate::WalStatus;
use crate::format::be32;
use crate::journal::Journal;
use rescue_core::{Job, Result, Source};
use std::collections::HashMap;

/// `data` always has the full page size. Bytes past `valid` could not be read.
pub struct Image {
    pub data: Vec<u8>,
    pub valid: usize,
}

/// Which moment a page is read as of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Current,
    /// The main file with any unfinished transaction undone.
    File,
    /// The main file's bytes as they are.
    Raw,
    /// The state at the end of the transaction that wrote this frame.
    Frame(usize),
}

pub struct Frame {
    pub page: u32,
    commit: u32,
    salts: [u32; 2],
    at: u64,
    pub status: WalStatus,
    /// The checksum follows from the frame before it.
    pub checked: bool,
    last_of_transaction: usize,
}

pub struct Wal<'a> {
    src: &'a dyn Source,
    pub header_valid: bool,
    pub frames: Vec<Frame>,
    by_page: HashMap<u32, Vec<usize>>,
    pub current: HashMap<u32, usize>,
    /// Database size after the last commit.
    pub pages: Option<u32>,
}

pub const FRAME_HEADER: u64 = 24;

pub fn valid_page_size(n: usize) -> bool {
    n.is_power_of_two() && (512..=65536).contains(&n)
}

fn checksum(mut s: [u32; 2], data: &[u8], big: bool) -> [u32; 2] {
    let word = |c: &[u8]| {
        let b = [c[0], c[1], c[2], c[3]];
        if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    for c in data.as_chunks::<8>().0 {
        s[0] = s[0].wrapping_add(word(c)).wrapping_add(s[1]);
        s[1] = s[1].wrapping_add(word(&c[4..])).wrapping_add(s[0]);
    }
    s
}

/// Page size stated by an intact WAL header.
pub fn wal_page_size(src: &dyn Source) -> Option<usize> {
    let h = src.read_vec(0, 32).ok()?;
    header_ok(&h).then(|| be32(&h, 8).unwrap_or(0) as usize)
}

fn header_ok(h: &[u8]) -> bool {
    let Some(magic) = be32(h, 0) else {
        return false;
    };
    let sum = checksum([0, 0], &h[..24], magic & 1 == 1);
    magic & !1 == 0x377f_0682
        && be32(h, 4) == Some(3_007_000)
        && be32(h, 8).is_some_and(|n| valid_page_size(n as usize))
        && [be32(h, 24), be32(h, 28)] == [Some(sum[0]), Some(sum[1])]
}

impl<'a> Wal<'a> {
    pub fn open(src: &'a dyn Source, page_size: usize, job: &Job) -> Result<Option<Self>> {
        let Ok(head) = src.read_vec(0, 32) else {
            return Ok(None);
        };
        let word = |b: &[u8], at| be32(b, at).unwrap_or(0);
        let header_valid = header_ok(&head) && word(&head, 8) as usize == page_size;
        let big = word(&head, 0) & 1 == 1;
        let salts = [word(&head, 16), word(&head, 20)];
        let mut running = [word(&head, 24), word(&head, 28)];
        let mut live = header_valid;
        let mut frames: Vec<Frame> = Vec::new();
        let size = FRAME_HEADER + page_size as u64;
        let mut at = 32u64;
        while at.saturating_add(size) <= src.len() {
            job.check()?;
            let raw = src.read_vec(at, size as usize).unwrap_or_default();
            let ok = raw.len() as u64 == size;
            let stored = [word(&raw, 16), word(&raw, 20)];
            let own = [word(&raw, 8), word(&raw, 12)];
            let checked = ok && {
                let s = checksum(running, &raw[..8], big);
                checksum(s, &raw[24..], big) == stored
            };
            let page = word(&raw, 0);
            live &= checked && own == salts && page != 0;
            frames.push(Frame {
                page,
                commit: word(&raw, 4),
                salts: own,
                at: at + FRAME_HEADER,
                status: if live {
                    WalStatus::Uncommitted
                } else {
                    WalStatus::Stale
                },
                checked,
                last_of_transaction: 0,
            });
            running = stored;
            at += size;
        }
        let last_commit = frames
            .iter()
            .rposition(|f| f.status == WalStatus::Uncommitted && f.commit != 0);
        let mut by_page: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut current = HashMap::new();
        for (i, f) in frames.iter_mut().enumerate() {
            if last_commit.is_some_and(|l| i <= l) {
                f.status = WalStatus::Committed;
                current.insert(f.page, i);
            }
            by_page.entry(f.page).or_default().push(i);
        }
        let mut end = frames.len().saturating_sub(1);
        for i in (0..frames.len()).rev() {
            let split = frames
                .get(i + 1)
                .is_some_and(|n| n.salts != frames[i].salts || n.status != frames[i].status);
            if frames[i].commit != 0 || split {
                end = i;
            }
            frames[i].last_of_transaction = end;
        }
        let pages = last_commit.map(|l| frames[l].commit);
        Ok(Some(Self {
            src,
            header_valid,
            frames,
            by_page,
            current,
            pages,
        }))
    }

    pub fn versions(&self, page: u32) -> &[usize] {
        self.by_page.get(&page).map_or(&[], Vec::as_slice)
    }

    fn as_of(&self, page: u32, frame: usize) -> Option<usize> {
        let end = self.frames.get(frame)?.last_of_transaction;
        let list = self.by_page.get(&page)?;
        let n = list.partition_point(|&i| i <= end);
        // Bounded: a hostile log could interleave endless generations.
        list[..n].iter().rev().take(64).copied().find(|&i| {
            self.frames[i].salts == self.frames[frame].salts
                && (self.frames[i].status == WalStatus::Stale)
                    == (self.frames[frame].status == WalStatus::Stale)
        })
    }
}

pub struct Pager<'a> {
    pub db: &'a dyn Source,
    pub wal: Option<Wal<'a>>,
    /// A journal that has to be rolled back.
    pub journal: Option<Journal<'a>>,
    pub page_size: usize,
}

impl Pager<'_> {
    pub fn file_pages(&self) -> u32 {
        u32::try_from(self.db.len().div_ceil(self.page_size as u64)).unwrap_or(u32::MAX - 1)
    }

    pub fn read(&self, page: u32, view: View) -> Option<Image> {
        let frame = match (view, &self.wal) {
            (View::Current, Some(w)) => w.current.get(&page).copied(),
            (View::Frame(f), Some(w)) => w.as_of(page, f),
            _ => None,
        };
        match frame {
            Some(f) => self.frame(f),
            None => {
                if view != View::Raw
                    && let Some(j) = &self.journal
                {
                    if let Some(&at) = j.originals.get(&page) {
                        return self.image(j.src, at);
                    }
                    // Undoing the transaction also cuts off what it appended.
                    if page > j.pages {
                        return None;
                    }
                }
                let at = u64::from(page.checked_sub(1)?).checked_mul(self.page_size as u64)?;
                self.image(self.db, at)
            }
        }
    }

    pub fn frame(&self, i: usize) -> Option<Image> {
        let w = self.wal.as_ref()?;
        self.image(w.src, w.frames.get(i)?.at)
    }

    /// A bad sector must cost one page, not the whole recovery, so read errors
    /// become missing bytes.
    fn image(&self, src: &dyn Source, at: u64) -> Option<Image> {
        let mut data = vec![0; self.page_size];
        let mut valid = 0;
        while valid < data.len() {
            match src.read_at(at.checked_add(valid as u64)?, &mut data[valid..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => valid += n.min(self.page_size - valid),
            }
        }
        data[valid..].fill(0);
        (valid > 0).then_some(Image { data, valid })
    }
}
