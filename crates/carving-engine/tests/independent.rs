//! Cross-check against files written by third-party code: CPython's `zipfile`,
//! `sqlite3` and `wave`, and Pillow. Needs `python` with Pillow on the path.

use carving_engine::carve;
use rescue_core::{Content, Job, MemorySource};
use std::process::Command;

const SCRIPT: &str = r#"
import io, os, random, sqlite3, sys, wave, zipfile
from PIL import Image
out = sys.argv[1]
random.seed(1)
def path(n): return os.path.join(out, n)
img = Image.frombytes("RGB", (64, 48), random.randbytes(64 * 48 * 3))
for name, args in [("a.jpg", {}), ("b.jpg", {"progressive": True}), ("c.png", {}),
                   ("d.gif", {}), ("e.bmp", {}), ("f.webp", {}), ("g.webp", {"lossless": True}),
                   ("h.pdf", {})]:
    img.save(path(name), **args)
img.save(path("i.gif"), save_all=True, append_images=[img.rotate(90)])
exif = Image.Exif(); exif[0x010E] = "x" * 2000
img.save(path("j.jpg"), exif=exif)
for name, method in [("k.zip", zipfile.ZIP_STORED), ("l.zip", zipfile.ZIP_DEFLATED)]:
    with zipfile.ZipFile(path(name), "w", method) as z:
        z.writestr("one.bin", random.randbytes(3000))
        z.writestr("two.txt", "hello " * 500)
class Stream(io.RawIOBase):
    # Unseekable output makes zipfile use data descriptors.
    def __init__(self, f): self.f = f
    def writable(self): return True
    def write(self, b): return self.f.write(b)
with open(path("m.zip"), "wb") as f, zipfile.ZipFile(Stream(f), "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr("one.txt", "text " * 900)
db = sqlite3.connect(path("n.sqlite"))
db.execute("create table t(a blob)")
db.executemany("insert into t values (?)", [(random.randbytes(500),) for _ in range(60)])
db.commit(); db.close()
with wave.open(path("o.wav"), "wb") as w:
    w.setnchannels(2); w.setsampwidth(2); w.setframerate(8000); w.writeframes(random.randbytes(6000))
"#;

#[test]
#[ignore = "needs python with Pillow"]
fn files_from_third_party_writers_are_carved_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("python")
        // -P keeps the working directory off the import path; -I would also hide
        // a per-user Pillow.
        .args(["-E", "-P", "-c", SCRIPT])
        .arg(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    let mut data = vec![0xa5u8; 1024];
    let mut truth = Vec::new();
    for path in &names {
        let file = std::fs::read(path).unwrap();
        truth.push((path.clone(), data.len() as u64, file.len() as u64));
        data.extend(&file);
        data.resize(data.len().next_multiple_of(512) + 512, 0xa5);
    }
    let report = carve(
        &MemorySource(data),
        "t",
        "m",
        &Default::default(),
        &Job::new(),
    )
    .unwrap();
    let found: Vec<_> = report
        .artifacts
        .iter()
        .map(|a| match &a.content {
            Content::Extents(e) => (e[0].offset.unwrap(), a.size),
            Content::Inline(_) => unreachable!(),
        })
        .collect();
    let missed: Vec<_> = truth
        .iter()
        .filter(|(_, at, len)| !found.contains(&(*at, *len)))
        .collect();
    println!(
        "{} samples, {} results, missed {missed:?}",
        truth.len(),
        found.len()
    );
    assert!(missed.is_empty() && found.len() == truth.len());
}
