use acquisition_engine::{BadRange, ImageOptions, ImageReport, Phase, map_path};
use rescue_core::{Error, Job, MemorySource, Result, Source};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

#[derive(Default)]
struct Faulty {
    data: Vec<u8>,
    persistent: Vec<Range<u64>>,
    /// Sector offset to the number of reads of it that still fail.
    transient: Mutex<BTreeMap<u64, u32>>,
    /// Cancel this job once this many reads have been made.
    cancel: Option<(Job, usize)>,
    /// Offset of every read made.
    reads: Mutex<Vec<u64>>,
}

impl Faulty {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            ..Default::default()
        }
    }
}

fn slice_at(data: &[u8], offset: u64, buf: &mut [u8]) -> Result<usize> {
    let rest = &data[offset as usize..];
    let n = rest.len().min(buf.len());
    buf[..n].copy_from_slice(&rest[..n]);
    Ok(n)
}

impl Source for Faulty {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let end = offset + buf.len() as u64;
        let mut reads = self.reads.lock().unwrap();
        reads.push(offset);
        if let Some((job, after)) = &self.cancel
            && reads.len() >= *after
        {
            job.cancel();
        }
        let error = || Error::Io(std::io::Error::other("bad sector"));
        if self
            .persistent
            .iter()
            .any(|r| offset < r.end && end > r.start)
        {
            return Err(error());
        }
        let mut failed = false;
        for (&at, left) in self.transient.lock().unwrap().iter_mut() {
            if *left > 0 && offset < at + 512 && end > at {
                *left -= 1;
                failed = true;
            }
        }
        if failed {
            return Err(error());
        }
        // Short reads, as real devices may give.
        let n = buf.len().min(3000);
        slice_at(&self.data, offset, &mut buf[..n])
    }
}

fn image(src: &dyn Source, out: &Path, opts: &ImageOptions, job: &Job) -> Result<ImageReport> {
    acquisition_engine::image(src, out, opts, job, &mut |_| job.child())
}

fn options() -> ImageOptions {
    ImageOptions {
        block_size: 64 * 1024,
        sector_size: 512,
        retries: 2,
        checkpoint_bytes: 128 * 1024,
    }
}

fn hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn out(&self) -> PathBuf {
        self.0.path().join("disk.img")
    }
    fn run(&self, src: &dyn Source) -> Result<ImageReport> {
        image(src, &self.out(), &options(), &Job::new())
    }
}

const LEN: usize = 1024 * 1024 + 300;

#[test]
fn clean_source_is_copied_exactly() {
    let dir = Dir::new();
    let data = pattern(LEN, 1);
    let job = Job::new();
    let report = image(&Faulty::new(data.clone()), &dir.out(), &options(), &job).unwrap();
    assert_eq!(fs::read(dir.out()).unwrap(), data);
    assert_eq!(report.sha256, hex(&data));
    assert_eq!(report.recovered_bytes, LEN as u64);
    assert!(report.unreadable.is_empty() && !report.resumed);
    assert_eq!(job.progress().done, LEN as u64);
    assert_eq!(job.progress().total, Some(LEN as u64));
    // No temporary files are left beside the image and its map.
    assert_eq!(fs::read_dir(dir.0.path()).unwrap().count(), 2);
}

#[test]
fn bad_sectors_are_zeroed_and_listed_and_transient_ones_recovered() {
    let dir = Dir::new();
    let data = pattern(LEN, 2);
    let mut src = Faulty::new(data.clone());
    src.persistent = vec![1000..1001, 200_000..203_000, LEN as u64 - 10..LEN as u64];
    // Fails in the three passes and once more: the second retry reads it.
    src.transient = Mutex::new([(500_224, 4)].into());
    let report = dir.run(&src).unwrap();

    let bad = |offset, len| BadRange { offset, len };
    assert_eq!(
        report.unreadable,
        [
            bad(512, 512),
            bad(199_680, 3584),
            bad(LEN as u64 - 300, 300),
        ]
    );
    let mut expected = data;
    for r in &report.unreadable {
        expected[r.offset as usize..(r.offset + r.len) as usize].fill(0);
    }
    assert_eq!(fs::read(dir.out()).unwrap(), expected);
    assert_eq!(report.sha256, hex(&expected));
    assert_eq!(report.recovered_bytes, LEN as u64 - 512 - 3584 - 300);

    // A later run tries the bad sectors again.
    src.persistent.clear();
    let again = dir.run(&src).unwrap();
    assert!(again.resumed && again.unreadable.is_empty());
    assert_eq!(again.sha256, hex(&src.data));
}

#[test]
fn interruption_resumes_without_rereading() {
    let dir = Dir::new();
    let data = pattern(4 * LEN, 3);
    let job = Job::new();
    let mut src = Faulty::new(data.clone());
    src.persistent = std::iter::once(70_000..70_100).collect();
    // About 3 MiB in, at 3000 bytes a read.
    src.cancel = Some((job.clone(), 1000));
    let first = image(&src, &dir.out(), &options(), &job);
    assert!(matches!(first, Err(Error::Cancelled)));
    assert_eq!(fs::read(dir.out()).unwrap().len(), data.len());
    assert_ne!(fs::read(dir.out()).unwrap(), data);
    let interrupted_map = fs::read(map_path(&dir.out())).unwrap();

    src.cancel = None;
    src.reads.lock().unwrap().clear();
    let report = dir.run(&src).unwrap();
    assert!(report.resumed);
    assert_eq!(report.unreadable.len(), 1);
    let mut expected = data;
    expected[69_632..70_144].fill(0);
    assert_eq!(fs::read(dir.out()).unwrap(), expected);
    // Beyond the MiB read to confirm the source, finished data is left alone.
    let finished = (1u64 << 20) + 65_536..2 << 20;
    // Apart from small samples: reading it all again would take 350 reads.
    let read = src.reads.lock().unwrap().clone();
    let again = read.iter().filter(|r| finished.contains(r)).count();
    assert!(again < 40, "{again}");

    // A crash leaves the image ahead of its map; that must resume too.
    fs::write(map_path(&dir.out()), interrupted_map).unwrap();
    assert_eq!(dir.run(&src).unwrap().sha256, hex(&expected));
}

#[test]
fn a_different_drive_with_the_same_beginning_is_refused() {
    let dir = Dir::new();
    let drive = |fill: u8| {
        let mut data = vec![0; 8 << 20];
        data[1 << 20..].fill(fill);
        data
    };
    let job = Job::new();
    let mut first = Faulty::new(drive(b'A'));
    first.cancel = Some((job.clone(), 1500));
    assert!(image(&first, &dir.out(), &options(), &job).is_err());
    let before = fs::read(dir.out()).unwrap();
    let err = dir.run(&MemorySource(drive(b'B'))).unwrap_err();
    assert!(err.to_string().contains("another device"), "{err}");
    assert_eq!(fs::read(dir.out()).unwrap(), before);
    assert_eq!(
        dir.run(&MemorySource(drive(b'A'))).unwrap().sha256,
        hex(&drive(b'A'))
    );
}

/// Works until `left` reads were made, then fails with `code`.
struct Unplugged {
    data: Vec<u8>,
    left: Mutex<u32>,
    reads: Mutex<u32>,
    error: fn() -> std::io::Error,
}

impl Source for Unplugged {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        *self.reads.lock().unwrap() += 1;
        let mut left = self.left.lock().unwrap();
        if *left == 0 {
            return Err((self.error)().into());
        }
        *left -= 1;
        slice_at(&self.data, offset, buf)
    }
}

#[test]
fn an_unplugged_drive_is_not_called_damaged() {
    // Whether or not the system says plainly that the drive is gone.
    #[cfg(windows)]
    const GONE: i32 = 1167;
    #[cfg(not(windows))]
    const GONE: i32 = 19;
    let errors: [fn() -> std::io::Error; 2] = [
        || std::io::Error::from_raw_os_error(GONE),
        || std::io::Error::other("general failure"),
    ];
    for error in errors {
        let dir = Dir::new();
        let src = Unplugged {
            data: pattern(16 << 20, 11),
            left: Mutex::new(100),
            reads: Mutex::new(0),
            error,
        };
        assert!(dir.run(&src).is_err());
        assert!(*src.reads.lock().unwrap() < 200);
        *src.left.lock().unwrap() = u32::MAX;
        let report = dir.run(&src).unwrap();
        assert!(report.resumed && report.unreadable.is_empty());
        assert_eq!(report.sha256, hex(&src.data));
    }
}

#[test]
fn a_change_after_writing_is_noticed() {
    let dir = Dir::new();
    let out = dir.out();
    let job = Job::new();
    let result = acquisition_engine::image(
        &MemorySource(pattern(LEN, 12)),
        &out,
        &options(),
        &job,
        &mut |phase| {
            assert_eq!(phase, Phase::Verify);
            let mut bytes = fs::read(&out).unwrap();
            bytes[700_000] ^= 1;
            fs::write(&out, bytes).unwrap();
            job.child()
        },
    );
    assert!(matches!(result, Err(Error::VerifyFailed(_))));
}

#[test]
fn an_unrelated_file_is_never_overwritten() {
    let dir = Dir::new();
    fs::write(dir.out(), b"holiday notes").unwrap();
    let err = dir.run(&MemorySource(pattern(LEN, 4))).unwrap_err();
    assert!(err.to_string().contains("will not be overwritten"));
    assert_eq!(fs::read(dir.out()).unwrap(), b"holiday notes");
    assert!(!map_path(&dir.out()).exists());

    // Nor is a file that happens to sit where the map would go.
    let dir = Dir::new();
    fs::write(map_path(&dir.out()), b"{}").unwrap();
    assert!(dir.run(&MemorySource(vec![1; 4096])).is_err());
    assert_eq!(fs::read(map_path(&dir.out())).unwrap(), b"{}");
    assert!(!dir.out().exists());
}

#[test]
fn resume_refuses_anything_that_does_not_match() {
    let dir = Dir::new();
    let data = pattern(LEN, 5);
    dir.run(&MemorySource(data.clone())).unwrap();
    let untouched = || assert_eq!(fs::read(dir.out()).unwrap(), data);

    let longer = pattern(LEN + 512, 5);
    assert!(dir.run(&MemorySource(longer)).is_err());
    untouched();
    assert!(dir.run(&MemorySource(pattern(LEN, 6))).is_err());
    untouched();

    // Unreadable where it would be checked: the source cannot be confirmed.
    let mut dead = Faulty::new(data.clone());
    dead.persistent = std::iter::once(0..LEN as u64).collect();
    assert!(dir.run(&dead).is_err());
    untouched();

    // The file was replaced by something else of the same size.
    fs::write(dir.out(), pattern(LEN, 7)).unwrap();
    assert!(dir.run(&MemorySource(data.clone())).is_err());
    assert_eq!(fs::read(dir.out()).unwrap(), pattern(LEN, 7));

    fs::remove_file(dir.out()).unwrap();
    assert!(dir.run(&MemorySource(data)).is_err());
    assert!(!dir.out().exists());
}

#[test]
fn a_damaged_or_foreign_map_is_refused() {
    let dir = Dir::new();
    let src = MemorySource(pattern(8192, 8));
    dir.run(&src).unwrap();
    let good = fs::read_to_string(map_path(&dir.out())).unwrap();
    for bad in [
        good.replace("\"version\":2", "\"version\":9"),
        good.replace("openrescue-image-map", "something-else"),
        good.replace("\"len\":8192,\"status\"", "\"len\":100,\"status\""),
        good.replace("\"start\":0", &format!("\"start\":{}", u64::MAX)),
        good.replace("\"sector_size\":512", "\"sector_size\":0"),
        good[..good.len() / 2].to_string(),
    ] {
        assert_ne!(bad, good);
        fs::write(map_path(&dir.out()), &bad).unwrap();
        assert!(dir.run(&src).is_err(), "{bad}");
    }
    fs::write(map_path(&dir.out()), good).unwrap();
    assert!(dir.run(&src).unwrap().resumed);
}

#[test]
fn empty_source_bad_options_and_prior_cancellation() {
    let dir = Dir::new();
    let job = Job::new();
    job.cancel();
    let r = image(&MemorySource(vec![1]), &dir.out(), &options(), &job);
    assert!(matches!(r, Err(Error::Cancelled)));
    assert!(!dir.out().exists());

    for (block_size, sector_size) in [(0, 512), (1000, 512), (4096, 0), (256, 512)] {
        let opts = ImageOptions {
            block_size,
            sector_size,
            ..options()
        };
        assert!(image(&MemorySource(vec![1]), &dir.out(), &opts, &Job::new()).is_err());
    }
    let report = dir.run(&MemorySource(vec![])).unwrap();
    assert_eq!(report.sha256, hex(b""));
}

#[test]
fn errors_other_than_io_stop_the_run() {
    /// Claims to be longer than it is, like a device that was unplugged.
    struct Short;
    impl Source for Short {
        fn len(&self) -> u64 {
            1 << 20
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
            MemorySource(vec![3; 1000]).read_at(offset, buf)
        }
    }
    let dir = Dir::new();
    assert!(matches!(dir.run(&Short), Err(Error::OutOfBounds { .. })));
    assert!(!dir.out().exists());
}

#[test]
#[ignore = "measurement; run with --release -- --ignored --nocapture"]
fn throughput() {
    let dir = Dir::new();
    let input = dir.0.path().join("source.bin");
    let len = 256 << 20;
    fs::write(&input, pattern(len, 9)).unwrap();
    let src = rescue_core::FileSource::open(&input).unwrap();
    let start = Instant::now();
    image(&src, &dir.out(), &ImageOptions::default(), &Job::new()).unwrap();
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{} MiB in {secs:.3} s = {:.0} MiB/s including sync and hash read-back",
        len >> 20,
        (len >> 20) as f64 / secs
    );
}
