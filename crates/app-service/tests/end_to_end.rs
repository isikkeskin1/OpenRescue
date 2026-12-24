//! Drives the application layer the way the interface does, from opening a
//! source to files on disk.

#[path = "../../filesystem-engine/tests/common/mod.rs"]
#[allow(unused_imports)]
mod common;
#[path = "../../backup-engine/src/testkit.rs"]
#[allow(dead_code)]
mod testkit;

use app_service::storage::{self, ScanOptions, Target};
use app_service::{
    Ctx, Outcome, Preview, Query, Session, Sessions, backup, database, query::SortKey,
};
use common::{Volume, fat::FatVolume};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use testkit::{Fixture, PASSWORD};

const PNG1: &[u8] = include_bytes!("data/1.png");
const PNG2: &[u8] = include_bytes!("data/2.png");

fn session(o: Outcome) -> Arc<dyn Session> {
    o.session.expect("a session")
}

fn index(s: &dyn Session, name: &str) -> usize {
    let found: Vec<_> = (0..s.items().len())
        .filter(|&i| s.items()[i].name == name)
        .collect();
    assert_eq!(found.len(), 1, "{name}");
    found[0]
}

fn saved(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            if e.path().is_dir() {
                todo.push(e.path());
            } else {
                let name = e.file_name().into_string().unwrap();
                out.insert(name, fs::read(e.path()).unwrap());
            }
        }
    }
    out
}

/// A partitioned disk: one picture before the partition, one deleted in it.
fn disk() -> Vec<u8> {
    let mut v = FatVolume::new(16, 5000, 1);
    let gone = v.add(0, "holiday photo.png", PNG1);
    v.add(0, "kept.txt", b"still here");
    let mut kept = PNG1.to_vec();
    // Another picture: a comment chunk makes its bytes differ.
    let at = kept.len() - 12;
    kept.splice(at..at, *b"\0\0\0\x02tEXtk\0\x6a\x2a\x6c\xe0");
    v.add(0, "kept.png", &kept);
    v.delete(gone);
    let volume = v.image();
    let start = 128;
    let mut disk = vec![0u8; start * 512];
    disk[20 * 512..20 * 512 + PNG2.len()].copy_from_slice(PNG2);
    disk[446 + 4] = 6;
    disk[446 + 8..446 + 12].copy_from_slice(&(start as u32).to_le_bytes());
    let sectors = (volume.len() / 512) as u32;
    disk[446 + 12..446 + 16].copy_from_slice(&sectors.to_le_bytes());
    disk[510..512].copy_from_slice(&[0x55, 0xAA]);
    disk.extend(volume);
    disk
}

#[test]
fn a_disk_image_is_scanned_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    let content = disk();
    fs::write(&path, &content).unwrap();
    let target = Target::Image { path: path.clone() };
    let info = storage::inspect(&target).unwrap();
    assert_eq!(info.partitions.len(), 1);
    assert_eq!(info.partitions[0].index, 1);

    let options = ScanOptions {
        partition: None,
        undelete: true,
        carve: true,
        existing: true,
        lost: false,
    };
    let s = session(storage::scan(&target, options, &Ctx::default()).unwrap());
    // The deleted picture is found twice and must be listed once, by name.
    let pictures: Vec<_> = s
        .items()
        .iter()
        .filter(|i| i.category == "Photos")
        .collect();
    assert_eq!(pictures.len(), 3, "{pictures:?}");
    let gone = index(&*s, "holiday photo.png");
    assert_eq!(s.items()[gone].state, "deleted");
    assert!(matches!(
        s.preview(gone).unwrap(),
        Preview::Image {
            mime: "image/png",
            ..
        }
    ));
    assert!(matches!(
        s.preview(index(&*s, "kept.txt")).unwrap(),
        Preview::Text { text } if text == "still here"
    ));

    let out = dir.path().join("out");
    let all: Vec<usize> = (0..s.items().len()).collect();
    let r = s.export(&all, &out, &Ctx::default()).unwrap();
    assert_eq!(r.failed, []);
    let files = saved(&out);
    assert_eq!(files["holiday photo.png"], PNG1);
    assert!(files.values().any(|f| f == PNG2));
    assert_eq!(files["kept.txt"], b"still here");
    assert_eq!(fs::read(&path).unwrap(), content, "the image was changed");

    // A picture that was never deleted is not offered as a find.
    let only_lost = ScanOptions {
        existing: false,
        ..options
    };
    let s = session(storage::scan(&target, only_lost, &Ctx::default()).unwrap());
    let names: Vec<_> = s.items().iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names.len(), 2, "{names:?}");

    // Only the partition: the picture before it is out of reach.
    let part = ScanOptions {
        partition: Some(1),
        ..options
    };
    let s = session(storage::scan(&target, part, &Ctx::default()).unwrap());
    assert_eq!(
        s.items().iter().filter(|i| i.category == "Photos").count(),
        2
    );
}

const EVERYTHING: ScanOptions = ScanOptions {
    partition: None,
    undelete: true,
    carve: true,
    existing: true,
    lost: false,
};

#[test]
fn an_old_entry_does_not_hide_the_picture_now_at_its_place() {
    // The deleted entry is shorter than what lies there now.
    let mut v = FatVolume::new(16, 5000, 1);
    let old = v.add(0, "old note.txt", &PNG1[..100]);
    v.delete(old);
    let mut volume = v.image();
    let at = volume.windows(100).position(|w| w == &PNG1[..100]).unwrap();
    volume[at..at + PNG1.len()].copy_from_slice(PNG1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    fs::write(&path, volume).unwrap();
    let o = storage::scan(&Target::Image { path }, EVERYTHING, &Ctx::default()).unwrap();
    let s = session(o);
    let found = s.items().iter().find(|i| i.state == "carved").unwrap();
    assert_eq!(found.size, Some(PNG1.len() as u64));
}

#[test]
fn folders_are_kept_and_pictures_without_an_extension_are_shown() {
    let mut v = FatVolume::new(16, 5000, 1);
    let folder = v.mkdir(0, "Trip 1");
    // Longer than the start that decides what the file is.
    let mut big = PNG1.to_vec();
    big.resize(20_000, 0);
    v.add(folder, "picture", &big);
    v.add(0, "picture", PNG2);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    fs::write(&path, v.image()).unwrap();
    let names = ScanOptions {
        carve: false,
        ..EVERYTHING
    };
    let s = session(storage::scan(&Target::Image { path }, names, &Ctx::default()).unwrap());
    let inside = (0..s.items().len())
        .find(|&i| s.items()[i].size == Some(20_000))
        .unwrap();
    let Preview::Image { data, .. } = s.preview(inside).unwrap() else {
        panic!("a picture expected")
    };
    assert_eq!(data.len(), 20_000usize.div_ceil(3) * 4);
    let out = dir.path().join("out");
    let all: Vec<usize> = (0..s.items().len())
        .filter(|&i| s.items()[i].exportable && s.items()[i].name == "picture")
        .collect();
    let r = s.export(&all, &out, &Ctx::default()).unwrap();
    assert_eq!((r.failed, r.problems), (vec![], vec![]));
    assert_eq!(fs::read(out.join("Trip 1").join("picture")).unwrap(), big);
    assert_eq!(fs::read(out.join("picture")).unwrap(), PNG2);
}

#[test]
fn an_unreadable_partition_is_an_error_not_an_empty_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    // The boot sector is recognised, but the volume behind it is cut off.
    let mut content = disk();
    content.truncate(129 * 512);
    fs::write(&path, content).unwrap();
    let names = ScanOptions {
        carve: false,
        ..EVERYTHING
    };
    match storage::scan(&Target::Image { path }, names, &Ctx::default()) {
        Err(_) => {}
        Ok(o) => assert!(
            !(o.problems.is_empty() && o.warnings.is_empty()),
            "an empty result without a reason"
        ),
    }
}

#[test]
fn a_damaged_backup_file_is_not_called_fine() {
    let f = Fixture::encrypted();
    let (domain, path, _) = f
        .files
        .iter()
        .find(|(_, _, d)| d.len() > 32)
        .expect("a file with several blocks");
    let on_disk = f.on_disk(domain, path);
    let data = fs::read(&on_disk).unwrap();
    fs::write(&on_disk, &data[..data.len() - 16]).unwrap();
    let password = Some(backup::Password::new(PASSWORD.into()));
    let s = session(backup::open(&f.root, password, &Ctx::default()).unwrap());
    let all: Vec<usize> = (0..s.items().len()).collect();
    let out = f.parent().join("out");
    let r = s.export(&all, &out, &Ctx::default()).unwrap();
    assert_eq!(r.failed.len() + r.problems.len(), 1, "{r:?}");
}

#[test]
fn pages_of_a_view_match_a_fresh_query() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    fs::write(&path, disk()).unwrap();
    let s = session(storage::scan(&Target::Image { path }, EVERYTHING, &Ctx::default()).unwrap());
    let sessions = Sessions::default();
    let id = sessions.add(s.clone());
    let mut q = Query {
        search: String::new(),
        category: None,
        state: None,
        sort: SortKey::Size,
        desc: true,
        offset: 0,
        limit: 2,
    };
    let ids = |p: app_service::ResultPage| p.items.into_iter().map(|i| i.id).collect::<Vec<_>>();
    let first = ids(sessions.query(id, &q).unwrap());
    q.offset = 2;
    let second = ids(sessions.query(id, &q).unwrap());
    q.offset = 0;
    q.limit = 4;
    assert_eq!(
        ids(sessions.query(id, &q).unwrap()),
        [first, second].concat()
    );
    q.search = "holiday".into();
    assert_eq!(sessions.query(id, &q).unwrap().matched, 1);
    sessions.close(id);
    assert!(sessions.query(id, &q).is_err());
}

#[test]
fn a_drive_is_copied_and_never_over_itself() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    let content = disk();
    fs::write(&path, &content).unwrap();
    let target = Target::Image { path: path.clone() };
    assert!(storage::image(&target, &path, &Ctx::default()).is_err());
    assert_eq!(fs::read(&path).unwrap(), content);
    let copy = dir.path().join("copy.img");
    storage::image(&target, &copy, &Ctx::default()).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), content);
}

#[test]
fn an_encrypted_backup_is_opened_and_saved() {
    let f = Fixture::encrypted();
    let open = |p: Option<&str>| {
        let p = p.map(|p| backup::Password::new(p.into()));
        backup::open(&f.root, p, &Ctx::default())
    };
    assert_eq!(open(None).err().unwrap().code, "password_required");
    assert_eq!(open(Some("no")).err().unwrap().code, "wrong_password");
    let s = session(open(Some(PASSWORD)).unwrap());
    assert_eq!(s.items().len(), f.files.len());
    let note = index(&*s, "note.txt");
    assert!(matches!(s.preview(note).unwrap(), Preview::Text { .. }));

    let all: Vec<usize> = (0..s.items().len()).collect();
    // Nothing may be saved into the backup itself.
    let inside = f.root.join("out");
    let e = s.export(&all, &inside, &Ctx::default()).err().unwrap();
    assert_eq!(e.code, "destination");
    let out = f.parent().join("out");
    let r = s.export(&all, &out, &Ctx::default()).unwrap();
    assert_eq!(r.failed, []);
    let files = saved(&out);
    for (_, path, data) in &f.files {
        assert_eq!(&files[path.rsplit('/').next().unwrap()], data, "{path}");
    }
    assert_eq!(
        backup::verify(&*s, &Ctx::default()).unwrap().warnings,
        [""; 0]
    );
    fs::remove_file(f.on_disk("AppDomain-com.example.app", "Library/one")).unwrap();
    assert!(
        !backup::verify(&*s, &Ctx::default())
            .unwrap()
            .warnings
            .is_empty()
    );
}

#[test]
fn a_backup_without_its_index_still_gives_files() {
    let f = Fixture::plain();
    fs::remove_file(f.root.join("Manifest.db")).unwrap();
    let o = backup::open(&f.root, None, &Ctx::default()).unwrap();
    assert!(!o.warnings.is_empty());
    let s = session(o);
    let kind = backup::RecordKind::Messages;
    assert_eq!(
        backup::records(&*s, kind, &Ctx::default())
            .err()
            .unwrap()
            .code,
        "unsupported"
    );
    let out = f.parent().join("out");
    let photo = (0..s.items().len())
        .find(|&i| s.items()[i].category == "Photos")
        .unwrap();
    s.export(&[photo], &out, &Ctx::default()).unwrap();
    let files = saved(&out);
    assert!(
        f.files
            .iter()
            .any(|(_, _, d)| files.values().any(|x| x == d))
    );

    // Encrypted files are useless without the index, and that is said.
    let f = Fixture::encrypted();
    fs::remove_file(f.root.join("Manifest.db")).unwrap();
    let e = backup::open(&f.root, None, &Ctx::default()).err().unwrap();
    assert!(e.message.contains("cannot be decrypted"), "{e}");
}

#[test]
fn contacts_become_a_table() {
    let (db, _) = testkit::database(
        "CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY, First TEXT, Last TEXT, Organization TEXT);
         CREATE TABLE ABMultiValue (UID INTEGER PRIMARY KEY, record_id INTEGER, property INTEGER,
           identifier INTEGER, label INTEGER, value TEXT);
         CREATE TABLE ABMultiValueLabel (value TEXT);
         INSERT INTO ABPerson VALUES (1, 'Ada', 'Lovelace', NULL), (2, NULL, NULL, '=cmd()');
         INSERT INTO ABMultiValue VALUES (1, 1, 3, 0, NULL, '+90 555 000 00 00');",
        None,
    );
    let f = Fixture::build(
        None,
        &[("HomeDomain", "Library/AddressBook/AddressBook.sqlitedb", db)],
    );
    let s = session(backup::open(&f.root, None, &Ctx::default()).unwrap());
    let kind = backup::RecordKind::Contacts;
    let t = session(backup::records(&*s, kind, &Ctx::default()).unwrap());
    let ada = index(&*t, "Ada Lovelace");
    let Preview::Fields { fields } = t.preview(ada).unwrap() else {
        panic!("fields expected")
    };
    assert!(fields.contains(&("phone".into(), "+90 555 000 00 00".into())));
    let out = f.parent().join("out");
    t.export(&[0, 1], &out, &Ctx::default()).unwrap();
    let csv = String::from_utf8(saved(&out).remove("contacts.csv").unwrap()).unwrap();
    assert!(csv.contains("\"'=cmd()\""), "{csv}");
    let calls = backup::RecordKind::Calls;
    let e = backup::records(&*s, calls, &Ctx::default()).err().unwrap();
    assert!(e.message.contains("only in encrypted"));
}

#[test]
fn deleted_rows_are_found_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA secure_delete = OFF;
         CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT, stars INTEGER);",
    )
    .unwrap();
    for i in 0..40 {
        let body = format!("note number {i} with some text in it");
        db.execute("INSERT INTO notes (body, stars) VALUES (?1, ?2)", (body, i))
            .unwrap();
    }
    db.execute("DELETE FROM notes WHERE id = 20", []).unwrap();
    db.close().unwrap();
    let before = fs::read(&path).unwrap();
    let s = session(database::open(&path, &Ctx::default()).unwrap());
    let live = s.items().iter().filter(|i| i.state == "existing").count();
    let tables: std::collections::BTreeSet<_> = s.items().iter().map(|i| &i.category).collect();
    assert_eq!(live, 39, "{tables:?}");
    let gone: Vec<usize> = (0..s.items().len())
        .filter(|&i| s.items()[i].state != "existing")
        .collect();
    assert_eq!(gone.len(), 1);
    assert_eq!(
        s.items()[gone[0]].name,
        "note number 19 with some text in it"
    );
    let out = dir.path().join("out");
    s.export(&gone, &out, &Ctx::default()).unwrap();
    let csv = String::from_utf8(saved(&out).remove("notes.csv").unwrap()).unwrap();
    assert!(csv.contains("note number 19"), "{csv}");
    assert_eq!(fs::read(&path).unwrap(), before);
}

/// Messages deleted from the databases of both apps, one of them only recently
/// enough to be found in the write-ahead log.
#[test]
fn deleted_messages_are_told_from_live_and_changed_ones() {
    let sms = "PRAGMA secure_delete=OFF;
        CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
        INSERT INTO handle VALUES (1, '+15550100');
        CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT,
          attributedBody BLOB, handle_id INTEGER, is_from_me INTEGER, date INTEGER, is_read INTEGER);
        INSERT INTO message VALUES
          (1, 'guid-1', 'I am still here', NULL, 1, 0, 707521234000000000, 0),
          (2, 'guid-2', 'the door code is 4711', NULL, 1, 0, 707521235000000000, 0),
          (3, 'guid-3', 'and I stay as well', NULL, 1, 1, 707521236000000000, 0);";
    let change = "PRAGMA secure_delete=OFF;
        UPDATE message SET is_read = 1 WHERE ROWID = 1;
        DELETE FROM message WHERE ROWID = 2;";
    let (sms, sms_wal) = testkit::database(sms, Some(change));
    let chat = "PRAGMA secure_delete=OFF;
        CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZCONTACTJID TEXT, ZPARTNERNAME TEXT);
        INSERT INTO ZWACHATSESSION VALUES (1, '15550100@s.whatsapp.net', 'Ada');
        CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZISFROMME INTEGER,
          ZTEXT TEXT, ZMESSAGEDATE REAL, ZMESSAGETYPE INTEGER);
        INSERT INTO ZWAMESSAGE VALUES (1, 1, 0, 'kept in WhatsApp', 707521234.5, 0),
          (2, 1, 1, 'removed from WhatsApp', 707521235.5, 0), (3, 1, 0, 'kept too', 707521236.5, 0);
        DELETE FROM ZWAMESSAGE WHERE Z_PK = 2;";
    let whatsapp = "AppDomainGroup-group.net.whatsapp.WhatsApp.shared";
    let f = Fixture::build(
        None,
        &[
            ("HomeDomain", "Library/SMS/sms.db", sms),
            ("HomeDomain", "Library/SMS/sms.db-wal", sms_wal.unwrap()),
            (
                whatsapp,
                "ChatStorage.sqlite",
                testkit::database(chat, None).0,
            ),
        ],
    );
    let before = testkit::snapshot(&f.root);
    let s = session(backup::open(&f.root, None, &Ctx::default()).unwrap());
    let kind = backup::RecordKind::DeletedMessages;
    let o = backup::records(&*s, kind, &Ctx::default()).unwrap();
    assert!(o.warnings[0].contains("finding none is common"));
    let t = session(o);
    let found: Vec<_> = t
        .items()
        .iter()
        .map(|i| (i.category.as_str(), i.name.as_str(), i.state))
        .collect();
    assert_eq!(
        found,
        [
            ("Messages", "the door code is 4711", "deleted"),
            ("WhatsApp", "removed from WhatsApp", "deleted"),
        ]
    );
    let Preview::Fields { fields } = t.preview(0).unwrap() else {
        panic!("fields expected")
    };
    assert!(fields.contains(&("conversation".into(), "+15550100".into())));
    assert!(
        fields.contains(&("date".into(), "2023-06-03T21:40:35Z".into())),
        "{fields:?}"
    );
    assert_eq!(testkit::snapshot(&f.root), before);

    let kind = backup::RecordKind::Whatsapp;
    let t = session(backup::records(&*s, kind, &Ctx::default()).unwrap());
    assert_eq!(t.items().len(), 2);
    assert_eq!(t.items()[0].category, "Ada");

    let none = Fixture::plain();
    let s = session(backup::open(&none.root, None, &Ctx::default()).unwrap());
    let e = backup::records(&*s, kind, &Ctx::default()).err().unwrap();
    assert!(e.message.contains("does not contain WhatsApp"));
}

#[test]
fn files_of_a_lost_partition_are_all_listed() {
    let mut content = disk();
    // The second partition is on the disk but in no table.
    let mut lost = FatVolume::new(16, 5000, 1);
    lost.add(0, "thesis.txt", b"finished at last");
    let gone = lost.add(0, "draft.txt", b"an older version");
    lost.delete(gone);
    content.resize(content.len() + 64 * 512, 0);
    content.extend(lost.image());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk.img");
    fs::write(&path, &content).unwrap();
    let target = Target::Image { path };
    let look = |lost, partition| {
        let options = ScanOptions {
            carve: false,
            existing: false,
            lost,
            partition,
            ..EVERYTHING
        };
        let s = session(storage::scan(&target, options, &Ctx::default()).unwrap());
        let mut names: Vec<_> = s.items().iter().map(|i| i.name.clone()).collect();
        names.sort();
        (names, s)
    };
    assert_eq!(look(false, None).0, ["holiday photo.png"]);
    let (names, s) = look(true, None);
    // "kept.txt" belongs to the known partition and was not asked for.
    assert_eq!(names, ["draft.txt", "holiday photo.png", "thesis.txt"]);
    let out = dir.path().join("out");
    let all: Vec<usize> = (0..s.items().len()).collect();
    let r = s.export(&all, &out, &Ctx::default()).unwrap();
    assert_eq!((r.failed, r.problems), (vec![], vec![]));
    assert_eq!(saved(&out)["thesis.txt"], b"finished at last");
    assert_eq!(look(true, Some(1)).0, ["holiday photo.png"]);

    // Without any table, the only way in is the search.
    let bare = dir.path().join("bare.img");
    content[..512].fill(0);
    fs::write(&bare, &content).unwrap();
    let options = ScanOptions {
        carve: false,
        lost: true,
        ..EVERYTHING
    };
    let s =
        session(storage::scan(&Target::Image { path: bare }, options, &Ctx::default()).unwrap());
    index(&*s, "kept.txt");
    index(&*s, "thesis.txt");
}

#[test]
#[cfg(windows)]
fn nothing_is_saved_to_a_drive_on_the_disk_being_recovered() {
    let system = format!("{}\\", std::env::var("SystemDrive").unwrap());
    let letter = system.trim_end_matches('\\').to_string();
    let disks = storage::disks().unwrap();
    let Some(d) = disks.iter().find(|d| d.letters.contains(&letter)) else {
        return;
    };
    let sources = storage::source_volumes(&Target::Disk { number: d.number });
    let e = storage::check_saving(&sources, system.as_ref())
        .err()
        .unwrap();
    assert_eq!(e.code, "destination");
}
