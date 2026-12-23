//! Pure parsers for server and device text.

use super::{Device, DeviceId, DeviceState};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub android_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryStatus {
    Charging,
    Discharging,
    NotCharging,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryHealth {
    Good,
    Overheat,
    Dead,
    OverVoltage,
    Failure,
    Cold,
}

/// What `dumpsys battery` reports. Vendors differ, so every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Battery {
    pub level_percent: Option<u8>,
    pub status: Option<BatteryStatus>,
    pub health: Option<BatteryHealth>,
    pub temperature_celsius: Option<f32>,
    pub voltage_mv: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Storage {
    pub total: u64,
    pub used: u64,
    pub available: u64,
}

pub(super) fn hex_u32(digits: &[u8]) -> Option<u32> {
    // `from_str_radix` alone would accept a sign.
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

fn field(s: &str) -> Option<String> {
    let s: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    (!s.is_empty()).then_some(s)
}

/// Parses `host:devices-l`. Lines that name no addressable device are skipped.
pub(super) fn devices(text: &str) -> Vec<Device> {
    text.lines()
        .take(256)
        .filter_map(|line| {
            if line.starts_with("(no serial") {
                return None;
            }
            let mut words = line.split_whitespace();
            let serial = words.next()?;
            if serial.len() > 256 || serial.chars().any(char::is_control) {
                return None;
            }
            let state = match words.next()? {
                "device" => DeviceState::Online,
                "unauthorized" => DeviceState::Unauthorized,
                "authorizing" => DeviceState::Authorizing,
                "offline" => DeviceState::Offline,
                "connecting" => DeviceState::Connecting,
                "recovery" => DeviceState::Recovery,
                "rescue" => DeviceState::Rescue,
                "sideload" => DeviceState::Sideload,
                "bootloader" => DeviceState::Bootloader,
                "no" => DeviceState::NoPermissions,
                _ => DeviceState::Unknown,
            };
            let model = words
                .find_map(|w| w.strip_prefix("model:"))
                .and_then(|m| field(&m.replace('_', " ")));
            Some(Device {
                id: DeviceId(serial.to_string()),
                state,
                model,
                hint: state.hint().to_string(),
            })
        })
        .collect()
}

/// Parses the output of the three `getprop` calls, one line each.
pub(super) fn identity(out: &str) -> Result<Identity> {
    let lines: Vec<&str> = out.lines().collect();
    let [manufacturer, model, version] = lines[..] else {
        return Err(Error::Protocol("unrecognised getprop output".into()));
    };
    Ok(Identity {
        manufacturer: field(manufacturer),
        model: field(model),
        android_version: field(version),
    })
}

pub(super) fn battery(out: &str) -> Result<Battery> {
    let mut b = Battery::default();
    let (mut level, mut scale) = (None::<u32>, None::<u32>);
    for line in out.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Ok(n) = value.trim().parse::<i64>() else {
            continue;
        };
        match key.trim() {
            "level" => level = u32::try_from(n).ok(),
            "scale" => scale = u32::try_from(n).ok(),
            "status" => {
                b.status = match n {
                    2 => Some(BatteryStatus::Charging),
                    3 => Some(BatteryStatus::Discharging),
                    4 => Some(BatteryStatus::NotCharging),
                    5 => Some(BatteryStatus::Full),
                    _ => None,
                }
            }
            "health" => {
                b.health = match n {
                    2 => Some(BatteryHealth::Good),
                    3 => Some(BatteryHealth::Overheat),
                    4 => Some(BatteryHealth::Dead),
                    5 => Some(BatteryHealth::OverVoltage),
                    6 => Some(BatteryHealth::Failure),
                    7 => Some(BatteryHealth::Cold),
                    _ => None,
                }
            }
            // Tenths of a degree. Values outside this range are not believable.
            "temperature" if (-500..=1500).contains(&n) => {
                b.temperature_celsius = Some(n as f32 / 10.0);
            }
            "voltage" => b.voltage_mv = u32::try_from(n).ok(),
            _ => {}
        }
    }
    b.level_percent = level.and_then(|l| {
        let scale = scale.unwrap_or(100);
        (scale > 0 && l <= scale).then(|| (u64::from(l) * 100 / u64::from(scale)) as u8)
    });
    if b == Battery::default() {
        return Err(Error::Protocol("unrecognised battery output".into()));
    }
    Ok(b)
}

/// Parses toybox `df -k`. Older formats with unit suffixes are rejected rather
/// than guessed at.
pub(super) fn storage(out: &str) -> Result<Storage> {
    let bad = || Error::Protocol("unrecognised df output".into());
    let mut lines = out.lines();
    lines
        .find(|l| l.contains("1K-blocks") || l.contains("1024-blocks"))
        .ok_or_else(bad)?;
    // A long filesystem name can push the numbers onto the next line.
    let words: Vec<&str> = lines.flat_map(str::split_whitespace).collect();
    let percent = words
        .iter()
        .position(|w| w.ends_with('%'))
        .ok_or_else(bad)?;
    let kib = |back: usize| {
        percent
            .checked_sub(back)
            .and_then(|i| words[i].parse::<u64>().ok())
            .and_then(|n| n.checked_mul(1024))
            .ok_or_else(bad)
    };
    Ok(Storage {
        total: kib(3)?,
        used: kib(2)?,
        available: kib(1)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn hex_lengths_are_strict() {
        assert_eq!(hex_u32(b"001F"), Some(31));
        for bad in [&b"+001"[..], b"-001", b" 001", b"00g1", b""] {
            assert_eq!(hex_u32(bad), None);
        }
    }

    #[test]
    fn device_states_models_and_junk() {
        let list = devices(
            "emulator-5554          device product:sdk model:Pixel_7 transport_id:1\n\
             AAAA                   unauthorized usb:1-1 transport_id:2\n\
             BBBB\toffline\n\
             CCCC no permissions (udev rules); see [http://x] usb:1-2\n\
             DDDD recovery\nEEEE sideload\nFFFF bootloader\nGGGG nonsense\n\
             (no serial number)     device\n\n   \nlonely\n",
        );
        use DeviceState::*;
        assert_eq!(
            list.iter().map(|d| d.state).collect::<Vec<_>>(),
            [
                Online,
                Unauthorized,
                Offline,
                NoPermissions,
                Recovery,
                Sideload,
                Bootloader,
                Unknown
            ]
        );
        assert_eq!(list[0].model.as_deref(), Some("Pixel 7"));
        assert!(list[1].hint.contains("Allow"));
        assert!(!format!("{list:?}").contains("emulator-5554"));
    }

    #[test]
    fn device_reports() {
        let id = identity("Google\r\nPixel 7\r\n14\r\n").unwrap();
        assert_eq!(id.model.as_deref(), Some("Pixel 7"));
        assert_eq!(identity("\n\n14\n").unwrap().manufacturer, None);
        assert!(identity("error: nope\n").is_err());

        let b = battery(
            "Current Battery Service state:\n  AC powered: false\n  status: 3\n  health: 2\n  \
             level: 40\n  scale: 50\n  voltage: 3900\n  temperature: 291\n",
        )
        .unwrap();
        assert_eq!(b.level_percent, Some(80));
        assert_eq!(b.status, Some(BatteryStatus::Discharging));
        assert_eq!(b.health, Some(BatteryHealth::Good));
        assert_eq!(b.temperature_celsius, Some(29.1));
        assert!(battery("Can't find service: battery").is_err());
        assert!(battery("level: 500\nscale: 100\n").is_err());

        let want = Storage {
            total: 1000 * 1024,
            used: 400 * 1024,
            available: 600 * 1024,
        };
        let head = "Filesystem 1K-blocks Used Available Use% Mounted on\n";
        for row in [
            "/dev/fuse 1000 400 600 40% /storage/emulated\n",
            "/dev/very/long/name\n 1000 400 600 40% /storage/emulated\n",
        ] {
            assert_eq!(storage(&format!("{head}{row}")).unwrap(), want);
        }
        assert!(storage("Filesystem Size Used Free Blksize\n/sdcard 1G 1M 1G 4096\n").is_err());
        assert!(storage(&format!("{head}x 40% y\n")).is_err());
        assert!(storage(&format!("{head}x {0} 1 1 1% y\n", u64::MAX)).is_err());
    }

    fn hostile() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            r"(Filesystem 1K-blocks|level|scale|temperature|model|no|device|[:% \n\t]|[0-9]{1,25}|-){0,60}",
        ]
    }

    proptest! {
        #[test]
        fn parsers_never_panic(text in hostile()) {
            let _ = devices(&text);
            let _ = identity(&text);
            let _ = battery(&text);
            let _ = storage(&text);
            let _ = hex_u32(text.as_bytes());
        }
    }
}
