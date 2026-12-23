//! Volumes made by Microsoft, not by our fixture builders. Windows ships them
//! as ordinary files, so reading them needs no rights and touches no disk.
//! Where they are absent the tests report that they were skipped.

use filesystem_engine::*;
use rescue_core::*;
use std::path::Path;

fn open(path: &str) -> Option<FileSource> {
    if Path::new(path).exists() {
        return Some(FileSource::open(path).unwrap());
    }
    eprintln!("SKIPPED: {path} does not exist on this computer");
    None
}

fn read(src: &dyn Source, a: &Artifact) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let out = Exporter::new(dir.path(), &[]).unwrap();
    std::fs::read(out.export(src, a, &Job::new()).unwrap().path).unwrap()
}

#[test]
fn fat_boot_image_from_windows() {
    let Some(src) = open(r"C:\Windows\Boot\DVD\EFI\en-US\efisys.bin") else {
        return;
    };
    assert_eq!(identify(&src), Some(FsKind::Fat12));
    let r = scan(&src, "efisys.bin", "file", true, &Job::new()).unwrap();
    for a in &r.artifacts {
        println!(
            "{:?} {} {:?}",
            a.provenance.original_path, a.size, a.provenance.state
        );
    }
    let boot = r
        .artifacts
        .iter()
        .find(|a| {
            let p = a.provenance.original_path.as_deref().unwrap_or("");
            p.to_ascii_uppercase().starts_with("EFI/BOOT/BOOT")
        })
        .expect("the image holds the EFI boot loader");
    assert_eq!(boot.provenance.state, State::Existing);
    check_program(&read(&src, boot));
}

/// A Windows program whose sections must fit the recovered length exactly.
fn check_program(exe: &[u8]) {
    let u16_at = |o: usize| usize::from(u16::from_le_bytes(exe[o..o + 2].try_into().unwrap()));
    let u32_at = |o: usize| u32::from_le_bytes(exe[o..o + 4].try_into().unwrap()) as usize;
    assert_eq!(&exe[..2], b"MZ");
    let pe = u32_at(0x3C);
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0");
    // The header holds a checksum over the whole file.
    let at = pe + 24 + 64;
    let mut sum = 0u64;
    for i in (0..exe.len()).step_by(2) {
        if i != at && i != at + 2 {
            let hi = exe.get(i + 1).copied().unwrap_or(0);
            sum += u64::from(u16::from_le_bytes([exe[i], hi]));
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
    }
    assert!(u16_at(pe + 6) > 0);
    assert_eq!(sum as usize + exe.len(), u32_at(at), "PE checksum");
}

#[test]
fn ntfs_volume_inside_boot_sdi() {
    let Some(src) = open(r"C:\Windows\System32\boot.sdi") else {
        return;
    };
    let found = find_lost_partitions(&src, &Job::new()).unwrap();
    println!("{found:#?}");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].fs, Some(FsKind::Ntfs));
    let vol = Window::new(&src, found[0].start, found[0].len);
    let r = scan(&vol, "boot.sdi", "file", true, &Job::new()).unwrap();
    println!("{:#?}", r);
    assert!(
        !r.warnings.iter().any(|w| w.contains("damaged")),
        "{:?}",
        r.warnings
    );
}
