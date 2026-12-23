//! Android shared storage through the user's own ADB server.

use crate::{Ctx, ExportSummary, Failed, Fault, Outcome, Result};
use device_manager::adb::{AdbClient, DeviceId, DeviceState, PushOptions, find_adb, start_server};
use rescue_core::Exporter;
use serde::Serialize;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Serialize)]
pub struct DeviceView {
    pub id: DeviceId,
    pub model: String,
    pub state: DeviceState,
    pub hint: String,
    pub ready: bool,
}
#[derive(Debug, Serialize)]
pub struct Status {
    pub server: bool,
    pub adb_path: Option<PathBuf>,
    pub devices: Vec<DeviceView>,
}
#[derive(Debug, Serialize)]
pub struct Details {
    pub rows: Vec<(String, String)>,
}
#[derive(Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: u32,
    pub modified: u32,
}

const MAX_DEPTH: usize = 64;
const MAX_FILES: usize = 1_000_000;

pub fn status(client: &AdbClient) -> Result<Status> {
    match client.devices() {
        Ok(list) => Ok(Status {
            server: true,
            adb_path: None,
            devices: list
                .into_iter()
                .map(|d| DeviceView {
                    model: d.model.unwrap_or_default().replace('_', " "),
                    ready: d.state == DeviceState::Online,
                    id: d.id,
                    state: d.state,
                    hint: d.hint,
                })
                .collect(),
        }),
        Err(device_manager::Error::AdbServerUnavailable { .. }) => Ok(Status {
            server: false,
            adb_path: find_adb(),
            devices: vec![],
        }),
        Err(e) => Err(e.into()),
    }
}

/// Only runs an `adb` that OpenRescue located itself, never a supplied path.
pub fn start() -> Result<()> {
    let adb = find_adb().ok_or_else(|| Fault::new("failed", "adb was not found."))?;
    Ok(start_server(&adb)?)
}

pub fn details(client: &AdbClient, id: &DeviceId) -> Result<Details> {
    let mut rows = Vec::new();
    let mut add = |k: &str, v: Option<String>| {
        if let Some(v) = v {
            rows.push((k.to_string(), v));
        }
    };
    let who = client.identity(id)?;
    add("Manufacturer", who.manufacturer);
    add("Model", who.model);
    add("Android version", who.android_version);
    // Vendors differ, so a missing battery or storage reading is not an error.
    if let Ok(b) = client.battery(id) {
        add("Battery", b.level_percent.map(|p| format!("{p}%")));
        add(
            "Battery temperature",
            b.temperature_celsius.map(|t| format!("{t:.1} °C")),
        );
        add("Battery health", b.health.map(|h| format!("{h:?}")));
    }
    if let Ok(s) = client.storage(id) {
        let gb = |n: u64| format!("{:.1} GB", n as f64 / (1u64 << 30) as f64);
        add(
            "Storage",
            Some(format!("{} free of {}", gb(s.available), gb(s.total))),
        );
    }
    Ok(Details { rows })
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

pub fn list(client: &AdbClient, id: &DeviceId, path: &str) -> Result<Vec<Entry>> {
    let mut out: Vec<_> = client
        .list(id, path)?
        .into_iter()
        .filter(|e| e.name_is_exact && e.name != "." && e.name != "..")
        .map(|e| Entry {
            path: join(path, &e.name),
            dir: e.stat.is_dir(),
            size: e.stat.size,
            modified: e.stat.modified,
            name: e.name,
        })
        .collect();
    out.sort_by(|a, b| (!a.dir, &a.name).cmp(&(!b.dir, &b.name)));
    Ok(out)
}

/// Copies files and folders, keeping the folder structure. Links are skipped.
pub fn pull(
    client: &AdbClient,
    id: &DeviceId,
    paths: &[String],
    dest: &Path,
    ctx: &Ctx,
) -> Result<Outcome> {
    let job = ctx.stage("Listing files", false);
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut stack: Vec<(String, PathBuf, usize)> = Vec::new();
    let mut failed = Vec::new();
    let safe = |n: &str| rescue_core::sanitize_component(n);
    for p in paths {
        match client.stat(id, p)? {
            Some(s) if s.is_dir() => {
                let name = p.rsplit('/').find(|c| !c.is_empty()).unwrap_or("device");
                stack.push((p.clone(), dest.join(safe(name)), 0));
            }
            Some(s) if s.is_file() => files.push((p.clone(), dest.to_path_buf())),
            _ => failed.push(Failed {
                name: p.clone(),
                reason: "It is not a regular file, or it no longer exists.".into(),
            }),
        }
    }
    while let Some((dir, to, depth)) = stack.pop() {
        job.check()?;
        if depth > MAX_DEPTH || files.len() > MAX_FILES {
            return Err(Fault::new("failed", "The folder is too deep or too large."));
        }
        match client.list(id, &dir) {
            Ok(entries) => {
                for e in entries {
                    let path = join(&dir, &e.name);
                    if e.name == "." || e.name == ".." || e.name.contains('/') {
                        continue;
                    }
                    if !e.name_is_exact {
                        failed.push(Failed {
                            name: path,
                            reason: "Its name is not valid text, so it cannot be requested.".into(),
                        });
                    } else if e.stat.is_dir() {
                        stack.push((path, to.join(safe(&e.name)), depth + 1));
                    } else if e.stat.is_file() {
                        files.push((path, to.clone()));
                    }
                }
            }
            Err(e) => failed.push(Failed {
                name: dir,
                reason: e.to_string(),
            }),
        }
        job.set_done(files.len() as u64);
    }
    let progress = ctx.stage("Copying files", false);
    progress.set_total(files.len() as u64);
    let mut out = ExportSummary {
        dest: dest.display().to_string(),
        failed,
        ..Default::default()
    };
    for (n, (remote, folder)) in files.iter().enumerate() {
        // The file's own byte counts must not disturb the count of files.
        let one = progress.child();
        if progress.check().is_err() {
            break;
        }
        let saved = Exporter::new(folder, &[])
            .map_err(device_manager::Error::from)
            .and_then(|ex| client.pull_to(id, remote, &ex, &one));
        match saved {
            Ok(_) => out.saved += 1,
            Err(e) => out.failed.push(Failed {
                name: remote.clone(),
                reason: e.to_string(),
            }),
        }
        progress.set_done(n as u64 + 1);
    }
    Ok(Outcome {
        export: Some(out),
        ..Default::default()
    })
}

/// Copies local files to a device folder. Never replaces an existing file.
pub fn push(
    client: &AdbClient,
    id: &DeviceId,
    files: &[PathBuf],
    remote_dir: &str,
    ctx: &Ctx,
) -> Result<Outcome> {
    let progress = ctx.stage("Copying files", false);
    progress.set_total(files.len() as u64);
    let mut out = ExportSummary {
        dest: remote_dir.to_string(),
        ..Default::default()
    };
    for (n, file) in files.iter().enumerate() {
        if progress.check().is_err() {
            break;
        }
        let one = progress.child();
        match push_one(client, id, file, remote_dir, &one) {
            Ok(()) => out.saved += 1,
            Err(e) => out.failed.push(Failed {
                name: file.display().to_string(),
                reason: e.message,
            }),
        }
        progress.set_done(n as u64 + 1);
    }
    Ok(Outcome {
        export: Some(out),
        ..Default::default()
    })
}

fn push_one(
    client: &AdbClient,
    id: &DeviceId,
    file: &Path,
    remote_dir: &str,
    job: &rescue_core::Job,
) -> Result<()> {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Fault::new("failed", "The file name is not valid text."))?;
    let mut f = File::open(file)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(Fault::new("failed", "Only files can be copied."));
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u32::try_from(d.as_secs()).ok());
    let options = PushOptions {
        overwrite: false,
        modified,
    };
    client.push(id, &join(remote_dir, name), &mut f, options, job)?;
    Ok(())
}
