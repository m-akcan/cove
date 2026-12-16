//! Minimal flattened device tree (DTB v17) writer.

pub struct Fdt {
    structure: Vec<u8>,
    strings: Vec<u8>,
    depth: usize,
}

const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_END: u32 = 9;

impl Default for Fdt {
    fn default() -> Self {
        Self::new()
    }
}

impl Fdt {
    pub fn new() -> Self {
        Self { structure: Vec::with_capacity(4096), strings: Vec::with_capacity(1024), depth: 0 }
    }

    fn u32(&mut self, v: u32) {
        self.structure.extend_from_slice(&v.to_be_bytes());
    }

    fn pad(&mut self) {
        while self.structure.len() % 4 != 0 {
            self.structure.push(0);
        }
    }

    pub fn begin(&mut self, name: &str) {
        self.u32(FDT_BEGIN_NODE);
        self.structure.extend_from_slice(name.as_bytes());
        self.structure.push(0);
        self.pad();
        self.depth += 1;
    }

    pub fn end(&mut self) {
        self.u32(FDT_END_NODE);
        self.depth -= 1;
    }

    fn string_off(&mut self, name: &str) -> u32 {
        // de-duplicate property names
        let needle = name.as_bytes();
        let mut i = 0;
        while i < self.strings.len() {
            let end = i + self.strings[i..].iter().position(|&b| b == 0).unwrap();
            if &self.strings[i..end] == needle {
                return i as u32;
            }
            i = end + 1;
        }
        let off = self.strings.len() as u32;
        self.strings.extend_from_slice(needle);
        self.strings.push(0);
        off
    }

    pub fn prop(&mut self, name: &str, value: &[u8]) {
        let off = self.string_off(name);
        self.u32(FDT_PROP);
        self.u32(value.len() as u32);
        self.u32(off);
        self.structure.extend_from_slice(value);
        self.pad();
    }

    pub fn prop_empty(&mut self, name: &str) {
        self.prop(name, &[]);
    }
    pub fn prop_u32(&mut self, name: &str, v: u32) {
        self.prop(name, &v.to_be_bytes());
    }
    pub fn prop_u64(&mut self, name: &str, v: u64) {
        self.prop(name, &v.to_be_bytes());
    }
    pub fn prop_cells(&mut self, name: &str, cells: &[u32]) {
        let mut b = Vec::with_capacity(cells.len() * 4);
        for c in cells {
            b.extend_from_slice(&c.to_be_bytes());
        }
        self.prop(name, &b);
    }
    pub fn prop_str(&mut self, name: &str, s: &str) {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        self.prop(name, &b);
    }
    pub fn prop_strs(&mut self, name: &str, list: &[&str]) {
        let mut b = Vec::new();
        for s in list {
            b.extend_from_slice(s.as_bytes());
            b.push(0);
        }
        self.prop(name, &b);
    }
    /// `reg = <addr_hi addr_lo size_hi size_lo>` with #address-cells = #size-cells = 2.
    pub fn prop_reg(&mut self, regions: &[(u64, u64)]) {
        let mut cells = Vec::new();
        for &(a, s) in regions {
            cells.extend_from_slice(&[(a >> 32) as u32, a as u32, (s >> 32) as u32, s as u32]);
        }
        self.prop_cells("reg", &cells);
    }

    pub fn finish(mut self) -> Vec<u8> {
        assert_eq!(self.depth, 0, "unbalanced FDT nodes");
        self.u32(FDT_END);
        let hdr = 40usize;
        let rsv = 16usize; // one terminating reserve entry
        let off_rsv = hdr;
        let off_struct = off_rsv + rsv;
        let off_strings = off_struct + self.structure.len();
        let total = off_strings + self.strings.len();
        let mut out = Vec::with_capacity(total);
        for v in [
            0xd00d_feedu32,
            total as u32,
            off_struct as u32,
            off_strings as u32,
            off_rsv as u32,
            17,
            16,
            0,
            self.strings.len() as u32,
            self.structure.len() as u32,
        ] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&self.structure);
        out.extend_from_slice(&self.strings);
        out
    }
}
