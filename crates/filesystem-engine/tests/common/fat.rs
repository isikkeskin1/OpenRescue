use super::*;

pub const SECTOR: usize = 512;
const RESERVED: usize = 32;

pub struct FatVolume {
    pub data: Vec<u8>,
    pub bits: u32,
    spc: usize,
    fat_sectors: usize,
    root_entries: usize,
    pub space: Space,
    /// Clusters of each folder; empty for the fixed root.
    pub dirs: Vec<Vec<u32>>,
    dir_slots: Vec<Vec<usize>>,
    files: Vec<(Vec<usize>, Vec<u32>)>,
    /// Clear the upper half of the start cluster on deletion, as Windows does.
    pub clear_high: bool,
    serial: u32,
}

impl FatVolume {
    pub fn new(bits: u32, clusters: usize, spc: usize) -> Self {
        let fat_sectors = ((clusters + 2) * bits as usize).div_ceil(8 * SECTOR);
        let root_entries = if bits == 32 { 0 } else { 512 };
        let sectors = RESERVED + 2 * fat_sectors + root_entries / 16 + clusters * spc;
        let mut b = vec![0; sectors * SECTOR];
        put(&mut b, 0, &[0xEB, 0x58, 0x90]);
        put(&mut b, 3, b"MSDOS5.0");
        put(&mut b, 11, &(SECTOR as u16).to_le_bytes());
        b[13] = spc as u8;
        put(&mut b, 14, &(RESERVED as u16).to_le_bytes());
        b[16] = 2;
        put(&mut b, 17, &(root_entries as u16).to_le_bytes());
        b[21] = 0xF8;
        put(&mut b, 32, &(sectors as u32).to_le_bytes());
        if bits == 32 {
            put(&mut b, 36, &(fat_sectors as u32).to_le_bytes());
            put(&mut b, 44, &2u32.to_le_bytes());
            put(&mut b, 48, &1u16.to_le_bytes());
            put(&mut b, 50, &6u16.to_le_bytes());
        } else {
            put(&mut b, 22, &(fat_sectors as u16).to_le_bytes());
        }
        put(&mut b, 510, &[0x55, 0xAA]);
        if bits == 32 {
            b.copy_within(0..512, 6 * 512);
        }
        let mut used = vec![false; clusters + 2];
        used[0] = true;
        used[1] = true;
        let mut v = Self {
            data: b,
            bits,
            spc,
            fat_sectors,
            root_entries,
            space: Space(used, 0),
            dirs: vec![vec![]],
            dir_slots: vec![vec![]],
            files: vec![],
            clear_high: false,
            serial: 0,
        };
        let eoc = v.eoc();
        v.link(0, eoc & !0xFF | 0xF8);
        v.link(1, eoc);
        if bits == 32 {
            v.space.0[2] = true;
            v.link(2, eoc);
            v.dirs[0] = vec![2];
        }
        v
    }

    fn eoc(&self) -> u32 {
        match self.bits {
            12 => 0xFFF,
            16 => 0xFFFF,
            _ => 0x0FFF_FFFF,
        }
    }
    pub fn link(&mut self, c: u32, to: u32) {
        for copy in 0..2 {
            let fat = (RESERVED + copy * self.fat_sectors) * SECTOR;
            let c = c as usize;
            match self.bits {
                12 => {
                    let at = fat + c * 3 / 2;
                    let old = u16::from_le_bytes([self.data[at], self.data[at + 1]]);
                    let v = if c % 2 == 1 {
                        old & 0x000F | (to as u16) << 4
                    } else {
                        old & 0xF000 | to as u16
                    };
                    put(&mut self.data, at, &v.to_le_bytes());
                }
                16 => put(&mut self.data, fat + c * 2, &(to as u16).to_le_bytes()),
                _ => put(&mut self.data, fat + c * 4, &to.to_le_bytes()),
            }
        }
    }
    fn root_at(&self) -> usize {
        (RESERVED + 2 * self.fat_sectors) * SECTOR
    }
    pub fn offset(&self, c: u32) -> usize {
        self.root_at() + self.root_entries * 32 + (c as usize - 2) * self.spc * SECTOR
    }
    fn chain(&mut self, list: &[u32]) {
        for w in list.windows(2) {
            self.link(w[0], w[1]);
        }
        if let Some(l) = list.last() {
            let eoc = self.eoc();
            self.link(*l, eoc);
        }
    }

    fn slots(&self, dir: usize) -> Vec<usize> {
        if dir == 0 && self.bits != 32 {
            return (0..self.root_entries)
                .map(|i| self.root_at() + i * 32)
                .collect();
        }
        let per = self.spc * SECTOR / 32;
        self.dirs[dir]
            .iter()
            .flat_map(|c| {
                let at = self.offset(*c);
                (0..per).map(move |i| at + i * 32)
            })
            .collect()
    }

    fn append(&mut self, dir: usize, entries: &[[u8; 32]]) -> Vec<usize> {
        loop {
            let free: Vec<usize> = self
                .slots(dir)
                .into_iter()
                .filter(|s| self.data[*s] == 0)
                .take(entries.len())
                .collect();
            if free.len() == entries.len() {
                for (s, e) in free.iter().zip(entries) {
                    put(&mut self.data, *s, e);
                }
                return free;
            }
            // Prefer the next cluster, as a driver would on an empty volume.
            let next = *self.dirs[dir].last().unwrap() + 1;
            let c = if self.space.0[next as usize] {
                self.space.take(1)[0]
            } else {
                self.space.mark(&[next], true);
                next
            };
            let at = self.offset(c);
            self.data[at..at + self.spc * SECTOR].fill(0);
            self.dirs[dir].push(c);
            let list = self.dirs[dir].clone();
            self.chain(&list);
        }
    }

    fn entries(&mut self, name: &str, attr: u8, first: u32, size: u32) -> Vec<[u8; 32]> {
        let (base, ext) = name.rsplit_once('.').unwrap_or((name, ""));
        let plain = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        };
        let short_ok = plain(base) && plain(ext) && base.len() <= 8 && ext.len() <= 3;
        let mut short = [b' '; 11];
        if short_ok {
            put(&mut short, 0, base.as_bytes());
            put(&mut short, 8, ext.as_bytes());
        } else {
            self.serial += 1;
            let clean = |s: &str, n: usize| -> String {
                s.chars()
                    .filter(|c| !matches!(c, ' ' | '.'))
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_uppercase()
                        } else {
                            '_'
                        }
                    })
                    .take(n)
                    .collect()
            };
            let tail = format!("~{}", self.serial);
            let stem = clean(base, 8 - tail.len());
            put(&mut short, 0, format!("{stem}{tail}").as_bytes());
            put(&mut short, 8, clean(ext, 3).as_bytes());
        }
        let mut out = Vec::new();
        if !short_ok {
            let sum = short
                .iter()
                .fold(0u8, |s, b| s.rotate_right(1).wrapping_add(*b));
            let mut units: Vec<u16> = name.encode_utf16().collect();
            if !units.len().is_multiple_of(13) {
                units.push(0);
                while !units.len().is_multiple_of(13) {
                    units.push(0xFFFF);
                }
            }
            let parts: Vec<&[u16]> = units.chunks(13).collect();
            for (i, p) in parts.iter().enumerate().rev() {
                let mut e = [0u8; 32];
                e[0] = (i as u8 + 1) | if i + 1 == parts.len() { 0x40 } else { 0 };
                e[11] = 0x0F;
                e[13] = sum;
                let places = (1..11).chain(14..26).chain(28..32);
                let places: Vec<usize> = places.collect();
                for (u, at) in p.iter().zip(places.chunks(2)) {
                    put(&mut e, at[0], &u.to_le_bytes());
                }
                out.push(e);
            }
        }
        let mut e = [0u8; 32];
        put(&mut e, 0, &short);
        e[11] = attr;
        put(&mut e, 20, &((first >> 16) as u16).to_le_bytes());
        // 2024-02-29 12:34:56
        put(&mut e, 22, &(12u16 << 11 | 34 << 5 | 28).to_le_bytes());
        put(&mut e, 24, &(44u16 << 9 | 2 << 5 | 29).to_le_bytes());
        put(&mut e, 26, &(first as u16).to_le_bytes());
        put(&mut e, 28, &size.to_le_bytes());
        out.push(e);
        out
    }

    fn erase(&mut self, slots: &[usize], clusters: &[u32]) {
        for s in slots {
            self.data[*s] = 0xE5;
        }
        if self.clear_high {
            put(&mut self.data, slots[slots.len() - 1] + 20, &[0, 0]);
        }
        for c in clusters {
            self.link(*c, 0);
        }
        self.space.mark(clusters, false);
    }
}

impl Volume for FatVolume {
    const CONTIGUITY_KNOWN: bool = false;

    fn mkdir(&mut self, parent: usize, name: &str) -> usize {
        let c = self.space.take(1)[0];
        self.chain(&[c]);
        let at = self.offset(c);
        self.data[at..at + self.spc * SECTOR].fill(0);
        let up = if parent == 0 { 0 } else { self.dirs[parent][0] };
        for (i, (dots, to)) in [(".", c), ("..", up)].into_iter().enumerate() {
            let e = self.entries("X", 0x10, to, 0)[0];
            put(&mut self.data, at + i * 32, &e);
            put(
                &mut self.data,
                at + i * 32,
                format!("{dots:<11}").as_bytes(),
            );
        }
        let e = self.entries(name, 0x10, c, 0);
        let slots = self.append(parent, &e);
        self.dirs.push(vec![c]);
        self.dir_slots.push(slots);
        self.dirs.len() - 1
    }
    fn add_at(&mut self, dir: usize, name: &str, data: &[u8], clusters: &[u32]) -> usize {
        self.space.mark(clusters, true);
        self.chain(clusters);
        for (c, part) in clusters.iter().zip(data.chunks(self.spc * SECTOR)) {
            let at = self.offset(*c);
            put(&mut self.data, at, part);
        }
        let first = clusters.first().copied().unwrap_or(0);
        let e = self.entries(name, 0x20, first, data.len() as u32);
        let slots = self.append(dir, &e);
        self.files.push((slots, clusters.to_vec()));
        self.files.len() - 1
    }
    fn delete(&mut self, file: usize) {
        let (slots, clusters) = self.files[file].clone();
        self.erase(&slots, &clusters);
    }
    fn delete_dir(&mut self, dir: usize) {
        let (slots, clusters) = (self.dir_slots[dir].clone(), self.dirs[dir].clone());
        self.erase(&slots, &clusters);
    }
    fn cluster(&self) -> usize {
        self.spc * SECTOR
    }
    fn space(&mut self) -> &mut Space {
        &mut self.space
    }
    fn place(&self, c: u32) -> usize {
        self.offset(c)
    }
    fn image(&self) -> Vec<u8> {
        self.data.clone()
    }
}
