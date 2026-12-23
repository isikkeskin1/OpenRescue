//! Damaged volumes must not panic, hang or claim space they do not have.

mod common;

use common::exfat::ExFatVolume;
use common::fat::FatVolume;
use common::ntfs::NtfsVolume;
use common::*;
use filesystem_engine::*;
use proptest::prelude::*;
use rescue_core::*;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

type Base = (Arc<Vec<u8>>, Vec<(u64, u64)>);

fn fill<V: Volume>(mut v: V) -> Vec<u8> {
    let mut rng = Rng(77);
    let d = v.mkdir(0, "folder");
    let e = v.mkdir(d, "nested folder");
    for i in 0..12 {
        let data = rng.bytes(200 + 900 * i);
        let f = v.add([0, d, e][i % 3], &format!("some file {i}.bin"), &data);
        if i % 2 == 0 {
            v.delete(f);
        }
    }
    v.delete_dir(e);
    v.image()
}

/// Files split over two records, on a volume whose file table is split too.
fn split_ntfs() -> Vec<u8> {
    use common::ntfs::*;
    let mut v = NtfsVolume::new(900, 1024, true);
    for i in 0..4u32 {
        let base = v.free_record();
        let (me, ext) = (base as u64 | 7 << 48, (base as u64 + 1) | 9 << 48);
        let mut list = Vec::new();
        for (kind, vcn, rec) in [(0x80u32, 0u64, me), (0x80, 2, ext)] {
            let mut e = [0u8; 32];
            put(&mut e, 0, &kind.to_le_bytes());
            put(&mut e, 4, &32u16.to_le_bytes());
            put(&mut e, 8, &vcn.to_le_bytes());
            put(&mut e, 16, &rec.to_le_bytes());
            list.extend(e);
        }
        let at = 700 + i * 4;
        let first = nonresident(0x80, 0, 0, &[(Some(at), 2)], 4000, 4000, 1024);
        let second = nonresident(0x80, 0, 2, &[(Some(at + 2), 2)], 0, 0, 1024);
        let list = resident(0x20, "", 0, &list);
        let used = (at..at + 4).collect();
        let f = v.add_raw(0, &[("split.bin", 1)], vec![list, first], used);
        let mut r = v.rec(9, 1, vec![second], vec![]);
        r.base = me;
        v.recs[base + 1] = Some(r);
        if i % 2 == 0 {
            v.delete(f);
            v.delete(base + 1);
        }
    }
    let img = v.image();
    assert!(scan_all(&img).artifacts.iter().all(|a| a.size == 4000));
    img
}

/// Images with the regions that hold metadata, where damage matters.
static BASES: LazyLock<Vec<Base>> = LazyLock::new(|| {
    let mut out = Vec::new();
    for img in [
        fill(FatVolume::new(12, 500, 1)),
        fill(FatVolume::new(16, 4200, 1)),
        fill(FatVolume::new(32, 600, 1)),
        fill(ExFatVolume::new(600, 2)),
        fill(NtfsVolume::new(600, 1024, false)),
        split_ntfs(),
    ] {
        // Any 64-byte block that is neither blank nor random-looking.
        let hot: Vec<(u64, u64)> = img
            .chunks(64)
            .enumerate()
            .filter(|(_, c)| {
                let zeros = c.iter().filter(|b| **b == 0 || **b == 255).count();
                (8..64).contains(&zeros)
            })
            .map(|(i, _)| (i as u64 * 64, 64))
            .chain([(0, 128)])
            .collect();
        out.push((Arc::new(img), hot));
    }
    out
});

fn check(src: &dyn Source) {
    let start = Instant::now();
    let _ = identify(src);
    let _ = list_partitions(src).unwrap();
    let _ = find_lost_partitions(src, &Job::new()).unwrap();
    if let Ok(r) = scan(src, "l", "a", true, &Job::new()) {
        for a in &r.artifacts {
            if let Content::Extents(list) = &a.content {
                for e in list {
                    if let Some(o) = e.offset {
                        assert!(o + e.len <= src.len(), "{a:#?}");
                    }
                }
                let sum: u64 = list.iter().map(|e| e.len).sum();
                assert!(list.is_empty() || sum >= a.size, "{a:#?}");
            }
        }
    }
    let took = start.elapsed();
    assert!(took < Duration::from_secs(10), "took {took:?}");
}

fn special() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        any::<u8>().prop_map(|b| vec![b]),
        any::<u32>().prop_map(|v| v.to_le_bytes().to_vec()),
        Just(vec![0xFF; 8]),
        Just(vec![0; 8]),
        Just(vec![0xFF, 0xFF, 0xFF, 0x7F]),
        (0u32..700).prop_map(|v| v.to_le_bytes().to_vec()),
        (0u16..700).prop_map(|v| v.to_le_bytes().to_vec()),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 3000,
        failure_persistence: None,
        rng_seed: proptest::test_runner::RngSeed::Fixed(42),
        ..ProptestConfig::default()
    })]

    #[test]
    fn mutated_volumes(
        which in 0usize..6,
        edits in prop::collection::vec((any::<prop::sample::Index>(), 0u64..64, special()), 1..12),
        cut in prop::option::weighted(0.2, 0.0f64..1.0),
    ) {
        let (base, hot) = &BASES[which];
        let patches = edits
            .into_iter()
            .map(|(i, off, bytes)| (hot[i.index(hot.len())].0 + off, bytes))
            .collect();
        let len = base.len() as u64;
        let len = cut.map_or(len, |c| (len as f64 * c) as u64);
        check(&Patched { base: base.clone(), patches, len });
    }

    #[test]
    fn random_bytes(seed: u64, len in 0usize..20_000) {
        check(&MemorySource(Rng(seed).bytes(len)));
    }
}

#[test]
fn looping_chains_and_folders_end() {
    let mut v = FatVolume::new(16, 5000, 1);
    let d = v.mkdir(0, "loop");
    let c = v.dirs[d][0];
    let data = Rng(1).bytes(512 * 4);
    v.add_at(0, "circle.bin", &data, &[50, 51, 52, 53]);
    v.link(51, 50);
    // The folder lists itself as its own child and its chain is a loop.
    let entry = v.offset(c);
    let mut own: Vec<u8> = v.data[entry..entry + 32].to_vec();
    own[..11].copy_from_slice(b"AGAIN      ");
    for i in 2..16 {
        put(&mut v.data, entry + i * 32, &own);
    }
    v.link(c, c);
    let img = v.image();
    check(&MemorySource(img.clone()));
    let r = scan_all(&img);
    let a = by_path(&r, "circle.bin");
    expect(a, State::Existing, Integrity::Partial, Confidence::Low);
    assert_eq!(a.size, 1024);
}

#[test]
fn many_files_claiming_the_whole_volume_stay_linear() {
    // 500 root entries, each a 2 MiB chain through the same clusters.
    let all: Vec<u32> = (10..4500).collect();
    let data = vec![7; all.len() * 512];
    let mut w = FatVolume::new(16, 5000, 1);
    w.add_at(0, "F0", &data, &all);
    let root = w
        .data
        .windows(11)
        .position(|x| x == b"F0         ")
        .unwrap();
    let e: Vec<u8> = w.data[root..root + 32].to_vec();
    for i in 0..500 {
        put(&mut w.data, root + i * 32, &e);
        put(&mut w.data, root + i * 32, format!("F{i:<10}").as_bytes());
    }
    check(&MemorySource(w.image()));
}

#[test]
fn huge_declared_sizes_allocate_nothing() {
    // A small exFAT source that claims four billion clusters.
    let mut b = ExFatVolume::new(600, 1).image();
    put(&mut b, 72, &(1u64 << 45).to_le_bytes());
    put(&mut b, 84, &(1u32 << 26).to_le_bytes());
    put(&mut b, 88, &(1u32 << 27).to_le_bytes());
    put(&mut b, 92, &0xFFFF_FFF0u32.to_le_bytes());
    let src = MemorySource(b);
    assert_eq!(identify(&src), Some(FsKind::ExFat));
    assert!(scan(&src, "l", "a", true, &Job::new()).is_ok());
    check(&src);
    let mut b = NtfsVolume::new(600, 1024, false).image();
    put(&mut b, 40, &(1u64 << 52).to_le_bytes());
    let r = scan_all(&b);
    assert!(r.warnings[0].contains("source ends"));
}

#[test]
fn impossible_sizes_are_not_exported() {
    let mut v = ExFatVolume::new(2000, 1);
    let data = Rng(2).bytes(900);
    let none = v.add_valid(0, "nothing.bin", &[], 0, &[]);
    let some = v.add_valid(0, "some.bin", &data, 900, &[100, 101]);
    let homeless = v.add_valid(0, "homeless.bin", &[], 0, &[]);
    v.claim_size(none, 1 << 60);
    v.claim_size(some, 1 << 60);
    v.claim_size(homeless, 4096);
    let img = v.image();
    let r = scan_all(&img);
    for name in ["nothing.bin", "homeless.bin"] {
        let a = by_path(&r, name);
        expect(a, State::Existing, Integrity::Corrupt, Confidence::Low);
        assert!(export(&img, a).is_err(), "{name}");
    }
    // Bytes that were really written are still offered.
    let a = by_path(&r, "some.bin");
    expect(a, State::Existing, Integrity::Partial, Confidence::Low);
    assert_eq!(export(&img, a).unwrap(), data);
}

#[test]
fn ntfs_holes_are_rated_and_bounded() {
    use common::ntfs::nonresident;
    let cs = 1024u64;
    let mut v = NtfsVolume::new(2000, cs as usize, false);
    let data = Rng(3).bytes(1024);
    let huge = 0x7FFF_FFFFu32;
    for (name, runs) in [
        ("huge.bin", vec![(None, huge)]),
        ("small.bin", vec![(None, 4)]),
        ("tail.bin", vec![(Some(900), 1), (None, huge)]),
        // Larger than the volume, as sparse files may be.
        ("sound.bin", vec![(None, 5000), (Some(901), 1)]),
    ] {
        let size = runs.iter().map(|r| u64::from(r.1)).sum::<u64>() * cs;
        let used: Vec<u32> = runs.iter().filter_map(|r| r.0).collect();
        v.write(&used, &data);
        let a = nonresident(0x80, 0x8000, 0, &runs, size, size, cs as usize);
        let f = v.add_raw(0, &[(name, 1)], vec![a], used);
        v.delete(f);
    }
    let img = v.image();
    let r = scan_all(&img);
    for name in ["huge.bin", "small.bin", "tail.bin"] {
        let a = by_path(&r, name);
        expect(a, State::Deleted, Integrity::Partial, Confidence::Low);
    }
    assert!(export(&img, by_path(&r, "huge.bin")).is_err());
    assert_eq!(export(&img, by_path(&r, "tail.bin")).unwrap(), data);
    let a = by_path(&r, "sound.bin");
    expect(a, State::Deleted, Integrity::Unchecked, Confidence::Medium);
    let out = export(&img, a).unwrap();
    assert_eq!(out.len(), 5001 * 1024);
    assert_eq!(out[5000 * 1024..], data);
}

fn broken_folders(img: &[u8]) -> Vec<String> {
    let mut w = scan_all(img).warnings;
    w.retain(|w| w.contains("could not be read to its end") || w.contains("more folders"));
    w
}

#[test]
fn folders_with_broken_chains_are_reported() {
    let mut v = ExFatVolume::new(4000, 1);
    for i in 0..60 {
        v.add_at(0, &format!("f{i}.txt"), b"hello", &[1000 + i]);
    }
    assert_eq!(scan_all(&v.image()).artifacts.len(), 60);
    assert!(broken_folders(&v.image()).is_empty());
    let root = v.root();
    // Free, out of range, and a loop.
    for to in [0, 0xFFFF_0000, root[0]] {
        v.set_link(root[1], to);
        let img = v.image();
        assert!(scan_all(&img).artifacts.len() < 60);
        let w = broken_folders(&img);
        assert!(w.len() == 1 && w[0].contains("the main folder"), "{w:?}");
    }

    for bits in [16, 32] {
        let mut v = FatVolume::new(bits, 5000, 1);
        let mut dirs = Vec::new();
        for n in 0..15 {
            let d = v.mkdir(0, &format!("DIR{n}"));
            for i in 0..20 {
                v.add(d, &format!("F{i}"), b"x");
            }
            dirs.push(v.dirs[d][0]);
        }
        assert!(broken_folders(&v.image()).is_empty());
        v.link(dirs[3], 0);
        let w = broken_folders(&v.image());
        assert!(w.len() == 1 && w[0].contains("DIR3"), "{w:?}");
        // The number of warnings stays small however many are damaged.
        for c in &dirs {
            v.link(*c, *c);
        }
        let w = broken_folders(&v.image());
        assert_eq!(w.len(), 11);
        assert!(w[10].starts_with("5 more"), "{w:?}");
    }

    let mut img = FatVolume::new(32, 5000, 1).image();
    put(&mut img, 44, &0x0FFF_0000u32.to_le_bytes());
    assert_eq!(broken_folders(&img).len(), 1);
}

#[test]
fn repeated_entries_for_one_scattered_file_stay_small() {
    let (pieces, copies) = (3000u32, 1500);
    let mut v = ExFatVolume::new(8000, 1);
    let data = Rng(4).bytes(pieces as usize * 512);
    let list: Vec<u32> = (0..pieces).map(|i| 50 + 2 * i).collect();
    let f = v.add_at(0, "a.bin", &data, &list);
    v.delete(f);
    let mut img = v.image();
    let at = img.chunks(32).position(|e| e[0] == 5 && e[1] == 2).unwrap() * 32;
    let set = img[at..at + 96].to_vec();
    // Free clusters full of copies are picked up as pieces of lost folders.
    for i in 0..copies {
        let p = v.place(6100 + i as u32 / 5) + i % 5 * 96;
        put(&mut img, p, &set);
    }
    let r = scan_all(&img);
    let extents: usize = r
        .artifacts
        .iter()
        .map(|a| match &a.content {
            Content::Extents(e) => e.len(),
            Content::Inline(_) => 0,
        })
        .sum();
    assert!(r.artifacts.len() > 100, "{}", r.artifacts.len());
    assert!(extents <= (1 << 19) + pieces as usize, "{extents}");
    assert!(r.warnings.iter().any(|w| w.contains("same content")));
    assert_eq!(export(&img, by_path(&r, "a.bin")).unwrap(), data);
}
