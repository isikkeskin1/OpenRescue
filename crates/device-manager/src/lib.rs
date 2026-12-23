//! Access to local volumes and disks (read-only) and to Android devices
//! through the user's own ADB server.

pub mod adb;
pub mod error;
pub mod volumes;

pub use error::{Error, Result};
