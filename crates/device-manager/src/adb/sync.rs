//! The `sync:` service (version 1): LIST, STAT, RECV and SEND. Paths are sent
//! as length-prefixed bytes, so no shell ever interprets them.
//!
//! Version 1 reports sizes and times as 32 bits: a size of 4 GiB or more is
//! reported modulo 4 GiB, although the file itself transfers completely.

use super::wire::{Conn, clean};
use super::{AdbClient, DeviceId};
use crate::{Error, Result};
use rescue_core::{
    Artifact, Confidence, Content, ExportOutcome, Exporter, Extent, FileSource, Integrity, Job,
    Provenance, State,
};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CHUNK: usize = 64 * 1024;
/// The device side rejects longer requests.
const MAX_PATH: usize = 1024;
const MAX_NAME: usize = 1024;
const MAX_ENTRIES: usize = 200_000;

const TYPE_MASK: u32 = 0o170_000;
const REGULAR: u32 = 0o100_000;
const DIRECTORY: u32 = 0o040_000;
const SYMLINK: u32 = 0o120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStat {
    /// Unix mode bits, including the file type.
    pub mode: u32,
    /// Modulo 4 GiB.
    pub size: u32,
    /// Seconds since the Unix epoch.
    pub modified: u32,
}

impl RemoteStat {
    pub fn is_file(&self) -> bool {
        self.mode & TYPE_MASK == REGULAR
    }
    pub fn is_dir(&self) -> bool {
        self.mode & TYPE_MASK == DIRECTORY
    }
    pub fn is_symlink(&self) -> bool {
        self.mode & TYPE_MASK == SYMLINK
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    /// False when the name on the device is not UTF-8; `name` then has
    /// replacement characters and cannot be used to fetch the file.
    pub name_is_exact: bool,
    pub stat: RemoteStat,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PushOptions {
    /// Replace an existing file. The device removes the old file before the
    /// new one arrives, so a failed transfer loses both.
    pub overwrite: bool,
    /// Modification time to set; the current time when `None`.
    pub modified: Option<u32>,
}

fn check_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.len() > MAX_PATH || path.contains('\0') {
        return Err(Error::InvalidInput(
            "a device path must be absolute, without NUL, and at most 1024 bytes".into(),
        ));
    }
    Ok(())
}

/// Writes are limited to shared storage.
fn check_push_path(path: &str) -> Result<()> {
    check_path(path)?;
    let shared = ["/sdcard/", "/storage/"]
        .iter()
        .any(|p| path.starts_with(p));
    if !shared || path.ends_with('/') || path.split('/').any(|c| c == ".." || c == ".") {
        return Err(Error::InvalidInput(
            "files can only be sent to a file name under /sdcard/ or /storage/".into(),
        ));
    }
    Ok(())
}

fn packet(id: &[u8; 4], value: u32, body: &[u8]) -> Vec<u8> {
    [&id[..], &value.to_le_bytes(), body].concat()
}

fn words<const N: usize>(conn: &mut Conn) -> Result<[u32; N]> {
    let mut out = [0; N];
    for w in &mut out {
        *w = u32::from_le_bytes(conn.array()?);
    }
    Ok(out)
}

/// Reads the message that follows a `FAIL` id.
fn failure(conn: &mut Conn) -> Error {
    let read = |conn: &mut Conn| -> Result<String> {
        let [len] = words(conn)?;
        if len as usize > MAX_CHUNK {
            return Err(Error::Protocol("oversized error message".into()));
        }
        let mut msg = vec![0; len as usize];
        conn.fill(&mut msg)?;
        Ok(clean(&msg))
    };
    match read(conn) {
        Ok(msg) => Error::Adb(msg),
        Err(e) => e,
    }
}

fn unexpected(id: &[u8]) -> Error {
    Error::Protocol(format!("unknown sync reply {:?}", clean(id)))
}

fn stat_on(conn: &mut Conn, path: &str) -> Result<Option<RemoteStat>> {
    conn.send(&packet(b"STAT", path.len() as u32, path.as_bytes()))?;
    let id: [u8; 4] = conn.array()?;
    if &id != b"STAT" {
        return Err(unexpected(&id));
    }
    let [mode, size, modified] = words(conn)?;
    // A zero mode is how the device says it could not stat the path.
    Ok((mode != 0).then_some(RemoteStat {
        mode,
        size,
        modified,
    }))
}

/// Free space that a copy may not use up.
const KEEP_FREE: u64 = 1 << 30;
const CHECK_EVERY: u64 = 64 << 20;

/// Stops a copy before it fills the disk. The protocol reports sizes modulo
/// 4 GiB, so a sender that never stops cannot be told from a large file.
struct Reserve<'a, W> {
    out: W,
    free: &'a dyn Fn() -> Option<u64>,
    since: u64,
}

impl<W: Write> Write for Reserve<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.since >= CHECK_EVERY {
            self.since = 0;
            if (self.free)().is_some_and(|n| n < KEEP_FREE) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::StorageFull,
                    "less than 1 GB is left on the drive with the temporary folder",
                ));
            }
        }
        let n = self.out.write(buf)?;
        self.since += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

impl AdbClient {
    /// `None` when the path does not exist or cannot be examined. Symbolic
    /// links are not followed.
    pub fn stat(&self, device: &DeviceId, path: &str) -> Result<Option<RemoteStat>> {
        check_path(path)?;
        stat_on(&mut self.service(device, "sync:")?, path)
    }

    /// Lists one directory. The protocol cannot tell an empty directory from
    /// one the device will not let us read.
    pub fn list(&self, device: &DeviceId, path: &str) -> Result<Vec<DirEntry>> {
        check_path(path)?;
        let mut conn = self.service(device, "sync:")?;
        conn.send(&packet(b"LIST", path.len() as u32, path.as_bytes()))?;
        let mut out = Vec::new();
        for seen in 0.. {
            let id: [u8; 4] = conn.array()?;
            match &id {
                b"DENT" => {}
                b"DONE" => {
                    words::<4>(&mut conn)?;
                    break;
                }
                b"FAIL" => return Err(failure(&mut conn)),
                other => return Err(unexpected(other)),
            }
            let [mode, size, modified, len] = words(&mut conn)?;
            if len == 0 || len as usize > MAX_NAME || seen >= MAX_ENTRIES {
                return Err(Error::Protocol(
                    "directory listing exceeds safety limits".into(),
                ));
            }
            let mut raw = vec![0; len as usize];
            conn.fill(&mut raw)?;
            if raw == b"." || raw == b".." {
                continue;
            }
            if raw.contains(&b'/') || raw.contains(&0) {
                return Err(Error::Protocol("impossible file name in listing".into()));
            }
            let name = String::from_utf8_lossy(&raw).into_owned();
            out.push(DirEntry {
                name_is_exact: name.as_bytes() == raw,
                name,
                stat: RemoteStat {
                    mode,
                    size,
                    modified,
                },
            });
        }
        // A missing directory also lists as empty.
        if out.is_empty() && stat_on(&mut conn, path)?.is_none() {
            return Err(Error::RemoteNotFound(path.to_string()));
        }
        Ok(out)
    }

    /// Streams a remote file into `out` and returns its length. On error,
    /// `out` holds an incomplete copy that the caller must discard.
    pub fn pull(
        &self,
        device: &DeviceId,
        path: &str,
        out: &mut dyn Write,
        job: &Job,
    ) -> Result<u64> {
        check_path(path)?;
        let mut conn = self.service(device, "sync:")?;
        let stat =
            stat_on(&mut conn, path)?.ok_or_else(|| Error::RemoteNotFound(path.to_string()))?;
        receive(&mut conn, path, stat, out, job)
    }

    /// Copies a remote file through [`Exporter`], so it is verified, safely
    /// named and never overwrites. It is staged in a private temporary file
    /// first, which needs free space for a second copy.
    pub fn pull_to(
        &self,
        device: &DeviceId,
        path: &str,
        exporter: &Exporter,
        job: &Job,
    ) -> Result<ExportOutcome> {
        check_path(path)?;
        let mut conn = self.service(device, "sync:")?;
        let stat =
            stat_on(&mut conn, path)?.ok_or_else(|| Error::RemoteNotFound(path.to_string()))?;
        let mut staged = tempfile::NamedTempFile::new()?;
        let folder = std::env::temp_dir();
        let mut out = Reserve {
            out: staged.as_file_mut(),
            free: &|| crate::volumes::free_space(&folder),
            since: CHECK_EVERY,
        };
        let size = receive(&mut conn, path, stat, &mut out, job)?;
        staged.as_file_mut().flush()?;

        let item = Artifact {
            id: 0,
            name: path.rsplit('/').next().unwrap_or_default().to_string(),
            size,
            modified: Some(i64::from(stat.modified)),
            content: Content::Extents(vec![Extent {
                offset: Some(0),
                len: size,
            }]),
            provenance: Provenance {
                source: "Android device".into(),
                acquisition: "ADB sync".into(),
                method: "file copy".into(),
                original_path: Some(path.to_string()),
                state: State::Existing,
                integrity: Integrity::Unchecked,
                confidence: Confidence::High,
                notes: vec![
                    "Copied from the device; content was not independently checked.".into(),
                ],
            },
        };
        let source = FileSource::open(staged.path())?;
        Ok(exporter.export(&source, &item, job)?)
    }

    /// Sends a file to shared storage and returns the bytes sent. An existing
    /// path is left alone unless `options.overwrite` is set; the check and the
    /// write are separate steps, as the protocol has no atomic form.
    pub fn push(
        &self,
        device: &DeviceId,
        path: &str,
        data: &mut dyn Read,
        options: PushOptions,
        job: &Job,
    ) -> Result<u64> {
        check_push_path(path)?;
        let spec = format!("{path},{}", REGULAR | 0o644);
        if spec.len() > MAX_PATH {
            return Err(Error::InvalidInput("the device path is too long".into()));
        }
        let mut conn = self.service(device, "sync:")?;
        if let Some(found) = stat_on(&mut conn, path)?
            && (!options.overwrite || found.is_dir())
        {
            return Err(Error::RemoteExists(path.to_string()));
        }
        let modified = options.modified.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX))
        });

        conn.send(&packet(b"SEND", spec.len() as u32, spec.as_bytes()))?;
        let mut buf = vec![0; MAX_CHUNK];
        let mut sent = 0u64;
        loop {
            // Returning early drops the connection, and the device then
            // deletes the partial file.
            job.check()?;
            let n = match data.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if let Err(e) = conn.send(&packet(b"DATA", n as u32, &buf[..n])) {
                // The device may have said why before closing, such as a full
                // disk; that is more useful than "disconnected".
                return Err(match conn.array::<4>() {
                    Ok(id) if &id == b"FAIL" => failure(&mut conn),
                    _ => e,
                });
            }
            sent += n as u64;
            job.set_done(sent);
        }
        conn.send(&packet(b"DONE", modified, &[]))?;
        let id: [u8; 4] = conn.array()?;
        match &id {
            b"OKAY" => {
                words::<1>(&mut conn)?;
                Ok(sent)
            }
            b"FAIL" => Err(failure(&mut conn)),
            other => Err(unexpected(other)),
        }
    }
}

fn receive(
    conn: &mut Conn,
    path: &str,
    stat: RemoteStat,
    out: &mut dyn Write,
    job: &Job,
) -> Result<u64> {
    if stat.is_dir() {
        return Err(Error::InvalidInput(format!("{path} is a directory")));
    }
    if stat.is_file() {
        job.set_total(u64::from(stat.size));
    }
    conn.send(&packet(b"RECV", path.len() as u32, path.as_bytes()))?;
    let mut buf = vec![0; MAX_CHUNK];
    let mut got = 0u64;
    loop {
        job.check()?;
        let id: [u8; 4] = conn.array()?;
        match &id {
            b"DATA" => {}
            b"DONE" => {
                words::<1>(conn)?;
                break;
            }
            b"FAIL" => return Err(failure(conn)),
            other => return Err(unexpected(other)),
        }
        let [len] = words(conn)?;
        let len = len as usize;
        // Empty chunks would let a hostile peer loop us forever.
        if len == 0 || len > MAX_CHUNK {
            return Err(Error::Protocol(format!("bad data chunk length {len}")));
        }
        conn.fill(&mut buf[..len])?;
        out.write_all(&buf[..len])?;
        got += len as u64;
        if got > u64::from(stat.size) {
            // The reported size wrapped or the file grew; the total is unknown.
            job.set_total(u64::MAX);
        }
        job.set_done(got);
    }
    // Sizes are modulo 4 GiB, so this still catches a short or changed file.
    if stat.is_file() && got as u32 != stat.size {
        return Err(Error::Protocol(
            "the received length differs from the file size; the file may have changed".into(),
        ));
    }
    Ok(got)
}

#[cfg(test)]
mod reserve_tests {
    use super::*;

    #[test]
    fn an_endless_sender_stops_before_the_disk_is_full() {
        let left = std::cell::Cell::new(3u64 << 30);
        let free = || {
            left.set(left.get() - CHECK_EVERY);
            Some(left.get())
        };
        let mut out = Reserve {
            out: std::io::sink(),
            free: &free,
            since: CHECK_EVERY,
        };
        let err = std::io::copy(&mut std::io::repeat(7), &mut out).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::StorageFull);
    }
}
