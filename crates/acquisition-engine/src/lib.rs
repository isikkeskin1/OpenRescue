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
use std::collections::BTreeMap;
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
/// Pieces of the source that identify it.
const SAMPLES: u64 = 64;
/// Failed reads in a row before asking whether the drive is still there.
const PATIENCE: u32 = 32;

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

/// The parts of the work that follow the first pass over the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Going over ranges that could not be read, in smaller pieces.
    Damaged,
    /// Comparing the finished image with what was read from the source.
    Verify,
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
///
/// Everything written is read back and compared with what the source supplied.
/// `phase` is called when a later phase begins and returns the job to measure it.
pub fn image(
    src: &dyn Source,
    out: &Path,
    opts: &ImageOptions,
    job: &Job,
    phase: &mut dyn FnMut(Phase) -> Job,
) -> Result<ImageReport> {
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
        job: job.clone(),
        phase,
        file,
        map,
        map_path: &map_path,
        interval: opts.checkpoint_bytes,
        pending: 0,
        saved: Instant::now(),
        written: BTreeMap::new(),
        fresh: Vec::new(),
        last_good: None,
        failures: 0,
        buf: Vec::new(),
    };
    let outcome = copy.run(opts);
    // Keep what was copied even when the run is cancelled or fails.
    let saved = copy.checkpoint();
    outcome?;
    saved?;

    let verify = (copy.phase)(Phase::Verify);
    let sha256 = copy.verify(&verify)?;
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
        let mut map = Map::new(len, sector);
        map.samples = samples(src, sector, job)?;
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
        same_samples(src, &map, out, job)?;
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
    same_samples(src, &map, out, job)?;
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

/// Digests of small pieces spread evenly over the source. They tell two drives
/// apart even where nothing has been copied yet. Blank pieces are recorded as
/// such; pieces that cannot be read are `None`.
fn samples(src: &dyn Source, sector: u64, job: &Job) -> Result<Vec<Option<String>>> {
    let len = src.len();
    let size = sector.max(4096).min(len);
    let mut buf = vec![0; size as usize];
    let mut out = Vec::new();
    for i in 0..SAMPLES {
        job.check()?;
        let at = (u128::from(len - size) * u128::from(i) / u128::from(SAMPLES - 1)) as u64;
        out.push(match src.read_exact_at(at / sector * sector, &mut buf) {
            Ok(()) => Some(hex(&Sha256::digest(&buf))),
            Err(e) if e.is_bad_read() => None,
            Err(e) => return Err(e),
        });
    }
    Ok(out)
}

fn same_samples(src: &dyn Source, map: &Map, out: &Path, job: &Job) -> Result<()> {
    let now = samples(src, map.sector_size, job)?;
    let mut both = map.samples.iter().zip(&now);
    if map.samples.len() != now.len() || both.any(|(a, b)| a.is_some() && b.is_some() && a != b) {
        return Err(refused(
            out,
            "it was started from another device, or the source has changed since",
        ));
    }
    Ok(())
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
            Err(e) if e.is_bad_read() => return Ok(false),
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

type Digest32 = [u8; 32];

struct Imager<'a> {
    src: &'a dyn Source,
    /// Measures the current phase.
    job: Job,
    phase: &'a mut dyn FnMut(Phase) -> Job,
    file: File,
    map: Map,
    map_path: &'a Path,
    interval: u64,
    pending: u64,
    saved: Instant,
    /// Length and digest of every piece written in this run, by offset.
    written: BTreeMap<u64, (u64, Digest32)>,
    /// Pieces written since the last checkpoint.
    fresh: Vec<u64>,
    /// Offset of a sector that could be read.
    last_good: Option<u64>,
    /// Failed reads since the last good one.
    failures: u32,
    buf: Vec<u8>,
}

impl Imager<'_> {
    fn run(&mut self, opts: &ImageOptions) -> Result<()> {
        let sector = self.map.sector_size;
        let block = (opts.block_size as u64).max(sector);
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
        let todo = self.map.bytes(from);
        let mut done = 0;
        if from == Status::Untried {
            done = self.src.len() - todo;
        } else if todo == 0 {
            return Ok(());
        } else {
            self.job = (self.phase)(Phase::Damaged);
            self.job.set_total(todo);
        }
        self.job.set_done(done);
        let mut at = 0;
        while let Some(Run { start, len, .. }) = self.map.next(at, from) {
            self.job.check()?;
            // Stay aligned to `size`, whatever the range boundaries are.
            let n = len.min(size - start % size);
            let mut piece = std::mem::take(&mut self.buf);
            piece.resize(n as usize, 0);
            let outcome = match self.src.read_exact_at(start, &mut piece) {
                Ok(()) => {
                    self.write(start, &piece)?;
                    self.last_good = Some(start);
                    self.failures = 0;
                    Status::Done
                }
                Err(e) if e.is_bad_read() => {
                    self.still_there()?;
                    if on_error == Status::Bad {
                        // A crash may have left data here that the map never
                        // recorded.
                        piece.fill(0);
                        self.write(start, &piece)?;
                    }
                    on_error
                }
                Err(e) => return Err(e),
            };
            self.buf = piece;
            self.map.set(start, n, outcome);
            at = start + n;
            done += n;
            self.job.set_done(done);
            self.pending += n;
            if self.pending >= self.interval || self.saved.elapsed() >= CHECKPOINT_EVERY {
                self.checkpoint()?;
            }
        }
        Ok(())
    }

    fn write(&mut self, at: u64, data: &[u8]) -> Result<()> {
        self.file.seek(SeekFrom::Start(at))?;
        self.file.write_all(data)?;
        let digest = Sha256::digest(data).into();
        self.written.insert(at, (data.len() as u64, digest));
        self.fresh.push(at);
        Ok(())
    }

    /// After many failures in a row, reads a sector that worked before. If that
    /// fails too, the drive is gone, and the rest must not be called damaged.
    fn still_there(&mut self) -> Result<()> {
        self.failures += 1;
        if !self.failures.is_multiple_of(PATIENCE) {
            return Ok(());
        }
        let Some(at) = self.last_good else {
            return Ok(());
        };
        let n = self.map.sector_size.min(self.src.len() - at);
        self.src
            .read_exact_at(at, &mut vec![0; n as usize])
            .map_err(|_| {
                Error::Io(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "the drive stopped responding; reconnect it and choose the same file to continue",
                ))
            })
    }

    /// The data is made durable, and read back, before the map claims it.
    fn checkpoint(&mut self) -> Result<()> {
        self.file.sync_data()?;
        let mut buf = Vec::new();
        for at in std::mem::take(&mut self.fresh) {
            let (len, digest) = self.written[&at];
            buf.resize(len as usize, 0);
            self.file.seek(SeekFrom::Start(at))?;
            self.file.read_exact(&mut buf)?;
            if Sha256::digest(&buf)[..] != digest {
                return Err(changed());
            }
        }
        self.map.save(self.map_path)?;
        self.pending = 0;
        self.saved = Instant::now();
        Ok(())
    }

    /// Reads the whole image once: compares the pieces of this run with what the
    /// source gave, and returns the digest of everything. Pieces of an earlier
    /// run were compared before its map listed them.
    fn verify(&mut self, job: &Job) -> Result<String> {
        const PIECE: u64 = 1 << 20;
        let len = self.src.len();
        if self.file.metadata()?.len() != len {
            return Err(changed());
        }
        job.set_total(len);
        self.file.seek(SeekFrom::Start(0))?;
        let mut whole = Sha256::new();
        let mut buf = Vec::new();
        let mut pieces = self.written.iter().peekable();
        let mut at = 0;
        while at < len {
            job.check()?;
            let next = pieces.peek().map_or(len, |(start, _)| **start);
            let (n, digest) = if next == at {
                let (_, (n, digest)) = pieces.next().expect("peeked");
                (*n, Some(digest))
            } else {
                ((next - at).min(PIECE), None)
            };
            buf.resize(n as usize, 0);
            self.file.read_exact(&mut buf)?;
            if digest.is_some_and(|d| Sha256::digest(&buf)[..] != d[..]) {
                return Err(changed());
            }
            whole.update(&buf);
            at += n;
            job.set_done(at);
        }
        Ok(hex(&whole.finalize()))
    }
}

fn changed() -> Error {
    Error::VerifyFailed("the image".into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
