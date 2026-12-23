//! The client against a simulated ADB server on an ephemeral port. This checks
//! our reading of the protocol, not behaviour of a real server or device.

use device_manager::Error;
use device_manager::adb::{AdbClient, DeviceId, DeviceState, PushOptions};
use rescue_core::{Exporter, Job};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERIAL: &str = "SIM0001";
const FILE: u32 = 0o100_644;
const DIR: u32 = 0o040_771;

#[derive(Clone, Copy, Default, PartialEq)]
enum Fault {
    #[default]
    None,
    DropMidTransfer,
    OversizedData,
    EmptyData,
    ShortFile,
    FailRecv,
    FailSend,
    OversizedName,
    SlashName,
    OversizedFail,
    BadStatus,
    BadHex,
    Silent,
    EndlessShell,
}

#[derive(Default)]
struct Sim {
    files: BTreeMap<String, (u32, Vec<u8>)>,
    fault: Fault,
    /// Every host and device request, in order.
    requests: Vec<String>,
}

type Shared = Arc<Mutex<Sim>>;

fn start(fault: Fault) -> (AdbClient, Shared, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let sim = Shared::default();
    {
        let mut s = sim.lock().unwrap();
        s.fault = fault;
        s.files.insert("/sdcard".into(), (DIR, vec![]));
        s.files.insert("/sdcard/empty".into(), (DIR, vec![]));
        s.files
            .insert("/sdcard/photo.jpg".into(), (FILE, pattern(200_000)));
        s.files.insert(
            "/sdcard/a b'; rm -rf $x.txt".into(),
            (FILE, b"odd".to_vec()),
        );
    }
    let shared = sim.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (stream, sim) = (stream.unwrap(), shared.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &sim);
            });
        }
    });
    let client = AdbClient::new(addr).with_timeout(Duration::from_secs(5));
    (client, sim, addr)
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 253) as u8).collect()
}

fn read_n(s: &mut TcpStream, n: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0; n];
    s.read_exact(&mut b)?;
    Ok(b)
}

fn read_u32(s: &mut TcpStream) -> io::Result<u32> {
    Ok(u32::from_le_bytes(read_n(s, 4)?.try_into().unwrap()))
}

fn block(s: &mut TcpStream, text: &str) -> io::Result<()> {
    write!(s, "{:04x}{text}", text.len())
}

fn reply(s: &mut TcpStream, id: &[u8; 4], nums: &[u32], body: &[u8]) -> io::Result<()> {
    let mut out = id.to_vec();
    nums.iter().for_each(|n| out.extend(n.to_le_bytes()));
    out.extend(body);
    s.write_all(&out)
}

fn serve(mut s: TcpStream, sim: &Shared) -> io::Result<()> {
    let fault = sim.lock().unwrap().fault;
    loop {
        let head = read_n(&mut s, 4)?;
        let len = usize::from_str_radix(std::str::from_utf8(&head).unwrap(), 16).unwrap();
        let req = String::from_utf8(read_n(&mut s, len)?).unwrap();
        sim.lock().unwrap().requests.push(req.clone());
        match fault {
            Fault::Silent => {
                std::thread::sleep(Duration::from_secs(2));
                return Ok(());
            }
            Fault::BadStatus => return s.write_all(b"HUH?"),
            _ => {}
        }
        if let Some(serial) = req.strip_prefix("host:transport:") {
            if serial != SERIAL {
                s.write_all(b"FAIL")?;
                return block(&mut s, &format!("device '{serial}' not found"));
            }
            s.write_all(b"OKAY")?;
            continue;
        }
        s.write_all(b"OKAY")?;
        match req.as_str() {
            "host:version" if fault == Fault::BadHex => return s.write_all(b"+004abcd"),
            "host:version" => return block(&mut s, "0029"),
            "host:devices-l" => {
                return block(
                    &mut s,
                    &format!(
                        "{SERIAL}                device product:p model:Sim_Phone device:d transport_id:1\n\
                         SIM0002                unauthorized transport_id:2\n"
                    ),
                );
            }
            "sync:" => return sync(&mut s, sim, fault),
            cmd if cmd.starts_with("shell:") && fault == Fault::EndlessShell => loop {
                s.write_all(&[b'x'; 4096])?;
            },
            cmd if cmd.starts_with("shell:getprop") => {
                return s.write_all(b"Acme\nSim Phone\n14\n");
            }
            "shell:dumpsys battery" => return s.write_all(b"  level: 55\n  scale: 100\n"),
            "shell:df -k /sdcard" => {
                return s.write_all(
                    b"Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/fuse 10 4 6 40% /s\n",
                );
            }
            _ => return Ok(()),
        }
    }
}

fn sync(s: &mut TcpStream, sim: &Shared, fault: Fault) -> io::Result<()> {
    loop {
        let id = read_n(s, 4)?;
        let len = read_u32(s)? as usize;
        let arg = String::from_utf8(read_n(s, len)?).unwrap();
        sim.lock()
            .unwrap()
            .requests
            .push(format!("{} {arg}", String::from_utf8_lossy(&id)));
        match &id[..] {
            b"STAT" => {
                let found = sim.lock().unwrap().files.get(&arg).cloned();
                let (mode, size) = found.map_or((0, 0), |(m, d)| (m, d.len() as u32));
                reply(
                    s,
                    b"STAT",
                    &[mode, size, if mode == 0 { 0 } else { 1000 }],
                    &[],
                )?;
            }
            b"LIST" => {
                if fault == Fault::OversizedName {
                    return reply(s, b"DENT", &[FILE, 1, 1, u32::MAX], &[]);
                }
                if fault == Fault::SlashName {
                    return reply(s, b"DENT", &[FILE, 1, 1, 4], b"../x");
                }
                let prefix = format!("{}/", arg.trim_end_matches('/'));
                let entries: Vec<_> = sim
                    .lock()
                    .unwrap()
                    .files
                    .iter()
                    .filter_map(|(p, (m, d))| {
                        let name = p.strip_prefix(&prefix)?;
                        (!name.contains('/')).then(|| (name.to_string(), *m, d.len() as u32))
                    })
                    .collect();
                if !entries.is_empty() {
                    reply(s, b"DENT", &[DIR, 0, 1, 2], b"..")?;
                }
                for (name, mode, size) in entries {
                    reply(
                        s,
                        b"DENT",
                        &[mode, size, 1000, name.len() as u32],
                        name.as_bytes(),
                    )?;
                }
                reply(s, b"DONE", &[0, 0, 0, 0], &[])?;
            }
            b"RECV" => {
                let data = sim.lock().unwrap().files[&arg].1.clone();
                match fault {
                    Fault::FailRecv => return reply(s, b"FAIL", &[17], b"Permission denied"),
                    Fault::OversizedData => return reply(s, b"DATA", &[u32::MAX], &[]),
                    Fault::OversizedFail => return reply(s, b"FAIL", &[u32::MAX], &[]),
                    Fault::EmptyData => return reply(s, b"DATA", &[0], &[]),
                    Fault::DropMidTransfer => {
                        return reply(s, b"DATA", &[60_000], &data[..1000]);
                    }
                    Fault::ShortFile => {
                        reply(s, b"DATA", &[10], &data[..10])?;
                    }
                    _ => {
                        for chunk in data.chunks(64 * 1024) {
                            reply(s, b"DATA", &[chunk.len() as u32], chunk)?;
                        }
                    }
                }
                reply(s, b"DONE", &[0], &[])?;
            }
            b"SEND" => {
                let (path, mode) = arg.rsplit_once(',').unwrap();
                assert_eq!(mode, "33188");
                let mut data = Vec::new();
                loop {
                    let id = read_n(s, 4)?;
                    let n = read_u32(s)? as usize;
                    if id == b"DONE" {
                        break;
                    }
                    assert!(id == b"DATA" && n <= 64 * 1024);
                    data.extend(read_n(s, n)?);
                }
                if fault == Fault::FailSend {
                    return reply(s, b"FAIL", &[23], b"No space left on device");
                }
                sim.lock()
                    .unwrap()
                    .files
                    .insert(path.to_string(), (FILE, data));
                reply(s, b"OKAY", &[0], &[])?;
            }
            _ => return Ok(()),
        }
    }
}

fn id(client: &AdbClient) -> DeviceId {
    client.devices().unwrap().remove(0).id
}

/// A client and device id for a server that misbehaves only in `sync:`.
fn faulty(fault: Fault) -> (AdbClient, Shared, DeviceId) {
    let (client, sim, _) = start(fault);
    let device = id(&client);
    (client, sim, device)
}

#[test]
fn version_listing_and_unauthorized() {
    let (client, _, _) = start(Fault::None);
    assert_eq!(client.server_version().unwrap(), 0x29);
    let devices = client.devices().unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].state, DeviceState::Online);
    assert_eq!(devices[0].model.as_deref(), Some("Sim Phone"));
    assert_eq!(devices[1].state, DeviceState::Unauthorized);
    assert!(devices[1].hint.contains("Allow"));
}

#[test]
fn fail_reply_is_reported_without_the_serial() {
    let (client, _, _) = start(Fault::None);
    let other = client.devices().unwrap().remove(1).id;
    let e = client.battery(&other).unwrap_err();
    let Error::Adb(message) = &e else {
        panic!("{e}")
    };
    assert_eq!(message, "device '<device>' not found");
}

#[test]
fn identity_battery_and_storage() {
    let (client, _, _) = start(Fault::None);
    let device = id(&client);
    let identity = client.identity(&device).unwrap();
    assert_eq!(identity.manufacturer.as_deref(), Some("Acme"));
    assert_eq!(identity.android_version.as_deref(), Some("14"));
    assert_eq!(client.battery(&device).unwrap().level_percent, Some(55));
    assert_eq!(client.storage(&device).unwrap().available, 6 * 1024);
}

#[test]
fn list_and_stat() {
    let (client, _, _) = start(Fault::None);
    let device = id(&client);
    let entries = client.list(&device, "/sdcard").unwrap();
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a b'; rm -rf $x.txt", "empty", "photo.jpg"]);
    assert!(entries[1].stat.is_dir() && entries[2].stat.is_file());
    assert_eq!(entries[2].stat.size, 200_000);
    assert!(client.list(&device, "/sdcard/empty").unwrap().is_empty());
    assert!(matches!(
        client.list(&device, "/sdcard/nope"),
        Err(Error::RemoteNotFound(_))
    ));
    assert_eq!(client.stat(&device, "/sdcard/nope").unwrap(), None);
}

#[test]
fn pull_matches_content_and_never_uses_a_shell() {
    let (client, sim, _) = start(Fault::None);
    let device = id(&client);
    let job = Job::new();
    let mut out = Vec::new();
    let n = client
        .pull(&device, "/sdcard/photo.jpg", &mut out, &job)
        .unwrap();
    assert_eq!(n, 200_000);
    assert_eq!(out, pattern(200_000));
    assert_eq!(job.progress().done, 200_000);
    assert_eq!(job.progress().total, Some(200_000));

    let mut odd = Vec::new();
    client
        .pull(
            &device,
            "/sdcard/a b'; rm -rf $x.txt",
            &mut odd,
            &Job::new(),
        )
        .unwrap();
    assert_eq!(odd, b"odd");
    assert!(
        !sim.lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| r.starts_with("shell:"))
    );
}

#[test]
fn pull_to_exports_verified_copies_without_overwriting() {
    let (client, _, _) = start(Fault::None);
    let device = id(&client);
    let dir = tempfile::tempdir().unwrap();
    let exporter = Exporter::new(dir.path(), &[]).unwrap();
    let get = || {
        client
            .pull_to(&device, "/sdcard/photo.jpg", &exporter, &Job::new())
            .unwrap()
    };
    let (one, two) = (get(), get());
    assert_eq!(std::fs::read(&one.path).unwrap(), pattern(200_000));
    assert_eq!(one.sha256, two.sha256);
    assert_eq!(two.path.file_name().unwrap(), "photo (1).jpg");
}

#[test]
fn hostile_transfers_fail_and_export_nothing() {
    for fault in [
        Fault::DropMidTransfer,
        Fault::OversizedData,
        Fault::OversizedFail,
        Fault::EmptyData,
        Fault::ShortFile,
        Fault::FailRecv,
    ] {
        let (client, _, device) = faulty(fault);
        let dir = tempfile::tempdir().unwrap();
        let exporter = Exporter::new(dir.path(), &[]).unwrap();
        let e = client
            .pull_to(&device, "/sdcard/photo.jpg", &exporter, &Job::new())
            .unwrap_err();
        match fault {
            Fault::DropMidTransfer => assert!(matches!(e, Error::Disconnected), "{e}"),
            Fault::FailRecv => assert!(e.to_string().contains("Permission denied"), "{e}"),
            _ => assert!(matches!(e, Error::Protocol(_)), "{e}"),
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn hostile_listings_and_replies_are_rejected() {
    for fault in [Fault::OversizedName, Fault::SlashName] {
        let (client, _, device) = faulty(fault);
        assert!(matches!(
            client.list(&device, "/sdcard"),
            Err(Error::Protocol(_))
        ));
    }
    let (client, _, _) = start(Fault::BadStatus);
    assert!(matches!(client.server_version(), Err(Error::Protocol(_))));
    let (client, _, _) = start(Fault::BadHex);
    assert!(matches!(client.server_version(), Err(Error::Protocol(_))));
}

#[test]
fn silence_and_endless_output_are_bounded() {
    let (client, _, _) = start(Fault::Silent);
    let client = client.with_timeout(Duration::from_millis(200));
    assert!(matches!(client.server_version(), Err(Error::Timeout)));

    let (client, _, device) = faulty(Fault::EndlessShell);
    assert!(matches!(client.battery(&device), Err(Error::Protocol(_))));
}

#[test]
fn absent_server_gives_guidance() {
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let e = AdbClient::new(addr)
        .with_timeout(Duration::from_secs(5))
        .devices()
        .unwrap_err();
    assert!(matches!(e, Error::AdbServerUnavailable { .. }), "{e}");
    assert!(e.to_string().contains("adb start-server"));
}

#[test]
fn push_round_trips_and_protects_existing_files() {
    let (client, sim, _) = start(Fault::None);
    let device = id(&client);
    let data = pattern(150_001);
    let push = |path: &str, bytes: &[u8], overwrite| {
        let options = PushOptions {
            overwrite,
            modified: Some(5),
        };
        client.push(&device, path, &mut &bytes[..], options, &Job::new())
    };

    assert_eq!(push("/sdcard/new,1.bin", &data, false).unwrap(), 150_001);
    let mut back = Vec::new();
    client
        .pull(&device, "/sdcard/new,1.bin", &mut back, &Job::new())
        .unwrap();
    assert_eq!(back, data);

    let content = |p: &str| sim.lock().unwrap().files[p].1.clone();
    assert!(matches!(
        push("/sdcard/photo.jpg", b"x", false),
        Err(Error::RemoteExists(_))
    ));
    assert_eq!(content("/sdcard/photo.jpg"), pattern(200_000));
    push("/sdcard/photo.jpg", b"x", true).unwrap();
    assert_eq!(content("/sdcard/photo.jpg"), b"x");
    assert!(matches!(
        push("/sdcard/empty", b"x", true),
        Err(Error::RemoteExists(_))
    ));
}

#[test]
fn push_refuses_bad_destinations_before_connecting() {
    let (client, sim, _) = start(Fault::None);
    let device = id(&client);
    let long = format!("/sdcard/{}", "x".repeat(1100));
    for path in [
        "/data/local/tmp/x",
        "sdcard/x",
        "/sdcard/../data/x",
        "/sdcard/dir/",
        "/sdcard/a\0b",
        &long,
    ] {
        let r = client.push(
            &device,
            path,
            &mut io::empty(),
            PushOptions::default(),
            &Job::new(),
        );
        assert!(matches!(r, Err(Error::InvalidInput(_))), "{path}");
    }
    assert_eq!(sim.lock().unwrap().requests, ["host:devices-l"]);
}

#[test]
fn push_failure_and_cancellation_store_nothing() {
    let (client, sim, device) = faulty(Fault::FailSend);
    let e = client
        .push(
            &device,
            "/sdcard/n",
            &mut &b"abc"[..],
            PushOptions::default(),
            &Job::new(),
        )
        .unwrap_err();
    assert!(e.to_string().contains("No space left"), "{e}");

    let job = Job::new();
    job.cancel();
    let r = client.push(
        &device,
        "/sdcard/n",
        &mut &b"abc"[..],
        PushOptions::default(),
        &job,
    );
    assert!(matches!(r, Err(Error::Core(rescue_core::Error::Cancelled))));
    assert!(!sim.lock().unwrap().files.contains_key("/sdcard/n"));
}
