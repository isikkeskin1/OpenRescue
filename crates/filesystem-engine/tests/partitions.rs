mod common;

use common::exfat::ExFatVolume;
use common::fat::FatVolume;
use common::ntfs::NtfsVolume;
use common::*;
use filesystem_engine::*;
use rescue_core::*;

fn slot(b: &mut [u8], sector: usize, i: usize, kind: u8, start: u32, count: u32) {
    let at = sector + 446 + i * 16;
    b[at + 4] = kind;
    put(b, at + 8, &start.to_le_bytes());
    put(b, at + 12, &count.to_le_bytes());
    put(b, sector + 510, &[0x55, 0xAA]);
}

fn list(b: &[u8]) -> PartitionTable {
    list_partitions(&MemorySource(b.to_vec())).unwrap()
}

/// CRC-32 written out here so the check does not rely on the parser's crate.
fn crc(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |mut c, x| {
        c ^= u32::from(*x);
        for _ in 0..8 {
            c = c >> 1 ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 };
        }
        c
    })
}

fn gpt(ss: usize, sectors: usize, parts: &[(usize, usize, &str)]) -> Vec<u8> {
    let mut b = vec![0u8; ss * sectors];
    slot(&mut b, 0, 0, 0xEE, 1, sectors as u32 - 1);
    let mut entries = vec![0u8; 128 * 128];
    for (i, (first, last, name)) in parts.iter().enumerate() {
        let e = &mut entries[i * 128..][..128];
        // Basic data: EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
        put(
            e,
            0,
            &[
                0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26,
                0x99, 0xC7,
            ],
        );
        put(e, 32, &(*first as u64).to_le_bytes());
        put(e, 40, &(*last as u64).to_le_bytes());
        for (j, u) in name.encode_utf16().enumerate() {
            put(e, 56 + j * 2, &u.to_le_bytes());
        }
    }
    let table = entries.len().div_ceil(ss);
    for (me, other, at) in [(1, sectors - 1, 2), (sectors - 1, 1, sectors - 1 - table)] {
        let mut h = [0u8; 92];
        put(&mut h, 0, b"EFI PART");
        put(&mut h, 8, &0x10000u32.to_le_bytes());
        put(&mut h, 12, &92u32.to_le_bytes());
        put(&mut h, 24, &(me as u64).to_le_bytes());
        put(&mut h, 32, &(other as u64).to_le_bytes());
        put(&mut h, 72, &(at as u64).to_le_bytes());
        put(&mut h, 80, &128u32.to_le_bytes());
        put(&mut h, 84, &128u32.to_le_bytes());
        put(&mut h, 88, &crc(&entries).to_le_bytes());
        let sum = crc(&h);
        put(&mut h, 16, &sum.to_le_bytes());
        put(&mut b, me * ss, &h);
        put(&mut b, at * ss, &entries);
    }
    b
}

#[test]
fn mbr_with_logical_partitions() {
    let fat = FatVolume::new(12, 1000, 1).image();
    let n = (fat.len() / 512) as u32;
    let mut b = vec![0u8; 6 << 20];
    slot(&mut b, 0, 0, 0x01, 64, n);
    slot(&mut b, 0, 1, 0x05, 4000, 7000);
    put(&mut b, 64 * 512, &fat);
    slot(&mut b, 4000 * 512, 0, 0x06, 10, n);
    slot(&mut b, 4000 * 512, 1, 0x05, 3000, 2000);
    put(&mut b, 4010 * 512, &fat);
    slot(&mut b, 7000 * 512, 0, 0x83, 20, 100);
    let t = list(&b);
    assert_eq!(t.scheme, Scheme::Mbr);
    let got: Vec<_> = t
        .partitions
        .iter()
        .map(|p| (p.index, p.start / 512, p.len / 512, p.fs))
        .collect();
    assert_eq!(
        got,
        [
            (1, 64, n.into(), Some(FsKind::Fat12)),
            (5, 4010, n.into(), Some(FsKind::Fat12)),
            (6, 7020, 100, None)
        ]
    );
    let json = serde_json::to_string(&t).unwrap();
    assert_eq!(serde_json::from_str::<PartitionTable>(&json).unwrap(), t);

    // A chain that points back at itself must end.
    slot(&mut b, 7000 * 512, 1, 0x05, 0, 2000);
    let t = list(&b);
    assert_eq!(t.partitions.len(), 3);
    assert!(t.warnings[0].contains("loops"));
}

#[test]
fn mbr_with_large_sectors() {
    let fat = FatVolume::new(12, 1000, 1).image();
    let mut b = vec![0u8; 64 * 4096];
    slot(&mut b, 0, 0, 0x01, 64, (fat.len() / 4096) as u32);
    b.extend(&fat);
    let t = list(&b);
    assert_eq!(t.sector_size, 4096);
    assert_eq!(t.partitions[0].start, 64 * 4096);
    assert_eq!(t.partitions[0].fs, Some(FsKind::Fat12));
}

#[test]
fn gpt_and_its_backup() {
    for ss in [512, 4096] {
        let good = gpt(ss, 2048, &[(100, 199, "Veri bölümü"), (300, 399, "")]);
        let t = list(&good);
        assert_eq!((t.scheme, t.sector_size), (Scheme::Gpt, ss as u32));
        assert_eq!(t.partitions.len(), 2);
        let p = &t.partitions[0];
        assert_eq!((p.start, p.len), (100 * ss as u64, 100 * ss as u64));
        assert_eq!(p.name.as_deref(), Some("Veri bölümü"));
        assert_eq!(p.kind, "Basic data");
        assert!(t.warnings.is_empty());

        // One flipped bit in the header, then in the entries.
        for at in [ss + 60, 2 * ss + 33] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            let u = list(&bad);
            assert_eq!(u.partitions, t.partitions);
            assert!(u.warnings[0].contains("backup"));
            bad[2047 * ss + 60] ^= 1;
            let u = list(&bad);
            assert_eq!((u.scheme, u.partitions.len()), (Scheme::Gpt, 0));
            assert!(u.warnings[0].contains("Both copies"));
        }
    }
}

#[test]
fn volume_without_a_table() {
    let t = list(&NtfsVolume::new(500, 4096, false).image());
    assert_eq!(t.scheme, Scheme::None);
    assert_eq!(t.partitions.len(), 1);
    assert_eq!(t.partitions[0].fs, Some(FsKind::Ntfs));
    assert!(list(&vec![0; 1 << 20]).partitions.is_empty());
    assert!(list(&[]).partitions.is_empty());
}

#[test]
fn lost_volumes_are_found_once() {
    let mut ntfs = NtfsVolume::new(500, 4096, false);
    let data = Rng(1).bytes(9000);
    ntfs.add(0, "kept.bin", &data);
    let fat = FatVolume::new(32, 65_525, 1).image();
    let ex = ExFatVolume::new(3000, 2).image();
    let listed = FatVolume::new(12, 1000, 1).image();
    let mut b = vec![0u8; 1 << 20];
    slot(&mut b, 0, 0, 0x01, 2048, (listed.len() / 512) as u32);
    let mut starts = Vec::new();
    for v in [&listed, &ntfs.image(), &fat, &ex] {
        starts.push(b.len() as u64);
        b.extend(v);
        // A stray mark that is not a boot sector.
        let mut junk = vec![0x11; 4096];
        put(&mut junk, 510, &[0x55, 0xAA]);
        b.extend(junk);
    }
    let find = |b: &[u8]| {
        let job = Job::new();
        let v = find_lost_partitions(&MemorySource(b.to_vec()), &job).unwrap();
        let p = job.progress();
        assert_eq!(Some(p.done), p.total);
        v
    };
    let got = find(&b);
    let want = [
        (starts[1], FsKind::Ntfs),
        (starts[2], FsKind::Fat32),
        (starts[3], FsKind::ExFat),
    ];
    let brief =
        |v: &[Partition]| -> Vec<_> { v.iter().map(|p| (p.start, p.fs.unwrap())).collect() };
    assert_eq!(brief(&got), want);

    // With every main boot sector gone, the backups lead to the same places.
    for (s, _) in want {
        b[s as usize..s as usize + 512].fill(0);
    }
    let again = find(&b);
    assert_eq!(brief(&again), want);
    let w = Window::new(MemorySource(b), again[0].start, again[0].len);
    let r = scan(&w, "l", "a", true, &Job::new()).unwrap();
    let a = by_path(&r, "kept.bin");
    let Content::Extents(e) = &a.content else {
        panic!()
    };
    let bytes = w.read_vec(e[0].offset.unwrap(), data.len()).unwrap();
    assert_eq!(bytes, data);
}

#[test]
fn overlapping_partitions_are_limited() {
    let same = vec![(100, 1899, "copy"); 100];
    let t = list(&gpt(512, 2048, &same));
    assert_eq!(t.partitions.len(), 1);
    assert!(t.warnings[0].contains("99 partitions"));
    // Slightly different ranges must not get around the limit.
    let shifted: Vec<_> = (0..100).map(|i| (100 + i, 1899, "copy")).collect();
    let t = list(&gpt(512, 2048, &shifted));
    let total: u64 = t.partitions.iter().map(|p| p.len).sum();
    assert!(t.partitions.len() > 1 && total <= 4 * 2048 * 512);
    // Two that disagree are both kept, as either may be the right one.
    let t = list(&gpt(512, 2048, &[(100, 999, "a"), (500, 1500, "b")]));
    assert_eq!(t.partitions.len(), 2);
    let outside = vec![(5000, 6000, "gone"); 100];
    assert!(list(&gpt(512, 2048, &outside)).warnings.len() <= 22);
}
