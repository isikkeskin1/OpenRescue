//! Framing: requests are four hex digits of length and then the text; replies
//! start with `OKAY` or `FAIL`.

use crate::{Error, Result};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

pub(super) struct Conn(TcpStream);

fn io_error(e: io::Error) -> Error {
    use io::ErrorKind as K;
    match e.kind() {
        K::WouldBlock | K::TimedOut => Error::Timeout,
        K::UnexpectedEof
        | K::ConnectionReset
        | K::ConnectionAborted
        | K::BrokenPipe
        | K::WriteZero => Error::Disconnected,
        _ => e.into(),
    }
}

/// Makes server or device text safe to show.
pub(super) fn clean(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .take(300)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl Conn {
    pub(super) fn open(addr: SocketAddr, timeout: Duration) -> Result<Self> {
        let unavailable = |source| Error::AdbServerUnavailable { addr, source };
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(unavailable)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true)?;
        Ok(Self(stream))
    }

    pub(super) fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.0.write_all(bytes).map_err(io_error)
    }

    pub(super) fn fill(&mut self, buf: &mut [u8]) -> Result<()> {
        self.0.read_exact(buf).map_err(io_error)
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0; N];
        self.fill(&mut b)?;
        Ok(b)
    }

    /// A four-hex-digit length followed by that many bytes, so at most 64 KiB.
    pub(super) fn hex_block(&mut self) -> Result<Vec<u8>> {
        let head: [u8; 4] = self.array()?;
        let len = super::parse::hex_u32(&head)
            .ok_or_else(|| Error::Protocol(format!("bad length {:?}", clean(&head))))?;
        let mut body = vec![0; len as usize];
        self.fill(&mut body)?;
        Ok(body)
    }

    pub(super) fn request(&mut self, text: &str) -> Result<()> {
        if text.len() > 0xffff {
            return Err(Error::InvalidInput("request is too long".into()));
        }
        self.send(format!("{:04x}{text}", text.len()).as_bytes())?;
        match &self.array::<4>()? {
            b"OKAY" => Ok(()),
            b"FAIL" => Err(Error::Adb(clean(&self.hex_block()?))),
            other => Err(Error::Protocol(format!("bad status {:?}", clean(other)))),
        }
    }

    pub(super) fn read_to_close(&mut self, max: usize, deadline: Instant) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            if Instant::now() > deadline {
                return Err(Error::Timeout);
            }
            match self.0.read(&mut chunk) {
                Ok(0) => return Ok(out),
                Ok(n) if out.len() + n > max => {
                    return Err(Error::Protocol("command output is too large".into()));
                }
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(io_error(e)),
            }
        }
    }
}
