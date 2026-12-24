//! End-to-end tests against synthetic backups. No real backup was used.

use crate::testkit::*;
use crate::*;
use rescue_core::{Confidence, Exporter, Integrity, Job, State};
use std::collections::HashSet;
use std::fs;
use std::ops::ControlFlow;
use std::path::Path;

fn open(f: &Fixture) -> Backup {
    Backup::open(&f.root, Some(PASSWORD), &Job::new()).unwrap()
}

fn id(f: &(String, String, Vec<u8>)) -> String {
    id_of(&f.0, &f.1)
}

/// Every file must come back byte for byte, both ways of reading it.
fn assert_ground_truth(f: &Fixture) {
    let out = tempfile::tempdir().unwrap();
    let to = Exporter::new(out.path(), std::slice::from_ref(&f.root)).unwrap();
    let b = open(f);
    let listed = b.files(&FileFilter::default()).unwrap();
    assert_eq!(listed.len(), f.files.len(), "the folder row is not a file");
    assert_eq!(b.file_count(), f.files.len() as u64);
    for file in &f.files {
        let row = listed.iter().find(|r| r.id == id(file)).unwrap();
        assert_eq!((&row.domain, &row.path), (&file.0, &file.1));
        assert_eq!(row.size, Some(file.2.len() as u64));
        assert_eq!(row.modified, Some(MODIFIED));
        assert!(row.present_on_disk);
        assert_eq!(row.encrypted, b.is_encrypted());

        let (data, p) = b.read_file(&row.id, &Job::new()).unwrap();
        assert!(data == file.2, "{} differs", file.1);
        assert_eq!(p.integrity, Integrity::Unchecked);
        assert!(p.confidence >= Confidence::Medium);
        assert_eq!(p.state, State::BackupCopy);
        assert_eq!(p.source, format!("iOS backup of {NAME}"));

        let job = Job::new();
        let (done, q) = b.extract(&row.id, &to, &job).unwrap();
        assert!(fs::read(&done.path).unwrap() == file.2);
        assert_eq!(
            done.path.file_name().unwrap(),
            file.1.rsplit('/').next().unwrap()
        );
        assert_eq!(q, p);
        assert_eq!(job.progress().total, Some(file.2.len() as u64));
        assert_eq!(job.progress().done, file.2.len() as u64);
    }
    let r = b.verify(&Job::new()).unwrap();
    assert_eq!(r.files_listed, f.files.len() as u64);
    let bad = [
        r.missing_count,
        r.size_mismatch_count,
        r.orphan_count,
        r.invalid_rows,
        r.inconsistent_ids,
    ];
    assert_eq!(bad, [0; 5]);
}

#[test]
fn plain_backup_round_trip() {
    assert_ground_truth(&Fixture::plain());
}

#[test]
fn encrypted_backup_round_trip() {
    assert_ground_truth(&Fixture::encrypted());
}

#[test]
fn single_stage_keybag_from_before_ios_10_2() {
    let bag = BagSpec {
        two_stage: false,
        ..BagSpec::default()
    };
    assert_ground_truth(&Fixture::build(Some(&bag), &sample_files()));
}

#[test]
fn password_errors_are_distinct() {
    let f = Fixture::encrypted();
    let open = |p| Backup::open(&f.root, p, &Job::new()).unwrap_err();
    assert!(matches!(open(None), BackupError::PasswordRequired));
    assert!(matches!(open(Some("")), BackupError::PasswordRequired));
    assert!(matches!(open(Some("nope")), BackupError::WrongPassword));
    // A password for a backup that needs none is ignored.
    let plain = Fixture::plain();
    assert!(
        !super::Backup::open(&plain.root, Some("x"), &Job::new())
            .unwrap()
            .is_encrypted()
    );
}

#[test]
fn opening_reports_progress_and_can_be_cancelled() {
    let f = Fixture::encrypted();
    let job = Job::new();
    Backup::open(&f.root, Some(PASSWORD), &job).unwrap();
    assert_eq!(job.progress().total, Some(50 + 2 * 20));
    assert_eq!(job.progress().done, 90);
    job.cancel();
    let e = Backup::open(&f.root, Some(PASSWORD), &job).unwrap_err();
    assert!(e.is_cancelled());
}

#[test]
fn nothing_secret_is_printed() {
    let f = Fixture::encrypted();
    let b = open(&f);
    let text = format!("{b:?} {:?}", b.info());
    assert!(!text.contains(PASSWORD) && !text.contains("SECRET"));
}

#[test]
fn the_backup_folder_is_never_changed() {
    let (db, wal) = database(
        MESSAGES,
        Some("INSERT INTO message(guid, text) VALUES ('new','new')"),
    );
    for bag in [None, Some(&BagSpec::default())] {
        let mut files = sample_files();
        files.push(("HomeDomain", "Library/SMS/sms.db", db.clone()));
        files.push(("HomeDomain", "Library/SMS/sms.db-wal", wal.clone().unwrap()));
        let f = Fixture::build(bag, &files);
        if bag.is_none() {
            // In WAL mode even a read-only open creates files next to it.
            let db = rusqlite::Connection::open(f.root.join("Manifest.db")).unwrap();
            db.execute_batch("PRAGMA journal_mode=WAL").unwrap();
            db.close().unwrap();
        }
        let before = snapshot(f.parent());
        let job = Job::new();
        assert_eq!(discover_in(&[f.parent().to_path_buf()]).len(), 1);
        let b = open(&f);
        b.verify(&job).unwrap();
        b.messages(&job).unwrap();
        for file in b.files(&FileFilter::default()).unwrap() {
            b.read_file(&file.id, &job).unwrap();
        }
        reconstruct(&f.root, &job).unwrap();
        drop(b);
        assert_eq!(snapshot(f.parent()), before);
    }
}

#[test]
fn the_decrypted_index_is_removed_on_drop() {
    let f = Fixture::encrypted();
    let b = open(&f);
    let path = b.index_path().to_path_buf();
    assert!(fs::read(&path).unwrap().starts_with(b"SQLite format 3\0"));
    drop(b);
    assert!(!path.exists() && !path.parent().unwrap().exists());
}

#[test]
fn paging_and_filters() {
    let f = Fixture::plain();
    let b = open(&f);
    let all = b.files(&FileFilter::default()).unwrap();
    let mut paged = Vec::new();
    let mut page = FileFilter {
        limit: Some(2),
        ..FileFilter::default()
    };
    loop {
        let got = b.files(&page).unwrap();
        assert!(got.len() <= 2);
        let Some(last) = got.last() else { break };
        page.after = Some(last.id.clone());
        paged.extend(got);
    }
    assert_eq!(paged, all);
    let count = |filter: FileFilter| b.files(&filter).unwrap().len();
    assert_eq!(
        count(FileFilter {
            category: Some(Category::Photos),
            ..Default::default()
        }),
        2
    );
    assert_eq!(
        count(FileFilter {
            domain: Some("HomeDomain".into()),
            ..Default::default()
        }),
        1
    );
    assert_eq!(
        count(FileFilter {
            path_contains: Some("img_0002".into()),
            ..Default::default()
        }),
        1
    );
    let bad = FileFilter {
        after: Some("' OR 1=1".into()),
        ..Default::default()
    };
    assert!(matches!(b.files(&bad), Err(BackupError::InvalidId)));
    // The callback may use the backup it is listing.
    b.for_each_file(&FileFilter::default(), &Job::new(), |x| {
        b.read_file(&x.id, &Job::new()).unwrap();
        ControlFlow::Break(())
    })
    .unwrap();
}

#[test]
fn verify_finds_missing_changed_and_orphaned_files() {
    for bag in [None, Some(&BagSpec::default())] {
        let f = Fixture::build(bag, &sample_files());
        let (gone, cut) = (&f.files[1], &f.files[0]);
        fs::remove_file(f.on_disk(&gone.0, &gone.1)).unwrap();
        let path = f.on_disk(&cut.0, &cut.1);
        let data = fs::read(&path).unwrap();
        fs::write(&path, &data[..1_000_000]).unwrap();
        let orphan = "ab".repeat(20);
        fs::create_dir_all(f.root.join("ab")).unwrap();
        fs::write(f.root.join("ab").join(&orphan), b"left over").unwrap();

        let b = open(&f);
        let r = b.verify(&Job::new()).unwrap();
        assert_eq!((r.missing_count, &r.missing[0].id), (1, &id(gone)));
        assert_eq!(
            (r.size_mismatch_count, &r.size_mismatches[0].id),
            (1, &id(cut))
        );
        assert_eq!((r.orphan_count, &r.orphans[0].id), (1, &orphan));

        let listed = b.files(&FileFilter::default()).unwrap();
        assert!(
            !listed
                .iter()
                .find(|x| x.id == id(gone))
                .unwrap()
                .present_on_disk
        );
        assert!(matches!(
            b.read_file(&id(gone), &Job::new()),
            Err(BackupError::MissingOnDisk)
        ));

        // What is left is still exported, and is called partial.
        let out = tempfile::tempdir().unwrap();
        let to = Exporter::new(out.path(), &[]).unwrap();
        let (done, p) = b.extract(&id(cut), &to, &Job::new()).unwrap();
        assert_eq!(
            (p.integrity, p.confidence),
            (Integrity::Partial, Confidence::Low)
        );
        assert!(fs::read(done.path).unwrap() == cut.2[..1_000_000]);
    }
}

#[test]
fn block_aligned_data_without_padding_is_accepted() {
    // Descriptions of the format disagree about padding, so both must work.
    // This content ends in a byte that alone looks like valid padding.
    let content = [vec![9; 31], vec![1]].concat();
    let f = Fixture::build(Some(&BagSpec::default()), &[("D", "p", content.clone())]);
    let path = f.on_disk("D", "p");
    let raw = fs::read(&path).unwrap();
    assert_eq!(raw.len(), 48);
    fs::write(&path, &raw[..32]).unwrap();
    let (data, p) = open(&f).read_file(&id_of("D", "p"), &Job::new()).unwrap();
    assert_eq!(data, content);
    assert_eq!(p.integrity, Integrity::Unchecked);
}

#[test]
fn hostile_ids_and_paths_stay_inside_the_backup_and_destination() {
    let f = Fixture::plain();
    fs::write(f.parent().join("secret"), b"outside").unwrap();
    let evil = "../".repeat(12) + "aaaa";
    assert_eq!(evil.len(), 40);
    let real = id_of("Evil", "x");
    fs::create_dir_all(f.root.join(&real[..2])).unwrap();
    fs::write(f.root.join(&real[..2]).join(&real), b"payload").unwrap();
    f.sql(&format!(
        "INSERT INTO Files VALUES ('{evil}', 'D', 'p', 1, NULL);
         INSERT INTO Files VALUES ('../secret', 'D', 'p', 1, x'00');
         INSERT INTO Files VALUES (NULL, 'D', 'p', 1, NULL);
         INSERT INTO Files VALUES (x'ff00', NULL, NULL, 1, 'text');
         INSERT INTO Files VALUES ('{real}', 'Evil', '../../..\\..\\Startup\\run.bat', 1, 'junk');"
    ));
    let b = open(&f);
    let mut ids = HashSet::new();
    let s = b
        .for_each_file(&FileFilter::default(), &Job::new(), |x| {
            assert!(x.id.len() == 40 && x.id.bytes().all(|c| c.is_ascii_hexdigit()));
            ids.insert(x.id);
            ControlFlow::Continue(())
        })
        .unwrap();
    // A NULL id is not greater than anything, so SQL already leaves it out.
    assert_eq!(s.invalid_rows, 3);
    assert_eq!(ids.len(), f.files.len() + 1);
    for bad in [evil.as_str(), "../secret", ""] {
        assert!(matches!(
            b.read_file(bad, &Job::new()),
            Err(BackupError::InvalidId)
        ));
    }
    let out = tempfile::tempdir().unwrap();
    let to = Exporter::new(out.path().join("deep/er"), &[]).unwrap();
    let (done, p) = b.extract(&real, &to, &Job::new()).unwrap();
    let dest = out.path().join("deep/er").canonicalize().unwrap();
    assert_eq!(done.path.parent().unwrap(), dest);
    assert_eq!(p.confidence, Confidence::Medium, "its record is unreadable");
    assert_eq!(b.verify(&Job::new()).unwrap().inconsistent_ids, 1);
}

#[test]
fn links_out_of_the_backup_are_not_followed() {
    let f = Fixture::plain();
    let victim = &f.files[2];
    let name = id(victim);
    let outside = f.parent().join("outside");
    let shard = f.root.join(&name[..2]);
    fs::rename(&shard, &outside).unwrap();
    link_dir(&outside, &shard);
    assert!(shard.join(&name).is_file(), "the link itself works");
    let b = open(&f);
    assert!(matches!(
        b.read_file(&name, &Job::new()),
        Err(BackupError::MissingOnDisk)
    ));
    assert_eq!(b.verify(&Job::new()).unwrap().missing_count, 1);
    assert!(
        reconstruct(&f.root, &Job::new())
            .unwrap()
            .files
            .iter()
            .all(|x| x.id != name)
    );
}

#[test]
fn files_below_snapshot_are_found() {
    let f = Fixture::plain();
    let file = &f.files[2];
    let name = id(file);
    fs::create_dir(f.root.join("Snapshot")).unwrap();
    fs::rename(
        f.root.join(&name[..2]),
        f.root.join("Snapshot").join(&name[..2]),
    )
    .unwrap();
    let b = open(&f);
    assert_eq!(b.read_file(&name, &Job::new()).unwrap().0, file.2);
    assert_eq!(b.verify(&Job::new()).unwrap().missing_count, 0);
}

#[test]
fn discovery_describes_without_identifiers() {
    let f = Fixture::encrypted();
    write_backup(&f.parent().join("second"), None, &sample_files());
    fs::create_dir(f.parent().join("unrelated")).unwrap();
    // The same backup given twice is listed once.
    let found = discover_in(&[f.parent().to_path_buf(), f.root.clone()]);
    assert_eq!(found.len(), 2);
    let info = found.iter().find(|i| i.path == f.root).unwrap();
    assert_eq!(info.device_name.as_deref(), Some(NAME));
    assert_eq!(info.product_type.as_deref(), Some("iPhone15,2"));
    assert_eq!(info.ios_version.as_deref(), Some("17.5"));
    assert_eq!(info.last_backup, Some(1_750_000_000));
    assert_eq!((info.encrypted, info.complete), (Some(true), Some(true)));
    assert_eq!(info.problems, Vec::<String>::new());
    assert!(!serde_json::to_string(&found).unwrap().contains("SECRET"));
}

#[test]
fn discovery_survives_missing_and_truncated_files() {
    let f = Fixture::plain();
    let info = fs::read(f.root.join("Info.plist")).unwrap();
    fs::write(f.root.join("Info.plist"), &info[..info.len() / 2]).unwrap();
    let status = fs::read(f.root.join("Status.plist")).unwrap();
    fs::write(f.root.join("Status.plist"), &status[..status.len() / 2]).unwrap();
    let found = discover_in(std::slice::from_ref(&f.root));
    assert_eq!(found[0].problems.len(), 2, "{:?}", found[0].problems);
    assert_eq!(found[0].complete, None);
    // Taken from Manifest.plist instead.
    assert_eq!(found[0].device_name.as_deref(), Some(NAME));

    for name in ["Info.plist", "Status.plist", "Manifest.plist"] {
        fs::remove_file(f.root.join(name)).unwrap();
    }
    let found = discover_in(std::slice::from_ref(&f.root));
    assert_eq!((found[0].problems.len(), found[0].encrypted), (3, None));
    // The index alone is enough for an unencrypted backup.
    assert_ground_truth_without_name(&f);

    fs::remove_file(f.root.join("Manifest.db")).unwrap();
    let found = discover_in(&[f.parent().to_path_buf()]);
    assert_eq!(found.len(), 1, "recognised by its files alone");
    assert_eq!(found[0].problems.len(), 4);
}

fn assert_ground_truth_without_name(f: &Fixture) {
    let b = open(f);
    for file in &f.files {
        assert!(b.read_file(&id(file), &Job::new()).unwrap().0 == file.2);
    }
}

#[test]
fn unfinished_backup_is_reported() {
    let f = Fixture::plain();
    let path = f.root.join("Status.plist");
    let mut d = plist::Value::from_file(&path)
        .unwrap()
        .into_dictionary()
        .unwrap();
    d.insert(
        "SnapshotState".into(),
        plist::Value::String("uploading".into()),
    );
    plist::Value::Dictionary(d).to_file_binary(&path).unwrap();
    let info = discover_in(std::slice::from_ref(&f.root)).remove(0);
    assert_eq!((info.complete, info.problems.len()), (Some(false), 1));
}

#[test]
fn damaged_encrypted_parts_give_damaged_not_wrong_password() {
    let damaged = |f: &Fixture| {
        let r = Backup::open(&f.root, Some(PASSWORD), &Job::new());
        assert!(matches!(r, Err(BackupError::Damaged(_))), "{r:?}");
    };
    let f = Fixture::encrypted();
    fs::remove_file(f.root.join("Manifest.plist")).unwrap();
    damaged(&f);
    let f = Fixture::encrypted();
    let index = f.root.join("Manifest.db");
    let mut raw = fs::read(&index).unwrap();
    raw[0] ^= 1;
    fs::write(&index, &raw).unwrap();
    damaged(&f);
    fs::write(&index, &raw[..8]).unwrap();
    damaged(&f);
    fs::remove_file(&index).unwrap();
    damaged(&f);
    let empty = tempfile::tempdir().unwrap();
    let r = Backup::open(empty.path(), None, &Job::new());
    assert!(matches!(r, Err(BackupError::NotABackup)));
}

#[test]
fn a_view_cannot_stand_in_for_the_index() {
    let f = Fixture::plain();
    f.sql(
        "DROP TABLE Files; CREATE VIEW Files AS
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n)
         SELECT i AS fileID, 'd' AS domain, 'p' AS relativePath, 1 AS flags, NULL AS file FROM n;",
    );
    let r = Backup::open(&f.root, None, &Job::new());
    assert!(matches!(r, Err(BackupError::Damaged(_))));
}

#[test]
fn corrupted_index_never_panics() {
    let f = Fixture::plain();
    let path = f.root.join("Manifest.db");
    let good = fs::read(&path).unwrap();
    for seed in 0..60usize {
        let mut raw = good.clone();
        for k in 0..20 {
            let h = seeded(&format!("{seed} {k}"));
            let at = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize % raw.len();
            raw[at] = h[4];
        }
        if seed % 3 == 0 {
            raw.truncate(raw.len() * (seed + 1) / 61);
        }
        fs::write(&path, raw).unwrap();
        if let Ok(b) = Backup::open(&f.root, None, &Job::new()) {
            let _ = b.verify(&Job::new());
        }
    }
}

#[test]
fn reconstruct_lists_content_without_inventing_names() {
    let mut files = sample_files();
    let (db, _) = database(MESSAGES, None);
    files.push(("HomeDomain", "Library/SMS/sms.db", db.clone()));
    let f = Fixture::build(None, &files);
    fs::write(f.root.join("Manifest.db"), b"ruined").unwrap();
    assert!(Backup::open(&f.root, None, &Job::new()).is_err());
    let r = reconstruct(&f.root, &Job::new()).unwrap();
    assert_eq!(r.files.len(), files.len());
    assert!(!r.encrypted);
    assert!(r.notes[0].contains("lost"));
    let find = |id: String| r.files.iter().find(|x| x.id == id).unwrap();
    let photo = find(id(&f.files[0]));
    assert_eq!(photo.kind, Some(FileKind::Jpeg));
    assert_eq!(photo.category, Category::Photos);
    assert_eq!(photo.known, None);
    // This one is named because its id is the hash of its known place.
    let sms = find(id_of("HomeDomain", "Library/SMS/sms.db"));
    assert_eq!(sms.known.as_ref().unwrap().path, "Library/SMS/sms.db");
    assert_eq!(sms.category, Category::Messages);

    let out = tempfile::tempdir().unwrap();
    let to = Exporter::new(out.path(), &[]).unwrap();
    let (done, p) = extract_unnamed(&f.root, &photo.id, &to, &Job::new()).unwrap();
    assert!(fs::read(&done.path).unwrap() == f.files[0].2);
    assert_eq!(
        done.path.file_name().unwrap().to_str(),
        Some(&*format!("{}.jpg", photo.id))
    );
    assert_eq!(p.original_path, None);
    assert!(p.notes[0].contains("lost"));
    assert!(extract_unnamed(&f.root, "../x", &to, &Job::new()).is_err());
}

#[test]
fn reconstruct_says_when_encryption_makes_it_pointless() {
    let f = Fixture::encrypted();
    let r = reconstruct(&f.root, &Job::new()).unwrap();
    assert!(r.encrypted);
    assert!(r.notes.iter().any(|n| n.contains("cannot be decrypted")));
    let out = tempfile::tempdir().unwrap();
    let to = Exporter::new(out.path(), &[]).unwrap();
    let e = extract_unnamed(&f.root, &r.files[0].id, &to, &Job::new());
    assert!(matches!(e, Err(BackupError::Unsupported(_))));
}

const MESSAGES: &str = "
CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT, text TEXT,
  attributedBody BLOB, handle_id INTEGER, is_from_me INTEGER, service TEXT, date INTEGER);
CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT, service TEXT);
CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, chat_identifier TEXT, display_name TEXT);
CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
CREATE TABLE chat_recoverable_message_join (chat_id INTEGER, message_id INTEGER);
CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, filename TEXT, transfer_name TEXT,
  mime_type TEXT, total_bytes INTEGER);
CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
INSERT INTO handle VALUES (7, '+15550100', 'SMS');
INSERT INTO chat VALUES (3, 'SMS;-;+15550100', '+15550100', '');
INSERT INTO chat_handle_join VALUES (3, 7);
INSERT INTO message VALUES (1, 'a', 'hello', NULL, 7, 0, 'SMS', 707521234000000000);
INSERT INTO message VALUES (2, 'b', NULL, NULL, 0, 1, 'SMS', 707521234);
INSERT INTO message VALUES (3, 'c', NULL, x'0102', 7, 0, 'SMS', 0);
INSERT INTO chat_message_join VALUES (3, 1), (3, 2);
INSERT INTO chat_recoverable_message_join VALUES (3, 3);
INSERT INTO attachment VALUES (5, '~/Library/SMS/Attachments/ab/11/G/IMG.HEIC', 'IMG.HEIC',
  'image/heic', 4);
INSERT INTO message_attachment_join VALUES (2, 5);";

#[test]
fn messages_with_write_ahead_log_and_attachment() {
    let body: String = typedstream("from the blob")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let newest = format!("INSERT INTO message VALUES (4, 'd', NULL, x'{body}', 7, 0, 'SMS', NULL)");
    let (db, wal) = database(MESSAGES, Some(&newest));
    let attachment = "Library/SMS/Attachments/ab/11/G/IMG.HEIC";
    for bag in [None, Some(&BagSpec::default())] {
        let f = Fixture::build(
            bag,
            &[
                ("HomeDomain", "Library/SMS/sms.db", db.clone()),
                ("HomeDomain", "Library/SMS/sms.db-wal", wal.clone().unwrap()),
                ("MediaDomain", attachment, b"heic".to_vec()),
            ],
        );
        let b = open(&f);
        let m = b.messages(&Job::new()).unwrap();
        assert_eq!(m.chats[0].participants, ["+15550100"]);
        let texts: Vec<_> = m.messages.iter().map(|m| m.text.as_deref()).collect();
        assert_eq!(texts, [Some("hello"), None, None, Some("from the blob")]);
        let sources: Vec<_> = m.messages.iter().map(|m| m.text_source).collect();
        use TextSource as T;
        assert_eq!(
            sources,
            [T::Column, T::None, T::Unreadable, T::AttributedBody]
        );
        assert_eq!(m.warnings.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.messages[0].date, Some(1_685_828_434));
        assert_eq!(m.messages[0].date, m.messages[1].date);
        assert_eq!(m.messages[2].date, None);
        assert_eq!(m.messages[0].handle.as_deref(), Some("+15550100"));
        assert!(m.messages[1].from_me && m.messages[2].recently_deleted);
        let a = &m.messages[1].attachments[0];
        let (data, _) = b
            .read_file(a.backup_id.as_ref().unwrap(), &Job::new())
            .unwrap();
        assert_eq!(data, b"heic");
    }
}

#[test]
fn a_file_without_its_key_is_an_error_and_not_ciphertext() {
    for lost in [&["EncryptionKey"][..], &["EncryptionKey", "Size"]] {
        let f = Fixture::encrypted();
        let file = &f.files[2];
        f.edit_encrypted_index(|db| {
            let mut blob: Vec<u8> = db
                .query_row(
                    "SELECT file FROM Files WHERE fileID = ?1",
                    [id(file)],
                    |r| r.get(0),
                )
                .unwrap();
            for name in lost {
                let at = blob
                    .windows(name.len())
                    .position(|w| w == name.as_bytes())
                    .unwrap();
                blob[at] = b'x';
            }
            db.execute(
                "UPDATE Files SET file = ?1 WHERE fileID = ?2",
                (blob, id(file)),
            )
            .unwrap();
        });
        let b = open(&f);
        let out = tempfile::tempdir().unwrap();
        let to = Exporter::new(out.path(), &[]).unwrap();
        for e in [
            b.read_file(&id(file), &Job::new()).unwrap_err(),
            b.extract(&id(file), &to, &Job::new()).unwrap_err(),
        ] {
            assert!(matches!(e, BackupError::Damaged(_)));
            assert!(e.to_string().contains("key of this file is missing"), "{e}");
        }
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
        // The file on disk is fine, so its size is not what is wrong.
        assert_eq!(b.verify(&Job::new()).unwrap().size_mismatch_count, 0);
        assert!(
            b.files(&FileFilter::default())
                .unwrap()
                .iter()
                .all(|x| x.encrypted)
        );
        assert_eq!(
            b.read_file(&id(&f.files[0]), &Job::new()).unwrap().0,
            f.files[0].2
        );
    }
}

/// Without limits this 1 MB database needed 477 MB for 500 messages.
#[test]
fn one_long_address_is_not_repeated_for_every_message() {
    let m = parsed(
        "CREATE TABLE handle (id TEXT);
         INSERT INTO handle VALUES (printf('%.*c', 1000000, 'x')), ('+15550100');
         CREATE TABLE message (text TEXT, handle_id INTEGER);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
         INSERT INTO message SELECT 'hi', 1 + i % 2 FROM n;",
        parse_messages,
    )
    .unwrap();
    assert_eq!(m.messages.len(), 500);
    assert!(m.messages.iter().all(|m| m.text.as_deref() == Some("hi")));
    let handles: HashSet<_> = m.messages.iter().map(|m| m.handle.as_deref()).collect();
    assert_eq!(handles, HashSet::from([None, Some("+15550100")]));
    assert!(m.warnings[0].contains("left out"), "{:?}", m.warnings);
}

fn parsed<T>(sql: &str, read: impl Fn(&Path, &Job) -> Result<T>) -> Result<T> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    fs::write(&path, database(sql, None).0).unwrap();
    read(&path, &Job::new())
}

#[test]
fn old_and_foreign_schemas_are_tolerated() {
    let m = parsed(
        "CREATE TABLE message (ROWID INTEGER PRIMARY KEY, text TEXT);
         INSERT INTO message VALUES (9, 'only text');",
        parse_messages,
    )
    .unwrap();
    assert_eq!(m.messages[0].text.as_deref(), Some("only text"));
    assert_eq!((m.messages[0].date_raw, m.messages[0].chat), (None, None));
    for r in [
        parsed("CREATE TABLE x (y)", parse_messages).is_err(),
        parsed("CREATE TABLE x (y)", parse_contacts).is_err(),
        parsed("CREATE TABLE x (y)", parse_calls).is_err(),
        parsed("CREATE TABLE x (y)", parse_notes).is_err(),
    ] {
        assert!(r);
    }
}

#[test]
fn contacts() {
    let c = parsed(
        "CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY, First TEXT, Last TEXT,
           CreationDate INTEGER);
         CREATE TABLE ABMultiValue (UID INTEGER PRIMARY KEY, record_id INTEGER, property INTEGER,
           identifier INTEGER, label INTEGER, value TEXT);
         CREATE TABLE ABMultiValueLabel (value TEXT);
         CREATE TABLE ABMultiValueEntry (parent_id INTEGER, key INTEGER, value TEXT);
         CREATE TABLE ABMultiValueEntryKey (value TEXT);
         INSERT INTO ABPerson VALUES (1, 'Ada', 'Örnek', 707521234), (2, NULL, NULL, NULL);
         INSERT INTO ABMultiValueLabel VALUES ('_$!<Home>!$_');
         INSERT INTO ABMultiValueEntryKey VALUES ('Street'), ('City');
         INSERT INTO ABMultiValue VALUES (10, 1, 3, 0, 1, '+15550100'),
           (11, 1, 4, 0, NULL, 'ada@example.com'), (12, 1, 5, 0, 1, NULL);
         INSERT INTO ABMultiValueEntry VALUES (12, 1, '1 Main St'), (12, 2, 'Town');",
        parse_contacts,
    )
    .unwrap();
    assert_eq!(c.items.len(), 2);
    let ada = &c.items[0];
    assert_eq!(ada.last.as_deref(), Some("Örnek"));
    assert_eq!(ada.created, Some(1_685_828_434));
    let kinds: Vec<_> = ada.values.iter().map(|v| v.kind).collect();
    use ContactValueKind::*;
    assert_eq!(kinds, [Phone, Email, Address]);
    assert_eq!(ada.values[0].label.as_deref(), Some("_$!<Home>!$_"));
    assert_eq!(ada.values[2].parts[1], ("City".into(), "Town".into()));
}

#[test]
fn calls() {
    let c = parsed(
        "CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, ZADDRESS BLOB, ZDATE REAL,
           ZDURATION REAL, ZORIGINATED INTEGER, ZANSWERED INTEGER);
         INSERT INTO ZCALLRECORD VALUES (1, CAST('+15550100' AS BLOB), 707521234.5, 61.5, 1, 0);",
        parse_calls,
    )
    .unwrap();
    let call = &c.items[0];
    assert_eq!(call.address.as_deref(), Some("+15550100"));
    assert_eq!(call.date, Some(1_685_828_434));
    assert_eq!((call.outgoing, call.answered), (Some(true), Some(false)));
    assert_eq!(call.duration_seconds, Some(61.5));
}

#[test]
fn notes() {
    use std::io::Write;
    let nested = |field: u8, body: &[u8]| [&[field << 3 | 2, body.len() as u8], body].concat();
    let body = nested(
        2,
        &[
            vec![0x10, 1],
            nested(3, &nested(2, "Groceries\nçay".as_bytes())),
        ]
        .concat(),
    );
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&body).unwrap();
    let hex: String = gz
        .finish()
        .unwrap()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let n = parsed(
        &format!(
            "CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, ZTITLE TEXT,
               ZTITLE1 TEXT, ZNOTEDATA INTEGER, ZMODIFICATIONDATE1 REAL,
               ZISPASSWORDPROTECTED INTEGER);
             CREATE TABLE ZICNOTEDATA (Z_PK INTEGER PRIMARY KEY, ZDATA BLOB);
             INSERT INTO ZICCLOUDSYNCINGOBJECT VALUES (1, NULL, 'Groceries', 1, 707521234, 0),
               (2, NULL, 'Locked', 2, 707521234, 1), (3, 'a folder', NULL, NULL, NULL, NULL),
               (4, NULL, 'Broken', 4, NULL, 0);
             INSERT INTO ZICNOTEDATA VALUES (1, x'{hex}'), (2, x'00ff'), (4, x'1f8b00');"
        ),
        parse_notes,
    )
    .unwrap();
    assert_eq!(n.items.len(), 3);
    assert_eq!(n.items[0].title.as_deref(), Some("Groceries"));
    assert_eq!(n.items[0].text.as_deref(), Some("Groceries\nçay"));
    assert_eq!(n.items[0].modified, Some(1_685_828_434));
    assert!(n.items[1].locked && n.items[1].text.is_none());
    assert_eq!(
        n.warnings.len(),
        1,
        "one note is broken, the locked one is not"
    );
}

/// Without limits 15 notes of 32 MB each needed 489 MB.
#[test]
fn compressed_notes_share_a_budget() {
    use std::io::Write;
    fn put(field: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![field << 3 | 2];
        let mut n = body.len();
        while n > 127 {
            out.push(n as u8 | 128);
            n >>= 7;
        }
        out.push(n as u8);
        out.extend(body);
        out
    }
    let zipped = |len: usize| {
        let body = put(2, &put(3, &put(2, &vec![b'x'; len])));
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&body).unwrap();
        gz.finish().unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE ZICCLOUDSYNCINGOBJECT (ZNOTEDATA INTEGER, ZTITLE1 TEXT);
         CREATE TABLE ZICNOTEDATA (ZDATA BLOB);",
    )
    .unwrap();
    let (large, bomb) = (zipped(15_000_000), zipped(32_000_000));
    // Four large notes fit, two do not, one is a bomb, and a short one still fits.
    for data in [
        &large,
        &large,
        &large,
        &large,
        &large,
        &large,
        &bomb,
        &zipped(5),
    ] {
        db.execute("INSERT INTO ZICNOTEDATA VALUES (?1)", [data])
            .unwrap();
        let sql = "INSERT INTO ZICCLOUDSYNCINGOBJECT VALUES (last_insert_rowid(), 'title')";
        db.execute(sql, []).unwrap();
    }
    db.close().unwrap();
    let n = parse_notes(&path, &Job::new()).unwrap();
    let lengths: Vec<_> = n
        .items
        .iter()
        .map(|n| n.text.as_ref().map(String::len))
        .collect();
    let l = Some(15_000_000);
    assert_eq!(lengths, [l, l, l, l, None, None, None, Some(5)]);
    assert!(n.items.iter().all(|n| n.title.is_some()));
    assert!(
        n.warnings[0].starts_with("2 texts were left out"),
        "{:?}",
        n.warnings
    );
    assert!(
        n.warnings[1].contains("1 notes could not be read"),
        "{:?}",
        n.warnings
    );
}

/// Writes an encrypted fixture to `BACKUP_FIXTURE_OUT` so that an unrelated
/// program can be checked against it.
#[test]
#[ignore = "writes a fixture for comparison with other software"]
fn export_fixture() {
    let out = std::env::var_os("BACKUP_FIXTURE_OUT").expect("BACKUP_FIXTURE_OUT is set");
    write_backup(Path::new(&out), Some(&BagSpec::default()), &sample_files());
}

#[test]
#[ignore = "takes long; run with --release for timings"]
fn half_a_million_entries() {
    let f = Fixture::build(None, &[]);
    let mut db = rusqlite::Connection::open(f.root.join("Manifest.db")).unwrap();
    let tx = db.transaction().unwrap();
    {
        let mut add = tx
            .prepare("INSERT INTO Files VALUES (?1, ?2, ?3, 1, ?4)")
            .unwrap();
        let blob = record(1234, MODIFIED, Some((3, [0; 40])));
        for i in 0..500_000 {
            let path = format!("Media/DCIM/{}APPLE/IMG_{i}.JPG", 100 + i / 1000);
            add.execute((
                id_of("CameraRollDomain", &path),
                "CameraRollDomain",
                &path,
                &blob,
            ))
            .unwrap();
        }
    }
    tx.commit().unwrap();
    db.close().unwrap();
    let start = std::time::Instant::now();
    let b = open(&f);
    eprintln!("open: {:?}", start.elapsed());
    let start = std::time::Instant::now();
    let s = b
        .for_each_file(&FileFilter::default(), &Job::new(), |_| {
            ControlFlow::Continue(())
        })
        .unwrap();
    eprintln!("list: {:?}", start.elapsed());
    assert_eq!(s.matched, 500_000);
    let start = std::time::Instant::now();
    assert_eq!(b.verify(&Job::new()).unwrap().missing_count, 500_000);
    eprintln!("verify: {:?}", start.elapsed());
}

#[test]
#[ignore = "takes long; run with --release for timings"]
fn unlock_with_real_round_counts() {
    let bag = BagSpec {
        dpic: 10_000_000,
        iter: 10_000,
        ..BagSpec::default()
    };
    let f = Fixture::build(Some(&bag), &sample_files());
    let start = std::time::Instant::now();
    open(&f);
    eprintln!("unlock: {:?}", start.elapsed());
}

const WHATSAPP: &str = "
    CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZCONTACTJID TEXT, ZPARTNERNAME TEXT);
    INSERT INTO ZWACHATSESSION VALUES (1, '15550100@s.whatsapp.net', 'Ada'),
      (2, '15550100-1@g.us', 'Family'), (3, '15550102@s.whatsapp.net', '');
    CREATE TABLE ZWAGROUPMEMBER (Z_PK INTEGER PRIMARY KEY, ZMEMBERJID TEXT);
    INSERT INTO ZWAGROUPMEMBER VALUES (7, '15550101@s.whatsapp.net'), (8, '99@lid');
    CREATE TABLE ZWAPROFILEPUSHNAME (Z_PK INTEGER PRIMARY KEY, ZJID TEXT, ZPUSHNAME TEXT);
    INSERT INTO ZWAPROFILEPUSHNAME VALUES (1, '15550101@s.whatsapp.net', 'Grace');
    CREATE TABLE ZWAMEDIAITEM (Z_PK INTEGER PRIMARY KEY, ZMESSAGE INTEGER, ZMEDIALOCALPATH TEXT,
      ZTITLE TEXT);
    INSERT INTO ZWAMEDIAITEM VALUES (1, 3, 'Media/a/photo.jpg', 'at the lake'),
      (2, 4, '../../secret', NULL);
    CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZGROUPMEMBER INTEGER,
      ZISFROMME INTEGER, ZTEXT TEXT, ZMESSAGEDATE REAL, ZMESSAGETYPE INTEGER);
    INSERT INTO ZWAMESSAGE VALUES (1, 1, NULL, 0, 'hello', 707521234.5, 0),
      (2, 1, NULL, 1, 'hi', 707521235, 0), (3, 2, 7, 0, NULL, 707521236, 1),
      (4, 2, 8, 0, NULL, 707521237, 14), (5, 3, NULL, 0, 'who?', -978307200, 0);";

#[test]
fn whatsapp_chats_are_read_from_both_apps() {
    let (db, wal) = database(
        WHATSAPP,
        Some("INSERT INTO ZWAMESSAGE VALUES (6, 1, NULL, 0, 'newest', 707521240, 0)"),
    );
    let business = "AppDomainGroup-group.net.whatsapp.WhatsAppSMB.shared";
    let domain = "AppDomainGroup-group.net.whatsapp.WhatsApp.shared";
    let f = Fixture::build(
        Some(&BagSpec::default()),
        &[
            (domain, "ChatStorage.sqlite", db),
            (domain, "ChatStorage.sqlite-wal", wal.unwrap()),
            (domain, "Message/Media/a/photo.jpg", b"jpeg".to_vec()),
            (business, "ChatStorage.sqlite", database(WHATSAPP, None).0),
        ],
    );
    let b = open(&f);
    let w = b.whatsapp(&Job::new()).unwrap();
    assert_eq!((w.messages.len(), w.warnings.len()), (11, 0));
    let m = &w.messages;
    let who = |i: usize| (m[i].chat.as_deref().unwrap(), m[i].sender.as_deref());
    assert_eq!(who(0), ("Ada", Some("Ada")));
    assert_eq!(who(1), ("Ada", None));
    assert_eq!(who(2), ("Family", Some("Grace (+15550101)")));
    assert_eq!(who(3), ("Family", Some("99@lid")));
    assert_eq!(who(4), ("+15550102", Some("+15550102")));
    assert_eq!(m[0].date, Some(1_685_828_434));
    assert_eq!(m[4].date, None);
    assert_eq!(m[3].kind, WhatsappKind::Removed);
    assert_eq!(m[3].media, None, "a path may not leave the folder");
    assert_eq!(m[2].caption.as_deref(), Some("at the lake"));
    assert_eq!(m[5].text.as_deref(), Some("newest"));
    let id = m[2].media_id.as_ref().unwrap();
    assert_eq!(b.read_file(id, &Job::new()).unwrap().0, b"jpeg");
    // The copy from the other app points into its own domain.
    assert_ne!(m[8].media_id, m[2].media_id);
    let plain = Fixture::plain();
    let e = open(&plain).whatsapp(&Job::new()).err().unwrap();
    assert!(matches!(e, BackupError::NotInManifest));
}
