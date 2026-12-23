use crate::{Error, Result};
use std::fs::File;
use std::io;
use std::path::Path;

/// Random-access, read-only recovery medium.
///
/// There is deliberately no way to write through this trait.
pub trait Source: Send + Sync {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads up to `buf.len()` bytes. Returns 0 only at or past the end.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize>;

    /// Fills `buf` or fails.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.read_at(offset.saturating_add(done as u64), &mut buf[done..])?;
            if n == 0 {
                return Err(Error::OutOfBounds {
                    offset,
                    len: buf.len(),
                });
            }
            done += n;
        }
        Ok(())
    }

    /// Reads `len` bytes, checking the range before allocating so that a
    /// corrupt length field cannot exhaust memory.
    fn read_vec(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        match offset.checked_add(len as u64) {
            Some(end) if end <= self.len() => {}
            _ => return Err(Error::OutOfBounds { offset, len }),
        }
        let mut buf = vec![0; len];
        self.read_exact_at(offset, &mut buf)?;
        Ok(buf)
    }
}

impl<S: Source + ?Sized> Source for std::sync::Arc<S> {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        (**self).read_at(offset, buf)
    }
}

impl<S: Source + ?Sized> Source for &S {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        (**self).read_at(offset, buf)
    }
}

/// An image or ordinary file, opened without write access.
pub struct FileSource {
    file: File,
    len: u64,
}

impl FileSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(Error::Unsupported("the path is not a regular file".into()));
        }
        Ok(Self {
            len: meta.len(),
            file,
        })
    }
}

impl Source for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        loop {
            match positioned_read(&self.file, buf, offset) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => return Ok(other?),
            }
        }
    }
}

#[cfg(windows)]
fn positioned_read(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
fn positioned_read(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

pub struct MemorySource(pub Vec<u8>);

impl Source for MemorySource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let Some(rest) = usize::try_from(offset).ok().and_then(|o| self.0.get(o..)) else {
            return Ok(0);
        };
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
}

/// A bounded view, such as one partition of a disk.
pub struct Window<S> {
    inner: S,
    start: u64,
    len: u64,
}

impl<S: Source> Window<S> {
    /// The view is clipped to the end of `inner`.
    pub fn new(inner: S, start: u64, len: u64) -> Self {
        let len = len.min(inner.len().saturating_sub(start));
        Self { inner, start, len }
    }
}

impl<S: Source> Source for Window<S> {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.len - offset) as usize;
        self.inner.read_at(self.start + offset, &mut buf[..n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_cannot_escape_its_bounds() {
        let w = Window::new(MemorySource((0..100).collect()), 10, 5);
        assert_eq!(w.read_vec(0, 5).unwrap(), [10, 11, 12, 13, 14]);
        assert!(w.read_vec(3, 3).is_err());
        assert!(w.read_vec(u64::MAX, 2).is_err());
        assert_eq!(Window::new(MemorySource(vec![0; 10]), 8, 100).len(), 2);
        assert_eq!(Window::new(MemorySource(vec![0; 10]), 80, 100).len(), 0);
    }

    #[test]
    fn huge_length_is_rejected_before_allocating() {
        assert!(MemorySource(vec![0; 8]).read_vec(0, usize::MAX).is_err());
    }
}
