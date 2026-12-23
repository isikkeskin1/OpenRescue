//! Recovery against volumes with known content.

mod common;

use common::exfat::ExFatVolume;
use common::fat::FatVolume;
use common::ntfs::*;
use common::*;
use rescue_core::*;
use std::collections::HashMap;

const TIME_UTC: i64 = 1_709_210_096;

/// Existing, deleted, overwritten and nested files on any filesystem.
fn common_cases<V: Volume>(mut v: V, time: i64) {
    let mut rng = Rng(1);
    let cs = v.cluster();
    let docs = v.mkdir(0, "Documents");
    let deep = v.mkdir(docs, "Yıllık rapor – 2024");
    let mut file = |v: &mut V, dir, name: &str, len| {
        let data = rng.bytes(len);
        (v.add(dir, name, &data), data)
    };
    let (_, live) = file(&mut v, 0, "live.bin", cs * 3 + 17);
    let (_, live_deep) = file(&mut v, deep, "fotoğraf 写真 😀.jpg", cs + 1);
    let (gone, gone_data) = file(&mut v, deep, "silinmiş uzun dosya adı.docx", cs * 4 + 100);
    let (top, top_data) = file(&mut v, 0, "TOP.TXT", 900);
    let old = v.mkdir(docs, "old folder");
    let (inner, inner_data) = file(&mut v, old, "inside deleted folder.txt", cs * 2);
    let (_, guard) = file(&mut v, 0, "guard.bin", 10);
    let (_, guard2) = file(&mut v, 0, "guard2.bin", 10);
    let spots = v.space().take_run(5);
    let partly = v.add_at(0, "partly overwritten.bin", &rng.bytes(cs * 4), &spots[..4]);
    let fully = v.add_at(0, "fully overwritten.bin", &rng.bytes(cs), &spots[4..]);
    for f in [gone, top, inner, partly, fully] {
        v.delete(f);
    }
    v.delete_dir(old);
    let new_a = rng.bytes(cs);
    let new_b = rng.bytes(cs - 1);
    v.add_at(docs, "new a.bin", &new_a, &spots[2..3]);
    v.add_at(docs, "new b.bin", &new_b, &spots[4..5]);

    let img = v.image();
    let r = scan_all(&img);
    let deep_path = "Documents/Yıllık rapor – 2024";
    for (path, data) in [
        ("live.bin".to_string(), &live),
        (format!("{deep_path}/fotoğraf 写真 😀.jpg"), &live_deep),
        ("guard.bin".into(), &guard),
        ("guard2.bin".into(), &guard2),
        ("Documents/new a.bin".into(), &new_a),
    ] {
        let a = by_path(&r, &path);
        expect(a, State::Existing, Integrity::Unchecked, Confidence::High);
        assert_eq!(&export(&img, a).unwrap(), data, "{path}");
        assert_eq!(a.modified, Some(time));
    }
    let top_name = if V::CONTIGUITY_KNOWN || img[3..8] == *b"EXFAT" {
        "TOP.TXT"
    } else {
        "_OP.TXT"
    };
    for (path, data) in [
        (
            format!("{deep_path}/silinmiş uzun dosya adı.docx"),
            &gone_data,
        ),
        (top_name.to_string(), &top_data),
        (
            "Documents/old folder/inside deleted folder.txt".into(),
            &inner_data,
        ),
    ] {
        let a = by_path(&r, &path);
        expect(a, State::Deleted, Integrity::Unchecked, Confidence::Medium);
        assert_eq!(&export(&img, a).unwrap(), data, "{path}");
        assert_eq!(a.modified, Some(time));
    }
    let a = by_path(&r, "partly overwritten.bin");
    expect(a, State::Deleted, Integrity::Partial, Confidence::Low);
    let a = by_path(&r, "fully overwritten.bin");
    expect(a, State::Deleted, Integrity::Corrupt, Confidence::Low);
    assert_eq!(r.artifacts.len(), 11, "{:?}", paths(&r));

    // Without existing files, only the five deleted ones remain.
    let src = MemorySource(img);
    let job = Job::new();
    let only = filesystem_engine::scan(&src, "l", "a", false, &job).unwrap();
    assert_eq!(only.artifacts.len(), 5);
    assert!(
        only.artifacts
            .iter()
            .all(|a| a.provenance.state == State::Deleted)
    );
    let p = job.progress();
    assert_eq!(Some(p.done), p.total);
    job.cancel();
    assert!(matches!(
        filesystem_engine::scan(&src, "l", "a", false, &job),
        Err(Error::Cancelled)
    ));
}

#[test]
fn fat12() {
    common_cases(FatVolume::new(12, 2000, 1), TIME_UTC);
}
#[test]
fn fat16() {
    common_cases(FatVolume::new(16, 5000, 2), TIME_UTC);
}
#[test]
fn fat32() {
    common_cases(FatVolume::new(32, 65_525, 1), TIME_UTC);
}
#[test]
fn exfat() {
    // The fixture stores one more second and a zone two hours ahead.
    common_cases(ExFatVolume::new(3000, 2), TIME_UTC + 1 - 7200);
}
#[test]
fn ntfs() {
    common_cases(NtfsVolume::new(2000, 4096, false), TIME_UTC);
    common_cases(NtfsVolume::new(4000, 1024, true), TIME_UTC);
}

/// Creates and deletes files at random, then compares every result with what
/// was written. A result of Medium or better must be exact.
///
/// Recall counts files whose bytes survive and whose layout the filesystem
/// still allows to be known: one piece on FAT and exFAT, any on NTFS.
fn precision_and_recall<V: Volume>(mut v: V, seed: u64) -> (u32, u32) {
    let mut rng = Rng(seed);
    let cs = v.cluster();
    let dirs: Vec<usize> = (0..4).map(|i| v.mkdir(0, &format!("folder {i}"))).collect();
    // Leaves old free space at the front, as on a volume in long use.
    v.space().1 = v.space().0.len() / 3;
    let mut truth: HashMap<String, Vec<u8>> = HashMap::new();
    let mut live: Vec<(usize, String, Vec<u32>)> = Vec::new();
    let mut dead: Vec<(String, Vec<u32>)> = Vec::new();
    for n in 0..150 {
        if live.len() > 10 && rng.below(5) < 2 {
            let (id, name, list) = live.swap_remove(rng.below(live.len() as u64) as usize);
            v.delete(id);
            dead.push((name, list));
            continue;
        }
        let name = format!("random file number {n}.dat");
        let len = 1 + rng.below(6 * cs as u64) as usize;
        let data = rng.bytes(len);
        let need = len.div_ceil(cs);
        // One in five is written wherever there is room, in pieces.
        let list = if rng.below(5) == 0 {
            let mut far = v.space().take(need + 3);
            let spare = far.split_off(need / 2 + 1);
            let (skip, rest) = spare.split_at(3.min(spare.len()));
            v.space().mark(skip, false);
            far.extend(rest);
            far.truncate(need);
            far
        } else if rng.below(4) == 0 {
            v.space().take_run(need)
        } else {
            // Most drivers move on to fresh space before reusing old space.
            v.space().take_fresh(need)
        };
        let id = v.add_at(dirs[n % 4], &name, &data, &list);
        truth.insert(name.clone(), data);
        live.push((id, name, list));
    }
    let img = v.image();
    // Whether the bytes survived is read from the image, because growing
    // folders also take over freed space.
    let survives = |name: &str, list: &[u32]| {
        list.iter().zip(truth[name].chunks(cs)).all(|(c, part)| {
            let at = v.place(*c);
            img[at..at + part.len()] == *part
        })
    };
    let in_one_piece = |l: &[u32]| l.windows(2).all(|w| w[1] == w[0] + 1);
    let intact: Vec<&String> = dead
        .iter()
        .filter(|(n, l)| survives(n, l) && (V::CONTIGUITY_KNOWN || in_one_piece(l)))
        .map(|(n, _)| n)
        .collect();
    let r = scan_all(&img);
    let (mut trusted, mut right, mut recovered) = (0, 0, 0);
    let tmp = tempfile::tempdir().unwrap();
    let out = Exporter::new(tmp.path(), &[]).unwrap();
    let src = MemorySource(img.clone());
    for a in &r.artifacts {
        let want = &truth[&a.name];
        let same = out
            .export(&src, a, &Job::new())
            .is_ok_and(|d| std::fs::read(d.path).unwrap() == *want);
        if a.provenance.state == State::Existing {
            assert!(same, "{a:#?}");
            continue;
        }
        if a.provenance.confidence >= Confidence::Medium {
            trusted += 1;
            right += u32::from(same);
            if !same {
                // The one mistake that leaves no trace: the space was reused
                // by a file in pieces that was deleted too, and FAT and exFAT
                // no longer say where those pieces were.
                let mine = &dead.iter().find(|(n, _)| *n == a.name).unwrap().1;
                let hidden = dead.iter().any(|(n, l)| {
                    *n != a.name && !in_one_piece(l) && l.iter().any(|c| mine.contains(c))
                });
                assert!(!V::CONTIGUITY_KNOWN && hidden, "{a:#?}");
            }
        }
        if same && intact.contains(&&a.name) {
            recovered += 1;
        }
    }
    let existing = r
        .artifacts
        .iter()
        .filter(|a| a.provenance.state == State::Existing)
        .count();
    assert_eq!(existing, live.len());
    let recall = f64::from(recovered) / intact.len() as f64;
    println!(
        "deleted {}, intact {}, recovered {recovered} (recall {recall:.2}), \
         trusted {trusted}, of those exact {right}",
        dead.len(),
        intact.len()
    );
    assert!(intact.len() > 5);
    assert_eq!(recovered, intact.len() as u32, "recall {recall}");
    (trusted, right)
}

/// Share of results at Medium or better that were exact, over many volumes.
fn precision(min: f64, run: impl Fn(u64) -> (u32, u32)) {
    let (mut trusted, mut right) = (0, 0);
    for seed in 1..=5 {
        let (t, r) = run(seed);
        trusted += t;
        right += r;
    }
    let p = f64::from(right) / f64::from(trusted);
    println!("precision {right}/{trusted} = {p:.3}");
    assert!(trusted > 100 && p >= min, "precision {p}");
}

#[test]
fn ground_truth_fat() {
    precision(0.95, |s| {
        precision_and_recall(FatVolume::new(16, 5000, 1), s)
    });
}
#[test]
fn ground_truth_exfat() {
    precision(0.95, |s| precision_and_recall(ExFatVolume::new(3000, 1), s));
}
#[test]
fn ground_truth_ntfs() {
    precision(1.0, |s| {
        precision_and_recall(NtfsVolume::new(3000, 1024, true), s)
    });
}

#[test]
fn fat_fragmented_file_is_never_trusted() {
    let mut v = FatVolume::new(16, 5000, 1);
    let mut rng = Rng(3);
    let data = rng.bytes(512 * 4);
    v.add_at(0, "live.bin", &rng.bytes(512), &[102]);
    let f = v.add_at(0, "pieces.bin", &data, &[100, 101, 103, 104]);
    let img = v.image();
    let live = scan_all(&img);
    assert_eq!(export(&img, by_path(&live, "pieces.bin")).unwrap(), data);
    v.delete(f);
    let r = scan_all(&v.image());
    let a = by_path(&r, "pieces.bin");
    expect(a, State::Deleted, Integrity::Partial, Confidence::Low);
}

#[test]
fn fat_large_folder_spans_clusters_and_renames_are_not_losses() {
    let mut v = FatVolume::new(32, 65_525, 1);
    let mut rng = Rng(4);
    let far = v.mkdir(0, "big");
    let mut want = Vec::new();
    for i in 0..60 {
        let data = rng.bytes(300);
        let name = format!("entry with a long name {i}.txt");
        let f = v.add_at(far, &name, &data, &[9000 + i]);
        want.push((f, format!("big/{name}"), data));
    }
    // Here the folder grows between its own files, so its pieces are apart
    // and only the first one still leads to its name.
    let mixed = v.mkdir(0, "mixed");
    let mut loose = Vec::new();
    for i in 0..60 {
        let data = rng.bytes(300);
        let name = format!("loose file with a long name {i}.txt");
        let f = v.add(mixed, &name, &data);
        loose.push((f, name, data));
    }
    // Renaming leaves a deleted entry that points at the same content.
    let moved = rng.bytes(700);
    let old = v.add_at(0, "before.txt", &moved, &[5000, 5001]);
    v.delete(old);
    v.add_at(0, "after.txt", &moved, &[5000, 5001]);
    for (f, _, _) in want.iter().chain(&loose) {
        v.delete(*f);
    }
    v.delete_dir(far);
    v.delete_dir(mixed);
    let img = v.image();
    let r = scan_all(&img);
    let mut found = 0;
    for (_, name, data) in &loose {
        for a in r.artifacts.iter().filter(|a| a.name == *name) {
            let path = a.provenance.original_path.clone().unwrap();
            assert!(path.starts_with("mixed/") || path.starts_with("?/"));
            assert_eq!(&export(&img, a).unwrap(), data);
            found += 1;
        }
    }
    println!("{found} of 60 files in the scattered folder");
    // A name split between two scattered pieces keeps only its short form.
    assert!(found >= 45, "{found}");
    for (_, path, data) in &want {
        let a = by_path(&r, path);
        assert_eq!(&export(&img, a).unwrap(), data);
        assert_eq!(a.provenance.confidence, Confidence::Medium);
    }
    assert!(!paths(&r).contains(&"before.txt"));
    assert!(r.warnings.iter().any(|w| w.contains("still exists")));
}

#[test]
fn fat_lost_folders_are_found_after_a_quick_format() {
    let mut v = FatVolume::new(32, 65_525, 1);
    let mut rng = Rng(5);
    let a = v.mkdir(0, "outer");
    let b = v.mkdir(a, "inner");
    let (one, two) = (rng.bytes(2000), rng.bytes(3000));
    v.add(a, "one.txt", &one);
    v.add(b, "two.txt", &two);
    // Clear both tables and the root folder.
    for c in 3..200 {
        v.link(c, 0);
    }
    let at = v.offset(2);
    v.data[at..at + 512].fill(0);
    let img = v.image();
    let r = scan_all(&img);
    for (path, data) in [("?/one.txt", &one), ("?/inner/two.txt", &two)] {
        let f = by_path(&r, path);
        expect(f, State::Deleted, Integrity::Unchecked, Confidence::Medium);
        assert_eq!(&export(&img, f).unwrap(), data);
    }
}

#[test]
fn fat32_start_cluster_without_its_upper_half() {
    let mut v = FatVolume::new(32, 140_000, 1);
    v.clear_high = true;
    let mut rng = Rng(6);
    let mut jpg = rng.bytes(3000);
    jpg[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
    let run = |at: u32, n: u32| (at..at + n).collect::<Vec<_>>();
    let photo = v.add_at(0, "photo.jpg", &jpg, &run(70_000, 6));
    let blob = v.add_at(0, "blob.xyz", &rng.bytes(3000), &run(80_000, 6));
    v.delete(photo);
    v.delete(blob);
    let img = v.image();
    let r = scan_all(&img);
    let a = by_path(&r, "photo.jpg");
    assert_eq!(export(&img, a).unwrap(), jpg);
    expect(a, State::Deleted, Integrity::Unchecked, Confidence::Low);
    // Nothing identifies this one, and the result must say so.
    let b = by_path(&r, "blob.xyz");
    assert_eq!(b.provenance.confidence, Confidence::Low);
    assert!(
        b.provenance
            .notes
            .iter()
            .any(|n| n.contains("start location"))
    );
}

#[test]
fn exfat_leftovers_are_checked() {
    let mut v = ExFatVolume::new(3000, 1);
    let mut rng = Rng(7);
    let (a, b, c) = (rng.bytes(2000), rng.bytes(1500), rng.bytes(1000));
    let chained = v.add_at(0, "chained.bin", &a, &[100, 101, 110, 111]);
    let cut = v.add_at(0, "chain gone.bin", &b, &[200, 201, 210]);
    let bent = v.add_at(0, "bent.bin", &c, &[300, 301]);
    let mut tail = rng.bytes(1000);
    let short = v.add_valid(0, "valid part.bin", &tail, 600, &[400, 401]);
    for f in [chained, cut, bent, short] {
        v.delete(f);
    }
    v.forget_links(cut);
    v.scramble(bent);
    let img = v.image();
    let r = scan_all(&img);
    let f = by_path(&r, "chained.bin");
    expect(f, State::Deleted, Integrity::Unchecked, Confidence::Medium);
    assert_eq!(export(&img, f).unwrap(), a);
    for name in ["chain gone.bin", "bent.bin"] {
        assert_eq!(by_path(&r, name).provenance.confidence, Confidence::Low);
    }
    tail[600..].fill(0);
    assert_eq!(
        export(&img, by_path(&r, "valid part.bin")).unwrap(),
        tail,
        "bytes never written must read as zeros, not as old disk content"
    );
}

#[test]
fn erased_space_is_called_out() {
    let mut v = NtfsVolume::new(2000, 4096, false);
    let f = v.add(0, "trimmed.bin", &[0; 9000]);
    v.delete(f);
    let r = scan_all(&v.image());
    let a = by_path(&r, "trimmed.bin");
    assert_eq!(a.provenance.confidence, Confidence::Low);
    assert!(a.provenance.notes.iter().any(|n| n.contains("zeros")));
}

#[test]
fn ntfs_layouts() {
    let cs = 1024;
    let mut v = NtfsVolume::new(4000, cs, false);
    let mut rng = Rng(8);

    let small = rng.bytes(300);
    let s = v.add_raw(
        0,
        &[("tiny.txt", 3)],
        vec![resident(0x80, "", 0, &small)],
        vec![],
    );

    // Pieces out of order on disk need negative steps; one is a hole.
    let mut sparse = rng.bytes(cs * 6);
    sparse[cs * 2..cs * 4].fill(0);
    v.write(&[900, 901], &sparse[..cs * 2]);
    v.write(&[700, 701], &sparse[cs * 4..]);
    let len = sparse.len() as u64;
    let runs = [(Some(900), 2), (None, 2), (Some(700), 2)];
    let attr = nonresident(0x80, 0x8000, 0, &runs, len, len, cs);
    let h = v.add_raw(0, &[("holes.bin", 1)], vec![attr], vec![900, 901, 700, 701]);

    let mut part = rng.bytes(cs * 2);
    v.write(&[1000, 1001], &part);
    let attr = nonresident(0x80, 0, 0, &[(Some(1000), 2)], 2048, 1100, cs);
    let i = v.add_raw(0, &[("init.bin", 1)], vec![attr], vec![1000, 1001]);
    part[1100..].fill(0);

    for f in [s, h, i] {
        v.delete(f);
    }
    let img = v.image();
    let r = scan_all(&img);
    let a = by_path(&r, "tiny.txt");
    assert!(matches!(a.content, Content::Inline(_)));
    expect(a, State::Deleted, Integrity::Unchecked, Confidence::High);
    assert_eq!(export(&img, a).unwrap(), small);
    for (name, data) in [("holes.bin", &sparse), ("init.bin", &part)] {
        let a = by_path(&r, name);
        expect(a, State::Deleted, Integrity::Unchecked, Confidence::Medium);
        assert_eq!(&export(&img, a).unwrap(), data, "{name}");
    }
}

/// A resident body long enough to cross a sector boundary proves that the
/// fix-up values were put back.
#[test]
fn ntfs_fixups_are_undone() {
    let mut v = NtfsVolume::new(2000, 4096, false);
    let data = Rng(9).bytes(600);
    let f = v.add_raw(
        0,
        &[("cross.bin", 1)],
        vec![resident(0x80, "", 0, &data)],
        vec![],
    );
    v.delete(f);
    let img = v.image();
    let a = scan_all(&img);
    assert_eq!(export(&img, by_path(&a, "cross.bin")).unwrap(), data);

    // A record whose sectors disagree was torn and must not be used.
    let mut torn = img.clone();
    torn[4 * 4096 + f * 1024 + 1022] ^= 1;
    let r = scan_all(&torn);
    assert!(!paths(&r).contains(&"cross.bin"));
    assert!(r.warnings.iter().any(|w| w.contains("1 file records")));
}

#[test]
fn ntfs_attribute_list_joins_records() {
    let cs = 1024;
    for in_cluster in [false, true] {
        let mut v = NtfsVolume::new(4000, cs, false);
        let data = Rng(10).bytes(cs * 5 - 9);
        v.write(&[800, 801, 802], &data[..cs * 3]);
        v.write(&[600, 601], &data[cs * 3..]);
        let len = data.len() as u64;
        let base = v.free_record();
        let entry = |kind: u32, vcn: u64, rec: u64| {
            let mut e = vec![0u8; 32];
            put(&mut e, 0, &kind.to_le_bytes());
            put(&mut e, 4, &32u16.to_le_bytes());
            e[7] = 26;
            put(&mut e, 8, &vcn.to_le_bytes());
            put(&mut e, 16, &rec.to_le_bytes());
            e
        };
        let (me, ext) = (base as u64 | 7 << 48, (base as u64 + 1) | 9 << 48);
        let list = [entry(0x10, 0, me), entry(0x80, 0, me), entry(0x80, 3, ext)].concat();
        let list_attr = if in_cluster {
            v.write(&[500], &list);
            nonresident(0x20, 0, 0, &[(Some(500), 1)], 96, 96, cs)
        } else {
            resident(0x20, "", 0, &list)
        };
        let first = nonresident(0x80, 0, 0, &[(Some(800), 3)], len, len, cs);
        let used = vec![800, 801, 802, 600, 601];
        let f = v.add_raw(0, &[("split.bin", 1)], vec![list_attr, first], used);
        assert_eq!(f, base);
        let second = nonresident(0x80, 0, 3, &[(Some(600), 2)], 0, 0, cs);
        let mut r = v.rec(9, 1, vec![second], vec![]);
        r.base = me;
        v.recs[base + 1] = Some(r);

        let img = v.image();
        let a = scan_all(&img);
        assert_eq!(export(&img, by_path(&a, "split.bin")).unwrap(), data);
        v.delete(f);
        v.delete(base + 1);
        let img = v.image();
        let r = scan_all(&img);
        let a = by_path(&r, "split.bin");
        expect(a, State::Deleted, Integrity::Unchecked, Confidence::Medium);
        assert_eq!(export(&img, a).unwrap(), data);

        // With the second record reused, only the first part is known.
        v.retire(base + 1);
        let img = v.image();
        let r = scan_all(&img);
        let a = by_path(&r, "split.bin");
        expect(a, State::Deleted, Integrity::Partial, Confidence::Low);
        assert_eq!(export(&img, a).unwrap(), data[..cs * 3]);
    }
}

#[test]
fn ntfs_content_that_is_not_plain_is_never_exported() {
    let cs = 1024;
    let mut v = NtfsVolume::new(4000, cs, false);
    let noise = Rng(11).bytes(cs * 2);
    for (i, (name, flags)) in [("packed.bin", 1), ("secret.bin", 0x4000)]
        .into_iter()
        .enumerate()
    {
        let at = 900 + i as u32 * 10;
        v.write(&[at, at + 1], &noise);
        let a = nonresident(0x80, flags, 0, &[(Some(at), 2)], 5000, 5000, cs);
        v.add_raw(0, &[(name, 1)], vec![a], vec![at, at + 1]);
    }
    let hole = nonresident(0x80, 0x8000, 0, &[(None, 5)], 5000, 5000, cs);
    let wof = resident(0x80, "WofCompressedData", 0, &noise[..100]);
    let w = v.add_raw(0, &[("notepad.exe", 1)], vec![hole, wof], vec![]);
    v.delete(w);
    let img = v.image();
    let r = scan_all(&img);
    for name in ["packed.bin", "secret.bin", "notepad.exe"] {
        let a = by_path(&r, name);
        assert_eq!(a.size, 5000);
        assert_eq!(a.provenance.confidence, Confidence::Low);
        assert!(a.provenance.notes[0].contains("not recoverable here"));
        assert!(export(&img, a).is_err(), "{name}");
    }
}

#[test]
fn ntfs_paths_do_not_trust_reused_folders() {
    let mut v = NtfsVolume::new(2000, 4096, false);
    let d = v.mkdir(0, "Original");
    let data = Rng(12).bytes(5000);
    let f = v.add(d, "orphan.bin", &data);
    v.delete(f);
    v.delete_dir(d);
    assert!(paths(&scan_all(&v.image())).contains(&"Original/orphan.bin"));
    // The folder's record now describes another folder.
    let record = f - 1;
    let r = v.recs[record].as_mut().unwrap();
    r.flags |= 1;
    r.attrs[1] = name_attr(5 | 5 << 48, "Impostor", 1);
    let img = v.image();
    let r = scan_all(&img);
    let a = by_path(&r, "?/orphan.bin");
    assert_eq!(export(&img, a).unwrap(), data);
}

#[test]
fn damaged_boot_sectors_fall_back_to_the_backup() {
    let mut ntfs = NtfsVolume::new(2000, 4096, false);
    let mut fat = FatVolume::new(32, 65_525, 1);
    let mut ex = ExFatVolume::new(3000, 2);
    ntfs.add(0, "a.bin", &[1; 5000]);
    fat.add(0, "a.bin", &[1; 5000]);
    ex.add(0, "a.bin", &[1; 5000]);
    for mut img in [ntfs.image(), fat.image(), ex.image()] {
        img[..512].fill(0);
        let r = scan_all(&img);
        assert_eq!(export(&img, by_path(&r, "a.bin")).unwrap(), [1; 5000]);
        assert!(r.warnings[0].contains("backup"));
    }
}

#[test]
fn other_filesystems_are_named_and_refused() {
    use filesystem_engine::{FsKind, identify};
    let blank = || vec![0u8; 8192];
    let mut bitlocker = NtfsVolume::new(100, 4096, false).image();
    put(&mut bitlocker, 3, b"-FVE-FS-");
    let mut to_go = FatVolume::new(32, 65_525, 1).image();
    let guid = [
        0x3B, 0xD6, 0x67, 0x49, 0x29, 0x2E, 0xD8, 0x4A, 0x83, 0x99, 0xF6, 0xA3, 0x39, 0xE3, 0xD0,
        0x01,
    ];
    put(&mut to_go, 424, &guid);
    let mut ext = blank();
    put(&mut ext, 1024, &[1, 0, 0, 0, 1]);
    put(&mut ext, 1080, &[0x53, 0xEF]);
    let mut hfs = blank();
    put(&mut hfs, 1024, b"H+\0\x04");
    let mut apfs = blank();
    put(&mut apfs, 32, b"NXSB");
    for (img, kind, word) in [
        (bitlocker, FsKind::BitLocker, "recovery key"),
        (to_go, FsKind::BitLocker, "recovery key"),
        (ext, FsKind::Ext, "ext2/3/4"),
        (hfs, FsKind::HfsPlus, "HFS+"),
        (apfs, FsKind::Apfs, "APFS"),
    ] {
        let src = MemorySource(img);
        assert_eq!(identify(&src), Some(kind));
        match filesystem_engine::scan(&src, "l", "a", true, &Job::new()) {
            Err(Error::Unsupported(m)) => assert!(m.contains(word), "{m}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(identify(&MemorySource(blank())), None);
    assert_eq!(identify(&MemorySource(vec![])), None);
}
