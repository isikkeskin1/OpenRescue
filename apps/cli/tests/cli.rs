use std::fs;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openrescue"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn finds_and_saves_a_picture_in_an_image() {
    let png = include_bytes!("../../../crates/app-service/tests/data/1.png");
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("card.img");
    let mut disk = vec![0u8; 64 * 512];
    disk[4096..4096 + png.len()].copy_from_slice(png);
    fs::write(&image, &disk).unwrap();
    let (image, out) = (image.to_str().unwrap(), dir.path().join("out"));
    let r = run(&["--json", "scan", image, "--carve"]);
    assert!(r.status.success(), "{r:?}");
    let list: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["state"], "carved");
    let r = run(&["scan", image, "--carve", "--save", out.to_str().unwrap()]);
    assert!(r.status.success(), "{r:?}");
    let saved = fs::read_dir(&out).unwrap().next().unwrap().unwrap().path();
    let saved = if saved.is_dir() {
        fs::read_dir(saved).unwrap().next().unwrap().unwrap().path()
    } else {
        saved
    };
    assert_eq!(fs::read(saved).unwrap(), png);
}

#[test]
fn errors_have_their_own_exit_code() {
    let r = run(&["scan", "Z:/does/not/exist.img"]);
    assert_eq!(r.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&r.stderr).starts_with("error: "));
    assert_eq!(run(&["scan"]).status.code(), Some(2));
}
