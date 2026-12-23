//! The checkpoint map: which parts of the image hold recovered data.

use rescue_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const FORMAT: &str = "openrescue-image-map";
const VERSION: u32 = 2;
/// A map larger than this is not one of ours.
const MAX_BYTES: u64 = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Untried,
    /// A large read failed here; it has to be retried in smaller pieces.
    Failed,
    /// A single sector read failed.
    Bad,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Run {
    pub start: u64,
    pub len: u64,
    pub status: Status,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Map {
    format: String,
    version: u32,
    pub source_len: u64,
    pub sector_size: u64,
    /// Digests that identify the source.
    pub samples: Vec<Option<String>>,
    /// Sorted, adjoining runs covering the whole source.
    pub runs: Vec<Run>,
}

fn refused(reason: impl Into<String>) -> Error {
    Error::invalid("imaging map", reason)
}

impl Map {
    pub fn new(source_len: u64, sector_size: u64) -> Self {
        let runs = (source_len > 0).then_some(Run {
            start: 0,
            len: source_len,
            status: Status::Untried,
        });
        Self {
            format: FORMAT.into(),
            version: VERSION,
            source_len,
            sector_size,
            samples: Vec::new(),
            runs: runs.into_iter().collect(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut text = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut text)?;
        if text.len() as u64 > MAX_BYTES {
            return Err(refused("the file is too large to be a map"));
        }
        let map: Map = serde_json::from_slice(&text)
            .map_err(|e| refused(format!("the file is not a map: {e}")))?;
        if map.format != FORMAT {
            return Err(refused("the file is not an OpenRescue map"));
        }
        if map.version != VERSION {
            return Err(refused(format!(
                "map version {} is not supported",
                map.version
            )));
        }
        let mut at = 0u64;
        for run in &map.runs {
            if run.start != at || run.len == 0 {
                return Err(refused("the ranges are not contiguous"));
            }
            at = at
                .checked_add(run.len)
                .ok_or_else(|| refused("a range overflows"))?;
        }
        if at != map.source_len || !valid_sector(map.sector_size) {
            return Err(refused("the ranges do not cover the source"));
        }
        Ok(map)
    }

    /// Replaces the map atomically, so that a crash leaves the old or the new
    /// one and never a fragment.
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = temporary(path);
        let result = (|| {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            let text = serde_json::to_vec(self).map_err(io::Error::other)?;
            file.write_all(&text)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            // Only ever our own temporary file: it was created with create_new.
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn bytes(&self, status: Status) -> u64 {
        self.runs
            .iter()
            .filter(|r| r.status == status)
            .map(|r| r.len)
            .sum()
    }

    /// First run with `status` that ends after `from`, clipped to start there.
    pub fn next(&self, from: u64, status: Status) -> Option<Run> {
        let i = self.runs.partition_point(|r| r.start + r.len <= from);
        self.runs[i..].iter().find(|r| r.status == status).map(|r| {
            let start = r.start.max(from);
            Run {
                start,
                len: r.start + r.len - start,
                status,
            }
        })
    }

    /// Sets the status of `start..start + len`, which must be inside the source.
    pub fn set(&mut self, start: u64, len: u64, status: Status) {
        if len == 0 {
            return;
        }
        let end = start + len;
        let first = self.runs.partition_point(|r| r.start + r.len <= start);
        let last = self.runs.partition_point(|r| r.start < end);
        let mut new = Vec::with_capacity(3);
        let head = self.runs[first];
        if head.start < start {
            new.push(Run {
                len: start - head.start,
                ..head
            });
        }
        new.push(Run { start, len, status });
        let tail = self.runs[last - 1];
        if tail.start + tail.len > end {
            new.push(Run {
                start: end,
                len: tail.start + tail.len - end,
                status: tail.status,
            });
        }
        // Merge with the neighbours so the list stays as short as possible.
        let from = first.saturating_sub(1);
        let to = (last + 1).min(self.runs.len());
        let mut merged: Vec<Run> = Vec::with_capacity(5);
        for run in self.runs[from..first]
            .iter()
            .chain(&new)
            .chain(&self.runs[last..to])
        {
            match merged.last_mut() {
                Some(prev) if prev.status == run.status => prev.len += run.len,
                _ => merged.push(*run),
            }
        }
        self.runs.splice(from..to, merged);
    }
}

pub(crate) fn valid_sector(n: u64) -> bool {
    n.is_power_of_two() && (1..=1 << 20).contains(&n)
}

fn temporary(path: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}-{nanos}.tmp", std::process::id()));
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn runs_match_a_byte_per_byte_model(
            ops in prop::collection::vec((0u64..200, 1u64..50, 0usize..4), 0..60)
        ) {
            const ALL: [Status; 4] = [Status::Untried, Status::Failed, Status::Bad, Status::Done];
            let mut map = Map::new(200, 1);
            let mut model = [Status::Untried; 200];
            for (start, len, s) in ops {
                let len = len.min(200 - start);
                map.set(start, len, ALL[s]);
                model[start as usize..(start + len) as usize].fill(ALL[s]);
                let mut at = 0;
                for (i, r) in map.runs.iter().enumerate() {
                    prop_assert_eq!(r.start, at);
                    prop_assert!(r.len > 0);
                    prop_assert!(i == 0 || map.runs[i - 1].status != r.status);
                    prop_assert!(model[at as usize..(at + r.len) as usize].iter().all(|&m| m == r.status));
                    at += r.len;
                }
                prop_assert_eq!(at, 200);
            }
        }
    }
}
