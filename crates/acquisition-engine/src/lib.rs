//! Resumable, bad-sector-aware disk imaging.
//!
//! The image is a raw copy of the source. A map file beside it records which
//! ranges hold data, so an interrupted run continues where it stopped. Ranges
//! that cannot be read are zero in the image and listed in the report.

mod map;

use map::{Map, Run, Status};
use rescue_core::{Error, Job, Result, Source};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ImageOptions {
    /// Read size of the first pass.
    pub block_size: usize,
    /// Smallest read, and the unit reported as unreadable. A resumed image
    /// keeps the value it was started with.
    pub sector_size: usize,
    /// Extra attempts for each unreadable sector, per run.
    pub retries: u32,
    /// The map is saved at least this often, in bytes processed.
    pub checkpoint_bytes: u64,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            block_size: 1 << 20,
            sector_size: 512,
            retries: 2,
            checkpoint_bytes: 256 << 20,
        }
    }
}

const MAX_BLOCK: usize = 64 << 20;
const CHECKPOINT_EVERY: Duration = Duration::from_secs(30);
/// How much recovered data is compared with the source before resuming.
const VERIFY: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BadRange {
    pub offset: u64,
    pub len: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageReport {
    pub image_path: PathBuf,
    pub map_path: PathBuf,
    pub source_len: u64,
    /// Bytes copied from the source. The rest is listed in `unreadable`.
    pub recovered_bytes: u64,
    pub unreadable: Vec<BadRange>,
    /// Of the finished image, read back from disk.
    pub sha256: String,
    pub resumed: bool,
}

/// The map file that belongs to an image at `out`.
pub fn map_path(out: &Path) -> PathBuf {
    let mut name: OsString = out.as_os_str().to_owned();
    name.push(".ormap");
    name.into()
}

/// Copies `src` to the raw image `out`, or continues an earlier copy.
///
/// The caller must make sure that `out` is not on the source and that there is
/// room for it. An existing file is only written to if its map shows that it is
/// an earlier image of this source.
pub fn image(src: &dyn Source, out: &Path, opts: &ImageOptions, job: &Job) -> Result<ImageReport> {
    let sector = opts.sector_size as u64;
    if !map::valid_sector(sector)
        || opts.block_size < opts.sector_size
        || opts.block_size > MAX_BLOCK
        || !opts.block_size.is_multiple_of(opts.sector_size)
    {
        return Err(Error::Unsupported(
            "the sector size must be a power of two and divide the block size, \
             which may be at most 64 MiB"
                .into(),
        ));
    }
    job.check()?;
    let len = src.len();
    job.set_total(len);

    let map_path = map_path(out);
    let (map, file, resumed) = open(src, out, &map_path, sector, job)?;
    let mut copy = Imager {
        src,
        job,
        file,
        map,
        map_path: &map_path,
        interval: opts.checkpoint_bytes,
        pending: 0,
        saved: Instant::now(),
        resolved: 0,
        buf: Vec::new(),
    };
    copy.resolved = copy.map.bytes(Status::Done) + copy.map.bytes(Status::Bad);
    job.set_done(copy.resolved);
    let outcome = copy.run(opts);
    // Keep what was copied even when the run is cancelled or fails.
    let saved = copy.checkpoint();
    outcome?;
    saved?;

    let sha256 = hash_back(&mut copy.file, len, job)?;
    let unreadable = copy
        .map
        .runs
        .iter()
        .filter(|r| r.status == Status::Bad)
        .map(|r| BadRange {
            offset: r.start,
            len: r.len,
        })
        .collect();
    Ok(ImageReport {
        image_path: out.to_path_buf(),
        recovered_bytes: copy.map.bytes(Status::Done),
        unreadable,
        sha256,
        resumed,
        source_len: len,
        map_path,
    })
}

fn exists(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn refused(out: &Path, reason: &str) -> Error {
    Error::invalid(
        "imaging destination",
        format!("{}: {reason}", out.display()),
    )
}

fn open(
    src: &dyn Source,
    out: &Path,
    map_path: &Path,
    sector: u64,
    job: &Job,
) -> Result<(Map, File, bool)> {
    let len = src.len();
    let image = exists(out)?;
    let Some(map_meta) = exists(map_path)? else {
        if image.is_some() {
            return Err(refused(
                out,
                "the file already exists and has no imaging map; it will not be overwritten",
            ));
        }
        // The map comes first: a crash in between leaves a map with nothing
        // done and no image, which a later run can safely continue.
        let map = Map::new(len, sector);
        map.save(map_path)?;
        let file = create(out, len)?;
        return Ok((map, file, false));
    };
    if !map_meta.is_file() {
        return Err(refused(out, "its map is not a regular file"));
    }
    let map = Map::load(map_path)?;
    if map.source_len != len {
        return Err(refused(
            out,
            "the existing image was made from a source of a different size",
        ));
    }
    let Some(image) = image else {
        if map.bytes(Status::Done) != 0 {
            return Err(refused(out, "the map exists but the image is missing"));
        }
        let file = create(out, len)?;
        return Ok((map, file, true));
    };
    if !image.is_file() || (image.len() != len && image.len() != 0) {
        return Err(refused(
            out,
            "the existing file is not the image its map describes",
        ));
    }
    let mut file = OpenOptions::new().read(true).write(true).open(out)?;
    same_source(src, &mut file, &map, out, job)?;
    file.set_len(len)?;
    Ok((map, file, true))
}

fn create(out: &Path, len: u64) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(out)?;
    file.set_len(len)?;
    Ok(file)
}

/// Compares the image with the source before anything is written to it: the
/// first MiB of recovered data, and the first MiB of the file. Sectors the
/// source cannot read now are passed over.
fn same_source(src: &dyn Source, file: &mut File, map: &Map, out: &Path, job: &Job) -> Result<()> {
    let different = || {
        refused(
            out,
            "its content does not match this source; it may belong to another device",
        )
    };
    let size = file.metadata()?.len();
    let sector = map.sector_size;
    let mut theirs = vec![0; sector as usize];
    let mut ours = vec![0; sector as usize];
    // Reads one sector of both. False if the source cannot supply it.
    let mut pair = |at: u64, theirs: &mut Vec<u8>, ours: &mut Vec<u8>| -> Result<bool> {
        job.check()?;
        let n = (map.source_len - at).min(sector) as usize;
        theirs.resize(n, 0);
        ours.resize(n, 0);
        match src.read_exact_at(at, theirs) {
            Ok(()) => {}
            Err(Error::Io(_)) => return Ok(false),
            Err(e) => return Err(e),
        }
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(ours)?;
        Ok(true)
    };

    let done = map.bytes(Status::Done).min(VERIFY);
    let (mut checked, mut compared, mut from) = (0, 0u64, 0);
    while checked < done {
        let Some(run) = map.next(from, Status::Done) else {
            break;
        };
        if size != map.source_len {
            return Err(different());
        }
        let n = run.len.min(sector);
        if pair(run.start, &mut theirs, &mut ours)? {
            if theirs != ours {
                return Err(different());
            }
            compared += n;
        }
        checked += n;
        from = run.start + n;
    }
    if done > 0 && compared == 0 {
        return Err(refused(
            out,
            "the source cannot be read well enough to confirm it is the same one",
        ));
    }
    // Data written after the last checkpoint must still come from this source.
    let mut at = 0;
    while at < size.min(VERIFY) {
        if pair(at, &mut theirs, &mut ours)? && theirs != ours && ours.iter().any(|&b| b != 0) {
            return Err(different());
        }
        at += sector;
    }
    Ok(())
}

struct Imager<'a> {
    src: &'a dyn Source,
    job: &'a Job,
    file: File,
    map: Map,
    map_path: &'a Path,
    interval: u64,
    pending: u64,
    saved: Instant,
    /// Bytes that are either copied or known to be unreadable.
    resolved: u64,
    buf: Vec<u8>,
}

impl Imager<'_> {
    fn run(&mut self, opts: &ImageOptions) -> Result<()> {
        let sector = self.map.sector_size;
        let block = (opts.block_size as u64).max(sector);
        self.buf.resize(block as usize, 0);
        // Fast pass first, so that the healthy areas are saved before time is
        // spent, and a failing drive stressed, on the damaged ones.
        self.pass(Status::Untried, block, Status::Failed)?;
        let middle = (block / 16).next_multiple_of(sector);
        if middle > sector {
            self.pass(Status::Failed, middle, Status::Failed)?;
        }
        self.pass(Status::Failed, sector, Status::Bad)?;
        for _ in 0..opts.retries {
            self.pass(Status::Bad, sector, Status::Bad)?;
        }
        Ok(())
    }

    /// Reads every range in state `from` once, in pieces of `size`.
    fn pass(&mut self, from: Status, size: u64, on_error: Status) -> Result<()> {
        let mut at = 0;
        while let Some(Run { start, len, .. }) = self.map.next(at, from) {
            self.job.check()?;
            // Stay aligned to `size`, whatever the range boundaries are.
            let n = len.min(size - start % size);
            let piece = &mut self.buf[..n as usize];
            let outcome = match self.src.read_exact_at(start, piece) {
                Ok(()) => {
                    write_at(&mut self.file, start, piece)?;
                    Status::Done
                }
                Err(Error::Io(_)) => {
                    if on_error == Status::Bad {
                        // A crash may have left data here that the map never
                        // recorded.
                        piece.fill(0);
                        write_at(&mut self.file, start, piece)?;
                    }
                    on_error
                }
                Err(e) => return Err(e),
            };
            self.map.set(start, n, outcome);
            at = start + n;
            if from != Status::Bad && outcome != Status::Failed {
                self.resolved += n;
                self.job.set_done(self.resolved);
            }
            self.pending += n;
            if self.pending >= self.interval || self.saved.elapsed() >= CHECKPOINT_EVERY {
                self.checkpoint()?;
            }
        }
        Ok(())
    }

    /// The data is made durable before the map claims it.
    fn checkpoint(&mut self) -> Result<()> {
        self.file.sync_data()?;
        self.map.save(self.map_path)?;
        self.pending = 0;
        self.saved = Instant::now();
        Ok(())
    }
}

fn write_at(file: &mut File, offset: u64, data: &[u8]) -> Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    Ok(())
}

fn hash_back(file: &mut File, len: u64, job: &Job) -> Result<String> {
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    let mut total = 0u64;
    loop {
        job.check()?;
        match file.read(&mut buf)? {
            0 => break,
            n => {
                hash.update(&buf[..n]);
                total += n as u64;
            }
        }
    }
    if total != len {
        return Err(Error::VerifyFailed("the image".into()));
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
