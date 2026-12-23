//! Drives and disk images: inspection, scanning and imaging.

use crate::session::export_each;
use crate::{Ctx, ExportSummary, Fault, Item, Outcome, Preview, Result, Session};
use acquisition_engine::ImageOptions;
use base64::Engine;
use carving_engine::CarveOptions;
use device_manager::volumes::{RawVolume, list_volumes};
use filesystem_engine::{list_partitions, scan as scan_filesystem};
use rescue_core::{
    Artifact, Confidence, Content, FileSource, ScanReport, Source, State, Window, check_destination,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Image { path: PathBuf },
    Volume { root: String },
}

#[derive(Debug, Clone, Copy)]
pub struct ScanOptions {
    /// `None` searches the whole medium.
    pub partition: Option<u32>,
    pub undelete: bool,
    pub carve: bool,
    pub existing: bool,
}

#[derive(Debug, Serialize)]
pub struct VolumeView {
    pub root: String,
    pub label: String,
    pub filesystem: String,
    pub kind: device_manager::volumes::DriveKind,
    pub total: u64,
    pub free: u64,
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
            volumes: vec![],
        },
        Target::Volume { root } => Opened {
            source: Arc::new(RawVolume::open(root)?),
            label: root.clone(),
            acquisition: "direct read of the drive",
            volumes: vec![PathBuf::from(root)],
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
            total: v.total.unwrap_or(0),
            free: v.free.unwrap_or(0),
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

pub fn scan(target: &Target, options: ScanOptions, ctx: &Ctx) -> Result<Outcome> {
    let o = open(target)?;
    let whole: &dyn Source = &*o.source;
    let mut table = list_partitions(whole)?;
    let mut report = ScanReport::default();
    report.warnings.append(&mut table.warnings);
    let mut parts = table.partitions;
    if let Some(want) = options.partition {
        parts.retain(|p| p.index == want);
        if parts.is_empty() {
            return Err(Fault::new("failed", "That partition is no longer there."));
        }
    }
    // A search by content also finds files that were never deleted. Listing them
    // first is the only way to recognise those.
    let with_existing = options.existing || options.carve;
    if options.undelete {
        if parts.is_empty() {
            report.warnings.push(
                "No file system was recognised, so names and folders cannot be recovered. \
                 Search by content instead."
                    .into(),
            );
        }
        for p in &parts {
            let label = if parts.len() == 1 {
                o.label.clone()
            } else {
                format!("{}, partition {}", o.label, p.index)
            };
            let job = ctx.stage("Reading the file system", true);
            let window = Window::new(whole, p.start, p.len);
            match scan_filesystem(&window, &label, o.acquisition, with_existing, &job) {
                Ok(mut found) => {
                    for a in &mut found.artifacts {
                        shift(a, p.start);
                    }
                    report.artifacts.append(&mut found.artifacts);
                    report.warnings.append(&mut found.warnings);
                }
                Err(rescue_core::Error::Cancelled) => {
                    return Err(rescue_core::Error::Cancelled.into());
                }
                // One damaged partition must not hide the others.
                Err(e) => report.warnings.push(format!("{label}: {e}")),
            }
        }
    }
    if options.carve {
        let job = ctx.stage("Searching by content", true);
        let (start, len) = match (options.partition, parts.first()) {
            (Some(_), Some(p)) => (p.start, p.len),
            _ => (0, whole.len()),
        };
        let window = Window::new(whole, start, len);
        let mut found = carving_engine::carve(
            &window,
            &o.label,
            o.acquisition,
            &CarveOptions::default(),
            &job,
        )?;
        // The same file found by name is the better result, unless its data is doubtful.
        let named: HashSet<u64> = report
            .artifacts
            .iter()
            .filter(|a| a.provenance.confidence > Confidence::Low)
            .filter_map(first_byte)
            .collect();
        for mut a in found.artifacts {
            shift(&mut a, start);
            if first_byte(&a).is_none_or(|b| !named.contains(&b)) {
                report.artifacts.push(a);
            }
        }
        report.warnings.append(&mut found.warnings);
    }
    if !options.existing {
        report
            .artifacts
            .retain(|a| a.provenance.state != State::Existing);
    }
    Ok(Outcome {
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
    let r = acquisition_engine::image(&*o.source, out, &ImageOptions::default(), &job)?;
    let bad: u64 = r.unreadable.iter().map(|b| b.len).sum();
    let mut warnings = Vec::new();
    if bad > 0 {
        warnings.push(format!(
            "{bad} bytes in {} places could not be read. They are zeros in the image and are \
             listed in the .ormap file beside it.",
            r.unreadable.len()
        ));
    }
    Ok(Outcome {
        warnings,
        ..Default::default()
    })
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
pub fn preview_bytes(name: &str, data: Vec<u8>, size: u64) -> Preview {
    let mime = match data.as_slice() {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'B', b'M', ..] if category(name) == "Photos" => Some("image/bmp"),
        d if d.len() > 12 && &d[..4] == b"RIFF" && &d[8..12] == b"WEBP" => Some("image/webp"),
        _ => None,
    };
    if let Some(mime) = mime {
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
        let limit = if category(&a.name) == "Photos" {
            PREVIEW_LIMIT
        } else {
            8192
        };
        let mut left = a.size.min(limit) as usize;
        let mut data = Vec::new();
        match &a.content {
            Content::Inline(d) => data.extend_from_slice(&d[..left]),
            Content::Extents(list) => {
                for e in list {
                    let n = e.len.min(left as u64) as usize;
                    match e.offset {
                        Some(o) => data.extend(self.source.read_vec(o, n)?),
                        None => data.resize(data.len() + n, 0),
                    }
                    left -= n;
                }
            }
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
                Ok(())
            },
        )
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
