use crate::{Artifact, Content, Error, Job, Result, Source};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf, Prefix};

const CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, Serialize)]
pub struct ExportOutcome {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
}

/// The only component that writes recovered data to disk.
pub struct Exporter {
    dest: PathBuf,
}

impl Exporter {
    /// `source_paths` are files or volume roots being recovered. The
    /// destination may not be on a volume listed in `source_volumes`.
    pub fn new(dest: impl Into<PathBuf>, source_volumes: &[PathBuf]) -> Result<Self> {
        let dest = dest.into();
        fs::create_dir_all(check_destination(&dest, source_volumes)?)?;
        fs::create_dir_all(&dest)?;
        Ok(Self {
            dest: dest.canonicalize()?,
        })
    }

    pub fn export(&self, src: &dyn Source, item: &Artifact, job: &Job) -> Result<ExportOutcome> {
        let list = match &item.content {
            Content::Inline(data) if data.len() as u64 == item.size => {
                return self.export_bytes(&item.name, data, job);
            }
            Content::Inline(_) => {
                return Err(Error::invalid(
                    "artifact",
                    "content length does not match its size",
                ));
            }
            Content::Extents(list) => list,
        };
        let mut extents = list.iter();
        let mut current = extents.next().copied();
        let mut at = 0u64;
        let mut left = item.size;
        self.write_verified(&item.name, job, |buf| {
            loop {
                if left == 0 {
                    return Ok(0);
                }
                let Some(e) = current else {
                    return Err(Error::invalid(
                        "artifact",
                        "extents are shorter than the file",
                    ));
                };
                if at >= e.len {
                    current = extents.next().copied();
                    at = 0;
                    continue;
                }
                let n = (buf.len() as u64).min(e.len - at).min(left) as usize;
                match e.offset {
                    Some(o) => {
                        let o = o
                            .checked_add(at)
                            .ok_or(Error::OutOfBounds { offset: o, len: n })?;
                        src.read_exact_at(o, &mut buf[..n])?;
                    }
                    None => buf[..n].fill(0),
                }
                at += n as u64;
                left -= n as u64;
                return Ok(n);
            }
        })
    }

    pub fn export_bytes(&self, name: &str, data: &[u8], job: &Job) -> Result<ExportOutcome> {
        let mut rest = data;
        self.write_verified(name, job, |buf| {
            let n = rest.len().min(buf.len());
            buf[..n].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            Ok(n)
        })
    }

    /// Saves a stream of unknown length, such as a decrypted or remote file.
    /// Fails if it exceeds `limit`, so a hostile sender cannot fill the disk.
    pub fn export_reader(
        &self,
        name: &str,
        reader: &mut dyn Read,
        limit: u64,
        job: &Job,
    ) -> Result<ExportOutcome> {
        let mut total = 0u64;
        self.write_verified(name, job, |buf| {
            loop {
                match reader.read(buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => job.check()?,
                    Err(e) => return Err(e.into()),
                    Ok(n) => {
                        total += n as u64;
                        if total > limit {
                            return Err(Error::invalid("stream", "it is longer than expected"));
                        }
                        return Ok(n);
                    }
                }
            }
        })
    }

    /// Writes to a temporary file, reads it back, then gives it a name that
    /// did not exist. A failure at any point leaves no partial file behind.
    fn write_verified(
        &self,
        name: &str,
        job: &Job,
        mut next: impl FnMut(&mut [u8]) -> Result<usize>,
    ) -> Result<ExportOutcome> {
        let mut tmp = tempfile::Builder::new()
            .prefix(".openrescue-")
            .suffix(".part")
            .tempfile_in(&self.dest)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; CHUNK];
        let mut bytes = 0;
        loop {
            job.check()?;
            let n = next(&mut buf)?;
            if n == 0 {
                break;
            }
            tmp.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            bytes += n as u64;
        }
        tmp.as_file().sync_all()?;
        let sha256 = hex(&hash.finalize());
        if hash_file(tmp.path(), job)? != sha256 {
            return Err(Error::VerifyFailed(self.dest.join(name)));
        }
        let safe = sanitize_component(name);
        for n in 0..100_000u32 {
            let path = self.dest.join(numbered(&safe, n));
            match tmp.persist_noclobber(&path) {
                Ok(_) => {
                    return Ok(ExportOutcome {
                        path,
                        sha256,
                        bytes,
                    });
                }
                Err(e) if path.symlink_metadata().is_ok() => tmp = e.file,
                Err(e) => return Err(e.error.into()),
            }
        }
        Err(Error::Unsupported(format!("too many files named {safe}")))
    }
}

/// Finds the closest existing ancestor and rejects it if it is on a source
/// volume. Nothing is created before this check passes.
pub fn check_destination(dest: &Path, source_volumes: &[PathBuf]) -> Result<PathBuf> {
    let abs = std::path::absolute(dest)?;
    let base = abs
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| Error::Unsupported("the destination drive does not exist".into()))?
        .canonicalize()?;
    for vol in source_volumes {
        let same = match (vol.canonicalize(), drive(&base), drive(vol)) {
            (Ok(v), ..) if base.starts_with(&v) => true,
            // Windows cannot open the root of a drive it does not recognise.
            (_, Some(a), Some(b)) if is_root(vol) => a == b,
            (Ok(_), ..) => false,
            (Err(e), ..) => return Err(e.into()),
        };
        // A shared folder of this computer can be on any of its drives.
        if same || is_local_share(&base) {
            return Err(Error::DestinationOnSource(dest.to_path_buf()));
        }
    }
    Ok(base)
}

fn prefix(p: &Path) -> Option<Prefix<'_>> {
    match p.components().next()? {
        Component::Prefix(p) => Some(p.kind()),
        _ => None,
    }
}

fn drive(p: &Path) -> Option<u8> {
    match prefix(p)? {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some(l.to_ascii_uppercase()),
        _ => None,
    }
}

fn is_root(p: &Path) -> bool {
    p.parent().is_none()
}

/// Covers the names a computer has for itself without a network lookup. Another
/// alias or address of this computer is not recognised.
fn is_local_share(p: &Path) -> bool {
    let Some(Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _)) = prefix(p) else {
        return false;
    };
    let server = server.to_string_lossy().to_ascii_lowercase();
    let own = std::env::var("COMPUTERNAME").unwrap_or_default();
    server == "localhost"
        || server == "."
        || server.starts_with("127.")
        || server == "::1"
        || server.ends_with(".ipv6-literal.net")
        || (!own.is_empty() && server.split('.').next() == Some(&own.to_ascii_lowercase()))
}

fn hash_file(path: &Path, job: &Job) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; CHUNK];
    loop {
        job.check()?;
        match f.read(&mut buf)? {
            0 => return Ok(hex(&hash.finalize())),
            n => hash.update(&buf[..n]),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn numbered(name: &str, n: u32) -> String {
    if n == 0 {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

/// Turns an untrusted name into one safe path component on every platform.
pub fn sanitize_component(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            // Direction overrides can disguise an extension.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    if out.len() > 180 {
        let ext = match out.rsplit_once('.') {
            Some((_, e)) if e.len() <= 16 => format!(".{e}"),
            _ => String::new(),
        };
        let mut cut = 180 - ext.len();
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str(&ext);
    }
    let trimmed = out.trim_end_matches([' ', '.']).trim_start();
    if trimmed.is_empty() {
        return "unnamed".into();
    }
    let stem = trimmed.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    let device = matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        upper.strip_prefix(p).is_some_and(|r| {
            r.chars().count() == 1 && r.chars().all(|c| "0123456789¹²³".contains(c))
        })
    });
    if device {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn the_source_volume_is_recognised_by_other_names() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().canonicalize().unwrap();
        let letter = drive(&here).unwrap() as char;
        let source = [PathBuf::from(format!("{letter}:\\"))];
        assert!(check_destination(dir.path(), &source).is_err());
        assert!(is_local_share(Path::new(r"\\localhost\C$\x")));
        assert!(is_local_share(Path::new(r"\\?\UNC\127.0.0.1\C$\x")));
        assert!(!is_local_share(Path::new(r"\\nas\media\x")));
        // A drive whose root cannot be opened must not block other drives.
        let gone = ('A'..='Z')
            .rev()
            .find(|c| *c != letter && !Path::new(&format!("{c}:\\")).exists());
        if let Some(gone) = gone {
            check_destination(dir.path(), &[format!("{gone}:\\").into()]).unwrap();
        }
    }

    use crate::*;
    use proptest::prelude::*;

    fn item(name: &str, size: u64, extents: Vec<Extent>) -> Artifact {
        Artifact {
            id: 1,
            name: name.into(),
            size,
            modified: None,
            content: Content::Extents(extents),
            provenance: Provenance {
                source: "test".into(),
                acquisition: "memory".into(),
                method: "test".into(),
                original_path: None,
                state: State::Deleted,
                integrity: Integrity::Unchecked,
                confidence: Confidence::Low,
                notes: vec![],
            },
        }
    }

    #[test]
    fn joins_fragments_and_sparse_runs_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let ex = Exporter::new(dir.path().join("out"), &[]).unwrap();
        let src = MemorySource(b"xxWORLDxxHELLOxx".to_vec());
        let run = |o, len| Extent { offset: o, len };
        let a = item(
            "a.txt",
            11,
            vec![run(Some(9), 5), run(None, 2), run(Some(2), 9)],
        );
        let one = ex.export(&src, &a, &Job::new()).unwrap();
        let two = ex.export(&src, &a, &Job::new()).unwrap();
        assert_eq!(fs::read(&one.path).unwrap(), b"HELLO\0\0WORL");
        assert_eq!(two.path.file_name().unwrap(), "a (1).txt");
        assert_eq!(one.sha256, two.sha256);
    }

    #[test]
    fn failure_and_cancellation_leave_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let ex = Exporter::new(dir.path(), &[]).unwrap();
        let src = MemorySource(vec![1; 10]);
        let bad = Extent {
            offset: Some(5),
            len: 50,
        };
        assert!(
            ex.export(&src, &item("a", 50, vec![bad]), &Job::new())
                .is_err()
        );
        assert!(
            ex.export(&src, &item("a", 50, vec![]), &Job::new())
                .is_err()
        );
        let job = Job::new();
        job.cancel();
        assert!(matches!(
            ex.export_bytes("b", b"x", &job),
            Err(Error::Cancelled)
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn streams_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let ex = Exporter::new(dir.path(), &[]).unwrap();
        let ok = ex.export_reader("a", &mut &b"abc"[..], 3, &Job::new());
        assert_eq!(ok.unwrap().bytes, 3);
        let endless = ex.export_reader("b", &mut std::io::repeat(0), 1 << 21, &Job::new());
        assert!(endless.is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn refuses_source_volume_before_creating_anything() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("new").join("deep");
        let r = Exporter::new(&dest, &[dir.path().to_path_buf()]);
        assert!(matches!(r, Err(Error::DestinationOnSource(_))));
        assert!(!dir.path().join("new").exists());
    }

    #[test]
    fn hostile_names_become_harmless() {
        assert_eq!(
            sanitize_component("../../Startup/x.exe"),
            ".._.._Startup_x.exe"
        );
        assert_eq!(sanitize_component(".."), "unnamed");
        assert_eq!(sanitize_component("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_component("COM1"), "_COM1");
        assert_eq!(sanitize_component("a.txt:stream"), "a.txt_stream");
        assert_eq!(sanitize_component("photo\u{202e}gpj.exe"), "photo_gpj.exe");
    }

    proptest! {
        #[test]
        fn sanitised_names_are_one_component(name in any::<String>()) {
            let s = sanitize_component(&name);
            prop_assert!(!s.is_empty() && s.len() <= 200);
            prop_assert_eq!(Path::new(&s).components().count(), 1);
            prop_assert!(!s.contains(['/', '\\', ':']) && s != ".." && s != ".");
            prop_assert!(!s.ends_with(['.', ' ']));
        }
    }
}
