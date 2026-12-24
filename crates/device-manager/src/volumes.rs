//! Windows volumes and raw, read-only access to them.

mod aligned;
#[cfg(windows)]
mod win;

use crate::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Fixed,
    /// As Windows reports it. Many USB hard disks report as fixed.
    Removable,
    Network,
    Optical,
    RamDisk,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    /// Such as `E:\`.
    pub root: String,
    /// `None` when unlabelled or when there is no readable medium.
    pub label: Option<String>,
    pub filesystem: Option<String>,
    pub kind: DriveKind,
    /// Bytes. `None` when it could not be read, such as an empty card reader.
    pub total: Option<u64>,
    /// Bytes available to the current user.
    pub free: Option<u64>,
}

/// A whole disk, which may hold several volumes or none that Windows knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    /// The number in `\\.\PhysicalDriveN`.
    pub number: u32,
    /// Maker and model as the disk reports them.
    pub model: Option<String>,
    pub total: Option<u64>,
}

/// Lists physical disks. Needs no administrator rights, unlike reading them.
pub fn list_disks() -> Result<Vec<Disk>> {
    #[cfg(windows)]
    {
        Ok(win::list_disks())
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

/// Lists drive letters. A drive that cannot be queried is still listed.
pub fn list_volumes() -> Result<Vec<Volume>> {
    #[cfg(windows)]
    {
        win::list_volumes()
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

/// Bytes the current user can still write to the volume holding `path`, which
/// must be an existing folder. `None` when it cannot be determined.
pub fn free_space(path: &std::path::Path) -> Option<u64> {
    #[cfg(windows)]
    {
        win::free_space(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Number of the physical disk that holds the volume at `root`. `None` when it
/// spans several disks or cannot be asked. Needs no administrator rights.
pub fn disk_number(root: &str) -> Option<u32> {
    #[cfg(windows)]
    {
        win::disk_number(drive_letter(root).ok()?)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        None
    }
}

#[cfg(not(windows))]
fn unsupported() -> crate::Error {
    rescue_core::Error::Unsupported("volume and disk access is implemented for Windows only".into())
        .into()
}

#[cfg(windows)]
fn drive_letter(root: &str) -> Result<char> {
    let mut chars = root.chars();
    match (chars.next(), chars.as_str()) {
        (Some(c), ":" | ":\\") if c.is_ascii_alphabetic() => Ok(c.to_ascii_uppercase()),
        _ => Err(crate::Error::InvalidInput(format!(
            "{root:?} is not a drive root such as E:\\"
        ))),
    }
}

macro_rules! raw_source {
    ($name:ident) => {
        impl $name {
            /// Logical sector size used to align reads.
            pub fn sector_size(&self) -> u32 {
                self.0.sector
            }
        }

        impl rescue_core::Source for $name {
            fn len(&self) -> u64 {
                self.0.len
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> rescue_core::Result<usize> {
                self.0.read_at(offset, buf)
            }
        }
    };
}

/// A mounted volume, `\\.\E:`, opened for reading only.
pub struct RawVolume(Device);

/// A whole disk, `\\.\PhysicalDriveN`, opened for reading only.
pub struct RawDisk(Device);

raw_source!(RawVolume);
raw_source!(RawDisk);

// Never constructed elsewhere, where opening reports Unsupported.
#[cfg_attr(not(windows), allow(dead_code))]
struct Device {
    #[cfg(windows)]
    file: std::fs::File,
    len: u64,
    sector: u32,
}

impl Device {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> rescue_core::Result<usize> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            // `seek_read` passes the offset in OVERLAPPED, so concurrent reads
            // do not depend on a shared file pointer.
            aligned::read(self.len, self.sector, offset, buf, |at, dst| {
                self.file.seek_read(dst, at)
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (offset, buf);
            Err(rescue_core::Error::Unsupported(
                "raw access is implemented for Windows only".into(),
            ))
        }
    }
}

impl RawVolume {
    pub fn open(root: &str) -> Result<Self> {
        #[cfg(windows)]
        {
            let letter = drive_letter(root)?;
            win::open_device(&format!(r"\\.\{letter}:"), true).map(Self)
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            Err(unsupported())
        }
    }
}

impl RawDisk {
    pub fn open(number: u32) -> Result<Self> {
        #[cfg(windows)]
        {
            win::open_device(&format!(r"\\.\PhysicalDrive{number}"), false).map(Self)
        }
        #[cfg(not(windows))]
        {
            let _ = number;
            Err(unsupported())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn only_drive_roots_are_accepted() {
        assert_eq!(drive_letter("e:").unwrap(), 'E');
        assert_eq!(drive_letter("E:\\").unwrap(), 'E');
        for bad in ["", "E", "EE:", r"\\.\E:", r"E:\dir", "1:", "é:"] {
            assert!(drive_letter(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn this_computers_own_drive_answers_without_rights() {
        let root = format!("{}\\", std::env::var("SystemDrive").unwrap());
        assert!(free_space(root.as_ref()).unwrap() > 0);
        assert!(disk_number(&root).is_some());
        assert_eq!(disk_number("nonsense"), None);
    }
}
