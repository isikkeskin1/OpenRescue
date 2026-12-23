//! File carving by signature with structural validation.
//!
//! A file is reported only when its own format structure can be walked, and its
//! length comes from that walk. Carving assumes files are stored contiguously;
//! fragmented files come out partial or damaged.

mod formats;
mod reader;

use reader::Reader;
use rescue_core::{
    Artifact, Confidence, Content, Error, Extent, Integrity, Job, Provenance, Result, ScanReport,
    Source, State,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Webp,
    /// HEIC, HEIF and AVIF still images.
    Heic,
    Mp4,
    Mov,
    M4a,
    Pdf,
    Zip,
    Docx,
    Xlsx,
    Pptx,
    Sqlite,
    Mp3,
    Wav,
    Avi,
}

impl Kind {
    fn prefix_and_extension(self) -> (&'static str, &'static str) {
        match self {
            Kind::Jpeg => ("jpeg", "jpg"),
            Kind::Png => ("png", "png"),
            Kind::Gif => ("gif", "gif"),
            Kind::Bmp => ("bmp", "bmp"),
            Kind::Webp => ("webp", "webp"),
            Kind::Heic => ("heic", "heic"),
            Kind::Mp4 => ("mp4", "mp4"),
            Kind::Mov => ("mov", "mov"),
            Kind::M4a => ("m4a", "m4a"),
            Kind::Pdf => ("pdf", "pdf"),
            Kind::Zip => ("zip", "zip"),
            Kind::Docx => ("docx", "docx"),
            Kind::Xlsx => ("xlsx", "xlsx"),
            Kind::Pptx => ("pptx", "pptx"),
            Kind::Sqlite => ("sqlite", "sqlite"),
            Kind::Mp3 => ("mp3", "mp3"),
            Kind::Wav => ("wav", "wav"),
            Kind::Avi => ("avi", "avi"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CarveOptions {
    /// Files are looked for at multiples of this offset. Filesystems start
    /// files on sector boundaries, so 512 is right for disks; 1 finds files
    /// anywhere, for example inside an unknown container, and is much slower.
    pub block_size: u64,
    /// Kinds to report. Empty means all. Other kinds are still recognised, so
    /// that pictures embedded in them are not reported as separate files.
    pub kinds: Vec<Kind>,
    pub max_results: usize,
}

impl Default for CarveOptions {
    fn default() -> Self {
        Self {
            block_size: 512,
            kinds: Vec::new(),
            max_results: 100_000,
        }
    }
}

const CHUNK: usize = 1 << 20;
/// Bytes needed to recognise any signature.
const HEAD: usize = 16;
const SECTOR: usize = 512;

/// Scans `src` for files. `label` and `acquisition` are recorded as provenance.
pub fn carve(
    src: &dyn Source,
    label: &str,
    acquisition: &str,
    opts: &CarveOptions,
    job: &Job,
) -> Result<ScanReport> {
    let block = opts.block_size;
    if block == 0 {
        return Err(Error::Unsupported("block size must not be zero".into()));
    }
    let len = src.len();
    job.set_total(len);
    job.set_done(0);

    let mut report = ScanReport::default();
    let mut reader = Reader::new(src, job);
    let mut counts: HashMap<Kind, u32> = HashMap::new();
    let mut buf = vec![0; CHUNK + HEAD];
    let mut unreadable = 0u64;
    let mut pos = 0u64;

    'scan: while pos < len {
        job.check()?;
        job.set_done(pos);
        let want = (len - pos).min(buf.len() as u64) as usize;
        let lost = read_tolerant(src, pos, &mut buf[..want], job)?;
        // The lookahead bytes are read again by the next chunk, so only count
        // losses in the part this chunk owns.
        unreadable += lost
            .iter()
            .filter(|&&at| at < pos + CHUNK as u64)
            .map(|&at| (len - at).min(SECTOR as u64))
            .sum::<u64>();

        let chunk_start = pos;
        let chunk_end = chunk_start.saturating_add(CHUNK as u64).min(len);
        while pos < chunk_end {
            let at = (pos - chunk_start) as usize;
            let head = &buf[at..want.min(at + HEAD)];
            let mut next = pos.saturating_add(block);
            if let Some(format) = formats::identify(head) {
                job.check()?;
                let found = reader.attempt(|r| formats::parse(format, r, pos));
                job.check()?;
                if let Some(f) = found {
                    if opts.kinds.is_empty() || opts.kinds.contains(&f.kind) {
                        if report.artifacts.len() >= opts.max_results {
                            report.warnings.push(format!(
                                "Stopped at the limit of {} results; the rest of the source was not scanned.",
                                opts.max_results
                            ));
                            break 'scan;
                        }
                        let n = counts.entry(f.kind).or_insert(0);
                        *n += 1;
                        let id = report.artifacts.len() as u64 + 1;
                        report
                            .artifacts
                            .push(artifact(&f, id, *n, pos, label, acquisition));
                    }
                    // Resume after the part that was actually verified.
                    next = next_block(pos.saturating_add(f.skip.max(1)), block);
                }
            }
            pos = next;
        }
    }
    job.set_done(len);

    if unreadable > 0 {
        report.warnings.push(format!(
            "{unreadable} bytes could not be read and were skipped. Imaging the drive first may recover more."
        ));
    }
    if reader.budget_exhausted() {
        report.warnings.push(
            "The source contains an unusual number of misleading file headers. To keep the scan \
             finishing, some long candidates were not examined in full."
                .into(),
        );
    }
    Ok(report)
}

fn next_block(offset: u64, block: u64) -> u64 {
    offset.div_ceil(block).saturating_mul(block)
}

/// Fills `buf`, zeroing sectors that fail. Returns the offsets that failed.
fn read_tolerant(src: &dyn Source, pos: u64, buf: &mut [u8], job: &Job) -> Result<Vec<u64>> {
    match src.read_exact_at(pos, buf) {
        Ok(()) => return Ok(Vec::new()),
        Err(e) if e.is_bad_read() => {}
        Err(e) => return Err(e),
    }
    let mut lost = Vec::new();
    for (i, sector) in buf.chunks_mut(SECTOR).enumerate() {
        job.check()?;
        let at = pos + (i * SECTOR) as u64;
        match src.read_exact_at(at, sector) {
            Ok(()) => {}
            Err(e) if e.is_bad_read() => {
                sector.fill(0);
                lost.push(at);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(lost)
}

fn artifact(
    f: &formats::Found,
    id: u64,
    number: u32,
    offset: u64,
    label: &str,
    acquisition: &str,
) -> Artifact {
    let (prefix, ext) = f.kind.prefix_and_extension();
    let mut notes = vec![
        "Found by its content. The original name, folder and dates cannot be recovered by this method."
            .to_string(),
    ];
    notes.extend(f.note.map(str::to_string));
    if f.integrity == Integrity::Partial {
        notes.push("The file is cut short or damaged; only part of it was found.".into());
    } else if f.confidence < Confidence::Verified {
        notes.push("Assumes the file was stored in one piece.".into());
    }
    Artifact {
        id,
        name: format!("{prefix}_{number:06}.{ext}"),
        size: f.len,
        modified: None,
        content: Content::Extents(vec![Extent {
            offset: Some(offset),
            len: f.len,
        }]),
        provenance: Provenance {
            source: label.into(),
            acquisition: acquisition.into(),
            method: format!("carving: {prefix} structure"),
            original_path: None,
            state: State::Carved,
            integrity: f.integrity,
            confidence: f.confidence,
            notes,
        },
    }
}
