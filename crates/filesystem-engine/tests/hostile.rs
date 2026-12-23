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
