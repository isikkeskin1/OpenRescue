//! A client for the protocol of the user's ADB server (TCP, usually
//! 127.0.0.1:5037). Everything a device or server sends is treated as hostile:
//! lengths are bounded, every socket has a timeout and text is cleaned.

mod locate;
mod parse;
mod sync;
mod wire;

pub use locate::{find_adb, start_server};
pub use parse::{Battery, BatteryHealth, BatteryStatus, Identity, Storage};
pub use sync::{DirEntry, PushOptions, RemoteStat};

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};
use wire::Conn;

const MAX_SHELL_OUTPUT: usize = 64 * 1024;

/// Identifies a device to [`AdbClient`]. It is the ADB serial, which is
/// personal data, so `Debug` does not print it.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(String);

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceId(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Online,
    Unauthorized,
    Authorizing,
    Offline,
    Connecting,
    Recovery,
    Rescue,
    Sideload,
    Bootloader,
    NoPermissions,
    Unknown,
}

impl DeviceState {
    /// What the state means and what the user can do, in plain language.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Online => "Connected and ready.",
            Self::Unauthorized => {
                "Unlock the phone and tap Allow on the \"Allow USB debugging?\" prompt. If no \
                 prompt appears, unplug the cable and plug it in again."
            }
            Self::Authorizing => "Waiting for authorization. Check the phone screen.",
            Self::Offline => {
                "The phone is not responding. Reconnect the cable, or turn USB debugging off and \
                 on again."
            }
            Self::Connecting => "Still connecting. Wait a moment and refresh.",
            Self::Recovery => {
                "The phone is in recovery mode. Files are usually not accessible; restart it into \
                 Android."
            }
            Self::Rescue => "The phone is in rescue mode, which gives no access to files.",
            Self::Sideload => {
                "The phone is waiting for an update package (sideload). Restart it into Android to \
                 access files."
            }
            Self::Bootloader => {
                "The phone is in the bootloader. Restart it into Android to access files."
            }
            Self::NoPermissions => {
                "This computer is not allowed to open the USB device. Check the USB driver."
            }
            Self::Unknown => "The phone reported a state OpenRescue does not recognise.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    pub state: DeviceState,
    /// Model as the ADB server lists it, when it does.
    pub model: Option<String>,
    pub hint: String,
}

/// Connects to an ADB server. Each operation uses its own connection.
#[derive(Debug, Clone)]
pub struct AdbClient {
    addr: SocketAddr,
    timeout: Duration,
}

impl Default for AdbClient {
    fn default() -> Self {
        Self::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 5037)))
    }
}

impl AdbClient {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            timeout: Duration::from_secs(30),
        }
    }

    /// How long any single connect, read or write may stall.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(Duration::from_millis(1));
        self
    }

    pub fn server_version(&self) -> Result<u32> {
        let mut conn = self.connect()?;
        conn.request("host:version")?;
        parse::hex_u32(&conn.hex_block()?)
            .ok_or_else(|| Error::Protocol("server version is not a number".into()))
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut conn = self.connect()?;
        conn.request("host:devices-l")?;
        Ok(parse::devices(&String::from_utf8_lossy(&conn.hex_block()?)))
    }

    /// Manufacturer, model and Android version. The serial is not queried.
    pub fn identity(&self, device: &DeviceId) -> Result<Identity> {
        let out = self.shell(
            device,
            "getprop ro.product.manufacturer; getprop ro.product.model; \
             getprop ro.build.version.release",
        )?;
        parse::identity(&out)
    }

    pub fn battery(&self, device: &DeviceId) -> Result<Battery> {
        parse::battery(&self.shell(device, "dumpsys battery")?)
    }

    /// Size of the shared storage volume.
    pub fn storage(&self, device: &DeviceId) -> Result<Storage> {
        parse::storage(&self.shell(device, "df -k /sdcard")?)
    }

    fn connect(&self) -> Result<Conn> {
        Conn::open(self.addr, self.timeout)
    }

    /// A connection switched to one device and then to one of its services.
    fn service(&self, device: &DeviceId, service: &str) -> Result<Conn> {
        let serial = device.0.as_str();
        if serial.is_empty() || serial.len() > 256 || serial.chars().any(char::is_control) {
            return Err(Error::InvalidInput("device identifier".into()));
        }
        let mut conn = self.connect()?;
        conn.request(&format!("host:transport:{serial}"))
            .and_then(|()| conn.request(service))
            .map_err(|e| match e {
                // Server messages quote the serial; keep it out of logs.
                Error::Adb(m) => Error::Adb(m.replace(serial, "<device>")),
                other => other,
            })?;
        Ok(conn)
    }

    /// Runs one of our fixed commands. No caller-supplied text reaches a
    /// device shell; paths go through the sync protocol only.
    fn shell(&self, device: &DeviceId, command: &'static str) -> Result<String> {
        let mut conn = self.service(device, &format!("shell:{command}"))?;
        let deadline = Instant::now() + self.timeout;
        let out = conn.read_to_close(MAX_SHELL_OUTPUT, deadline)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}
