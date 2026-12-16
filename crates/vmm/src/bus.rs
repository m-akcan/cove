//! MMIO dispatch.

use std::sync::Arc;

pub trait MmioDevice: Send + Sync {
    fn read(&self, offset: u64, data: &mut [u8]);
    fn write(&self, offset: u64, data: &[u8]);
}

#[derive(Default, Clone)]
pub struct Bus {
    ranges: Vec<(u64, u64, Arc<dyn MmioDevice>)>,
}

impl Bus {
    pub fn insert(&mut self, base: u64, size: u64, dev: Arc<dyn MmioDevice>) {
        self.ranges.push((base, size, dev));
        self.ranges.sort_by_key(|r| r.0);
    }

    #[inline]
    fn find(&self, addr: u64) -> Option<(&Arc<dyn MmioDevice>, u64)> {
        self.ranges
            .iter()
            .find(|(b, s, _)| addr >= *b && addr < b + s)
            .map(|(b, _, d)| (d, addr - b))
    }

    /// Returns false if nothing is mapped at `addr`.
    pub fn read(&self, addr: u64, data: &mut [u8]) -> bool {
        match self.find(addr) {
            Some((d, off)) => {
                d.read(off, data);
                true
            }
            None => false,
        }
    }

    pub fn write(&self, addr: u64, data: &[u8]) -> bool {
        match self.find(addr) {
            Some((d, off)) => {
                d.write(off, data);
                true
            }
            None => false,
        }
    }
}
