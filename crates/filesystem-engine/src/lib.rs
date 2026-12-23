//! Partition tables and deleted-file recovery for FAT, exFAT and NTFS.
//!
//! Everything read from a source is treated as hostile. Work and memory are
//! bounded by the size of the source, never by a length field alone.

mod boot;
mod cluster;
mod exfat;
mod fat;
mod ntfs;
mod partition;
mod util;

pub use boot::{FsKind, identify};
pub use partition::{Partition, PartitionTable, Scheme, find_lost_partitions, list_partitions};

use rescue_core::{Error, Job, Provenance, Result, ScanReport, Source};

/// Finds deleted files, and existing ones when `include_existing` is set, on
/// the volume that starts at offset 0 of `src`.
///
/// `src` must be one volume. For a partitioned disk, call [`list_partitions`]
/// and pass a `rescue_core::Window` for each partition.
pub fn scan(
    src: &dyn Source,
    label: &str,
    acquisition: &str,
    include_existing: bool,
    job: &Job,
) -> Result<ScanReport> {
    job.check()?;
    let cx = Context {
        src,
        label,
        acquisition,
        include_existing,
        job,
    };
    let Some(kind) = identify(src) else {
        return Err(Error::Unsupported(
            "no FAT, exFAT or NTFS filesystem starts here. If this is a whole disk, choose one of \
             its partitions; if the volume was formatted or damaged, search by content instead"
                .into(),
        ));
    };
    let Some((geometry, from_backup)) = boot::geometry(src) else {
        return Err(Error::Unsupported(match kind {
            FsKind::BitLocker => "this volume is encrypted with BitLocker. Unlock it in Windows \
                with its password or recovery key, then scan the unlocked drive. Without the key \
                its content cannot be recovered"
                .into(),
            other => format!(
                "this volume uses {other}. Recovering deleted files by name from {other} is not \
                 implemented; searching by content may still find some files"
            ),
        }));
    };
    let mut report = match geometry {
        boot::Geometry::Fat(g) => fat::scan(&cx, &g)?,
        boot::Geometry::ExFat(g) => exfat::scan(&cx, &g)?,
        boot::Geometry::Ntfs(g) => ntfs::scan(&cx, &g)?,
    };
    if from_backup {
        report.warnings.insert(
            0,
            "The boot sector is damaged; its backup copy was used.".into(),
        );
    }
    Ok(report)
}

struct Context<'a> {
    src: &'a dyn Source,
    label: &'a str,
    acquisition: &'a str,
    include_existing: bool,
    job: &'a Job,
}

/// What an engine concluded about one file, before provenance is attached.
struct Judged {
    state: rescue_core::State,
    integrity: rescue_core::Integrity,
    confidence: rescue_core::Confidence,
    notes: Vec<String>,
}

impl Context<'_> {
    fn provenance(&self, method: &str, original_path: Option<String>, j: Judged) -> Provenance {
        Provenance {
            source: self.label.into(),
            acquisition: self.acquisition.into(),
            method: method.into(),
            original_path,
            state: j.state,
            integrity: j.integrity,
            confidence: j.confidence,
            notes: j.notes,
        }
    }
}
