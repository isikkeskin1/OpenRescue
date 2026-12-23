//! MBR and GPT partition tables, and volumes a table no longer mentions.

use crate::boot::{FsKind, Geometry, boot_kind, identify};
use crate::util::*;
use rescue_core::{Job, Result, Source, Window};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    /// No partition table. A filesystem may fill the whole source.
    None,
    Mbr,
    Gpt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    /// Slot in the table, from 1. MBR logical partitions start at 5. Zero for
    /// a volume without a table; lost volumes are counted from 1.
    pub index: u32,
    /// Byte offset in the source.
    pub start: u64,
    /// Length in bytes, clipped to the source.
    pub len: u64,
    /// Declared type in plain words, or its raw code when unknown.
    pub kind: String,
    /// GPT partition name.
    pub name: Option<String>,
    /// Filesystem actually found at `start`.
    pub fs: Option<FsKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionTable {
    pub scheme: Scheme,
    pub sector_size: u32,
    pub partitions: Vec<Partition>,
    pub warnings: Vec<String>,
}

/// Reads the partition table. A source without one yields [`Scheme::None`],
/// with a single partition when a filesystem starts at offset 0.
pub fn list_partitions(src: &dyn Source) -> Result<PartitionTable> {
    let mut table = PartitionTable {
        scheme: Scheme::None,
        sector_size: 512,
        partitions: Vec::new(),
        warnings: Vec::new(),
    };
    // A boot sector carries the same 55AA mark as an MBR, so it is ruled out
    // first. Other filesystems leave sector 0 free, so there the table wins.
    if boot_kind(src).is_none() {
        let mbr = src.read_vec(0, 512).ok().filter(|b| is_mbr(b));
        let ordinary = mbr.as_ref().is_some_and(|b| {
            let types: Vec<u8> = (0..4).map(|i| b[446 + i * 16 + 4]).collect();
            types.iter().any(|t| *t != 0) && !types.contains(&0xEE)
        });
        if !ordinary && read_gpt(src, &mut table) {
            prune(&mut table, src.len());
            return Ok(table);
        }
        if let Some(b) = mbr.filter(|_| ordinary) {
            read_mbr(src, &b, &mut table);
            prune(&mut table, src.len());
            if !table.partitions.is_empty() {
                table.scheme = Scheme::Mbr;
                return Ok(table);
            }
        }
    }
    if let Some(fs) = identify(src) {
        table.partitions.push(Partition {
            index: 0,
            start: 0,
            len: src.len(),
            kind: "Whole source, no partition table".into(),
            name: None,
            fs: Some(fs),
        });
    }
    Ok(table)
}

/// Partitions do not overlap in a sound table. Overlapping ones are kept in
/// case only one of them is wrong, but a hostile table could list the whole
/// disk thousands of times, and callers scan every partition.
fn prune(table: &mut PartitionTable, disk: u64) {
    const MAX_COVER: u64 = 4;
    const MAX_WARNINGS: usize = 20;
    let mut seen = HashSet::new();
    let mut room = disk.saturating_mul(MAX_COVER);
    let before = table.partitions.len();
    table.partitions.retain(|p| {
        let keep = p.len <= room && seen.insert((p.start, p.len));
        if keep {
            room -= p.len;
        }
        keep
    });
    let dropped = before - table.partitions.len();
    let more = table.warnings.len().saturating_sub(MAX_WARNINGS);
    if more > 0 {
        table.warnings.truncate(MAX_WARNINGS);
        table
            .warnings
            .push(format!("{more} more problems of this kind were found."));
    }
    if dropped > 0 {
        table.warnings.push(format!(
            "{dropped} partitions were left out because they repeat or overlap others; the table \
             is damaged."
        ));
    }
}

fn is_mbr(b: &[u8]) -> bool {
    b[510..512] == [0x55, 0xAA] && (0..4).all(|i| matches!(b[446 + i * 16], 0 | 0x80))
}

fn add(
    src: &dyn Source,
    table: &mut PartitionTable,
    index: u32,
    range: Option<(u64, u64)>,
    kind: String,
    name: Option<String>,
) {
    let Some((start, len)) = range.filter(|(s, l)| *s < src.len() && *l > 0) else {
        table.warnings.push(format!(
            "Partition {index} lies outside the source and was left out."
        ));
        return;
    };
    let clipped = len.min(src.len() - start);
    if clipped < len {
        table.warnings.push(format!(
            "Partition {index} continues past the end of the source; the image may be incomplete."
        ));
    }
    table.partitions.push(Partition {
        index,
        start,
        len: clipped,
        kind,
        name,
        fs: identify(&Window::new(src, start, clipped)),
    });
}

type Entry = (u8, u64, u64);

/// Type, first sector and sector count of one MBR slot.
fn mbr_entry(b: &[u8], i: usize) -> Option<Entry> {
    let e = b.get(446 + i * 16..462 + i * 16)?;
    let (kind, start, count) = (e[4], u32_at(e, 8)?, u32_at(e, 12)?);
    (kind != 0 && count > 0).then_some((kind, start.into(), count.into()))
}

fn is_extended(kind: u8) -> bool {
    matches!(kind, 0x05 | 0x0F | 0x85)
}

fn read_mbr(src: &dyn Source, b: &[u8], table: &mut PartitionTable) {
    let primary: Vec<(u32, Entry)> = (0..4)
        .filter_map(|i| Some((i as u32 + 1, mbr_entry(b, i)?)))
        .collect();
    // An MBR does not say how large its sectors are. The size that puts a
    // known structure at a partition start is the right one.
    let fits = |ss: u64| {
        primary.iter().any(|(_, (kind, start, count))| {
            if is_extended(*kind) {
                *start > 0
                    && src
                        .read_vec(start * ss, 512)
                        .is_ok_and(|b| b[510..512] == [0x55, 0xAA])
            } else {
                *start > 0 && identify(&Window::new(src, start * ss, count * ss)).is_some()
            }
        })
    };
    let ss: u64 = if !fits(512) && fits(4096) { 4096 } else { 512 };
    table.sector_size = ss as u32;
    let mut logical = 5;
    for (index, (kind, start, count)) in primary {
        if start == 0 {
            table
                .warnings
                .push(format!("Partition {index} has no valid start."));
        } else if is_extended(kind) {
            read_extended(src, start, ss, &mut logical, table);
        } else {
            let range = Some((start * ss, count * ss));
            add(src, table, index, range, mbr_kind(kind), None);
        }
    }
}

fn read_extended(
    src: &dyn Source,
    first: u64,
    ss: u64,
    logical: &mut u32,
    table: &mut PartitionTable,
) {
    let mut seen = HashSet::new();
    let mut at = first;
    loop {
        if !seen.insert(at) || seen.len() > 1024 {
            table
                .warnings
                .push("The list of logical partitions loops; reading stopped.".into());
            return;
        }
        let Some(b) = src
            .read_vec(at * ss, 512)
            .ok()
            .filter(|b| b[510..512] == [0x55, 0xAA])
        else {
            table
                .warnings
                .push("The list of logical partitions is damaged; some may be missing.".into());
            return;
        };
        if let Some((kind, start, count)) = mbr_entry(&b, 0).filter(|e| !is_extended(e.0)) {
            let range = Some(((at + start) * ss, count * ss));
            add(src, table, *logical, range, mbr_kind(kind), None);
            *logical += 1;
        }
        // Links are relative to the first extended sector, not to this one.
        match mbr_entry(&b, 1).filter(|e| is_extended(e.0)) {
            Some((_, next, _)) => at = first + next,
            None => return,
        }
    }
}

fn mbr_kind(kind: u8) -> String {
    match kind {
        0x01 => "FAT12",
        0x04 | 0x06 | 0x0E => "FAT16",
        0x07 => "NTFS or exFAT",
        0x0B | 0x0C => "FAT32",
        0x27 => "Windows recovery",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0xAF => "Apple HFS+",
        0xEF => "EFI system",
        k => return format!("Type 0x{k:02X}"),
    }
    .into()
}

/// Returns true when a GPT was recognised, even if no copy was usable.
fn read_gpt(src: &dyn Source, table: &mut PartitionTable) -> bool {
    let mut seen_signature = false;
    for ss in [512u64, 4096] {
        let backup = (src.len() / ss).saturating_sub(1);
        // The primary header may name a backup elsewhere, for example when an
        // image was extended after it was partitioned.
        let named = src
            .read_vec(ss, 40)
            .ok()
            .filter(|h| h.starts_with(b"EFI PART"))
            .and_then(|h| u64_at(&h, 32));
        let copies = [Some(1), Some(backup), named];
        for (n, lba) in copies.into_iter().flatten().enumerate() {
            let Some(at) = lba.checked_mul(ss) else {
                continue;
            };
            if src.read_vec(at, 8).is_ok_and(|s| s == b"EFI PART") {
                seen_signature = true;
                table.sector_size = ss as u32;
            }
            let Some(entries) = gpt_entries(src, lba, ss) else {
                continue;
            };
            table.scheme = Scheme::Gpt;
            table.sector_size = ss as u32;
            if n > 0 {
                table
                    .warnings
                    .push("The main partition table is damaged; the backup copy was used.".into());
            }
            for (index, e) in entries {
                let range = (|| {
                    let (first, last) = (u64_at(&e, 32)?, u64_at(&e, 40)?);
                    let count = last.checked_sub(first)?.checked_add(1)?;
                    Some((first.checked_mul(ss)?, count.checked_mul(ss)?))
                })();
                let units: Vec<u16> = e[56..128]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .take_while(|u| *u != 0)
                    .collect();
                let name = (!units.is_empty()).then(|| String::from_utf16_lossy(&units));
                add(src, table, index, range, gpt_kind(&e[..16]), name);
            }
            return true;
        }
    }
    if seen_signature {
        table.scheme = Scheme::Gpt;
        table.warnings.push(
            "Both copies of the partition table are damaged. Search for lost partitions instead."
                .into(),
        );
    }
    seen_signature
}

/// Used entries of one GPT copy, if both of its checksums match.
fn gpt_entries(src: &dyn Source, lba: u64, ss: u64) -> Option<Vec<(u32, Vec<u8>)>> {
    let mut h = src.read_vec(lba.checked_mul(ss)?, ss as usize).ok()?;
    let size = u32_at(&h, 12)? as usize;
    if !h.starts_with(b"EFI PART") || !(92..=h.len()).contains(&size) || u64_at(&h, 24)? != lba {
        return None;
    }
    let crc = u32_at(&h, 16)?;
    h[16..20].fill(0);
    if crc32fast::hash(&h[..size]) != crc {
        return None;
    }
    let at = u64_at(&h, 72)?.checked_mul(ss)?;
    let (count, each) = (u32_at(&h, 80)?, u32_at(&h, 84)? as usize);
    let bytes = (count as usize).checked_mul(each)?;
    if !(128..=4096).contains(&each) || bytes > 4 << 20 {
        return None;
    }
    let raw = src.read_vec(at, bytes).ok()?;
    if crc32fast::hash(&raw) != u32_at(&h, 88)? {
        return None;
    }
    Some(
        raw.chunks_exact(each)
            .zip(1..)
            .filter(|(e, _)| e[..16] != [0; 16])
            .map(|(e, i)| (i, e.to_vec()))
            .collect(),
    )
}

fn gpt_kind(g: &[u8]) -> String {
    let hex = |r: &[u8]| r.iter().map(|b| format!("{b:02X}")).collect::<String>();
    let rev = |r: &[u8]| hex(&r.iter().rev().copied().collect::<Vec<_>>());
    let id = format!(
        "{}-{}-{}-{}-{}",
        rev(&g[..4]),
        rev(&g[4..6]),
        rev(&g[6..8]),
        hex(&g[8..10]),
        hex(&g[10..16])
    );
    match id.as_str() {
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" => "EFI system".into(),
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => "Microsoft reserved".into(),
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" => "Basic data".into(),
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC" => "Windows recovery".into(),
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4" => "Linux".into(),
        "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F" => "Linux swap".into(),
        "48465300-0000-11AA-AA11-00306543ECAC" => "Apple HFS+".into(),
        "7C3457EF-0000-11AA-AA11-00306543ECAC" => "Apple APFS".into(),
        _ => id,
    }
}

/// Searches the space no partition covers for FAT, exFAT and NTFS volumes.
///
/// A boot sector counts only if the structures it points to are present. A
/// backup boot sector is resolved to the start of its volume. Volumes nested
/// inside one that was found, such as disk images stored as files, are not
/// reported.
pub fn find_lost_partitions(src: &dyn Source, job: &Job) -> Result<Vec<Partition>> {
    const CHUNK: u64 = 1 << 20;
    let mut covered: Vec<(u64, u64)> = list_partitions(src)?
        .partitions
        .iter()
        .map(|p| (p.start, p.start + p.len))
        .collect();
    covered.sort_unstable();
    covered.push((src.len(), src.len()));
    let mut gaps = Vec::new();
    let mut from = 0u64;
    for (start, end) in covered {
        if start > from {
            gaps.push((from, start));
        }
        from = from.max(end);
    }
    job.set_total(gaps.iter().map(|(a, b)| b - a).sum());

    let mut found: Vec<Partition> = Vec::new();
    let mut done = 0;
    for (gap, end) in gaps {
        let mut at = gap.next_multiple_of(512);
        while at + 512 <= end {
            job.check()?;
            job.set_done(done + (at - gap));
            let len = CHUNK.min(end - at) & !511;
            let mut next = at + len;
            // An unreadable chunk is retried by sector so that one bad sector
            // does not hide a boot sector beside it.
            let chunk = src.read_vec(at, len as usize).ok();
            for i in 0..len / 512 {
                let pos = at + i * 512;
                let single;
                let sector = match &chunk {
                    Some(c) => &c[(i * 512) as usize..(i as usize + 1) * 512],
                    None => match src.read_vec(pos, 512) {
                        Ok(s) => {
                            single = s;
                            &single[..]
                        }
                        Err(_) => continue,
                    },
                };
                if sector[510..] != [0x55, 0xAA] {
                    continue;
                }
                let Some(g) = Geometry::parse(sector) else {
                    continue;
                };
                let Some(start) = g.volume_start(src, pos) else {
                    continue;
                };
                let floor = found.last().map_or(gap, |p| gap.max(p.start + p.len));
                if start < floor {
                    continue;
                }
                let len = g.len().min(src.len() - start);
                found.push(Partition {
                    index: found.len() as u32 + 1,
                    start,
                    len,
                    kind: "Lost volume".into(),
                    name: None,
                    fs: Some(g.kind()),
                });
                next = (start + len).max(pos + 512).next_multiple_of(512);
                break;
            }
            at = next;
        }
        done += end - gap;
        job.set_done(done);
    }
    Ok(found)
}
