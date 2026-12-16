//! Split virtqueue (virtio 1.x) with EVENT_IDX and indirect descriptors.

use std::io;
use std::num::Wrapping;
use std::sync::atomic::{Ordering, fence};

use crate::memory::GuestMemory;

const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;
const VIRTQ_DESC_F_INDIRECT: u16 = 4;
const VIRTQ_AVAIL_F_NO_INTERRUPT: u16 = 1;

#[derive(Debug, Clone, Copy)]
pub struct Desc {
    pub addr: u64,
    pub len: u32,
    pub write: bool,
}

#[derive(Debug)]
pub struct Chain {
    pub head: u16,
    pub descs: Vec<Desc>,
}

impl Chain {
    pub fn readable(&self) -> impl Iterator<Item = &Desc> {
        self.descs.iter().filter(|d| !d.write)
    }
    pub fn writable(&self) -> impl Iterator<Item = &Desc> {
        self.descs.iter().filter(|d| d.write)
    }
    pub fn readable_len(&self) -> usize {
        self.readable().map(|d| d.len as usize).sum()
    }
    pub fn writable_len(&self) -> usize {
        self.writable().map(|d| d.len as usize).sum()
    }

    /// Copy up to `out.len()` bytes from the readable part, starting at `skip`.
    pub fn read_at(&self, mem: &GuestMemory, mut skip: usize, out: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        for d in self.readable() {
            if done == out.len() {
                break;
            }
            let len = d.len as usize;
            if skip >= len {
                skip -= len;
                continue;
            }
            let n = (len - skip).min(out.len() - done);
            mem.read(d.addr + skip as u64, &mut out[done..done + n])?;
            done += n;
            skip = 0;
        }
        Ok(done)
    }

    /// Copy `data` into the writable part, starting at `skip`.
    pub fn write_at(&self, mem: &GuestMemory, mut skip: usize, data: &[u8]) -> io::Result<usize> {
        let mut done = 0;
        for d in self.writable() {
            if done == data.len() {
                break;
            }
            let len = d.len as usize;
            if skip >= len {
                skip -= len;
                continue;
            }
            let n = (len - skip).min(data.len() - done);
            mem.write(d.addr + skip as u64, &data[done..done + n])?;
            done += n;
            skip = 0;
        }
        Ok(done)
    }

    /// iovecs over a byte window of the readable (or writable) descriptors.
    pub fn iovecs(
        &self,
        mem: &GuestMemory,
        writable: bool,
        mut skip: usize,
        mut limit: usize,
    ) -> io::Result<Vec<libc::iovec>> {
        let mut v = Vec::with_capacity(self.descs.len());
        for d in self.descs.iter().filter(|d| d.write == writable) {
            if limit == 0 {
                break;
            }
            let len = d.len as usize;
            if skip >= len {
                skip -= len;
                continue;
            }
            let n = (len - skip).min(limit);
            let p = mem
                .ptr(d.addr + skip as u64, n)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "descriptor out of range"))?;
            v.push(libc::iovec { iov_base: p.cast(), iov_len: n });
            limit -= n;
            skip = 0;
        }
        Ok(v)
    }
}

#[derive(Debug, Clone)]
pub struct Queue {
    pub max_size: u16,
    pub size: u16,
    pub ready: bool,
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
    pub event_idx: bool,
    next_avail: Wrapping<u16>,
    next_used: Wrapping<u16>,
    signalled_used: Option<Wrapping<u16>>,
}

impl Queue {
    pub fn new(max_size: u16) -> Self {
        Self {
            max_size,
            size: max_size,
            ready: false,
            desc: 0,
            avail: 0,
            used: 0,
            event_idx: false,
            next_avail: Wrapping(0),
            next_used: Wrapping(0),
            signalled_used: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.max_size);
    }

    fn avail_idx(&self, mem: &GuestMemory) -> io::Result<Wrapping<u16>> {
        let v = mem.load_u16(self.avail + 2)?;
        fence(Ordering::Acquire);
        Ok(Wrapping(v))
    }

    fn used_event_addr(&self) -> u64 {
        self.avail + 4 + 2 * self.size as u64
    }
    fn avail_event_addr(&self) -> u64 {
        self.used + 4 + 8 * self.size as u64
    }

    /// True if the driver has published buffers we have not consumed.
    pub fn has_pending(&self, mem: &GuestMemory) -> bool {
        self.avail_idx(mem).map(|i| i != self.next_avail).unwrap_or(false)
    }

    pub fn pop(&mut self, mem: &GuestMemory) -> Option<Chain> {
        if !self.ready {
            return None;
        }
        let avail_idx = self.avail_idx(mem).ok()?;
        if avail_idx == self.next_avail {
            return None;
        }
        let slot = (self.next_avail.0 % self.size) as u64;
        let head = mem.load_u16(self.avail + 4 + slot * 2).ok()?;
        self.next_avail += Wrapping(1);
        match self.walk(mem, head) {
            Ok(descs) => Some(Chain { head, descs }),
            Err(e) => {
                log::warn!("virtqueue: bad descriptor chain at head {head}: {e}");
                // complete it with zero length so the driver can recover it
                let _ = self.add_used(mem, head, 0);
                None
            }
        }
    }

    /// Undo the last `pop` (used when a device cannot process a chain yet).
    pub fn undo_pop(&mut self) {
        self.next_avail -= Wrapping(1);
    }

    fn walk(&self, mem: &GuestMemory, head: u16) -> io::Result<Vec<Desc>> {
        let mut out = Vec::with_capacity(4);
        let mut idx = head;
        let mut budget = self.size as usize;
        loop {
            if idx >= self.size || budget == 0 {
                return Err(io::Error::other("descriptor index out of range / loop"));
            }
            budget -= 1;
            let base = self.desc + idx as u64 * 16;
            let addr: u64 = mem.read_obj(base)?;
            let len: u32 = mem.read_obj(base + 8)?;
            let flags: u16 = mem.read_obj(base + 12)?;
            let next: u16 = mem.read_obj(base + 14)?;
            if flags & VIRTQ_DESC_F_INDIRECT != 0 {
                let n = len as usize / 16;
                let mut i = 0u16;
                let mut ibudget = n;
                loop {
                    if i as usize >= n || ibudget == 0 {
                        return Err(io::Error::other("bad indirect table"));
                    }
                    ibudget -= 1;
                    let b = addr + i as u64 * 16;
                    let a: u64 = mem.read_obj(b)?;
                    let l: u32 = mem.read_obj(b + 8)?;
                    let f: u16 = mem.read_obj(b + 12)?;
                    let nx: u16 = mem.read_obj(b + 14)?;
                    out.push(Desc { addr: a, len: l, write: f & VIRTQ_DESC_F_WRITE != 0 });
                    if f & VIRTQ_DESC_F_NEXT == 0 {
                        break;
                    }
                    i = nx;
                }
            } else {
                out.push(Desc { addr, len, write: flags & VIRTQ_DESC_F_WRITE != 0 });
            }
            if flags & VIRTQ_DESC_F_NEXT == 0 {
                break;
            }
            idx = next;
        }
        Ok(out)
    }

    pub fn add_used(&mut self, mem: &GuestMemory, head: u16, len: u32) -> io::Result<()> {
        let slot = (self.next_used.0 % self.size) as u64;
        let e = self.used + 4 + slot * 8;
        mem.write_obj::<u32>(e, head as u32)?;
        mem.write_obj::<u32>(e + 4, len)?;
        self.next_used += Wrapping(1);
        fence(Ordering::Release);
        mem.store_u16(self.used + 2, self.next_used.0)
    }

    /// Tell the driver which avail index we want to be notified at, then
    /// re-check for work that raced in. Returns true if more work is pending.
    pub fn enable_notification(&mut self, mem: &GuestMemory) -> bool {
        if self.event_idx {
            let _ = mem.store_u16(self.avail_event_addr(), self.next_avail.0);
        }
        fence(Ordering::SeqCst);
        self.has_pending(mem)
    }

    /// Whether the driver wants an interrupt for what we have used so far.
    pub fn needs_notification(&mut self, mem: &GuestMemory) -> bool {
        fence(Ordering::SeqCst);
        let new = self.next_used;
        if self.event_idx {
            let old = self.signalled_used.replace(new);
            let Some(old) = old else { return true };
            let used_event = Wrapping(mem.load_u16(self.used_event_addr()).unwrap_or(0));
            // vring_need_event
            (new - used_event - Wrapping(1)) < (new - old)
        } else {
            let flags = mem.load_u16(self.avail).unwrap_or(0);
            flags & VIRTQ_AVAIL_F_NO_INTERRUPT == 0
        }
    }
}
