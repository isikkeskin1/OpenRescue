//! Structurally valid files built in code from fixed seeds.
#![allow(dead_code)]

use carving_engine::{CarveOptions, Kind, carve};
use rescue_core::{Artifact, Content, Job, MemorySource, ScanReport};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 24) as u8).collect()
    }
}

pub fn scan_with(data: &[u8], opts: &CarveOptions) -> ScanReport {
    let src = MemorySource(data.to_vec());
    carve(&src, "test", "memory", opts, &Job::new()).unwrap()
}

pub fn scan(data: &[u8]) -> Vec<Artifact> {
    scan_with(data, &CarveOptions::default()).artifacts
}

pub fn offset(a: &Artifact) -> usize {
    match &a.content {
        Content::Extents(e) => e[0].offset.unwrap() as usize,
        Content::Inline(_) => panic!("carved items are extents"),
    }
}

fn be32(n: usize) -> [u8; 4] {
    (n as u32).to_be_bytes()
}
fn le32(n: usize) -> [u8; 4] {
    (n as u32).to_le_bytes()
}
fn le16(n: usize) -> [u8; 2] {
    (n as u16).to_le_bytes()
}

fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let mut s = vec![0xff, marker];
    s.extend((body.len() as u16 + 2).to_be_bytes());
    s.extend(body);
    s
}

pub fn jpeg_with(seed: u64, scan_len: usize, exif: &[u8]) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let mut f = vec![0xff, 0xd8];
    f.extend(segment(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"));
    if !exif.is_empty() {
        f.extend(segment(0xe1, exif));
    }
    f.extend(segment(0xdb, &[0; 65]));
    f.extend(segment(0xc0, &[8, 0, 16, 0, 16, 1, 1, 0x11, 0]));
    f.extend(segment(0xc4, &[0; 20]));
    f.extend(segment(0xda, &[1, 1, 0, 0, 63, 0]));
    for (i, b) in r.bytes(scan_len).into_iter().enumerate() {
        f.push(b);
        if b == 0xff {
            f.push(0);
        }
        if i % 500 == 499 {
            f.extend([0xff, 0xd0]);
        }
    }
    f.extend([0xff, 0xd9]);
    f
}

fn jpeg(seed: u64) -> Vec<u8> {
    jpeg_with(seed, 3000, &[])
}

fn chunk(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut c = be32(body.len()).to_vec();
    c.extend(tag);
    c.extend(body);
    let crc = crc32fast::hash(&c[4..]);
    c.extend(crc.to_be_bytes());
    c
}

pub fn png(seed: u64) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
    f.extend(chunk(b"IHDR", &[0, 0, 0, 9, 0, 0, 0, 9, 8, 2, 0, 0, 0]));
    f.extend(chunk(b"IDAT", &r.bytes(2000)));
    f.extend(chunk(b"IDAT", &r.bytes(700)));
    f.extend(chunk(b"IEND", &[]));
    f
}

fn gif(seed: u64) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let mut f = b"GIF89a\x10\0\x10\0\x81\0\0".to_vec();
    f.extend(r.bytes(12));
    f.extend([0x21, 0xf9, 4, 0, 0, 0, 0, 0]);
    f.extend(*b",\0\0\0\0\x10\0\x10\0\0\x08");
    for _ in 0..8 {
        f.push(255);
        f.extend(r.bytes(255));
    }
    f.extend([0, 0x3b]);
    f
}

fn bmp(seed: u64) -> Vec<u8> {
    let (w, h) = (33, 20);
    let pixels = 100 * h;
    let mut f = b"BM".to_vec();
    for v in [54 + pixels, 0, 54, 40, w, h] {
        f.extend(le32(v));
    }
    f.extend([1, 0, 24, 0]);
    f.extend([0; 24]);
    f.extend(Rng::new(seed).bytes(pixels));
    f
}

fn riff(form: &[u8; 4], chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = form.to_vec();
    for (tag, data) in chunks {
        body.extend(*tag);
        body.extend(le32(data.len()));
        body.extend(data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut f = b"RIFF".to_vec();
    f.extend(le32(body.len()));
    f.extend(body);
    f
}

fn wav(seed: u64) -> Vec<u8> {
    let mut fmt = Vec::new();
    fmt.extend(le16(1));
    fmt.extend(le16(1));
    fmt.extend(le32(8000));
    fmt.extend(le32(8000));
    fmt.extend(le16(1));
    fmt.extend(le16(8));
    riff(
        b"WAVE",
        &[(b"fmt ", fmt), (b"data", Rng::new(seed).bytes(4001))],
    )
}

fn avi(seed: u64) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let list = |name: &[u8], data: Vec<u8>| [name, &data].concat();
    riff(
        b"AVI ",
        &[
            (b"LIST", list(b"hdrl", r.bytes(200))),
            (b"LIST", list(b"movi", r.bytes(3000))),
            (b"idx1", r.bytes(64)),
        ],
    )
}

fn webp(seed: u64) -> Vec<u8> {
    riff(b"WEBP", &[(b"VP8 ", Rng::new(seed).bytes(1500))])
}

fn bx(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = be32(body.len() + 8).to_vec();
    b.extend(tag);
    b.extend(body);
    b
}

fn iso(brand: &[u8; 4], seed: u64) -> Vec<u8> {
    let mut f = bx(b"ftyp", &[brand, &[0; 4][..], brand].concat());
    if brand == b"heic" {
        let mut meta = vec![0; 4];
        meta.extend(bx(b"hdlr", &[0; 24]));
        f.extend(bx(b"meta", &meta));
        f.extend(bx(b"mdat", &Rng::new(seed).bytes(3000)));
    } else {
        f.extend(bx(b"mdat", &Rng::new(seed).bytes(3000)));
        f.extend(bx(b"moov", &bx(b"mvhd", &[0; 100])));
    }
    f
}

pub fn pdf(seed: u64, updated: bool) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let mut f = b"%PDF-1.7\n".to_vec();
    for n in 1..=3 {
        f.extend(format!("{n} 0 obj\n<<>>\nstream\n").into_bytes());
        f.extend(r.bytes(400));
        f.extend(b"\nendstream\nendobj\n");
    }
    let trailer = |f: &mut Vec<u8>| {
        let at = f.len();
        f.extend(format!("xref\n0 1\ntrailer\n<<>>\nstartxref\n{at}\n%%EOF\n").into_bytes());
    };
    trailer(&mut f);
    if updated {
        f.extend(b"4 0 obj\n<<>>\nendobj\n");
        trailer(&mut f);
    }
    f
}

/// A zip with stored entries.
pub fn zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (mut f, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in entries {
        let local = f.len();
        let mut common = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        common.extend(crc32fast::hash(data).to_le_bytes());
        common.extend(le32(data.len()));
        common.extend(le32(data.len()));
        common.extend(le16(name.len()));
        common.extend([0, 0]);
        f.extend(b"PK\x03\x04");
        f.extend(&common);
        f.extend(name.as_bytes());
        f.extend(data);
        dir.extend(b"PK\x01\x02\x14\0");
        dir.extend(&common);
        dir.extend([0; 10]);
        dir.extend(le32(local));
        dir.extend(name.as_bytes());
    }
    let at = f.len();
    f.extend(&dir);
    f.extend(b"PK\x05\x06\0\0\0\0");
    f.extend(le16(entries.len()));
    f.extend(le16(entries.len()));
    f.extend(le32(dir.len()));
    f.extend(le32(at));
    f.extend([0, 0]);
    f
}

pub fn office(part: &str, seed: u64) -> Vec<u8> {
    zip(&[
        ("[Content_Types].xml", b"<Types/>".to_vec()),
        (part, Rng::new(seed).bytes(900)),
    ])
}

pub fn sqlite(seed: u64) -> Vec<u8> {
    let mut f = Rng::new(seed).bytes(4096);
    f[..108].fill(0);
    f[..16].copy_from_slice(b"SQLite format 3\0");
    f[16..24].copy_from_slice(&[4, 0, 1, 1, 0, 64, 32, 32]);
    f[24..28].copy_from_slice(&be32(3));
    f[28..32].copy_from_slice(&be32(4));
    f[44..48].copy_from_slice(&be32(4));
    f[56..60].copy_from_slice(&be32(1));
    f[92..96].copy_from_slice(&be32(3));
    f[100] = 0x0d;
    f
}

pub fn mp3(seed: u64, tagged: bool, frames: usize) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let mut f = Vec::new();
    if tagged {
        f.extend(b"ID3\x03\0\0\0\0\0\x20");
        f.extend([1; 32]);
    }
    for _ in 0..frames {
        // MPEG-1 layer III, 128 kbit/s, 44.1 kHz: 417 bytes.
        f.extend([0xff, 0xfb, 0x90, 0x00]);
        f.extend(r.bytes(413));
    }
    f
}

pub fn every_kind(seed: u64) -> Vec<(Kind, Vec<u8>)> {
    let s = seed * 100;
    vec![
        (Kind::Jpeg, jpeg(s + 1)),
        (Kind::Png, png(s + 2)),
        (Kind::Gif, gif(s + 3)),
        (Kind::Bmp, bmp(s + 4)),
        (Kind::Webp, webp(s + 5)),
        (Kind::Heic, iso(b"heic", s + 6)),
        (Kind::Mp4, iso(b"isom", s + 7)),
        (Kind::Mov, iso(b"qt  ", s + 8)),
        (Kind::M4a, iso(b"M4A ", s + 9)),
        (Kind::Pdf, pdf(s + 10, seed.is_multiple_of(2))),
        (Kind::Zip, zip(&[("a.bin", Rng::new(s + 11).bytes(1200))])),
        (Kind::Docx, office("word/document.xml", s + 12)),
        (Kind::Xlsx, office("xl/workbook.xml", s + 13)),
        (Kind::Pptx, office("ppt/presentation.xml", s + 14)),
        (Kind::Sqlite, sqlite(s + 15)),
        (Kind::Mp3, mp3(s + 16, true, 8)),
        (Kind::Wav, wav(s + 17)),
        (Kind::Avi, avi(s + 18)),
    ]
}
