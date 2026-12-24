//! Command line for `OpenRescue`. Results go to stdout, everything else to stderr.

use app_service::backup::{Password, RecordKind};
use app_service::storage::{ScanOptions, Target};
use app_service::{Ctx, Fault, Jobs, Query, Result, Session, Sessions, backup, database, storage};
use app_service::{jobs::State, query, query::SortKey};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// Free, local data recovery. Sources are only read, never changed.
#[derive(Parser)]
#[command(name = "openrescue", version)]
struct Cli {
    /// Print results as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List connected drives and disks.
    Drives,
    /// Show the partitions of a drive or disk image.
    Inspect { source: String },
    /// Find deleted files on a drive (such as E:), a whole disk (such as disk1) or in an image.
    Scan {
        source: String,
        /// Partition number from `inspect`. The default is all of them.
        #[arg(long)]
        partition: Option<u32>,
        /// Also search by content. Slower, and names are lost.
        #[arg(long)]
        carve: bool,
        /// Do not read the file system. Needs --carve.
        #[arg(long, requires = "carve")]
        no_undelete: bool,
        /// Include files that are not deleted.
        #[arg(long)]
        existing: bool,
        /// Also look for partitions that were deleted or lost.
        #[arg(long, conflicts_with_all = ["partition", "no_undelete"])]
        lost: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Copy a drive to an image file. Run again with the same file to resume.
    Image { source: String, file: PathBuf },
    /// List iPhone and iPad backups.
    Backups { folder: Option<PathBuf> },
    /// Open a backup. Asks for the password if it needs one.
    Backup {
        folder: PathBuf,
        #[arg(long, value_enum, default_value = "files")]
        show: Show,
        /// Read the password from the first line of standard input.
        #[arg(long)]
        password_stdin: bool,
        #[command(flatten)]
        out: Output,
    },
    /// Compare a backup's index with its files.
    Verify {
        folder: PathBuf,
        #[arg(long)]
        password_stdin: bool,
    },
    /// Read rows from an `SQLite` file, including deleted ones.
    Database {
        file: PathBuf,
        #[command(flatten)]
        out: Output,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Show {
    Files,
    Messages,
    Contacts,
    Calls,
    Notes,
    Whatsapp,
    /// Deleted messages still inside the databases of Messages and WhatsApp.
    DeletedMessages,
}

#[derive(Args)]
struct Output {
    /// Only items whose name or folder contains this.
    #[arg(long, default_value = "")]
    search: String,
    /// Only this type, as shown in the list.
    #[arg(long = "type")]
    category: Option<String>,
    /// Only this status: deleted, existing, carved, superseded.
    #[arg(long)]
    status: Option<String>,
    /// Save the matching items to this folder.
    #[arg(long)]
    save: Option<PathBuf>,
}

fn target(source: &str) -> Target {
    let b = source.as_bytes();
    let drive = matches!(b, [c, b':'] | [c, b':', b'\\' | b'/'] if c.is_ascii_alphabetic());
    let disk = source
        .to_ascii_lowercase()
        .strip_prefix("disk")
        .and_then(|n| n.parse().ok());
    // A file of that name wins; `./disk1` is never needed.
    if let (Some(number), false) = (disk, Path::new(source).exists()) {
        Target::Disk { number }
    } else if drive {
        Target::Volume {
            root: format!("{}:\\", source[..1].to_ascii_uppercase()),
        }
    } else {
        Target::Image {
            path: source.into(),
        }
    }
}

/// Runs a job, drawing its progress when a person is watching.
fn run(
    sessions: &Sessions,
    work: impl FnOnce(&Ctx) -> Result<app_service::Outcome> + Send + 'static,
) -> Result<app_service::JobStatus> {
    let jobs = Jobs::default();
    let id = jobs.start(sessions, work);
    let live = std::io::stderr().is_terminal();
    let status = loop {
        let s = jobs.status(id)?;
        if s.state != State::Running {
            break s;
        }
        if live {
            let part = s.total.filter(|t| *t > 0).map(|t| s.done * 100 / t);
            let part = part.map_or(String::new(), |p| format!(" {p}%"));
            eprint!("\r\x1b[K{}{part}", s.stage);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if live {
        eprint!("\r\x1b[K");
    }
    for p in &status.problems {
        eprintln!("problem: {}", clean(p));
    }
    for w in &status.warnings {
        eprintln!("note: {}", clean(w));
    }
    match &status.error {
        Some(e) => Err(e.clone()),
        None => Ok(status),
    }
}

/// Recovered names could carry terminal control codes.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

fn print(text: &str) -> Result<()> {
    writeln!(std::io::stdout().lock(), "{text}")?;
    Ok(())
}

fn json(value: &impl serde::Serialize) -> Result<()> {
    let text =
        serde_json::to_string_pretty(value).map_err(|e| Fault::new("internal", e.to_string()))?;
    print(&text)
}

/// Lists or saves. Returns whether everything asked for was done.
fn show(sessions: &Sessions, id: u64, out: Output, as_json: bool) -> Result<bool> {
    let s: Arc<dyn Session> = sessions.get(id)?;
    let mut q = Query {
        search: out.search,
        category: out.category,
        state: out.status,
        sort: SortKey::Name,
        desc: false,
        offset: 0,
        limit: 1000,
    };
    let Some(dest) = out.save else {
        let mut all = Vec::new();
        let view = query::View::new(s.items(), &q);
        loop {
            let page = view.page(s.items(), q.offset, q.limit);
            q.offset += page.items.len();
            let end = page.items.is_empty();
            if as_json {
                all.extend(page.items);
            } else {
                for i in page.items {
                    let size = i.size.map_or(String::new(), |n| n.to_string());
                    print(&format!(
                        "{:<11} {:<8} {size:>12}  {}",
                        i.state,
                        i.confidence,
                        clean(i.path.as_ref().unwrap_or(&i.name))
                    ))?;
                }
            }
            if end {
                break;
            }
        }
        if as_json {
            json(&all)?;
        } else {
            eprintln!("{} items", q.offset);
        }
        return Ok(true);
    };
    let picks = app_service::session::parse_picks(&query::ids(s.items(), &q), s.items().len())?;
    if let Some(note) = storage::check_saving(s.volumes(), &dest)? {
        eprintln!("note: {note}");
    }
    let status = run(sessions, move |ctx| {
        Ok(app_service::Outcome {
            export: Some(s.export(&picks, &dest, ctx)?),
            ..Default::default()
        })
    })?;
    let done = status.export.unwrap_or_default();
    for f in &done.failed {
        eprintln!("not saved: {}: {}", clean(&f.name), clean(&f.reason));
    }
    for p in &done.problems {
        eprintln!(
            "saved with a problem: {}: {}",
            clean(&p.name),
            clean(&p.reason)
        );
    }
    if as_json {
        json(&done)?;
    } else {
        eprintln!("{} saved, {} not saved", done.saved, done.failed.len());
    }
    Ok(done.failed.is_empty() && done.problems.is_empty())
}

fn open_backup(sessions: &Sessions, folder: &Path, stdin: bool) -> Result<u64> {
    let mut password = None;
    if stdin {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let end = line.trim_end_matches(['\r', '\n']).len();
        line.truncate(end);
        password = Some(line);
    }
    loop {
        let (path, p) = (folder.to_path_buf(), password.take().map(Password::new));
        match run(sessions, move |ctx| backup::open(&path, p, ctx)) {
            Ok(s) => {
                return s
                    .session
                    .ok_or_else(|| Fault::new("internal", "The backup did not open."));
            }
            Err(e) if e.code == "password_required" && !stdin && std::io::stdin().is_terminal() => {
                password = Some(rpassword::prompt_password("Backup password: ")?);
            }
            Err(e) => return Err(e),
        }
    }
}

fn session(s: app_service::JobStatus) -> Result<u64> {
    s.session
        .ok_or_else(|| Fault::new("internal", "The task gave no results."))
}

fn execute(cli: Cli) -> Result<bool> {
    let sessions = Sessions::default();
    match cli.command {
        Command::Drives => {
            let list = storage::volumes()?;
            let disks = storage::disks()?;
            if cli.json {
                json(&serde_json::json!({ "drives": list, "disks": disks }))?;
            } else {
                for d in disks {
                    let on = if d.letters.is_empty() {
                        "no drive letter".into()
                    } else {
                        d.letters.join(" ")
                    };
                    print(&format!(
                        "disk{:<4} {:>20} {} ({on})",
                        d.number,
                        d.total.map_or("unknown".into(), |n| n.to_string()),
                        clean(&d.model)
                    ))?;
                }
                for v in list {
                    print(&format!(
                        "{:<4} {:<8} {:>16} {}",
                        v.root,
                        v.filesystem,
                        v.total.map_or("unreadable".into(), |n| n.to_string()),
                        clean(&v.label)
                    ))?;
                }
            }
        }
        Command::Inspect { source } => {
            let info = storage::inspect(&target(&source))?;
            if cli.json {
                json(&info)?;
            } else {
                for w in &info.warnings {
                    eprintln!("note: {}", clean(w));
                }
                for p in info.partitions {
                    print(&format!(
                        "{:<3} {:<10} {:>16} {:>16} {}",
                        p.index,
                        p.fs.as_deref().unwrap_or("-"),
                        p.start,
                        p.len,
                        clean(&format!("{} {}", p.kind, p.name))
                    ))?;
                }
            }
        }
        Command::Scan {
            source,
            partition,
            carve,
            no_undelete,
            existing,
            lost,
            out,
        } => {
            let options = ScanOptions {
                partition,
                undelete: !no_undelete,
                carve,
                existing,
                lost,
            };
            let t = target(&source);
            let s = run(&sessions, move |ctx| storage::scan(&t, options, ctx))?;
            let whole = s.problems.is_empty();
            return Ok(show(&sessions, session(s)?, out, cli.json)? && whole);
        }
        Command::Image { source, file } => {
            let t = target(&source);
            if let Some(note) = storage::check_saving(&storage::source_volumes(&t), &file)? {
                eprintln!("note: {note}");
            }
            let s = run(&sessions, move |ctx| storage::image(&t, &file, ctx))?;
            if !s.problems.is_empty() {
                eprintln!("The image was saved, without the areas that could not be read.");
                return Ok(false);
            }
            eprintln!("The image was saved and compared with what was read from the drive.");
        }
        Command::Backups { folder } => {
            let list = backup::discover(folder);
            if cli.json {
                json(&list)?;
            } else {
                for b in list {
                    let name = clean(b.device_name.as_deref().unwrap_or("Unnamed device"));
                    print(&format!("{name}\t{}", b.path.display()))?;
                }
            }
        }
        Command::Backup {
            folder,
            show: what,
            password_stdin,
            out,
        } => {
            let id = open_backup(&sessions, &folder, password_stdin)?;
            let kind = match what {
                Show::Files => return show(&sessions, id, out, cli.json),
                Show::Messages => RecordKind::Messages,
                Show::Contacts => RecordKind::Contacts,
                Show::Calls => RecordKind::Calls,
                Show::Notes => RecordKind::Notes,
                Show::Whatsapp => RecordKind::Whatsapp,
                Show::DeletedMessages => RecordKind::DeletedMessages,
            };
            let b = sessions.get(id)?;
            let s = run(&sessions, move |ctx| backup::records(&*b, kind, ctx))?;
            return show(&sessions, session(s)?, out, cli.json);
        }
        Command::Verify {
            folder,
            password_stdin,
        } => {
            let b = sessions.get(open_backup(&sessions, &folder, password_stdin)?)?;
            let s = run(&sessions, move |ctx| backup::verify(&*b, ctx))?;
            if s.warnings.is_empty() {
                eprintln!("Every listed file is present and has the expected size.");
            }
            return Ok(s.warnings.is_empty());
        }
        Command::Database { file, out } => {
            let s = run(&sessions, move |ctx| database::open(&file, ctx))?;
            return show(&sessions, session(s)?, out, cli.json);
        }
    }
    Ok(true)
}

/// 0: done. 1: could not be done. 2: wrong usage. 3: finished with problems.
fn main() -> ExitCode {
    backup::remove_stale_copies();
    match execute(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(3),
        Err(e) => {
            eprintln!("error: {}", clean(&e.message));
            if e.code == "permission" {
                eprintln!("Run this from a terminal opened as administrator.");
            }
            ExitCode::FAILURE
        }
    }
}
