use crate::Context;
use crate::boot::{FatGeometry, FsKind};
use crate::cluster::{self, Format, Item, Link, Root, Volume, Width};
use crate::util::*;
use rescue_core::{Result, ScanReport};
use std::cell::Cell;

pub fn scan(cx: &Context, g: &FatGeometry) -> Result<ScanReport> {
    let width = match g.kind {
        FsKind::Fat12 => Width::F12,
        FsKind::Fat16 => Width::F16,
        _ => Width::F32,
    };
    let copy = |i: u8| g.fat + u64::from(i) * g.fat_len;
    let looks_right = |i: &u8| {
        cx.src
            .read_vec(copy(*i), 2)
            .is_ok_and(|b| b == [g.media, 0xFF])
    };
    let mut warnings = vec![
        "FAT stores local time without a time zone, so dates are shown as if they were UTC.".into(),
    ];
    let named = g.active_fat.filter(|i| *i < g.fats);
    let current = named.or_else(|| (0..g.fats).find(looks_right)).unwrap_or(0);
    if named.is_none() && current > 0 {
        warnings.push("The first allocation table is damaged; its copy was used.".into());
    }
    let mut vol = Volume::new(cx.src, g.heap, g.cluster, g.clusters, copy(current), width);
    if vol.count < g.clusters {
        warnings.push(cluster::SHORT_SOURCE.into());
    }
    let mut alloc = Bitmap::new(u64::from(vol.count) + 2);
    for c in 2..vol.count + 2 {
        if c % 65536 == 2 {
            cx.job.check()?;
        }
        if vol.link(c) != Link::Free {
            alloc.set(c.into());
        }
    }
    alloc.index();
    vol.alloc = alloc;
    let root = match width {
        Width::F32 => Root::Cluster(g.root_cluster),
        _ => Root::Fixed {
            offset: g.root.0,
            len: g.root.1,
        },
    };
    let format = Fat {
        fat32: width == Width::F32,
        probes: Cell::new(1 << 20),
    };
    cluster::scan(cx, &vol, &format, root, warnings)
}

struct Fat {
    fat32: bool,
    /// Reads left for guessing erased start locations, over the whole scan.
    probes: Cell<u32>,
}

const DOTS: [&[u8; 11]; 2] = [b".          ", b"..         "];

impl Format for Fat {
    const NAME: &'static str = "FAT";

    fn feed(
        &self,
        pending: &mut Vec<[u8; 32]>,
        e: &[u8; 32],
        _lost: bool,
        out: &mut Vec<Item>,
    ) -> bool {
        if e[0] == 0 {
            pending.clear();
            return true;
        }
        let attr = e[11];
        if attr & 0x3F == 0x0F {
            if pending.len() == 20 {
                pending.remove(0);
            }
            pending.push(*e);
            return false;
        }
        let long = std::mem::take(pending);
        if attr & 0xC8 != 0 || e[0] == b'.' || !plausible_short(e) {
            return false;
        }
        let deleted = e[0] == 0xE5;
        let mut notes = Vec::new();
        let name = match long_name(&long, e) {
            Some(n) => n,
            None => {
                if deleted {
                    notes.push(
                        "Deletion erased the first letter of the name; it is shown as _.".into(),
                    );
                }
                if e[usize::from(deleted)..11].iter().any(|b| *b >= 0x80) {
                    notes.push(
                        "Letters of the short name that depend on an unknown code page are \
                         shown as _."
                            .into(),
                    );
                }
                short_name(e)
            }
        };
        let half = |o| u32::from(u16::from_le_bytes([e[o], e[o + 1]]));
        let size = u64::from(half(28) | half(30) << 16);
        out.push(Item {
            name,
            is_dir: attr & 0x10 != 0,
            deleted,
            first: half(26) | if self.fat32 { half(20) << 16 } else { 0 },
            size: if attr & 0x10 != 0 { 0 } else { size },
            valid: size,
            contiguous: false,
            modified: dos_time(half(24) as u16, half(22) as u16),
            notes,
            weak: false,
        });
        false
    }

    fn accepts(&self, _vol: &Volume, data: &[u8], cluster: u32, nth: u64) -> bool {
        if nth == 0 {
            return self.is_head(data, cluster);
        }
        // A continuation has no signature of its own, so all of it must make
        // sense as entries.
        let mut used = 0;
        for e in data.as_chunks::<32>().0 {
            if e[0] == 0 {
                break;
            }
            let long = e[11] == 0x0F && e[12] == 0 && e[26..28] == [0, 0];
            // Reserved bits and the hundredths field rule out ordinary text.
            let short = e[11] & 0xC0 == 0
                && e[12] & 0xE7 == 0
                && e[13] < 200
                && e[0] != b'.'
                && plausible_short(e);
            if !long && !short {
                return false;
            }
            used += 1;
        }
        used > 0
    }

    fn is_lost_folder(&self, vol: &Volume, head: &[u8], cluster: u32) -> bool {
        if self.is_head(head, cluster) {
            return true;
        }
        // Later pieces of a scattered folder have no `.` entry. Every file in
        // one must carry a real date and a possible location.
        if !self.accepts(vol, head, cluster, 1) {
            return false;
        }
        let (mut pending, mut items) = (Vec::new(), Vec::new());
        for e in head.as_chunks::<32>().0 {
            if self.feed(&mut pending, e, true, &mut items) {
                break;
            }
        }
        !items.is_empty()
            && items
                .iter()
                .all(|i| i.modified.is_some() && (vol.valid(i.first) || i.size == 0))
    }

    fn parent(&self, head: &[u8]) -> Option<u32> {
        head.starts_with(DOTS[0])
            .then(|| self.start_of(head.get(32..64)?))
            .flatten()
    }

    fn locate(&self, vol: &Volume, item: &mut Item, parent: u32) -> bool {
        // Windows clears the upper half of the start cluster when it deletes
        // a file on FAT32. That matters only where clusters go beyond 16 bits.
        let last = u64::from(vol.count) + 1;
        if !self.fat32 || item.first > 0xFFFF || last <= 0xFFFF || (item.size == 0 && !item.is_dir)
        {
            return true;
        }
        let low = item.first;
        let probe = |want: &dyn Fn(&[u8], u32) -> bool| {
            let mut hits = Vec::new();
            for high in 0..=(last >> 16) as u32 {
                let c = high << 16 | low;
                if !vol.is_free(c) || self.probes.get() == 0 {
                    continue;
                }
                self.probes.set(self.probes.get() - 1);
                if vol.read(c, 512).is_some_and(|d| want(&d, c)) {
                    hits.push(c);
                }
            }
            hits
        };
        if item.is_dir {
            // A folder names itself and its parent, so a match is proof.
            let hits = probe(&|d, c| {
                self.is_head(d, c) && self.parent(d).is_some_and(|p| p == parent || p == 0)
            });
            if let [only] = hits[..] {
                item.first = only;
            }
            return true;
        }
        let Some((at, magic)) = signature(&item.name) else {
            return false;
        };
        let hits = probe(&|d, _| d.get(at..at + magic.len()) == Some(magic));
        match hits[..] {
            [only] if only == low => true,
            [only] => {
                item.first = only;
                item.notes.push(
                    "The start location was completed by finding the only free place whose \
                     content matches this file type."
                        .into(),
                );
                false
            }
            _ => false,
        }
    }
}

impl Fat {
    fn start_of(&self, e: &[u8]) -> Option<u32> {
        let high = if self.fat32 { u16_at(e, 20)? } else { 0 };
        Some(u32::from(high) << 16 | u32::from(u16_at(e, 26)?))
    }
    /// The first cluster of a folder starts with `.` naming itself and `..`.
    fn is_head(&self, d: &[u8], cluster: u32) -> bool {
        d.len() >= 64
            && d[..11] == DOTS[0][..]
            && d[32..43] == DOTS[1][..]
            && d[11] & 0xD8 == 0x10
            && d[43] & 0xD8 == 0x10
            && self.start_of(d) == Some(cluster)
    }
}

/// Leading bytes that identify common file types by extension.
fn signature(name: &str) -> Option<(usize, &'static [u8])> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" => (0, &[0xFF, 0xD8, 0xFF]),
        "png" => (0, b"\x89PNG\r\n\x1a\n"),
        "gif" => (0, b"GIF8"),
        "pdf" => (0, b"%PDF-"),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "apk" => (0, b"PK\x03\x04"),
        "doc" | "xls" | "ppt" => (0, &[0xD0, 0xCF, 0x11, 0xE0]),
        "mp4" | "m4v" | "m4a" | "mov" | "3gp" | "heic" => (4, b"ftyp"),
        "avi" | "wav" | "webp" => (0, b"RIFF"),
        "rar" => (0, b"Rar!"),
        "7z" => (0, b"7z\xBC\xAF\x27\x1C"),
        _ => return None,
    })
}

fn legal_short(b: u8) -> bool {
    b >= 0x20 && b != 0x7F && !b"\"*+,./:;<=>?[\\]|".contains(&b)
}

fn plausible_short(e: &[u8; 32]) -> bool {
    let first = e[0] == 0xE5 || e[0] == 0x05 || (legal_short(e[0]) && e[0] != b' ');
    first && e[1..11].iter().all(|b| legal_short(*b))
}

fn short_name(e: &[u8; 32]) -> String {
    let text = |r: &[u8], lower: bool| -> String {
        let s: String = r
            .iter()
            .map(|b| if b.is_ascii() { *b as char } else { '_' })
            .collect();
        let s = s.trim_end().to_string();
        if lower { s.to_ascii_lowercase() } else { s }
    };
    let mut raw = [0; 11];
    raw.copy_from_slice(&e[..11]);
    // 05 stands for a real first byte of E5; both end up outside ASCII.
    if matches!(raw[0], 0xE5 | 0x05) {
        raw[0] = b'_';
    }
    let base = text(&raw[..8], e[12] & 8 != 0);
    let ext = text(&raw[8..], e[12] & 16 != 0);
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

pub(crate) fn checksum(short: &[u8]) -> u8 {
    short
        .iter()
        .fold(0u8, |s, b| s.rotate_right(1).wrapping_add(*b))
}

/// The 13 characters of a long-name entry.
fn units(e: &[u8; 32]) -> impl Iterator<Item = u16> + '_ {
    [1..11, 14..26, 28..32]
        .into_iter()
        .flatten()
        .step_by(2)
        .map(|i| u16::from_le_bytes([e[i], e[i + 1]]))
}

/// Joins the long-name entries stored just before short entry `e`, if they
/// provably belong to it.
fn long_name(long: &[[u8; 32]], e: &[u8; 32]) -> Option<String> {
    let deleted = e[0] == 0xE5;
    let sum = long.last()?[13];
    let mut name: Vec<u16> = Vec::new();
    let mut complete = false;
    for (part, seq) in long.iter().rev().zip(1u8..) {
        if part[13] != sum {
            break;
        }
        // Deletion replaces the sequence number, so order is by position.
        if deleted != (part[0] == 0xE5) || (!deleted && part[0] & 0x3F != seq) {
            break;
        }
        let all: Vec<u16> = units(part).collect();
        let used = all.iter().position(|u| *u == 0).unwrap_or(13);
        name.extend(&all[..used]);
        if used < 13 || (!deleted && part[0] & 0x40 != 0) {
            complete = true;
            break;
        }
    }
    if name.is_empty() || (!deleted && !complete) {
        return None;
    }
    let text = String::from_utf16_lossy(&name);
    if !deleted {
        return (checksum(&e[..11]) == sum).then_some(text);
    }
    // The checksum covers the erased first letter. Exactly one byte satisfies
    // it, and that byte must agree with the long name.
    let mut short = [0; 11];
    short.copy_from_slice(&e[..11]);
    let first = (0..=255u8).find(|b| {
        short[0] = *b;
        checksum(&short) == sum
    })?;
    let start = text.chars().find(|c| !matches!(c, '.' | ' '))?;
    let agrees = if start.is_ascii_alphanumeric() {
        first == start.to_ascii_uppercase() as u8
    } else {
        first == 0x05 || (legal_short(first) && first != b' ')
    };
    // A cut-off name would show in the extension.
    let ext: String = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
    let long_ext = text.rsplit_once('.').map_or("", |(_, x)| x);
    let same_ext = !long_ext.is_ascii()
        || !ext.is_ascii()
        || !long_ext.bytes().all(|b| b.is_ascii_alphanumeric())
        || long_ext
            .chars()
            .take(3)
            .collect::<String>()
            .eq_ignore_ascii_case(&ext);
    (agrees && same_ext).then_some(text)
}
