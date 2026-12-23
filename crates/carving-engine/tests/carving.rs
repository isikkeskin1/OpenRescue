mod common;

use carving_engine::{CarveOptions, Kind, carve};
use common::{Rng, *};
use proptest::prelude::*;
use rescue_core::{Confidence, Error, Integrity, Job, MemorySource, Result, Source, State};
use std::collections::BTreeSet;
use std::time::Instant;

/// Places files at sector offsets in random data.
fn disk(files: &[(Kind, Vec<u8>)], gap: usize, seed: u64) -> (Vec<u8>, BTreeSet<(usize, usize)>) {
    let mut r = Rng::new(seed);
    let mut data = r.bytes(1024);
    let mut truth = BTreeSet::new();
    for (_, f) in files {
        truth.insert((data.len(), f.len()));
        data.extend(f);
        let pad = data.len().next_multiple_of(512) - data.len() + gap * 512;
        data.extend(r.bytes(pad));
    }
    (data, truth)
}

fn measure(gap: usize) {
    let files: Vec<_> = (1..=6).flat_map(every_kind).collect();
    let (data, truth) = disk(&files, gap, 7);
    let found = scan(&data);
    let got: BTreeSet<_> = found.iter().map(|a| (offset(a), a.size as usize)).collect();
    let hits = truth.intersection(&got).count();
    let precision = hits as f64 / got.len() as f64;
    let recall = hits as f64 / truth.len() as f64;
    println!(
        "gap {gap}: {} files, precision {precision}, recall {recall}",
        truth.len()
    );
    assert_eq!(
        (precision, recall),
        (1.0, 1.0),
        "missing {:?}",
        truth.difference(&got)
    );

    for (a, (kind, bytes)) in found.iter().zip(&files) {
        let ext = a.name.rsplit('.').next().unwrap();
        assert_eq!(
            ext,
            format!("{kind:?}").to_lowercase().replace("jpeg", "jpg")
        );
        assert_eq!(&data[offset(a)..offset(a) + a.size as usize], bytes);
        let p = &a.provenance;
        assert_eq!(p.state, State::Carved);
        assert_eq!(p.original_path, None);
        assert!(p.notes[0].contains("cannot be recovered"));
        // Only formats whose checksums were compared count as valid.
        let expected = match kind {
            Kind::Png | Kind::Zip | Kind::Docx | Kind::Xlsx | Kind::Pptx => Integrity::Valid,
            _ => Integrity::Unchecked,
        };
        assert_eq!(
            p.confidence >= Confidence::High,
            expected == Integrity::Valid
        );
        assert_eq!(p.integrity, expected, "{kind:?}");
        assert_eq!(p.confidence == Confidence::Verified, *kind == Kind::Png);
    }
    assert_eq!(found[0].name, "jpeg_000001.jpg");
}

#[test]
fn every_format_is_found_exactly_among_random_data() {
    measure(3);
}

#[test]
fn adjacent_files_are_separated() {
    measure(0);
}

#[test]
fn any_byte_offset_with_block_size_one() {
    let mut data = Rng::new(3).bytes(777);
    let mut truth = Vec::new();
    for (_, f) in every_kind(1) {
        truth.push((data.len(), f.len()));
        data.extend(f);
        data.extend(Rng::new(data.len() as u64).bytes(333));
    }
    let opts = CarveOptions {
        block_size: 1,
        ..Default::default()
    };
    let got: Vec<_> = scan_with(&data, &opts)
        .artifacts
        .iter()
        .map(|a| (offset(a), a.size as usize))
        .collect();
    assert_eq!(got, truth);
}

#[test]
fn files_cut_off_by_the_end_of_the_source_are_partial() {
    for (kind, f) in every_kind(1) {
        // Cut inside the content of each format.
        let cut = match kind {
            Kind::Pdf => f.len() - 40,
            // Lose the index; the only entry is complete.
            Kind::Zip => f.len() - 30,
            Kind::Docx | Kind::Xlsx | Kind::Pptx => 500,
            Kind::Sqlite => 3000,
            _ => f.len() * 2 / 3,
        };
        let mut data = Rng::new(1).bytes(512);
        data.extend(&f[..cut]);
        let found = scan(&data);
        assert_eq!(found.len(), 1, "{kind:?}");
        let p = &found[0].provenance;
        assert_eq!(p.integrity, Integrity::Partial, "{kind:?}");
        assert_eq!(p.confidence, Confidence::Low, "{kind:?}");
        assert!(found[0].size as usize <= cut);
    }
}

#[test]
fn a_truncated_file_does_not_hide_the_next_one() {
    let files = every_kind(2);
    let next = png(99);
    for (kind, f) in &files {
        // Declared-length formats cannot tell their data from what follows.
        if !matches!(kind, Kind::Jpeg | Kind::Png | Kind::Gif | Kind::Pdf) {
            continue;
        }
        let mut data = f[..f.len() / 2].to_vec();
        data.resize(data.len().next_multiple_of(512), 0x55);
        let at = data.len();
        data.extend(&next);
        data.extend(Rng::new(5).bytes(4096));
        let found = scan(&data);
        assert!(
            found
                .iter()
                .any(|a| offset(a) == at && a.size as usize == next.len()),
            "after truncated {kind:?}: {found:?}"
        );
    }
}

#[test]
fn embedded_thumbnails_are_not_separate_files() {
    let thumb = jpeg_with(1, 600, &[]);
    // APP0 ends at 20 and APP1 data starts at 24; pad the thumbnail to 512.
    let mut exif = vec![0; 512 - 24];
    exif.extend(&thumb);
    let photo = jpeg_with(2, 4000, &exif);
    assert_eq!(&photo[512..515], [0xff, 0xd8, 0xff]);

    for block_size in [512, 1] {
        let opts = CarveOptions {
            block_size,
            ..Default::default()
        };
        let found = scan_with(&photo, &opts).artifacts;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].size as usize, photo.len());
    }
    // Also when the photo itself is cut off after its headers.
    let found = scan(&photo[..photo.len() - 100]);
    assert_eq!(found.len(), 1);
    assert_eq!(offset(&found[0]), 0);

    // A picture stored inside an archive belongs to the archive, even when the
    // caller only asked for pictures.
    let archive = zip(&[("pad", vec![0; 512 - 33 - 31]), ("t", thumb)]);
    assert_eq!(&archive[512..515], [0xff, 0xd8, 0xff]);
    let opts = CarveOptions {
        kinds: vec![Kind::Jpeg],
        ..Default::default()
    };
    assert!(scan_with(&archive, &opts).artifacts.is_empty());
}

#[test]
fn random_noise_yields_nothing() {
    let data = Rng::new(42).bytes(4 << 20);
    for block_size in [512, 1] {
        let opts = CarveOptions {
            block_size,
            ..Default::default()
        };
        assert_eq!(scan_with(&data, &opts).artifacts, []);
    }
}

#[test]
fn headers_without_structure_yield_nothing() {
    let heads: [&[u8]; 14] = [
        b"\xff\xd8\xff\xe0",
        b"\xff\xd8\xff\xd9",
        b"\x89PNG\r\n\x1a\n",
        b"GIF89a",
        b"BM",
        b"RIFF\x00\x10\0\0WAVE",
        b"\0\0\0\x18ftypisom",
        b"%PDF-1.4\n",
        b"%PDF-1.4\nstartxref\n0\n%%EOF",
        b"PK\x03\x04",
        b"SQLite format 3\0",
        b"ID3\x03\0\0\0\0\0\x10",
        b"\xff\xfb\x90\x00",
        b"RIFF\xff\xff\xff\xffWEBP",
    ];
    let mut r = Rng::new(9);
    let mut data = Vec::new();
    for _ in 0..40 {
        for head in heads {
            data.extend(head);
            data.extend(r.bytes(1024 - head.len()));
        }
    }
    assert_eq!(scan(&data), []);
}

#[test]
fn damaged_content_is_reported_as_damaged() {
    let mut p = png(1);
    p[100] ^= 1;
    let found = scan(&p);
    assert_eq!(found[0].provenance.integrity, Integrity::Corrupt);
    assert_eq!(found[0].provenance.confidence, Confidence::Low);

    let mut z = zip(&[("a", vec![7; 100])]);
    z[60] ^= 1;
    assert_eq!(scan(&z)[0].provenance.integrity, Integrity::Corrupt);
}

#[test]
fn files_written_over_an_old_database_are_found() {
    let (_, db) = every_kind(1)
        .into_iter()
        .find(|(k, _)| *k == Kind::Sqlite)
        .unwrap();
    let page = usize::from(u16::from_be_bytes([db[16], db[17]]));
    let mut data = db;
    let at = page.next_multiple_of(512);
    data.resize(at, 0);
    // The header still promises all of its pages.
    let picture = jpeg_with(3, 700, &[]);
    data.extend(&picture);
    data.resize(data.len() + (1 << 20), 0);
    let found = scan(&data);
    assert!(
        found
            .iter()
            .any(|a| offset(a) == at && a.size as usize == picture.len())
    );
}

#[test]
fn overlapping_archive_entries_do_not_multiply_the_work() {
    let one = zip(&[("a", vec![7; 1 << 20])]);
    let index = one.len() - 22 - 47;
    let entry = one[index..index + 47].to_vec();
    assert_eq!(entry[..4], *b"PK\x01\x02");
    let n = 60_000u32;
    let mut data = one[..index].to_vec();
    (0..n).for_each(|_| data.extend(&entry));
    let mut end = one[one.len() - 22..].to_vec();
    end[8..10].copy_from_slice(&(n as u16).to_le_bytes());
    end[10..12].copy_from_slice(&(n as u16).to_le_bytes());
    end[12..16].copy_from_slice(&(n * 47).to_le_bytes());
    data.extend(end);
    let src = Metered(data, Default::default());
    let report = carve(&src, "t", "m", &Default::default(), &Job::new()).unwrap();
    assert_eq!(report.artifacts[0].provenance.integrity, Integrity::Corrupt);
    let read = src.1.load(std::sync::atomic::Ordering::Relaxed);
    assert!(read < 20 * src.0.len(), "{read} bytes read");
}

struct Metered(Vec<u8>, std::sync::atomic::AtomicUsize);

impl Source for Metered {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let n = buf.len().min(self.0.len() - offset as usize);
        buf[..n].copy_from_slice(&self.0[offset as usize..][..n]);
        self.1.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

#[test]
fn archive_inside_archive_is_one_result() {
    let outer = zip(&[
        ("inner.zip", office("word/document.xml", 1)),
        ("b", vec![1; 9]),
    ]);
    let found = scan(&outer);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].size as usize, outer.len());
    assert!(found[0].name.ends_with(".zip"));
}

#[test]
fn untagged_mp3_needs_a_long_run() {
    assert!(scan(&mp3(1, false, 31)).is_empty());
    let long = mp3(1, false, 40);
    assert_eq!(scan(&long)[0].size as usize, long.len());
}

#[test]
fn options_limit_results_and_reject_zero_block_size() {
    let (data, _) = disk(&every_kind(1), 0, 1);
    let opts = CarveOptions {
        max_results: 2,
        ..Default::default()
    };
    let report = scan_with(&data, &opts);
    assert_eq!(report.artifacts.len(), 2);
    assert!(report.warnings[0].contains("limit"));
    let zero = CarveOptions {
        block_size: 0,
        ..Default::default()
    };
    let src = MemorySource(data);
    assert!(carve(&src, "t", "m", &zero, &Job::new()).is_err());
}

#[test]
fn progress_and_cancellation() {
    let src = MemorySource(vec![0; 3 << 20]);
    let job = Job::new();
    carve(&src, "t", "m", &Default::default(), &job).unwrap();
    assert_eq!(job.progress().done, 3 << 20);
    assert_eq!(job.progress().total, Some(3 << 20));
    job.cancel();
    let r = carve(&src, "t", "m", &Default::default(), &job);
    assert!(matches!(r, Err(Error::Cancelled)));
}

/// Fails every read that touches one range.
struct Bad(Vec<u8>, std::ops::Range<u64>);

impl Source for Bad {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset < self.1.end && offset + buf.len() as u64 > self.1.start {
            return Err(std::io::Error::other("bad sector").into());
        }
        MemorySource(self.0.clone()).read_at(offset, buf)
    }
}

#[test]
fn unreadable_sectors_are_skipped_and_reported() {
    let good = png(1);
    let cut = jpeg_with(3, 20_000, &[]);
    let mut data = cut.clone();
    data.resize(32 * 1024, 0);
    data.extend(&good);
    let src = Bad(data, 4096..4608);
    let report = carve(&src, "t", "m", &Default::default(), &Job::new()).unwrap();
    assert!(report.warnings[0].starts_with("512 bytes"));
    assert_eq!(report.artifacts.len(), 2);
    assert_eq!(report.artifacts[0].provenance.integrity, Integrity::Partial);
    assert!(report.artifacts[0].size <= 4096);
    assert_eq!(report.artifacts[1].size as usize, good.len());
}

/// Counts bytes read, to show that work stays proportional to the source.
struct Counting(MemorySource, std::sync::atomic::AtomicU64);

impl Source for Counting {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let n = self.0.read_at(offset, buf)?;
        self.1
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

#[test]
fn converging_headers_do_not_cause_quadratic_scanning() {
    // Every sector starts a GIF comment whose sub-blocks lead into the next
    // sector, so every candidate would walk to the end of the source.
    let size = 8 << 20;
    let mut data = vec![0x11; size];
    for block in data.chunks_mut(512) {
        block[..16].copy_from_slice(b"GIF89a\x10\0\x10\0\0\0\0\x21\xfe\xff");
        block[271] = 0xff;
    }
    let src = Counting(MemorySource(data), Default::default());
    let start = Instant::now();
    let report = carve(&src, "t", "m", &Default::default(), &Job::new()).unwrap();
    let read = src.1.load(std::sync::atomic::Ordering::Relaxed);
    println!("read {read} bytes of {size} in {:?}", start.elapsed());
    assert_eq!(report.artifacts, []);
    // Unbounded walking would read tens of gigabytes.
    assert!(read < 40 * size as u64);
    assert!(report.warnings.iter().any(|w| w.contains("misleading")));
}

#[test]
fn many_unterminated_archives_and_documents_finish() {
    let mut data = vec![0; 8 << 20];
    for (i, block) in data.chunks_mut(512).enumerate() {
        let file = if i % 2 == 0 {
            zip(&[("a", vec![1; 8])])[..39].to_vec()
        } else {
            b"%PDF-1.4\n1 0 obj\nendobj\n".to_vec()
        };
        block[..file.len()].copy_from_slice(&file);
    }
    let src = Counting(MemorySource(data), Default::default());
    carve(&src, "t", "m", &Default::default(), &Job::new()).unwrap();
    let read = src.1.load(std::sync::atomic::Ordering::Relaxed);
    println!("read {read} bytes");
    assert!(read < 20 * (8 << 20));
}

#[test]
#[ignore = "measurement; run with --release -- --ignored --nocapture"]
fn throughput() {
    let files: Vec<_> = (1..=20).flat_map(every_kind).collect();
    let (mut data, truth) = disk(&files, 2, 1);
    data.extend(Rng::new(2).bytes((256 << 20) - data.len()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk.img");
    std::fs::write(&path, &data).unwrap();
    drop(data);
    let src = rescue_core::FileSource::open(&path).unwrap();
    let start = Instant::now();
    let report = carve(&src, "t", "m", &Default::default(), &Job::new()).unwrap();
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{} MiB in {secs:.3} s = {:.0} MiB/s, {} of {} found",
        src.len() >> 20,
        (src.len() >> 20) as f64 / secs,
        report.artifacts.len(),
        truth.len()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn mutated_files_never_panic_or_point_outside(
        which in 0usize..18,
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..12),
        wide in prop::option::of((any::<prop::sample::Index>(), any::<u32>())),
        keep in any::<prop::sample::Index>(),
        block_size in prop::sample::select(vec![1u64, 512]),
    ) {
        let mut f = every_kind(1).swap_remove(which).1;
        for (i, b) in edits {
            // Mostly headers, where the lengths and offsets live.
            let i = i.index(f.len().min(if b & 1 == 0 { 96 } else { f.len() }));
            f[i] = b;
        }
        if let Some((i, v)) = wide {
            let i = i.index(f.len() - 4);
            f[i..i + 4].copy_from_slice(&v.to_be_bytes());
        }
        f.truncate(keep.index(f.len()) + 1);
        let opts = CarveOptions { block_size, ..Default::default() };
        for a in scan_with(&f, &opts).artifacts {
            prop_assert!(a.size > 0);
            prop_assert!(offset(&a) + a.size as usize <= f.len());
        }
    }
}
