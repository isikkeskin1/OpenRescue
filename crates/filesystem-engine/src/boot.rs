//! Boot sector geometry and filesystem identification.

use crate::util::*;
use rescue_core::Source;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsKind {
    Fat12,
    Fat16,
    Fat32,
    ExFat,
    Ntfs,
    BitLocker,
    Ext,
    HfsPlus,
    Apfs,
}

impl fmt::Display for FsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Fat12 => "FAT12",
            Self::Fat16 => "FAT16",
            Self::Fat32 => "FAT32",
            Self::ExFat => "exFAT",
            Self::Ntfs => "NTFS",
            Self::BitLocker => "BitLocker",
            Self::Ext => "ext2/3/4",
            Self::HfsPlus => "HFS+",
            Self::Apfs => "APFS",
        })
    }
}

/// All offsets and lengths are bytes from the start of the volume.
#[derive(Debug, Clone)]
pub struct FatGeometry {
    pub kind: FsKind,
    pub fat: u64,
    pub fat_len: u64,
    pub fats: u8,
    /// FAT32 can name one copy as the only current one.
    pub active_fat: Option<u8>,
    pub media: u8,
    /// Fixed root folder of FAT12/16: offset and length.
    pub root: (u64, u64),
    pub root_cluster: u32,
    pub heap: u64,
    pub cluster: u64,
    pub clusters: u32,
    pub len: u64,
    pub backup: u64,
}

impl FatGeometry {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if u16_at(b, 510)? != 0xAA55 || !matches!(b[0], 0xEB | 0xE9) {
            return None;
        }
        let ss = u64::from(u16_at(b, 11)?);
        let spc = u64::from(u8_at(b, 13)?);
        let reserved = u64::from(u16_at(b, 14)?);
        let fats = u8_at(b, 16)?;
        let root_entries = u64::from(u16_at(b, 17)?);
        let media = u8_at(b, 21)?;
        if !matches!(ss, 512 | 1024 | 2048 | 4096)
            || !spc.is_power_of_two()
            || reserved == 0
            || !(1..=4).contains(&fats)
            || (media != 0xF0 && media < 0xF8)
        {
            return None;
        }
        let total = match u16_at(b, 19)? {
            0 => u64::from(u32_at(b, 32)?),
            n => u64::from(n),
        };
        let small_fat = u64::from(u16_at(b, 22)?);
        let fat_sectors = match small_fat {
            0 => u64::from(u32_at(b, 36)?),
            n => n,
        };
        let root_sectors = (root_entries * 32).div_ceil(ss);
        let root_at = reserved + u64::from(fats) * fat_sectors;
        let data = total.checked_sub(root_at + root_sectors)?;
        let clusters = u32::try_from(data / spc).ok()?;
        if clusters == 0 || fat_sectors == 0 {
            return None;
        }
        // The sector-count field, not the cluster count alone, tells FAT32
        // apart: undersized FAT32 volumes exist and use the FAT32 layout.
        let kind = match clusters {
            _ if small_fat == 0 && root_entries == 0 => FsKind::Fat32,
            0..4085 => FsKind::Fat12,
            4085..65525 => FsKind::Fat16,
            _ => return None,
        };
        let bits = match kind {
            FsKind::Fat12 => 12,
            FsKind::Fat16 => 16,
            _ => 32,
        };
        if (u64::from(clusters) + 2) * bits > fat_sectors * ss * 8 || clusters > 0x0FFF_FFF0 {
            return None;
        }
        let fat32 = kind == FsKind::Fat32;
        if !fat32 && root_entries == 0 {
            return None;
        }
        let flags = if fat32 { u16_at(b, 40)? } else { 0 };
        let backup = if fat32 { u64::from(u16_at(b, 50)?) } else { 0 };
        Some(Self {
            kind,
            fat: reserved * ss,
            fat_len: fat_sectors * ss,
            fats,
            active_fat: (flags & 0x80 != 0).then_some((flags & 15) as u8),
            media,
            root: (root_at * ss, root_entries * 32),
            root_cluster: if fat32 { u32_at(b, 44)? } else { 0 },
            heap: (root_at + root_sectors) * ss,
            cluster: spc * ss,
            clusters,
            len: total * ss,
            backup: backup * ss,
        })
    }

    fn present_at(&self, src: &dyn Source, base: u64) -> bool {
        let Some(at) = base.checked_add(self.fat) else {
            return false;
        };
        src.read_vec(at, 8).is_ok_and(|f| {
            f[0] == self.media
                && f[1] == 0xFF
                && match self.kind {
                    FsKind::Fat12 => f[2] == 0xFF,
                    FsKind::Fat16 => f[3] & 0x3F == 0x3F,
                    _ => f[2] == 0xFF && f[3] & 15 == 15 && f[4] >= 0xF8 && f[5..7] == [255; 2],
                }
        })
    }
}

#[derive(Debug, Clone)]
pub struct ExFatGeometry {
    pub fat: u64,
    pub heap: u64,
    pub cluster: u64,
    pub clusters: u32,
    pub root_cluster: u32,
    /// Which allocation bitmap is current.
    pub second_active: bool,
    pub len: u64,
    pub sector: u64,
}

impl ExFatGeometry {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.get(3..11)? != b"EXFAT   "
            || u16_at(b, 510)? != 0xAA55
            || b[11..64].iter().any(|x| *x != 0)
        {
            return None;
        }
        let (ss, sc) = (u8_at(b, 108)?, u8_at(b, 109)?);
        if !(9..=12).contains(&ss) || u32::from(ss) + u32::from(sc) > 25 {
            return None;
        }
        let sector = 1u64 << ss;
        let clusters = u32_at(b, 92)?;
        let len = u64_at(b, 72)?.checked_mul(sector)?;
        let second = u16_at(b, 106)? & 1 == 1 && u8_at(b, 110)? == 2;
        let fat_len = u64::from(u32_at(b, 84)?) * sector;
        let first_fat = u64::from(u32_at(b, 80)?) * sector;
        let g = Self {
            fat: first_fat + if second { fat_len } else { 0 },
            heap: u64::from(u32_at(b, 88)?) * sector,
            cluster: sector << sc,
            clusters,
            root_cluster: u32_at(b, 96)?,
            second_active: second,
            len,
            sector,
        };
        let end = u64::from(clusters)
            .checked_mul(g.cluster)?
            .checked_add(g.heap)?;
        let ok = clusters > 0
            && clusters <= 0xFFFF_FFF5
            && first_fat >= 24 * sector
            && fat_len >= (u64::from(clusters) + 2) * 4
            && g.heap >= g.fat + fat_len
            && end <= len;
        ok.then_some(g)
    }

    fn present_at(&self, src: &dyn Source, base: u64) -> bool {
        base.checked_add(self.fat)
            .and_then(|at| src.read_vec(at, 8).ok())
            .is_some_and(|f| f == [0xF8, 255, 255, 255, 255, 255, 255, 255])
    }
}

#[derive(Debug, Clone)]
pub struct NtfsGeometry {
    pub cluster: u64,
    pub clusters: u64,
    pub record: usize,
    pub mft: u64,
    pub mirror: u64,
    pub sector: u64,
    /// Without the backup boot sector that follows the volume.
    pub len: u64,
}

impl NtfsGeometry {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.get(3..11)? != b"NTFS    " || u16_at(b, 510)? != 0xAA55 {
            return None;
        }
        let sector = u64::from(u16_at(b, 11)?);
        let spc = match u8_at(b, 13)? {
            n if n.is_power_of_two() && n <= 128 => u64::from(n),
            // Large clusters are stored as a negative power of two.
            n if n >= 0xF0 => 1 << (256 - u32::from(n)),
            _ => return None,
        };
        let cluster = sector * spc;
        let record = match u8_at(b, 64)? as i8 {
            n if n > 0 => cluster.checked_mul(n as u64)?,
            n if (-16..=-9).contains(&n) => 1 << -n,
            _ => return None,
        };
        let sectors = u64_at(b, 40)?;
        let len = sectors.checked_mul(sector)?;
        let g = Self {
            cluster,
            clusters: sectors / spc,
            record: record as usize,
            mft: u64_at(b, 48)?.checked_mul(cluster)?,
            mirror: u64_at(b, 56)?.checked_mul(cluster)?,
            sector,
            len,
        };
        let ok = matches!(sector, 512 | 1024 | 2048 | 4096)
            && cluster <= 2 << 20
            && (512..=65536).contains(&record)
            && record.is_power_of_two()
            && len > 0
            && len < 1 << 62
            && g.mft > 0
            && g.mft < len;
        ok.then_some(g)
    }

    fn present_at(&self, src: &dyn Source, base: u64) -> bool {
        [self.mft, self.mirror].iter().any(|m| {
            base.checked_add(*m)
                .and_then(|at| src.read_vec(at, 4).ok())
                .is_some_and(|f| f == b"FILE")
        })
    }
}

#[derive(Debug, Clone)]
pub enum Geometry {
    Fat(FatGeometry),
    ExFat(ExFatGeometry),
    Ntfs(NtfsGeometry),
}

impl Geometry {
    pub fn parse(sector: &[u8]) -> Option<Self> {
        if is_bitlocker(sector) {
            return None;
        }
        NtfsGeometry::parse(sector)
            .map(Self::Ntfs)
            .or_else(|| ExFatGeometry::parse(sector).map(Self::ExFat))
            .or_else(|| FatGeometry::parse(sector).map(Self::Fat))
    }
    pub fn kind(&self) -> FsKind {
        match self {
            Self::Fat(g) => g.kind,
            Self::ExFat(_) => FsKind::ExFat,
            Self::Ntfs(_) => FsKind::Ntfs,
        }
    }
    /// Bytes the volume occupies, including the NTFS backup boot sector.
    pub fn len(&self) -> u64 {
        match self {
            Self::Fat(g) => g.len,
            Self::ExFat(g) => g.len,
            Self::Ntfs(g) => g.len + g.sector,
        }
    }
    /// Distance from the start of the volume to its backup boot sector.
    fn backup(&self) -> Option<u64> {
        match self {
            Self::Fat(g) => (g.backup > 0).then_some(g.backup),
            Self::ExFat(g) => Some(12 * g.sector),
            Self::Ntfs(g) => Some(g.len),
        }
    }
    fn present_at(&self, src: &dyn Source, base: u64) -> bool {
        match self {
            Self::Fat(g) => g.present_at(src, base),
            Self::ExFat(g) => g.present_at(src, base),
            Self::Ntfs(g) => g.present_at(src, base),
        }
    }
    /// Start of the volume this boot sector, found at `at`, really describes.
    /// A backup copy is resolved to the volume it belongs to.
    pub fn volume_start(&self, src: &dyn Source, at: u64) -> Option<u64> {
        let from_backup = self
            .backup()
            .and_then(|d| at.checked_sub(d))
            .filter(|base| self.present_at(src, *base));
        from_backup.or_else(|| self.present_at(src, at).then_some(at))
    }
}

fn is_bitlocker(b: &[u8]) -> bool {
    // BitLocker To Go looks like FAT32 and is known by this GUID instead.
    const GUID: [u8; 16] = [
        0x3B, 0xD6, 0x67, 0x49, 0x29, 0x2E, 0xD8, 0x4A, 0x83, 0x99, 0xF6, 0xA3, 0x39, 0xE3, 0xD0,
        0x01,
    ];
    b.get(3..11) == Some(b"-FVE-FS-") || b.get(424..440) == Some(&GUID)
}

/// Filesystems whose first sector is a boot sector.
pub fn boot_kind(src: &dyn Source) -> Option<FsKind> {
    let sector = src.read_vec(0, 512).ok()?;
    if is_bitlocker(&sector) {
        return Some(FsKind::BitLocker);
    }
    Geometry::parse(&sector).map(|g| g.kind())
}

/// Geometry from the boot sector, or from its backup when it is damaged.
/// The flag is true when the backup was used.
pub fn geometry(src: &dyn Source) -> Option<(Geometry, bool)> {
    let first = src.read_vec(0, 512).ok();
    if let Some(s) = &first {
        if is_bitlocker(s) {
            return None;
        }
        if let Some(g) = Geometry::parse(s) {
            return Some((g, false));
        }
    }
    let len = src.len();
    let places = [
        Some(6 * 512),
        Some(6 * 4096),
        Some(12 * 512),
        Some(12 * 4096),
        len.checked_sub(512),
        len.checked_sub(4096),
    ];
    places.into_iter().flatten().find_map(|at| {
        let g = Geometry::parse(&src.read_vec(at, 512).ok()?)?;
        (at > 0 && g.backup() == Some(at) && g.present_at(src, 0)).then_some((g, true))
    })
}

/// Names the filesystem that starts at offset 0 of `src`, if any.
pub fn identify(src: &dyn Source) -> Option<FsKind> {
    if let Some(k) = boot_kind(src) {
        return Some(k);
    }
    if src.read_vec(32, 4).is_ok_and(|m| m == b"NXSB") {
        return Some(FsKind::Apfs);
    }
    if let Ok(b) = src.read_vec(1024, 1024) {
        let version = u16::from_be_bytes([b[2], b[3]]);
        if (&b[..2] == b"H+" && version == 4) || (&b[..2] == b"HX" && version == 5) {
            return Some(FsKind::HfsPlus);
        }
        let ext = u16_at(&b, 56) == Some(0xEF53)
            && u32_at(&b, 0) != Some(0)
            && u32_at(&b, 4) != Some(0)
            && u32_at(&b, 24).is_some_and(|n| n <= 6);
        if ext {
            return Some(FsKind::Ext);
        }
    }
    geometry(src).map(|(g, _)| g.kind())
}
