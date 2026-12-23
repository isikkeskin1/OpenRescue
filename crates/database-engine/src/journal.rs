//! Rollback journals: undoing an unfinished transaction without writing.
//!
//! This follows SQLite's own playback, including where it gives up, because the
//! aim is to show the state SQLite would arrive at.

use crate::format::be32;
use crate::pager::valid_page_size;
use rescue_core::{Job, Result, Source};
use std::collections::HashMap;

const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];

pub struct Journal<'a> {
    pub src: &'a dyn Source,
    pub page_size: usize,
    /// Database size before the transaction.
    pub pages: u32,
    /// Where each original page is stored.
    pub originals: HashMap<u32, u64>,
    /// Playback stopped at a record that should have been good.
    pub cut_short: bool,
}

pub enum Opened<'a> {
    /// Empty, or its header was cleared: the last transaction finished.
    Finished,
    Hot(Journal<'a>),
    /// Something is there, but it cannot be used.
    Unusable(&'static str),
}

pub fn open<'a>(src: &'a dyn Source, job: &Job) -> Result<Opened<'a>> {
    let mut first = [0];
    match src.read_at(0, &mut first) {
        Ok(0) => return Ok(Opened::Finished),
        Ok(_) if first[0] == 0 => return Ok(Opened::Finished),
        Ok(_) => {}
        Err(_) => return Ok(Opened::Unusable("it cannot be read")),
    }
    let header = |at: u64| {
        src.read_vec(at, 28)
            .ok()
            .filter(|h| h.starts_with(&MAGIC))
            .map(|h| [8, 12, 16, 20, 24].map(|i| be32(&h, i).unwrap_or(0)))
    };
    let Some([_, _, pages, sector, page_size]) = header(0) else {
        return Ok(Opened::Unusable("its header is damaged"));
    };
    let sizes_ok = valid_page_size(page_size as usize)
        && sector.is_power_of_two()
        && (32..=65536).contains(&sector);
    if !sizes_ok {
        return Ok(Opened::Unusable("its header is damaged"));
    }
    if names_super_journal(src) {
        // Whether to undo depends on whether that other file still exists.
        return Ok(Opened::Unusable(
            "it belongs to a transaction across several databases, whose outcome is recorded in another file",
        ));
    }
    let (sector, record) = (u64::from(sector), u64::from(page_size) + 8);
    let lock_page = (1u64 << 30) / u64::from(page_size) + 1;
    let mut j = Journal {
        src,
        page_size: page_size as usize,
        pages,
        originals: HashMap::new(),
        cut_short: false,
    };
    let mut at = 0u64;
    'segments: while at.saturating_add(sector) <= src.len() {
        let Some([count, nonce, ..]) = header(at) else {
            break;
        };
        at += sector;
        // A count of zero means the records were never synced, and SQLite does
        // not touch the database before that.
        let count = match count {
            u32::MAX => (src.len() - at) / record,
            n => u64::from(n),
        };
        for _ in 0..count {
            job.check()?;
            let Ok(raw) = src.read_vec(at, record as usize) else {
                j.cut_short = true;
                break 'segments;
            };
            let page = be32(&raw, 0).unwrap_or(0);
            let data = &raw[4..4 + j.page_size];
            if page == 0
                || u64::from(page) == lock_page
                || be32(&raw, 4 + j.page_size) != Some(checksum(nonce, data))
            {
                j.cut_short = true;
                break 'segments;
            }
            if page <= pages {
                j.originals.entry(page).or_insert(at + 4);
            }
            at += record;
        }
        at = at.next_multiple_of(sector);
    }
    Ok(Opened::Hot(j))
}

fn checksum(nonce: u32, page: &[u8]) -> u32 {
    let mut sum = nonce;
    let mut at = page.len() - 200;
    while at > 0 {
        sum = sum.wrapping_add(u32::from(page[at]));
        at = at.saturating_sub(200);
    }
    sum
}

/// The journal of a transaction across attached databases ends with the name
/// of a shared file: name, length, byte sum, magic.
fn names_super_journal(src: &dyn Source) -> bool {
    let Some(at) = src.len().checked_sub(16) else {
        return false;
    };
    let Ok(tail) = src.read_vec(at, 16) else {
        return false;
    };
    let len = be32(&tail, 0).unwrap_or(0);
    if tail[8..] != MAGIC || len == 0 || len > 65_536 {
        return false;
    }
    let Some(from) = at.checked_sub(u64::from(len)) else {
        return false;
    };
    src.read_vec(from, len as usize).is_ok_and(|name| {
        // SQLite adds the bytes as signed values.
        let sum = name
            .iter()
            .fold(0u32, |s, &b| s.wrapping_add(i32::from(b as i8) as u32));
        be32(&tail, 4) == Some(sum)
    })
}
