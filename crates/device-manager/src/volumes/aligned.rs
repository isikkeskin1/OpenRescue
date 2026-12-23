//! Device handles accept only whole-sector reads; this adapts arbitrary ones.

// Only Windows has raw devices here; the logic is still tested everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use std::io;

/// Largest single device read, which bounds the bounce buffer.
const MAX_CHUNK: u64 = 1 << 20;

/// Reads at `offset` using only sector-aligned requests into sector-aligned
/// memory. May return fewer bytes than asked; returns 0 only at or past `len`.
pub(super) fn read(
    len: u64,
    sector: u32,
    offset: u64,
    buf: &mut [u8],
    mut device: impl FnMut(u64, &mut [u8]) -> io::Result<usize>,
) -> rescue_core::Result<usize> {
    if offset >= len || buf.is_empty() {
        return Ok(0);
    }
    let sector = u64::from(sector);
    let skip = offset % sector;
    let start = offset - skip;
    let want = (buf.len() as u64).min(len - offset).min(MAX_CHUNK);
    let span = (skip + want).next_multiple_of(sector) as usize;

    let align = sector as usize;
    let mut store = vec![0u8; span + align];
    let pad = (store.as_ptr() as usize).wrapping_neg() & (align - 1);
    let bounce = &mut store[pad..pad + span];

    let got = loop {
        match device(start, bounce) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => break other?,
        }
    };
    let n = (got as u64).saturating_sub(skip).min(want) as usize;
    if n == 0 {
        // Returning 0 here would look like the end of the device.
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("the device returned no data at offset {offset}"),
        )
        .into());
    }
    buf[..n].copy_from_slice(&bounce[skip as usize..skip as usize + n]);
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn strict(data: &[u8], sector: u32) -> impl FnMut(u64, &mut [u8]) -> io::Result<usize> {
        move |at, dst| {
            let s = sector as usize;
            assert_eq!(at % u64::from(sector), 0, "unaligned offset");
            assert_eq!(dst.len() % s, 0, "unaligned length");
            assert_eq!(dst.as_ptr() as usize % s, 0, "unaligned memory");
            let rest = &data[(at as usize).min(data.len())..];
            let n = rest.len().min(dst.len());
            dst[..n].copy_from_slice(&rest[..n]);
            Ok(n)
        }
    }

    proptest! {
        #[test]
        fn any_range_reads_correctly_through_aligned_requests(
            sectors in 1usize..20,
            big in any::<bool>(),
            offset in 0u64..100_000,
            want in 0usize..20_000,
        ) {
            let sector = if big { 4096 } else { 512 };
            let data: Vec<u8> = (0..sectors * sector as usize).map(|i| (i % 251) as u8).collect();
            let mut out = vec![0; want];
            let n = read(data.len() as u64, sector, offset, &mut out, strict(&data, sector)).unwrap();
            let expected = (data.len() as u64).saturating_sub(offset).min(want as u64) as usize;
            prop_assert_eq!(n, expected);
            if n > 0 {
                prop_assert_eq!(&out[..n], &data[offset as usize..offset as usize + n]);
            }
        }
    }

    #[test]
    fn large_reads_are_chunked_and_a_dry_device_is_an_error() {
        let data = vec![7; 3 << 20];
        let mut out = vec![0; 3 << 20];
        let n = read(data.len() as u64, 512, 0, &mut out, strict(&data, 512)).unwrap();
        assert_eq!(n, MAX_CHUNK as usize);
        assert!(read(4096, 512, 0, &mut out, |_, _| Ok(0)).is_err());
        assert!(read(4096, 512, 600, &mut out, |_, _| Ok(50)).is_err());
    }
}
