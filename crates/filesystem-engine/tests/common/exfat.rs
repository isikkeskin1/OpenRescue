use super::*;

const SS: usize = 512;
const FAT_AT: usize = 24;

pub struct ExFatVolume {
    data: Vec<u8>,
    spc: usize,
    heap: usize,
    clusters: usize,
    space: Space,
    dirs: Vec<Vec<u32>>,
    dir_slots: Vec<Vec<usize>>,
    files: Vec<(Vec<usize>, Vec<u32>)>,
}

impl ExFatVolume {
    pub fn new(clusters: usize, spc: usize) -> Self {
        let fat_sectors = ((clusters + 2) * 4).div_ceil(SS);
        let heap = FAT_AT + fat_sectors;
        let sectors = heap + clusters * spc;
        let mut b = vec![0u8; sectors * SS];
        put(&mut b, 0, &[0xEB, 0x76, 0x90]);
        put(&mut b, 3, b"EXFAT   ");
        put(&mut b, 72, &(sectors as u64).to_le_bytes());
        put(&mut b, 80, &(FAT_AT as u32).to_le_bytes());
        put(&mut b, 84, &(fat_sectors as u32).to_le_bytes());
        put(&mut b, 88, &(heap as u32).to_le_bytes());
        put(&mut b, 92, &(clusters as u32).to_le_bytes());
        b[105] = 1;
        b[108] = 9;
        b[109] = spc.trailing_zeros() as u8;
        b[110] = 1;
        b[111] = 0x80;
        for s in 0..9 {
            put(&mut b, s * SS + 510, &[0x55, 0xAA]);
        }
        let mut used = vec![false; clusters + 2];
        used[0] = true;
        used[1] = true;
        let mut v = Self {
            data: b,
            spc,
            heap,
            clusters,
            space: Space(used, 0),
            dirs: vec![],
            dir_slots: vec![vec![]],
            files: vec![],
        };
        v.link(0, 0xFFFF_FFF8);
        v.link(1, u32::MAX);
        let map = v.space.take(clusters.div_ceil(8).div_ceil(v.cluster()));
        v.chain(&map);
        let root = v.space.take(1);
        v.chain(&root);
        put(&mut v.data, 96, &root[0].to_le_bytes());
        v.dirs.push(root);
        let mut e = [0u8; 32];
        e[0] = 0x81;
        put(&mut e, 20, &map[0].to_le_bytes());
        put(&mut e, 24, &(clusters.div_ceil(8) as u64).to_le_bytes());
        v.append(0, &[e]);
        let sum = v.data[..11 * SS]
            .iter()
            .enumerate()
            .filter(|(i, _)| ![106, 107, 112].contains(i))
            .fold(0u32, |s, (_, b)| {
                s.rotate_right(1).wrapping_add(u32::from(*b))
            });
        for i in 0..SS / 4 {
            put(&mut v.data, 11 * SS + i * 4, &sum.to_le_bytes());
        }
        v.data.copy_within(0..12 * SS, 12 * SS);
        v
    }
    fn link(&mut self, c: u32, to: u32) {
        put(
            &mut self.data,
            FAT_AT * SS + c as usize * 4,
            &to.to_le_bytes(),
        );
    }
    fn chain(&mut self, list: &[u32]) {
        for w in list.windows(2) {
            self.link(w[0], w[1]);
        }
        if let Some(l) = list.last() {
            self.link(*l, u32::MAX);
        }
    }
    pub fn offset(&self, c: u32) -> usize {
        (self.heap + (c as usize - 2) * self.spc) * SS
    }
    fn append(&mut self, dir: usize, set: &[[u8; 32]]) -> Vec<usize> {
        loop {
            let per = self.cluster() / 32;
            let free: Vec<usize> = self.dirs[dir]
                .iter()
                .flat_map(|c| (0..per).map(|i| self.offset(*c) + i * 32))
                .filter(|s| self.data[*s] == 0)
                .take(set.len())
                .collect();
            if free.len() == set.len() {
                for (s, e) in free.iter().zip(set) {
                    put(&mut self.data, *s, e);
                }
                return free;
            }
            let c = self.space.take(1)[0];
            let (at, len) = (self.offset(c), self.cluster());
            self.data[at..at + len].fill(0);
            self.dirs[dir].push(c);
            let list = self.dirs[dir].clone();
            self.chain(&list);
            if dir > 0 {
                self.grow_entry(dir, list.len() * self.cluster());
            }
        }
    }
    /// A folder's own entry holds its length, under a new checksum.
    fn grow_entry(&mut self, dir: usize, len: usize) {
        let slots = self.dir_slots[dir].clone();
        put(&mut self.data, slots[1] + 8, &(len as u64).to_le_bytes());
        put(&mut self.data, slots[1] + 24, &(len as u64).to_le_bytes());
        let flat: Vec<u8> = slots
            .iter()
            .flat_map(|s| self.data[*s..*s + 32].to_vec())
            .collect();
        put(&mut self.data, slots[0] + 2, &set_sum(&flat).to_le_bytes());
    }
    fn set(
        name: &str,
        attr: u8,
        clusters: &[u32],
        size: usize,
        valid: usize,
        no_chain: bool,
    ) -> Vec<[u8; 32]> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut file = [0u8; 32];
        file[0] = 0x85;
        file[1] = 1 + units.len().div_ceil(15) as u8;
        file[4] = attr;
        // 2024-02-29 12:34:56 plus one second, two hours ahead of UTC.
        let stamp = (44u32 << 9 | 2 << 5 | 29) << 16 | 12 << 11 | 34 << 5 | 28;
        for at in [8, 12, 16] {
            put(&mut file, at, &stamp.to_le_bytes());
        }
        file[21] = 100;
        file[22..25].fill(0x88);
        let mut s = [0u8; 32];
        s[0] = 0xC0;
        s[1] = 1 | u8::from(no_chain) << 1;
        s[3] = units.len() as u8;
        put(&mut s, 8, &(valid as u64).to_le_bytes());
        let first = clusters.first().copied().unwrap_or(0);
        put(&mut s, 20, &first.to_le_bytes());
        put(&mut s, 24, &(size as u64).to_le_bytes());
        let mut set = vec![file, s];
        for part in units.chunks(15) {
            let mut e = [0u8; 32];
            e[0] = 0xC1;
            for (i, u) in part.iter().enumerate() {
                put(&mut e, 2 + i * 2, &u.to_le_bytes());
            }
            set.push(e);
        }
        let sum = set_sum(&set.concat());
        put(&mut set[0], 2, &sum.to_le_bytes());
        set
    }
    pub fn add_valid(
        &mut self,
        dir: usize,
        name: &str,
        data: &[u8],
        valid: usize,
        clusters: &[u32],
    ) -> usize {
        self.space.mark(clusters, true);
        for (c, part) in clusters.iter().zip(data.chunks(self.cluster())) {
            let at = self.offset(*c);
            put(&mut self.data, at, part);
        }
        let one_piece = clusters.windows(2).all(|w| w[1] == w[0] + 1);
        if !one_piece {
            self.chain(clusters);
        }
        let set = Self::set(name, 0x20, clusters, data.len(), valid, one_piece);
        let slots = self.append(dir, &set);
        self.files.push((slots, clusters.to_vec()));
        self.files.len() - 1
    }
    fn erase(&mut self, slots: &[usize], clusters: &[u32]) {
        for s in slots {
            self.data[*s] &= 0x7F;
        }
        self.space.mark(clusters, false);
    }
    /// Damages the leftover start cluster of a deleted file.
    pub fn scramble(&mut self, file: usize) {
        let at = self.files[file].0[1] + 20;
        self.data[at] ^= 0x15;
    }
    /// Changes a file's recorded size and renews the entry's checksum.
    pub fn claim_size(&mut self, file: usize, size: u64) {
        let slots = self.files[file].0.clone();
        put(&mut self.data, slots[1] + 24, &size.to_le_bytes());
        let flat: Vec<u8> = slots
            .iter()
            .flat_map(|s| self.data[*s..*s + 32].to_vec())
            .collect();
        put(&mut self.data, slots[0] + 2, &set_sum(&flat).to_le_bytes());
    }
    pub fn root(&self) -> Vec<u32> {
        self.dirs[0].clone()
    }
    pub fn set_link(&mut self, c: u32, to: u32) {
        self.link(c, to);
    }
    pub fn forget_links(&mut self, file: usize) {
        for c in self.files[file].1.clone() {
            self.link(c, 0);
        }
    }
}

fn set_sum(flat: &[u8]) -> u16 {
    flat.iter()
        .enumerate()
        .filter(|(i, _)| *i != 2 && *i != 3)
        .fold(0u16, |s, (_, b)| {
            s.rotate_right(1).wrapping_add(u16::from(*b))
        })
}

impl Volume for ExFatVolume {
    const CONTIGUITY_KNOWN: bool = false;

    fn mkdir(&mut self, parent: usize, name: &str) -> usize {
        let c = self.space.take(1);
        self.chain(&c);
        let (at, len) = (self.offset(c[0]), self.cluster());
        self.data[at..at + len].fill(0);
        let set = Self::set(name, 0x10, &c, len, len, false);
        let slots = self.append(parent, &set);
        self.dirs.push(c);
        self.dir_slots.push(slots);
        self.dirs.len() - 1
    }
    fn add_at(&mut self, dir: usize, name: &str, data: &[u8], clusters: &[u32]) -> usize {
        self.add_valid(dir, name, data, data.len(), clusters)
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
        self.spc * SS
    }
    fn space(&mut self) -> &mut Space {
        &mut self.space
    }
    fn place(&self, c: u32) -> usize {
        self.offset(c)
    }
    fn image(&self) -> Vec<u8> {
        let mut out = self.data.clone();
        // The bitmap starts at the first cluster and is contiguous.
        let at = self.offset(2);
        for c in 0..self.clusters {
            if self.space.0[c + 2] {
                out[at + c / 8] |= 1 << (c % 8);
            }
        }
        out
    }
}
