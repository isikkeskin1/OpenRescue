#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Thin command layer. All logic lives in `app-service`.

use app_service::{
    Fault, JobStatus, Jobs, Preview, Query, Result, ResultPage, Sessions, android, backup,
    database, session::parse_picks, storage,
};
use device_manager::adb::{AdbClient, DeviceId};
use rescue_core::{Plan, Situation};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{Manager, State};

#[derive(Default)]
struct App {
    jobs: Jobs,
    sessions: Sessions,
}

type S<'a> = State<'a, App>;

/// Pages the interface may open in the user's browser. Nothing else is accepted.
fn allowed_link(url: &str) -> bool {
    const FIXED: [&str; 2] = [
        "https://github.com/isikkeskin1/OpenRescue",
        "https://developer.android.com/tools/releases/platform-tools",
    ];
    FIXED.contains(&url)
        || Situation::ALL
            .iter()
            .any(|s| rescue_core::plan(*s).links.iter().any(|l| l.url == url))
}

#[tauri::command]
fn plan(situation: Situation) -> Plan {
    rescue_core::plan(situation)
}

#[tauri::command]
fn open_link(url: String) -> Result<()> {
    if !allowed_link(&url) {
        return Err(Fault::new("failed", "This link is not allowed."));
    }
    storage::open_in_shell(url.as_ref())
}

#[tauri::command]
fn reveal_folder(path: PathBuf) -> Result<()> {
    // Only an existing folder: opening a file could run it.
    if !path.is_dir() {
        return Err(Fault::new("failed", "The folder no longer exists."));
    }
    storage::open_in_shell(path.as_os_str())
}

#[tauri::command(async)]
fn volumes() -> Result<Vec<storage::VolumeView>> {
    storage::volumes()
}

#[tauri::command(async)]
fn inspect(target: storage::Target) -> Result<storage::StorageInfo> {
    storage::inspect(&target)
}

#[tauri::command(async)]
fn disks() -> Result<Vec<storage::DiskView>> {
    storage::disks()
}

#[tauri::command]
fn scan(
    app: S,
    target: storage::Target,
    partition: Option<u32>,
    undelete: bool,
    carve: bool,
    existing: bool,
    lost: bool,
) -> u64 {
    app.jobs.start(&app.sessions, move |ctx| {
        let options = storage::ScanOptions {
            partition,
            undelete,
            carve,
            existing,
            lost,
        };
        storage::scan(&target, options, ctx)
    })
}

#[tauri::command]
fn create_image(app: S, target: storage::Target, out: PathBuf) -> u64 {
    app.jobs
        .start(&app.sessions, move |ctx| storage::image(&target, &out, ctx))
}

#[tauri::command]
fn job(app: S, id: u64) -> Result<JobStatus> {
    app.jobs.status(id)
}

#[tauri::command]
fn cancel(app: S, id: u64) {
    app.jobs.cancel(id);
}

#[tauri::command(async)]
fn query(app: S<'_>, session: u64, query: Query) -> Result<ResultPage> {
    app.sessions.query(session, &query)
}

#[tauri::command(async)]
fn match_ids(app: S<'_>, session: u64, query: Query) -> Result<Vec<String>> {
    Ok(app_service::query::ids(
        app.sessions.get(session)?.items(),
        &query,
    ))
}

#[tauri::command(async)]
fn preview(app: S<'_>, session: u64, id: String) -> Result<Preview> {
    let s = app.sessions.get(session)?;
    let pick = parse_picks(&[id], s.items().len())?;
    s.preview(pick[0])
}

/// Asked before saving: an error refuses the folder, text warns about it.
#[tauri::command(async)]
fn check_saving(
    app: S<'_>,
    session: Option<u64>,
    target: Option<storage::Target>,
    dest: PathBuf,
) -> Result<Option<String>> {
    let mut sources = target.as_ref().map_or(vec![], storage::source_volumes);
    if let Some(id) = session {
        sources.extend_from_slice(app.sessions.get(id)?.volumes());
    }
    storage::check_saving(&sources, &dest)
}

#[tauri::command]
fn export_items(app: S, session: u64, ids: Vec<String>, dest: PathBuf) -> Result<u64> {
    let s = app.sessions.get(session)?;
    let picks = parse_picks(&ids, s.items().len())?;
    Ok(app.jobs.start(&app.sessions, move |ctx| {
        Ok(app_service::Outcome {
            export: Some(s.export(&picks, &dest, ctx)?),
            ..Default::default()
        })
    }))
}

#[tauri::command]
fn close_session(app: S, session: u64) {
    app.sessions.close(session);
}

#[tauri::command(async)]
fn backups(extra: Option<PathBuf>) -> Vec<backup::BackupView> {
    backup::discover(extra)
}

#[tauri::command]
fn open_backup(app: S, path: PathBuf, password: Option<String>) -> u64 {
    let password = password.map(backup::Password::new);
    app.jobs
        .start(&app.sessions, move |ctx| backup::open(&path, password, ctx))
}

#[tauri::command]
fn backup_records(app: S, session: u64, kind: backup::RecordKind) -> Result<u64> {
    let s = app.sessions.get(session)?;
    Ok(app
        .jobs
        .start(&app.sessions, move |ctx| backup::records(&*s, kind, ctx)))
}

#[tauri::command]
fn verify_backup(app: S, session: u64) -> Result<u64> {
    let s = app.sessions.get(session)?;
    Ok(app
        .jobs
        .start(&app.sessions, move |ctx| backup::verify(&*s, ctx)))
}

#[tauri::command]
fn open_database(app: S, path: PathBuf) -> u64 {
    app.jobs
        .start(&app.sessions, move |ctx| database::open(&path, ctx))
}

#[tauri::command(async)]
fn adb_status() -> Result<android::Status> {
    android::status(&AdbClient::default())
}

#[tauri::command(async)]
fn adb_start() -> Result<()> {
    android::start()
}

#[tauri::command(async)]
fn adb_details(device: DeviceId) -> Result<android::Details> {
    android::details(&AdbClient::default(), &device)
}

#[tauri::command(async)]
fn adb_list(device: DeviceId, path: String) -> Result<Vec<android::Entry>> {
    android::list(&AdbClient::default(), &device, &path)
}

#[tauri::command]
fn adb_pull(app: S, device: DeviceId, paths: Vec<String>, dest: PathBuf) -> u64 {
    app.jobs.start(&app.sessions, move |ctx| {
        android::pull(&AdbClient::default(), &device, &paths, &dest, ctx)
    })
}

#[tauri::command]
fn adb_push(app: S, device: DeviceId, files: Vec<PathBuf>, remote_dir: String) -> u64 {
    app.jobs.start(&app.sessions, move |ctx| {
        android::push(&AdbClient::default(), &device, &files, &remote_dir, ctx)
    })
}

fn main() {
    backup::remove_stale_copies();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(App::default())
        .invoke_handler(tauri::generate_handler![
            plan,
            open_link,
            reveal_folder,
            volumes,
            inspect,
            disks,
            scan,
            create_image,
            job,
            cancel,
            query,
            match_ids,
            preview,
            check_saving,
            export_items,
            close_session,
            backups,
            open_backup,
            backup_records,
            verify_backup,
            open_database,
            adb_status,
            adb_start,
            adb_details,
            adb_list,
            adb_pull,
            adb_push
        ])
        .build(tauri::generate_context!())
        .expect("the application window could not be created")
        .run(|app, event| {
            // The process ends without dropping anything, so decrypted copies
            // of a backup's index have to be let go of here.
            if let tauri::RunEvent::Exit = event {
                let app = app.state::<App>();
                app.jobs.shut_down(Duration::from_secs(5));
                app.sessions.clear();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::allowed_link;

    #[test]
    fn only_known_links_open() {
        assert!(allowed_link("https://iforgot.apple.com/"));
        assert!(!allowed_link("https://iforgot.apple.com.evil.example/"));
        assert!(!allowed_link("file:///C:/Windows/System32/calc.exe"));
    }
}
