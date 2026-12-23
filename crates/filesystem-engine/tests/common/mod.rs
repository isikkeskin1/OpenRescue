//! Builders for small volumes with known content. They are written from the
//! format descriptions and share no code with the parsers under test.
#![allow(dead_code)]

pub mod exfat;
pub mod fat;
pub mod ntfs;

use rescue_core::*;
use std::sync::Arc;

/// SplitMix64, so that fixtures never change between runs.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

pub fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}

/// First-fit cluster allocator shared by the builders, with the end of the
/// space used so far.
pub struct Space(pub Vec<bool>, pub usize);

impl Space {
    pub fn take(&mut self, n: usize) -> Vec<u32> {
        let free: Vec<u32> = (0..self.0.len())
            .filter(|i| !self.0[*i])
            .take(n)
            .map(|i| i as u32)
            .collect();
        assert_eq!(free.len(), n, "fixture volume is full");
        self.mark(&free, true);
        free
    }
    pub fn take_run(&mut self, n: usize) -> Vec<u32> {
        let at = (0..self.0.len() - n)
            .find(|i| self.0[*i..*i + n].iter().all(|u| !u))
            .expect("fixture volume is full");
        let run: Vec<u32> = (at..at + n).map(|i| i as u32).collect();
        self.mark(&run, true);
        run
    }
    /// A run after everything written so far, while there is room.
    pub fn take_fresh(&mut self, n: usize) -> Vec<u32> {
        let at = self.1;
        if at + n > self.0.len() {
            return self.take_run(n);
        }
        let run: Vec<u32> = (at..at + n).map(|i| i as u32).collect();
        self.mark(&run, true);
        run
    }
    pub fn mark(&mut self, list: &[u32], used: bool) {
        for c in list {
            self.0[*c as usize] = used;
            self.1 = self.1.max(*c as usize + 1);
        }
    }
}

/// What every builder can do, for tests that run on all filesystems.
/// Folder 0 is the root.
pub trait Volume {
    const CONTIGUITY_KNOWN: bool;
    fn mkdir(&mut self, parent: usize, name: &str) -> usize;
    fn add(&mut self, dir: usize, name: &str, data: &[u8]) -> usize {
        let n = data.len().div_ceil(self.cluster());
        let list = self.space().take_run(n);
        self.add_at(dir, name, data, &list)
    }
    /// Writes a file to exactly these clusters, which are marked used.
    fn add_at(&mut self, dir: usize, name: &str, data: &[u8], clusters: &[u32]) -> usize;
    fn delete(&mut self, file: usize);
    fn delete_dir(&mut self, dir: usize);
    fn cluster(&self) -> usize;
    fn space(&mut self) -> &mut Space;
    /// Byte offset of a cluster in the image.
    fn place(&self, c: u32) -> usize;
    fn image(&self) -> Vec<u8>;
}

pub fn scan_all(img: &[u8]) -> ScanReport {
    let src = MemorySource(img.to_vec());
    filesystem_engine::scan(&src, "fixture", "memory", true, &Job::new()).unwrap()
}

/// Bytes of an artifact as the real exporter writes them.
pub fn export(img: &[u8], a: &Artifact) -> Result<Vec<u8>> {
    let dir = tempfile::tempdir().unwrap();
    let out = Exporter::new(dir.path(), &[])?;
    let done = out.export(&MemorySource(img.to_vec()), a, &Job::new())?;
    Ok(std::fs::read(done.path)?)
}

pub fn by_path<'a>(r: &'a ScanReport, path: &str) -> &'a Artifact {
    let hits: Vec<_> = r
        .artifacts
        .iter()
        .filter(|a| a.provenance.original_path.as_deref() == Some(path))
        .collect();
    assert_eq!(hits.len(), 1, "{path} in {:#?}", paths(r));
    hits[0]
}

pub fn paths(r: &ScanReport) -> Vec<&str> {
    r.artifacts
        .iter()
        .map(|a| a.provenance.original_path.as_deref().unwrap_or("-"))
        .collect()
}

#[track_caller]
pub fn expect(a: &Artifact, state: State, integrity: Integrity, confidence: Confidence) {
    let p = &a.provenance;
    assert_eq!(
        (p.state, p.integrity, p.confidence),
        (state, integrity, confidence),
        "{a:#?}"
    );
}

/// A shared image with a few bytes replaced, to avoid copying it per case.
pub struct Patched {
    pub base: Arc<Vec<u8>>,
    pub patches: Vec<(u64, Vec<u8>)>,
    pub len: u64,
}

impl Source for Patched {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.len - offset) as usize;
        let at = offset as usize;
        buf[..n].copy_from_slice(&self.base[at..at + n]);
        for (p, bytes) in &self.patches {
            for (i, b) in bytes.iter().enumerate() {
                let q = p + i as u64;
                if q >= offset && q < offset + n as u64 {
                    buf[(q - offset) as usize] = *b;
                }
            }
        }
        Ok(n)
    }
}
