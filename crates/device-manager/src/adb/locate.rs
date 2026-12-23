//! Finding, and only on request starting, the user's own adb. None is bundled.

use crate::{Error, Result};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = if cfg!(windows) { "adb.exe" } else { "adb" };
const START_LIMIT: Duration = Duration::from_secs(20);

/// Looks in `PATH`, then `ANDROID_HOME`, then the default SDK folder. Runs
/// nothing.
pub fn find_adb() -> Option<PathBuf> {
    find_in(|name| std::env::var_os(name))
}

fn find_in(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = var("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let mut sdk = |root: Option<OsString>, sub: &[&str]| {
        if let Some(root) = root.filter(|r| !r.is_empty()) {
            let mut dir = PathBuf::from(root);
            dir.extend(sub);
            dirs.push(dir.join("platform-tools"));
        }
    };
    sdk(var("ANDROID_HOME"), &[]);
    if cfg!(windows) {
        sdk(var("LOCALAPPDATA"), &["Android", "Sdk"]);
    } else if cfg!(target_os = "macos") {
        sdk(var("HOME"), &["Library", "Android", "sdk"]);
    } else {
        sdk(var("HOME"), &["Android", "Sdk"]);
    }
    dirs.into_iter()
        // A relative entry would let a file in the working folder be run.
        .filter(|d| d.is_absolute())
        .map(|d| d.join(EXE))
        .find(|p| p.is_file())
}

/// Runs `adb start-server`. Call only when the user asked for it.
pub fn start_server(adb: &Path) -> Result<()> {
    if !adb.is_absolute() || !adb.is_file() {
        return Err(Error::InvalidInput(
            "the adb path must be the full path of an existing file".into(),
        ));
    }
    let mut command = Command::new(adb);
    command
        .arg("start-server")
        .stdin(Stdio::null())
        // The daemon inherits these, so pipes would never close.
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + START_LIMIT;
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => {
                return Err(io::Error::other(format!("adb start-server failed: {status}")).into());
            }
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Timeout);
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn search_order_and_relative_entries() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("sdk").join("platform-tools");
        let on_path = dir.path().join("bin");
        for d in [&tools, &on_path] {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join(EXE), b"not a program").unwrap();
        }
        let env = |path: Option<&Path>| {
            let path = path.map(|p| p.as_os_str().to_owned());
            let home = dir.path().join("sdk").into_os_string();
            move |name: &str| match name {
                "PATH" => path.clone(),
                "ANDROID_HOME" => Some(home.clone()),
                _ => None,
            }
        };
        assert_eq!(find_in(env(Some(&on_path))), Some(on_path.join(EXE)));
        assert_eq!(find_in(env(None)), Some(tools.join(EXE)));
        assert_eq!(find_in(env(Some(Path::new(".")))), Some(tools.join(EXE)));
        assert_eq!(find_in(|_| None), None);
    }

    #[test]
    fn start_server_rejects_relative_and_missing_paths() {
        assert!(start_server(Path::new("adb.exe")).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(start_server(&dir.path().join(EXE)).is_err());
    }
}
