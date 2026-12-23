//! Builds synthetic backups with known content.
//!
//! Encryption calls the published crates directly and not this crate's own
//! code, so that a mistake in one is not repeated in the other.

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyInit, KeyIvInit, block_padding::Pkcs7};
use aes_kw::KwAes256;
use plist::{Uid, Value};
use rusqlite::Connection;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

pub const PASSWORD: &str = "tést pass 1";

pub struct BagSpec {
    pub password: &'static str,
    pub dpic: u32,
    pub iter: u32,
    /// iOS 10.2 and later derive in two stages.
    pub two_stage: bool,
    /// False skips the derivation, for parser tests with huge counts.
    pub derive: bool,
}

impl Default for BagSpec {
    fn default() -> Self {
        Self {
            password: PASSWORD,
            dpic: 50,
            iter: 20,
            two_stage: true,
            derive: true,
        }
    }
}

pub fn wrap(kek: &[u8; 32], key: &[u8; 32]) -> [u8; 40] {
    let mut out = [0; 40];
    KwAes256::new(kek.into()).wrap_key(key, &mut out).unwrap();
    out
}

pub fn cbc(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let mut buf = plain.to_vec();
    buf.resize(plain.len() / 16 * 16 + 16, 0);
    cbc::Encryptor::<aes::Aes256>::new(key.into(), &[0; 16].into())
        .encrypt_padded::<Pkcs7>(&mut buf, plain.len())
        .unwrap()
        .to_vec()
}

pub fn seeded(seed: &str) -> [u8; 32] {
    Sha256::digest(seed).into()
}

fn tlv(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend(tag);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
}

/// The keybag and its class keys.
pub fn keybag(spec: &BagSpec) -> (Vec<u8>, BTreeMap<u32, [u8; 32]>) {
    let (dpsl, salt) = (&seeded("dpsl")[..20], &seeded("salt")[..20]);
    let mut derived = [0; 32];
    if spec.derive {
        let mut first = [0; 32];
        let mut input = spec.password.as_bytes();
        if spec.two_stage {
            pbkdf2::pbkdf2_hmac::<Sha256>(input, dpsl, spec.dpic, &mut first);
            input = &first;
        }
        pbkdf2::pbkdf2_hmac::<Sha1>(input, salt, spec.iter, &mut derived);
    }
    let num = |n: u32| n.to_be_bytes();
    let mut b = Vec::new();
    tlv(&mut b, b"VERS", &num(5));
    tlv(&mut b, b"TYPE", &num(1));
    tlv(&mut b, b"UUID", &[1; 16]);
    tlv(&mut b, b"HMCK", &[2; 40]);
    tlv(&mut b, b"WRAP", &num(0));
    tlv(&mut b, b"SALT", salt);
    tlv(&mut b, b"ITER", &num(spec.iter));
    if spec.two_stage {
        tlv(&mut b, b"DPWT", &num(1));
        tlv(&mut b, b"DPIC", &num(spec.dpic));
        tlv(&mut b, b"DPSL", dpsl);
    }
    let mut keys = BTreeMap::new();
    for class in [1, 2, 3, 4, 11] {
        let key = seeded(&format!("class {class}"));
        tlv(&mut b, b"UUID", &[class as u8; 16]);
        tlv(&mut b, b"CLAS", &num(class));
        tlv(&mut b, b"WRAP", &num(2));
        tlv(&mut b, b"KTYP", &num(0));
        tlv(&mut b, b"WPKY", &wrap(&derived, &key));
        keys.insert(class, key);
    }
    (b, keys)
}

fn dict(items: Vec<(&str, Value)>) -> Value {
    Value::Dictionary(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn uid(n: u64) -> Value {
    Value::Uid(Uid::new(n))
}

fn binary(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    out
}

/// An archived `MBFile`.
pub fn record(size: i64, modified: i64, key: Option<(u32, [u8; 40])>) -> Vec<u8> {
    let class = key.map_or(0, |k| k.0);
    let mut file = vec![
        ("$class", uid(3)),
        ("Size", Value::Integer(size.into())),
        ("LastModified", Value::Integer(modified.into())),
        ("Mode", Value::Integer(0o100_644.into())),
        ("ProtectionClass", Value::Integer(i64::from(class).into())),
        ("RelativePath", uid(2)),
    ];
    let name = |n: &str| dict(vec![("$classname", Value::String(n.into()))]);
    let mut objects = vec![
        Value::String("$null".into()),
        Value::Boolean(false),
        Value::String("a/path".into()),
        name("MBFile"),
    ];
    if let Some((class, wrapped)) = key {
        file.push(("EncryptionKey", uid(4)));
        let data = [&class.to_le_bytes()[..], &wrapped].concat();
        objects.push(dict(vec![
            ("NS.data", Value::Data(data)),
            ("$class", uid(5)),
        ]));
        objects.push(name("NSMutableData"));
    }
    objects[1] = dict(file);
    binary(&dict(vec![
        ("$version", Value::Integer(100_000.into())),
        ("$archiver", Value::String("NSKeyedArchiver".into())),
        ("$top", dict(vec![("root", uid(1))])),
        ("$objects", Value::Array(objects)),
    ]))
}

pub fn id_of(domain: &str, path: &str) -> String {
    Sha1::digest(format!("{domain}-{path}"))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// An `NSAttributedString` as Messages stores it, in the published layout.
pub fn typedstream(s: &str) -> Vec<u8> {
    let mut b = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\
        \x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+"
        .to_vec();
    match s.len() {
        n if n < 0x80 => b.push(n as u8),
        n if n < 0x10000 => {
            b.push(0x81);
            b.extend((n as u16).to_le_bytes());
        }
        n => {
            b.push(0x82);
            b.extend((n as u32).to_le_bytes());
        }
    }
    b.extend(s.as_bytes());
    b.extend(b"\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00");
    b
}

/// Runs `sql` in a new database and returns the file and its write-ahead log.
/// With `wal`, what `newest` writes exists only in the log.
pub fn database(sql: &str, newest: Option<&str>) -> (Vec<u8>, Option<Vec<u8>>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(sql).unwrap();
    let Some(newest) = newest else {
        db.close().unwrap();
        return (fs::read(&path).unwrap(), None);
    };
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    db.execute_batch(newest).unwrap();
    let wal = fs::read(dir.path().join("x.db-wal")).unwrap();
    (fs::read(&path).unwrap(), Some(wal))
}

pub type FileSpec<'a> = (&'a str, &'a str, Vec<u8>);

pub const NAME: &str = "Test iPhone";
pub const MODIFIED: i64 = 1_700_000_000;

/// Contents of different kinds and sizes.
pub fn sample_files() -> Vec<FileSpec<'static>> {
    let photo = |n: usize| -> Vec<u8> {
        let noise = (0..n.div_ceil(32)).flat_map(|i| seeded(&format!("noise {i}")));
        let start = b"\xff\xd8\xff\xe0".iter().copied();
        start.chain(noise.take(n)).chain([0xff, 0xd9]).collect()
    };
    let dcim = "CameraRollDomain";
    let app = "AppDomain-com.example.app";
    vec![
        (dcim, "Media/DCIM/100APPLE/IMG_0001.JPG", photo(3_000_000)),
        (dcim, "Media/DCIM/100APPLE/IMG_0002.JPG", photo(10)),
        // One block exactly, so padding adds a whole block.
        (app, "Documents/note.txt", b"sixteen bytes!!!".to_vec()),
        (app, "Library/one", vec![1]),
        ("HomeDomain", "Library/Preferences/empty", vec![]),
    ]
}

pub struct Fixture {
    dir: TempDir,
    pub root: PathBuf,
    pub files: Vec<(String, String, Vec<u8>)>,
}

impl Fixture {
    pub fn plain() -> Self {
        Self::build(None, &sample_files())
    }

    pub fn encrypted() -> Self {
        Self::build(Some(&BagSpec::default()), &sample_files())
    }

    pub fn build(bag: Option<&BagSpec>, files: &[FileSpec]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Shaped like a device identifier, and not a real one.
        let root = dir.path().join("00000000-0000000000000000");
        write_backup(&root, bag, files);
        let own = |f: &FileSpec| (f.0.to_string(), f.1.to_string(), f.2.clone());
        Self {
            dir,
            root,
            files: files.iter().map(own).collect(),
        }
    }

    pub fn parent(&self) -> &Path {
        self.dir.path()
    }

    pub fn on_disk(&self, domain: &str, path: &str) -> PathBuf {
        let id = id_of(domain, path);
        self.root.join(&id[..2]).join(id)
    }

    /// Decrypts the index, changes it and encrypts it again.
    pub fn edit_encrypted_index(&self, edit: impl FnOnce(&Connection)) {
        let index = self.root.join("Manifest.db");
        let key = seeded("manifest key");
        let mut raw = fs::read(&index).unwrap();
        let plain = cbc::Decryptor::<aes::Aes256>::new(&key.into(), &[0; 16].into())
            .decrypt_padded::<Pkcs7>(&mut raw)
            .unwrap();
        let copy = self.parent().join("edit.db");
        fs::write(&copy, plain).unwrap();
        let db = Connection::open(&copy).unwrap();
        edit(&db);
        db.close().unwrap();
        fs::write(&index, cbc(&key, &fs::read(&copy).unwrap())).unwrap();
        fs::remove_file(copy).unwrap();
    }

    /// Changes the index of an unencrypted fixture.
    pub fn sql(&self, sql: &str) {
        let db = Connection::open(self.root.join("Manifest.db")).unwrap();
        db.execute_batch(sql).unwrap();
        db.close().unwrap();
    }
}

pub fn write_backup(root: &Path, bag: Option<&BagSpec>, files: &[FileSpec]) {
    fs::create_dir_all(root).unwrap();
    let keys = bag.map(keybag);
    let index = root.join("Manifest.db");
    let db = Connection::open(&index).unwrap();
    db.execute_batch(
        "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT,
           flags INTEGER, file BLOB);
         CREATE INDEX FilesDomainIdx ON Files(domain);
         CREATE INDEX FilesRelativePathIdx ON Files(relativePath);
         CREATE INDEX FilesFlagsIdx ON Files(flags);
         CREATE TABLE Properties (key TEXT PRIMARY KEY, value BLOB);",
    )
    .unwrap();
    for (domain, path, content) in files {
        let id = id_of(domain, path);
        let (body, key) = match &keys {
            Some((_, classes)) => {
                let key = seeded(&id);
                (cbc(&key, content), Some((3, wrap(&classes[&3], &key))))
            }
            None => (content.clone(), None),
        };
        let shard = root.join(&id[..2]);
        fs::create_dir_all(&shard).unwrap();
        fs::write(shard.join(&id), body).unwrap();
        let record = record(content.len() as i64, MODIFIED, key);
        db.execute(
            "INSERT INTO Files VALUES (?1, ?2, ?3, 1, ?4)",
            (&id, domain, path, record),
        )
        .unwrap();
    }
    let folder = ("CameraRollDomain", "Media/DCIM");
    db.execute(
        "INSERT INTO Files VALUES (?1, ?2, ?3, 2, ?4)",
        (
            id_of(folder.0, folder.1),
            folder.0,
            folder.1,
            record(0, 0, None),
        ),
    )
    .unwrap();
    db.close().unwrap();

    let text = |s: &str| Value::String(s.into());
    let mut manifest = vec![
        ("IsEncrypted", Value::Boolean(bag.is_some())),
        ("Version", text("10.0")),
        (
            "Lockdown",
            dict(vec![
                ("DeviceName", text(NAME)),
                ("ProductVersion", text("17.5")),
                ("SerialNumber", text("SECRETSERIAL")),
            ]),
        ),
    ];
    if let Some((blob, classes)) = &keys {
        let key = seeded("manifest key");
        let raw = fs::read(&index).unwrap();
        fs::write(&index, cbc(&key, &raw)).unwrap();
        let wrapped = [&4u32.to_le_bytes()[..], &wrap(&classes[&4], &key)].concat();
        manifest.push(("BackupKeyBag", Value::Data(blob.clone())));
        manifest.push(("ManifestKey", Value::Data(wrapped)));
    }
    fs::write(root.join("Manifest.plist"), binary(&dict(manifest))).unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
    dict(vec![
        ("Device Name", text(NAME)),
        ("Product Type", text("iPhone15,2")),
        ("Product Version", text("17.5")),
        ("Last Backup Date", Value::Date(when.into())),
        ("Serial Number", text("SECRETSERIAL")),
        ("IMEI", text("SECRETIMEI")),
        ("Phone Number", text("SECRETPHONE")),
    ])
    .to_file_xml(root.join("Info.plist"))
    .unwrap();
    dict(vec![
        ("SnapshotState", text("finished")),
        ("BackupState", text("new")),
        ("IsFullBackup", Value::Boolean(false)),
    ])
    .to_file_binary(root.join("Status.plist"))
    .unwrap();
}

/// Every path below `dir` with its size, modification time and hash.
pub fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, SystemTime, Vec<u8>)> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            // Asked of the file itself: Windows answers from a cached copy in the
            // parent folder when the directory listing is used.
            let m = e.path().symlink_metadata().unwrap();
            let mut hash = Vec::new();
            if m.is_dir() {
                todo.push(e.path());
            } else {
                hash = Sha256::digest(fs::read(e.path()).unwrap()).to_vec();
            }
            out.insert(e.path(), (m.len(), m.modified().unwrap(), hash));
        }
    }
    out
}

/// Links to a folder without needing special rights.
pub fn link_dir(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        // A junction needs no privilege, unlike a symbolic link.
        let run = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(run.status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}
