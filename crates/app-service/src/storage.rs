//! Drives and disk images: inspection, scanning and imaging.

use crate::session::export_each;
use crate::{Ctx, ExportSummary, Fault, Item, Outcome, Preview, Result, Session};
use acquisition_engine::{ImageOptions, Phase};
use base64::Engine;
use carving_engine::CarveOptions;
use device_manager::volumes::{DriveKind, RawDisk, RawVolume, disk_number, list_volumes};
use filesystem_engine::{find_lost_partitions, list_partitions, scan as scan_filesystem};
use rescue_core::{
    Artifact, Confidence, Content, FileSource, Integrity, Provenance, ScanReport, Source, State,
    Window, check_destination,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Image { path: PathBuf },
    Volume { root: String },
    Disk { number: u32 },
}

#[derive(Debug, Clone, Copy)]
pub struct ScanOptions {
    /// `None` searches the whole medium.
    pub partition: Option<u32>,
    pub undelete: bool,
    pub carve: bool,
    pub existing: bool,
    /// Search the space outside the known partitions for lost ones. All their
    /// files are listed, because none of them can be reached otherwise.
    pub lost: bool,
}

#[derive(Debug, Serialize)]
pub struct VolumeView {
    pub root: String,
    pub label: String,
    pub filesystem: String,
    pub kind: DriveKind,
    /// `None` when Windows cannot read the drive. It may still be scanned.
    pub total: Option<u64>,
    pub free: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PartitionView {
    pub index: u32,
    pub start: u64,
    pub len: u64,
    pub kind: String,
    pub name: String,
    pub fs: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StorageInfo {
    pub size: u64,
    pub scheme: String,
    pub partitions: Vec<PartitionView>,
    pub warnings: Vec<String>,
}

struct Opened {
    source: Arc<dyn Source>,
    label: String,
    acquisition: &'static str,
    /// Volumes that must never be written to while recovering.
    volumes: Vec<PathBuf>,
}

fn open(target: &Target) -> Result<Opened> {
    Ok(match target {
        Target::Image { path } => Opened {
            source: Arc::new(FileSource::open(path)?),
            label: path
                .file_name()
                .map_or_else(|| "image".into(), |n| n.to_string_lossy().into_owned()),
            acquisition: "disk image",
            volumes: source_volumes(target),
        },
        Target::Volume { root } => Opened {
            source: Arc::new(RawVolume::open(root)?),
            label: root.clone(),
            acquisition: "direct read of the drive",
            volumes: source_volumes(target),
        },
        Target::Disk { number } => Opened {
            source: Arc::new(RawDisk::open(*number)?),
            label: format!("disk {number}"),
            acquisition: "direct read of the disk",
            volumes: source_volumes(target),
        },
    })
}

pub fn volumes() -> Result<Vec<VolumeView>> {
    Ok(list_volumes()?
        .into_iter()
        .map(|v| VolumeView {
            root: v.root,
            label: v.label.unwrap_or_default(),
            filesystem: v.filesystem.unwrap_or_default(),
            kind: v.kind,
            total: v.total,
            free: v.free,
        })
        .collect())
}

#[derive(Debug, Serialize)]
pub struct DiskView {
    pub number: u32,
    pub model: String,
    pub total: Option<u64>,
    /// Drive letters on it, such as `E:`.
    pub letters: Vec<String>,
}

pub fn disks() -> Result<Vec<DiskView>> {
    let on: Vec<_> = list_volumes()?
        .into_iter()
        .filter_map(|v| Some((disk_number(&v.root)?, v.root)))
        .collect();
    Ok(device_manager::volumes::list_disks()?
        .into_iter()
        .map(|d| DiskView {
            number: d.number,
            model: d.model.unwrap_or_default(),
            total: d.total,
            letters: on
                .iter()
                .filter(|(n, _)| *n == d.number)
                .map(|(_, root)| root.trim_end_matches('\\').to_string())
                .collect(),
        })
        .collect())
}

pub fn inspect(target: &Target) -> Result<StorageInfo> {
    let o = open(target)?;
    let table = list_partitions(&*o.source)?;
    Ok(StorageInfo {
        size: o.source.len(),
        scheme: format!("{:?}", table.scheme),
        partitions: table
            .partitions
            .iter()
            .map(|p| PartitionView {
                index: p.index,
                start: p.start,
                len: p.len,
                kind: p.kind.clone(),
                name: p.name.clone().unwrap_or_default(),
                fs: p.fs.map(|f| f.to_string()),
            })
            .collect(),
        warnings: table.warnings,
    })
}

fn shift(artifact: &mut Artifact, by: u64) {
    if let Content::Extents(list) = &mut artifact.content {
        for e in list {
            e.offset = e.offset.map(|o| o + by);
        }
    }
}

fn first_byte(a: &Artifact) -> Option<u64> {
    match &a.content {
        Content::Extents(list) => list.first().and_then(|e| e.offset),
        Content::Inline(_) => None,
    }
}

/// Drops content finds that are already known by name. A stale directory entry
/// must not hide a better find at the same place, so when in doubt both stay.
fn without_known(carved: Vec<Artifact>, named: &[Artifact]) -> Vec<Artifact> {
    let mut starts: HashMap<u64, Vec<&Artifact>> = HashMap::new();
    let mut live = Vec::new();
    for a in named.iter().filter(|a| is_exportable(a)) {
        if let Some(b) = first_byte(a) {
            starts.entry(b).or_default().push(a);
        }
        if a.provenance.state == State::Existing
            && let Content::Extents(list) = &a.content
        {
            live.extend(list.iter().filter_map(|e| Some((e.offset?, e.len))));
        }
    }
    live.sort_unstable();
    carved
        .into_iter()
        .filter(|c| {
            let Some(at) = first_byte(c) else {
                return true;
            };
            // Inside a file that was never deleted, such as a picture in a
            // database.
            let i = live.partition_point(|(start, _)| *start <= at);
            if i > 0 && at - live[i - 1].0 < live[i - 1].1 {
                return false;
            }
            !starts.get(&at).into_iter().flatten().any(|n| {
                n.provenance.confidence > Confidence::Low
                    && n.size >= c.size
                    && category(&n.name) == category(&c.name)
            })
        })
        .collect()
}

pub fn scan(target: &Target, options: ScanOptions, ctx: &Ctx) -> Result<Outcome> {
    let o = open(target)?;
    let whole: &dyn Source = &*o.source;
    let mut table = list_partitions(whole)?;
    let mut report = ScanReport::default();
    report.warnings.append(&mut table.warnings);
    let mut parts = table.partitions;
    let mut problems = Vec::new();
    let mut first_error = None;
    let mut read = 0;
    if let Some(want) = options.partition {
        parts.retain(|p| p.index == want);
        if parts.is_empty() {
            return Err(Fault::new("failed", "That partition is no longer there."));
        }
    }
    // A search by content also finds files that were never deleted. Listing them
    // first is the only way to recognise those.
    let with_existing = options.existing || options.carve;
    let listed = parts.len();
    if options.lost && options.partition.is_none() {
        let job = ctx.stage("Looking for lost partitions", true);
        parts.extend(find_lost_partitions(whole, &job)?);
        report.warnings.push(match parts.len() - listed {
            0 => "No lost partition was found outside the known ones.".into(),
            1 => "A lost partition was found. All its files are listed.".into(),
            n => format!("{n} lost partitions were found. All their files are listed."),
        });
    }
    let mut from_lost = 0..0;
    if options.undelete {
        if parts.is_empty() {
            report.warnings.push(
                "No file system was recognised, so names and folders cannot be recovered. \
                 Search by content instead."
                    .into(),
            );
        }
        for (i, p) in parts.iter().enumerate() {
            let lost = i >= listed;
            let label = if lost {
                format!("{}, lost partition {}", o.label, p.index)
            } else if parts.len() == 1 {
                o.label.clone()
            } else {
                format!("{}, partition {}", o.label, p.index)
            };
            let job = ctx.stage("Reading the file system", true);
            let window = Window::new(whole, p.start, p.len);
            match scan_filesystem(&window, &label, o.acquisition, with_existing || lost, &job) {
                Ok(mut found) => {
                    for a in &mut found.artifacts {
                        shift(a, p.start);
                    }
                    read += 1;
                    // Lost partitions come last, so their files are in one run.
                    if !lost {
                        from_lost.start = report.artifacts.len() + found.artifacts.len();
                    }
                    report.artifacts.append(&mut found.artifacts);
                    from_lost.end = report.artifacts.len();
                    report.warnings.append(&mut found.warnings);
                }
                Err(rescue_core::Error::Cancelled) => {
                    return Err(rescue_core::Error::Cancelled.into());
                }
                // One damaged partition must not hide the others.
                Err(e) => {
                    problems.push(format!("{label} could not be read: {e}"));
                    first_error.get_or_insert(e);
                }
            }
        }
    }
    // "Nothing was found" would be untrue when nothing could be read.
    if read == 0
        && !options.carve
        && let Some(e) = first_error
    {
        return Err(e.into());
    }
    if options.carve {
        let job = ctx.stage("Searching by content", true);
        let (start, len) = match (options.partition, parts.first()) {
            (Some(_), Some(p)) => (p.start, p.len),
            _ => (0, whole.len()),
        };
        let window = Window::new(whole, start, len);
        let options = CarveOptions::default();
        match carving_engine::carve(&window, &o.label, o.acquisition, &options, &job) {
            Ok(mut found) => {
                for a in &mut found.artifacts {
                    shift(a, start);
                }
                let mut new = without_known(found.artifacts, &report.artifacts);
                report.artifacts.append(&mut new);
                report.warnings.append(&mut found.warnings);
            }
            // What was found by name is still worth showing.
            Err(e) if read > 0 => problems.push(match e {
                rescue_core::Error::Cancelled => {
                    "The search by content was stopped, so only files found by name are listed."
                        .into()
                }
                e => format!("The search by content failed: {e}"),
            }),
            Err(e) => return Err(e.into()),
        }
    }
    if !options.existing {
        let mut i = 0;
        report.artifacts.retain(|a| {
            i += 1;
            a.provenance.state != State::Existing || from_lost.contains(&(i - 1))
        });
    }
    Ok(Outcome {
        problems,
        warnings: report.warnings,
        session: Some(Arc::new(ScanSession::new(
            o.source,
            o.volumes,
            report.artifacts,
        ))),
        export: None,
    })
}

pub fn image(target: &Target, out: &Path, ctx: &Ctx) -> Result<Outcome> {
    let o = open(target)?;
    check_destination(out, &o.volumes)?;
    if let Target::Image { path } = target
        && out.exists()
        && path.canonicalize()? == out.canonicalize()?
    {
        return Err(Fault::new("destination", "Choose a different file name."));
    }
    let already = out.metadata().map_or(0, |m| m.len());
    if let Some(free) = free_space(out)
        && free.saturating_add(already) < o.source.len()
    {
        return Err(Fault::new(
            "destination",
            "There is not enough free space for a full copy of this drive.",
        ));
    }
    let job = ctx.stage("Copying to an image", true);
    let mut phase = |p| {
        let text = match p {
            Phase::Damaged => "Trying the damaged areas again",
            Phase::Verify => "Checking the image",
        };
        ctx.stage(text, true)
    };
    let options = ImageOptions::default();
    let r = acquisition_engine::image(&*o.source, out, &options, &job, &mut phase)?;
    let bad: u64 = r.unreadable.iter().map(|b| b.len).sum();
    let mut problems = Vec::new();
    if bad > 0 {
        problems.push(format!(
            "{bad} bytes in {} places could not be read. They are zeros in the image and are \
             listed in the .ormap file beside it.",
            r.unreadable.len()
        ));
    }
    Ok(Outcome {
        problems,
        ..Default::default()
    })
}

/// Drive letter of a path, as a root such as `E:\\`.
fn drive_root(path: &Path) -> Option<String> {
    let abs = std::path::absolute(path).ok()?;
    let text = abs
        .to_str()?
        .trim_start_matches(r"\\?\")
        .to_ascii_uppercase();
    let mut chars = text.chars();
    match (chars.next()?, chars.next()?) {
        (c, ':') if c.is_ascii_alphabetic() => Some(format!("{c}:\\")),
        _ => None,
    }
}

/// Checks where a user wants to save. An error means it is refused; text means
/// it is allowed but unwise.
pub fn check_saving(sources: &[PathBuf], dest: &Path) -> Result<Option<String>> {
    check_destination(dest, sources)?;
    let disk = |p: &Path| disk_number(&drive_root(p)?);
    let to = disk(dest);
    Ok(
        (to.is_some() && sources.iter().any(|s| disk(s) == to)).then(|| {
            "This folder is on the same physical disk as the drive you are recovering, only on \
         another partition. If that disk is failing, saving here can make it worse. A different \
         disk is safer."
                .into()
        }),
    )
}

pub fn source_volumes(target: &Target) -> Vec<PathBuf> {
    match target {
        Target::Image { .. } => vec![],
        Target::Volume { root } => vec![root.into()],
        // A volume that spans disks has no single number. It counts as being on
        // this one, because it may be.
        Target::Disk { number } => list_volumes()
            .unwrap_or_default()
            .into_iter()
            .filter(|v| v.kind == DriveKind::Fixed || v.kind == DriveKind::Removable)
            .filter(|v| disk_number(&v.root).is_none_or(|n| n == *number))
            .map(|v| v.root.into())
            .collect(),
    }
}

fn free_space(path: &Path) -> Option<u64> {
    let abs = std::path::absolute(path).ok()?;
    let abs = abs.to_str()?.to_ascii_uppercase();
    list_volumes()
        .ok()?
        .into_iter()
        .find(|v| abs.starts_with(&v.root.to_ascii_uppercase()))?
        .free
}

pub fn category(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "heif" | "avif" | "tif"
        | "tiff" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "svg" => "Photos",
        "mp4" | "mov" | "m4v" | "avi" | "mkv" | "3gp" | "wmv" | "webm" | "mts" => "Videos",
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "opus" | "amr" | "wma" => "Audio",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "txt" | "rtf" | "csv" | "md" | "epub" => "Documents",
        "zip" | "rar" | "7z" | "gz" | "tar" => "Archives",
        "db" | "sqlite" | "sqlite3" | "sqlitedb" => "Databases",
        _ => "Other",
    }
}

pub const PREVIEW_LIMIT: u64 = 24 << 20;

/// Decides from content, because a recovered name may not match its data.
fn picture(name: &str, data: &[u8]) -> Option<&'static str> {
    match data {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'B', b'M', ..] if category(name) == "Photos" => Some("image/bmp"),
        d if d.len() > 12 && &d[..4] == b"RIFF" && &d[8..12] == b"WEBP" => Some("image/webp"),
        _ => None,
    }
}

pub fn preview_bytes(name: &str, data: Vec<u8>, size: u64) -> Preview {
    if let Some(mime) = picture(name, &data) {
        if size > PREVIEW_LIMIT {
            return none("This picture is too large to preview. It can still be saved.");
        }
        return Preview::Image {
            mime,
            data: base64::engine::general_purpose::STANDARD.encode(data),
        };
    }
    let head = &data[..data.len().min(8192)];
    let text = match std::str::from_utf8(head) {
        Ok(t) => Some(t),
        // Cutting at 8 KB can split the last character.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&head[..e.valid_up_to()]).ok(),
        Err(_) => None,
    };
    match text {
        Some(t) if !t.is_empty() && !t.chars().any(|c| c.is_control() && !"\r\n\t".contains(c)) => {
            Preview::Text { text: t.into() }
        }
        _ => none("No preview for this type of file."),
    }
}

pub fn none(reason: &str) -> Preview {
    Preview::None {
        reason: reason.into(),
    }
}

struct ScanSession {
    source: Arc<dyn Source>,
    volumes: Vec<PathBuf>,
    artifacts: Vec<Artifact>,
    items: Vec<Item>,
}

impl ScanSession {
    fn start_of(&self, a: &Artifact, limit: u64) -> Result<Vec<u8>> {
        let mut left = a.size.min(limit) as usize;
        let mut data = Vec::new();
        match &a.content {
            Content::Inline(d) => data.extend_from_slice(&d[..left]),
            Content::Extents(list) => {
                for e in list {
                    if left == 0 {
                        break;
                    }
                    let n = e.len.min(left as u64) as usize;
                    match e.offset {
                        Some(o) => data.extend(self.source.read_vec(o, n)?),
                        None => data.resize(data.len() + n, 0),
                    }
                    left -= n;
                }
            }
        }
        Ok(data)
    }

    fn new(source: Arc<dyn Source>, volumes: Vec<PathBuf>, artifacts: Vec<Artifact>) -> Self {
        let items = artifacts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let mut item =
                    Item::new(i, a.name.clone(), category(&a.name).into(), &a.provenance);
                item.size = Some(a.size);
                item.modified = a.modified;
                item.exportable = is_exportable(a);
                item
            })
            .collect();
        Self {
            source,
            volumes,
            artifacts,
            items,
        }
    }
}

/// What a user has to know about a file that was saved although it is not whole.
pub(crate) fn doubt(p: &Provenance) -> Option<String> {
    let text = match (p.integrity, p.confidence) {
        (Integrity::Partial, _) => "Only part of this file could be recovered.",
        (Integrity::Corrupt, _) => "The content of this file is damaged.",
        (_, Confidence::Low) => "Some of its content may belong to another file.",
        _ => return None,
    };
    Some(text.into())
}

/// Engines list files whose data is out of reach, such as encrypted ones, with
/// no content, so that the user learns they exist.
fn is_exportable(a: &Artifact) -> bool {
    match &a.content {
        Content::Inline(d) => d.len() as u64 == a.size,
        Content::Extents(list) => {
            list.iter().fold(0u64, |sum, e| sum.saturating_add(e.len)) >= a.size
        }
    }
}

impl Session for ScanSession {
    fn items(&self) -> &[Item] {
        &self.items
    }
    fn preview(&self, i: usize) -> Result<Preview> {
        let a = &self.artifacts[i];
        if !is_exportable(a) {
            return Ok(none("The content of this file cannot be recovered."));
        }
        let mut data = self.start_of(a, 8192)?;
        // The name can be missing or wrong, so the content decides.
        if picture(&a.name, &data).is_some() && a.size <= PREVIEW_LIMIT {
            data = self.start_of(a, PREVIEW_LIMIT)?;
        }
        Ok(preview_bytes(&a.name, data, a.size))
    }
    fn export(&self, picks: &[usize], dest: &Path, ctx: &Ctx) -> Result<ExportSummary> {
        export_each(
            picks,
            &self.items,
            dest,
            &self.volumes,
            ctx,
            |i, to, job| {
                to.export(&*self.source, &self.artifacts[i], job)?;
                Ok(doubt(&self.artifacts[i].provenance))
            },
        )
    }
    fn volumes(&self) -> &[PathBuf] {
        &self.volumes
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Opens a folder or link with the system's own handler. Callers validate it.
pub fn open_in_shell(what: &OsStr) -> Result<()> {
    #[cfg(windows)]
    let program = std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("explorer.exe"))
        .ok_or_else(|| Fault::new("failed", "Windows Explorer was not found."))?;
    #[cfg(target_os = "macos")]
    let program = PathBuf::from("/usr/bin/open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = PathBuf::from("/usr/bin/xdg-open");
    std::process::Command::new(program).arg(what).spawn()?;
    Ok(())
}
