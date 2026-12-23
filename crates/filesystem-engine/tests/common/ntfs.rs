use super::*;

const SS: usize = 512;
const REC: usize = 1024;
pub const TIME: i64 = 1_709_210_096;

/// One file record before it is serialised.
#[derive(Clone)]
pub struct Rec {
    pub seq: u16,
    pub flags: u16,
    pub base: u64,
    pub attrs: Vec<Vec<u8>>,
    pub clusters: Vec<u32>,
}

pub struct NtfsVolume {
    data: Vec<u8>,
    cs: usize,
    clusters: usize,
    space: Space,
    pub recs: Vec<Option<Rec>>,
    dirs: Vec<usize>,
    mft_runs: Vec<(u32, u32)>,
}

pub const MFT_RECORDS: usize = 256;

fn pad8(mut v: Vec<u8>) -> Vec<u8> {
    v.resize(v.len().next_multiple_of(8), 0);
    v
}

pub fn resident(kind: u32, name: &str, flags: u16, body: &[u8]) -> Vec<u8> {
    let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let at = (24 + units.len()).next_multiple_of(8);
    let mut a = vec![0u8; at];
    put(&mut a, 0, &kind.to_le_bytes());
    a[9] = (units.len() / 2) as u8;
    put(&mut a, 10, &24u16.to_le_bytes());
    put(&mut a, 12, &flags.to_le_bytes());
    put(&mut a, 16, &(body.len() as u32).to_le_bytes());
    put(&mut a, 20, &(at as u16).to_le_bytes());
    put(&mut a, 24, &units);
    a.extend(body);
    let mut a = pad8(a);
    let len = a.len() as u32;
    put(&mut a, 4, &len.to_le_bytes());
    a
}

/// `runs` holds cluster number, or `None` for a hole, and length.
pub fn nonresident(
    kind: u32,
    flags: u16,
    vcn: u64,
    runs: &[(Option<u32>, u32)],
    size: u64,
    init: u64,
    cs: usize,
) -> Vec<u8> {
    let mut a = vec![0u8; 64];
    let count: u64 = runs.iter().map(|r| u64::from(r.1)).sum();
    put(&mut a, 0, &kind.to_le_bytes());
    a[8] = 1;
    put(&mut a, 12, &flags.to_le_bytes());
    put(&mut a, 16, &vcn.to_le_bytes());
    put(&mut a, 24, &(vcn + count).wrapping_sub(1).to_le_bytes());
    put(&mut a, 32, &64u16.to_le_bytes());
    put(&mut a, 40, &(count * cs as u64).to_le_bytes());
    put(&mut a, 48, &size.to_le_bytes());
    put(&mut a, 56, &init.to_le_bytes());
    let mut last = 0i64;
    for (lcn, len) in runs {
        match lcn {
            None => {
                a.push(0x04);
                a.extend(len.to_le_bytes());
            }
            Some(l) => {
                a.push(0x34);
                a.extend(len.to_le_bytes());
                let step = i64::from(*l) - last;
                a.extend(&step.to_le_bytes()[..3]);
                last = i64::from(*l);
            }
        }
    }
    a.push(0);
    let mut a = pad8(a);
    let len = a.len() as u32;
    put(&mut a, 4, &len.to_le_bytes());
    a
}

pub fn runs_of(clusters: &[u32]) -> Vec<(Option<u32>, u32)> {
    let mut out: Vec<(Option<u32>, u32)> = Vec::new();
    for c in clusters {
        match out.last_mut() {
            Some((Some(s), n)) if *s + *n == *c => *n += 1,
            _ => out.push((Some(*c), 1)),
        }
    }
    out
}

fn stamp() -> [u8; 8] {
    ((TIME + 11_644_473_600) as u64 * 10_000_000).to_le_bytes()
}

pub fn name_attr(parent: u64, name: &str, space: u8) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut b = vec![0u8; 66];
    put(&mut b, 0, &parent.to_le_bytes());
    for at in [8, 16, 24, 32] {
        put(&mut b, at, &stamp());
    }
    b[64] = units.len() as u8;
    b[65] = space;
    b.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    resident(0x30, "", 0, &b)
}

fn info() -> Vec<u8> {
    let mut b = vec![0u8; 48];
    for at in [0, 8, 16, 24] {
        put(&mut b, at, &stamp());
    }
    resident(0x10, "", 0, &b)
}

impl NtfsVolume {
    /// `split_mft` stores the file table in two distant pieces.
    pub fn new(clusters: usize, cs: usize, split_mft: bool) -> Self {
        let mut data = vec![0u8; clusters * cs + SS];
        put(&mut data, 0, &[0xEB, 0x52, 0x90]);
        put(&mut data, 3, b"NTFS    ");
        put(&mut data, 11, &(SS as u16).to_le_bytes());
        data[13] = (cs / SS) as u8;
        data[21] = 0xF8;
        put(&mut data, 40, &((clusters * cs / SS) as u64).to_le_bytes());
        put(&mut data, 48, &4u64.to_le_bytes());
        put(&mut data, 56, &2u64.to_le_bytes());
        data[64] = if REC >= cs {
            (REC / cs) as u8
        } else {
            (-10i8) as u8
        };
        data[68] = 1;
        put(&mut data, 510, &[0x55, 0xAA]);
        let end = data.len() - SS;
        data.copy_within(0..SS, end);
        let mut v = Self {
            data,
            cs,
            clusters,
            space: Space(vec![false; clusters], 0),
            recs: vec![None; MFT_RECORDS],
            dirs: vec![5],
            mft_runs: vec![],
        };
        v.space.mark(&[0, 1, 2, 3], true);
        let need = (MFT_RECORDS * REC / cs) as u32;
        v.mft_runs = if split_mft {
            let half = need / 2;
            vec![(4, half), (clusters as u32 / 2, need - half)]
        } else {
            vec![(4, need)]
        };
        let mft: Vec<u32> = v.mft_runs.iter().flat_map(|(s, n)| *s..*s + *n).collect();
        v.space.mark(&mft, true);
        let size = (MFT_RECORDS * REC) as u64;
        let root = 5 | 5 << 48;
        let data_attr = nonresident(0x80, 0, 0, &runs_of(&mft), size, size, cs);
        v.recs[0] = Some(v.rec(
            1,
            1,
            vec![info(), name_attr(root, "$MFT", 3), data_attr],
            mft,
        ));
        v.recs[5] = Some(v.rec(5, 3, vec![info(), name_attr(root, ".", 3)], vec![]));
        let map = v.space.take_run(clusters.div_ceil(8).div_ceil(cs));
        let len = clusters.div_ceil(8) as u64;
        let a = nonresident(0x80, 0, 0, &runs_of(&map), len, len, cs);
        v.recs[6] = Some(v.rec(6, 1, vec![info(), name_attr(root, "$Bitmap", 3), a], map));
        v
    }
    pub fn rec(&self, seq: u16, flags: u16, attrs: Vec<Vec<u8>>, clusters: Vec<u32>) -> Rec {
        Rec {
            seq,
            flags,
            base: 0,
            attrs,
            clusters,
        }
    }
    pub fn free_record(&self) -> usize {
        (24..MFT_RECORDS)
            .find(|i| self.recs[*i].is_none())
            .expect("no free record")
    }
    pub fn reference(&self, record: usize) -> u64 {
        record as u64 | u64::from(self.recs[record].as_ref().unwrap().seq) << 48
    }
    pub fn dir_ref(&self, dir: usize) -> u64 {
        self.reference(self.dirs[dir])
    }
    pub fn write(&mut self, clusters: &[u32], data: &[u8]) {
        self.space.mark(clusters, true);
        for (c, part) in clusters.iter().zip(data.chunks(self.cs)) {
            put(&mut self.data, *c as usize * self.cs, part);
        }
    }
    /// Adds a file whose attributes besides the standard ones are given.
    pub fn add_raw(
        &mut self,
        dir: usize,
        names: &[(&str, u8)],
        mut attrs: Vec<Vec<u8>>,
        clusters: Vec<u32>,
    ) -> usize {
        let parent = self.dir_ref(dir);
        let mut all = vec![info()];
        // Attributes are kept in ascending order of type.
        let mut names: Vec<_> = names
            .iter()
            .map(|(n, s)| name_attr(parent, n, *s))
            .collect();
        if attrs.first().is_some_and(|a| a[0] == 0x20) {
            all.push(attrs.remove(0));
        }
        all.append(&mut names);
        all.append(&mut attrs);
        let n = self.free_record();
        self.recs[n] = Some(self.rec(7, 1, all, clusters));
        n
    }
    /// Lets another file take over a deleted record.
    pub fn retire(&mut self, record: usize) {
        self.recs[record] = None;
    }
}

impl Volume for NtfsVolume {
    const CONTIGUITY_KNOWN: bool = true;

    fn mkdir(&mut self, parent: usize, name: &str) -> usize {
        let p = self.dir_ref(parent);
        let n = self.free_record();
        self.recs[n] = Some(self.rec(3, 3, vec![info(), name_attr(p, name, 1)], vec![]));
        self.dirs.push(n);
        self.dirs.len() - 1
    }
    fn add_at(&mut self, dir: usize, name: &str, data: &[u8], clusters: &[u32]) -> usize {
        self.write(clusters, data);
        let len = data.len() as u64;
        let a = nonresident(0x80, 0, 0, &runs_of(clusters), len, len, self.cs);
        self.add_raw(
            dir,
            &[("SHORT~1", 2), (name, 1)],
            vec![a],
            clusters.to_vec(),
        )
    }
    fn delete(&mut self, file: usize) {
        let r = self.recs[file].as_mut().unwrap();
        r.flags &= !1;
        r.seq += 1;
        let list = r.clusters.clone();
        self.space.mark(&list, false);
    }
    fn delete_dir(&mut self, dir: usize) {
        self.delete(self.dirs[dir]);
    }
    fn cluster(&self) -> usize {
        self.cs
    }
    fn space(&mut self) -> &mut Space {
        &mut self.space
    }
    fn place(&self, c: u32) -> usize {
        c as usize * self.cs
    }
    fn image(&self) -> Vec<u8> {
        let mut out = self.data.clone();
        let map = self.recs[6].as_ref().unwrap().clusters[0] as usize * self.cs;
        for c in 0..self.clusters {
            if self.space.0[c] {
                out[map + c / 8] |= 1 << (c % 8);
            }
        }
        let mut table = Vec::new();
        for (i, r) in self.recs.iter().enumerate() {
            let mut b = vec![0u8; REC];
            if let Some(r) = r {
                put(&mut b, 0, b"FILE");
                put(&mut b, 4, &48u16.to_le_bytes());
                put(&mut b, 6, &3u16.to_le_bytes());
                put(&mut b, 16, &r.seq.to_le_bytes());
                put(&mut b, 20, &56u16.to_le_bytes());
                put(&mut b, 22, &r.flags.to_le_bytes());
                put(&mut b, 32, &r.base.to_le_bytes());
                put(&mut b, 44, &(i as u32).to_le_bytes());
                let mut body = r.attrs.concat();
                body.extend([255, 255, 255, 255, 0, 0, 0, 0]);
                assert!(56 + body.len() <= REC, "record {i} is too large");
                put(&mut b, 24, &(56 + body.len() as u32).to_le_bytes());
                put(&mut b, 28, &(REC as u32).to_le_bytes());
                put(&mut b, 56, &body);
                // Replace the last two bytes of each sector.
                put(&mut b, 48, &[0x5A, 0xA5]);
                for s in 0..2 {
                    let end = s * 512 + 510;
                    let old = [b[end], b[end + 1]];
                    put(&mut b, 50 + s * 2, &old);
                    put(&mut b, end, &[0x5A, 0xA5]);
                }
            }
            table.extend(b);
        }
        let mut rest = &table[..];
        for (start, n) in &self.mft_runs {
            let (now, later) = rest.split_at(*n as usize * self.cs);
            put(&mut out, *start as usize * self.cs, now);
            rest = later;
        }
        let mirror = 2 * self.cs;
        put(&mut out, mirror, &table[..(4 * REC).min(2 * self.cs)]);
        out
    }
}
