//! The only unsafe code in this crate: Win32 calls on locals we own.
#![allow(unsafe_code)]

use super::{Device, Disk, DriveKind, Volume};
use crate::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY, FSCTL_ALLOW_EXTENDED_DASD_IO, GET_LENGTH_INFORMATION,
    IOCTL_DISK_GET_DRIVE_GEOMETRY, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_LENGTH_INFO,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_NUMBER,
};

/// Stops Windows showing "insert a disk" boxes on this thread while alive.
struct QuietErrors(u32);

impl QuietErrors {
    fn new() -> Self {
        let mut old = 0;
        // SAFETY: `old` is a valid out-pointer for the duration of the call.
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old) };
        Self(old)
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        // SAFETY: a null out-pointer is documented as allowed.
        unsafe { SetThreadErrorMode(self.0, null_mut()) };
    }
}

pub(super) fn list_volumes() -> Result<Vec<Volume>> {
    let _quiet = QuietErrors::new();
    // SAFETY: takes no arguments.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok((0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| volume(&format!("{}:\\", (b'A' + i) as char)))
        .collect())
}

fn volume(root: &str) -> Volume {
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let kind = match unsafe { GetDriveTypeW(wide.as_ptr()) } {
        2 => DriveKind::Removable,
        3 => DriveKind::Fixed,
        4 => DriveKind::Network,
        5 => DriveKind::Optical,
        6 => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    };

    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    // SAFETY: both buffers are writable for the lengths passed; the unused
    // out-pointers may be null.
    let named = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    } != 0;

    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: the out-pointers refer to live locals; the last may be null.
    let sized =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, null_mut()) } != 0;

    let text = |b: &[u16]| {
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        (end > 0).then(|| String::from_utf16_lossy(&b[..end]))
    };
    Volume {
        root: root.to_string(),
        label: named.then(|| text(&label)).flatten(),
        filesystem: named.then(|| text(&fs)).flatten(),
        kind,
        total: sized.then_some(total),
        free: sized.then_some(free),
    }
}

pub(super) fn free_space(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated, `free` is a live local, and the other
    // out-pointers may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, null_mut(), null_mut()) };
    (ok != 0).then_some(free)
}

pub(super) fn disk_number(letter: char) -> Option<u32> {
    let _quiet = QuietErrors::new();
    // No access rights are needed to ask for metadata.
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(format!(r"\\.\{letter}:"))
        .ok()?;
    let mut number = STORAGE_DEVICE_NUMBER::default();
    query(&file, IOCTL_STORAGE_GET_DEVICE_NUMBER, &mut number).ok()?;
    // Optical drives are numbered separately from disks.
    const FILE_DEVICE_DISK: u32 = 7;
    (number.DeviceType == FILE_DEVICE_DISK).then_some(number.DeviceNumber)
}

pub(super) fn list_disks() -> Vec<Disk> {
    let _quiet = QuietErrors::new();
    // Numbers can have gaps after a disk was unplugged.
    (0..64)
        .filter_map(|number| {
            let file = OpenOptions::new()
                .access_mode(0)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(format!(r"\\.\PhysicalDrive{number}"))
                .ok()?;
            Some(Disk {
                number,
                model: model(&file),
                total: disk_size(&file),
            })
        })
        .collect()
}

/// `DiskSize` of `DISK_GEOMETRY_EX`, which a 24-byte `DISK_GEOMETRY` precedes.
fn disk_size(file: &File) -> Option<u64> {
    let mut out = [0u8; 256];
    let n = ask(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut out)?;
    let size = i64::from_le_bytes(out[..n].get(24..32)?.try_into().ok()?);
    u64::try_from(size).ok().filter(|s| *s > 0)
}

/// Vendor and product text of a `STORAGE_DEVICE_DESCRIPTOR`.
fn model(file: &File) -> Option<String> {
    // A zeroed STORAGE_PROPERTY_QUERY asks for the standard device descriptor.
    let mut out = [0u8; 1024];
    let n = ask(file, IOCTL_STORAGE_QUERY_PROPERTY, &[0; 12], &mut out)?;
    let out = &out[..n];
    let text = |at: usize| {
        let start = u32::from_le_bytes(out.get(at..at + 4)?.try_into().ok()?) as usize;
        let rest = out.get(start..).filter(|_| start > 0)?;
        let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
        let s = String::from_utf8_lossy(&rest[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let words: Vec<String> = [text(12), text(16)].into_iter().flatten().collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// Runs an IOCTL on byte buffers and returns how much was written.
fn ask(file: &File, code: u32, input: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut returned = 0;
    // SAFETY: the handle is open and synchronous, and both buffers are valid
    // for exactly the sizes passed. These codes use buffered transfer, so
    // alignment does not matter.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            input.as_ptr().cast(),
            input.len() as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    (ok != 0).then_some((returned as usize).min(out.len()))
}

pub(super) fn open_device(path: &str, is_volume: bool) -> Result<Device> {
    let _quiet = QuietErrors::new();
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => Error::NeedsAdministrator(path.to_string()),
            _ => Error::from(io::Error::new(e.kind(), format!("cannot open {path}: {e}"))),
        })?;

    if is_volume {
        // Without this a filesystem hides the sectors past its own end, such
        // as the NTFS backup boot sector. It changes only what this handle may
        // read, and filesystems that lack it simply refuse.
        let _ = allow_extended_io(&file);
    }

    let mut length = GET_LENGTH_INFORMATION::default();
    query(&file, IOCTL_DISK_GET_LENGTH_INFO, &mut length)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot get the size of {path}: {e}")))?;
    let len = u64::try_from(length.Length)
        .map_err(|_| Error::from(io::Error::other("the device reported a negative size")))?;

    let mut geometry = DISK_GEOMETRY::default();
    let sector = match query(&file, IOCTL_DISK_GET_DRIVE_GEOMETRY, &mut geometry) {
        Ok(())
            if geometry.BytesPerSector.is_power_of_two()
                && (512..=65536).contains(&geometry.BytesPerSector) =>
        {
            geometry.BytesPerSector
        }
        // A multiple of every common sector size, so reads stay aligned.
        _ => 4096,
    };
    Ok(Device { file, len, sector })
}

/// Runs an input-less IOCTL whose output is one plain structure.
fn query<T: Default>(file: &File, code: u32, out: &mut T) -> io::Result<()> {
    let mut returned = 0;
    // SAFETY: the handle is open, `out` is writable for exactly the size
    // passed, `T` is only ever a plain Win32 struct, and the handle is
    // synchronous so no OVERLAPPED is needed.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            null(),
            0,
            (out as *mut T).cast(),
            size_of::<T>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if returned as usize != size_of::<T>() {
        return Err(io::Error::other("short IOCTL reply"));
    }
    Ok(())
}

fn allow_extended_io(file: &File) -> bool {
    let mut returned = 0;
    // SAFETY: this control code has no input or output buffers.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_ALLOW_EXTENDED_DASD_IO,
            null(),
            0,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        ) != 0
    }
}
