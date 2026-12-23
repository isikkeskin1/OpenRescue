use crate::Context;
use crate::boot::ExFatGeometry;
use crate::cluster::{self, Format, Item, Link, Root, Volume, Width};
use crate::util::*;
use rescue_core::{Result, ScanReport};

pub fn scan(cx: &Context, g: &ExFatGeometry) -> Result<ScanReport> {
    let mut vol = Volume::new(cx.src, g.heap, g.cluster, g.clusters, g.fat, Width::Ex);
    match read_bitmap(cx, &vol, g)? {
        Some(b) => vol.alloc = b,
        None => {
            vol.alloc = Bitmap::new(u64::from(vol.count) + 2);
            vol.alloc.index();
            vol.alloc_known = false;
        }
    }
    let format = ExFat {
        max: u64::from(g.clusters) * g.cluster,
    };
    let warnings = (vol.count < g.clusters)
        .then(|| cluster::SHORT_SOURCE.to_string())
        .into_iter()
        .collect();
    let root = Root::Cluster(g.root_cluster);
    cluster::scan(cx, &vol, &format, root, warnings)
}

/// Finds the allocation bitmap through the root folder and loads it.
fn read_bitmap(cx: &Context, vol: &Volume, g: &ExFatGeometry) -> Result<Option<Bitmap>> {
    let mut dir = g.root_cluster;
    let mut entry = None;
    // The bitmap is among the first entries; the bound also ends any loop.
    'dir: for _ in 0..1024 {
        cx.job.check()?;
        let Some(data) = vol.valid(dir).then(|| vol.read(dir, u64::MAX)).flatten() else {
            break;
        };
        for e in data.as_chunks::<32>().0 {
            match e[0] {
                0 => break 'dir,
                0x81 if (e[1] & 1 == 1) == g.second_active => {
                    entry = u32_at(e, 20).zip(u64_at(e, 24));
                    break 'dir;
                }
                _ => {}
            }
        }
        match vol.link(dir) {
            Link::Next(n) => dir = n,
            _ => break,
        }
    }
    let need = u64::from(vol.count).div_ceil(8);
    let Some((mut c, len)) = entry else {
        return Ok(None);
    };
    if len < need {
        return Ok(None);
    }
    let mut out = Bitmap::new(u64::from(vol.count) + 2);
    let mut bit = 2;
    let mut left = need;
    while left > 0 {
        cx.job.check()?;
        let Some(data) = vol.valid(c).then(|| vol.read(c, left)).flatten() else {
            return Ok(None);
        };
        for byte in &data {
            for i in 0..8 {
                if byte >> i & 1 == 1 {
                    out.set(bit + i);
                }
            }
            bit += 8;
        }
        left -= data.len() as u64;
        if left > 0 {
            match vol.link(c) {
                Link::Next(n) => c = n,
                _ => return Ok(None),
            }
        }
    }
    out.index();
    Ok(Some(out))
}

struct ExFat {
    max: u64,
}

const USED: u8 = 0x80;

impl Format for ExFat {
    const NAME: &'static str = "exFAT";

    fn feed(
        &self,
        pending: &mut Vec<[u8; 32]>,
        e: &[u8; 32],
        lost: bool,
        out: &mut Vec<Item>,
    ) -> bool {
        if e[0] == 0 {
            pending.clear();
            return true;
        }
        if let Some(first) = pending.first() {
            let total = usize::from(first[1]) + 1;
            // A mix of used and unused entries means the set was partly reused.
            if e[0] & 0x40 != 0 && e[0] & USED == first[0] & USED {
                pending.push(*e);
                if pending.len() == total {
                    out.extend(self.item(pending, lost));
                    pending.clear();
                }
                return false;
            }
            pending.clear();
        }
        if e[0] | USED == 0x85 && e[1] >= 2 {
            pending.push(*e);
        }
        false
    }

    fn accepts(&self, _vol: &Volume, data: &[u8], _cluster: u32, _nth: u64) -> bool {
        // Entries in a lost folder must pass their checksum, so this only
        // turns away clusters that cannot be a folder at all.
        data.first()
            .is_some_and(|t| *t == 0 || matches!(*t | USED, 0x85 | 0xC0 | 0xC1 | 0xE0 | 0xE1))
    }

    fn is_lost_folder(&self, _vol: &Volume, head: &[u8], _cluster: u32) -> bool {
        let entries = head.as_chunks::<32>().0;
        // A folder's later clusters may begin inside a set of entries.
        let Some(at) = entries.iter().position(|e| e[0] & 0x40 == 0) else {
            return false;
        };
        if entries[at][0] | USED != 0x85 {
            return false;
        }
        entries
            .get(at..at + usize::from(entries[at][1]) + 1)
            .is_some_and(|set| self.item(set, true).is_some())
    }
}

impl ExFat {
    fn item(&self, set: &[[u8; 32]], lost: bool) -> Option<Item> {
        let (file, stream) = (set.first()?, set.get(1)?);
        if stream[0] | USED != 0xC0 {
            return None;
        }
        // The checksum was made while the entries were in use. If it matches
        // with those bits restored, the undefined leftovers are untouched.
        let intact = checksum(set) == u16::from_le_bytes([file[2], file[3]]);
        let deleted = file[0] & USED == 0;
        if lost && !intact {
            return None;
        }
        let len = usize::from(stream[3]);
        let mut name = Vec::with_capacity(len);
        for e in set.get(2..2 + len.div_ceil(15))? {
            if e[0] | USED != 0xC1 {
                return None;
            }
            name.extend(
                e[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c)),
            );
        }
        name.truncate(len);
        let bad = |u: &u16| *u < 0x20 || (*u < 0x80 && b"\"*/:<>?\\|".contains(&(*u as u8)));
        if name.is_empty() || name.iter().any(bad) {
            return None;
        }
        let (mut valid, size) = (u64_at(stream, 8)?, u64_at(stream, 24)?);
        let first = u32_at(stream, 20)?;
        let mut weak = !intact;
        if valid > size {
            valid = size;
            weak = true;
        }
        if deleted && size > self.max {
            return None;
        }
        let mut notes = Vec::new();
        if !intact {
            notes.push("The folder entry fails its checksum, so some details may be wrong.".into());
        }
        if valid < size {
            notes.push(format!(
                "Only the first {valid} bytes were ever written; the rest reads as zeros."
            ));
        }
        Some(Item {
            name: String::from_utf16_lossy(&name),
            is_dir: file[4] & 0x10 != 0,
            deleted,
            first,
            size,
            valid,
            contiguous: stream[1] & 2 != 0,
            modified: time(u32_at(file, 12)?, file[21], file[23]),
            notes,
            weak,
        })
    }
}

pub(crate) fn checksum(set: &[[u8; 32]]) -> u16 {
    let mut sum = 0u16;
    for (n, e) in set.iter().enumerate() {
        for (i, b) in e.iter().enumerate() {
            let b = match (n, i) {
                (0, 2 | 3) => continue,
                (_, 0) => b | USED,
                _ => *b,
            };
            sum = sum.rotate_right(1).wrapping_add(b.into());
        }
    }
    sum
}

fn time(stamp: u32, tens: u8, zone: u8) -> Option<i64> {
    let local = dos_time((stamp >> 16) as u16, stamp as u16)? + i64::from(tens.min(199) / 100);
    // Seven-bit signed count of quarter hours; without the top bit the zone
    // is unknown and local time is all there is.
    let quarters = if zone & 0x80 != 0 {
        i64::from((zone << 1) as i8 >> 1)
    } else {
        0
    };
    Some(local - quarters * 900)
}
