//! virtio-blk backed by a (sparse) raw file.
//!
//! * zero-copy: `preadv`/`pwritev` directly into guest memory
//! * DISCARD / WRITE_ZEROES punch holes (`F_PUNCHHOLE`), so space freed in
//!   the guest is returned to APFS
//! * FLUSH uses `F_BARRIERFSYNC` (ordering barrier without a full drive flush)

use std::sync::atomic::{AtomicU64, Ordering};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::sync::Arc;

use super::{ActivateCtx, Chain, Queue, VirtioDevice};
use crate::event::{Kqueue, Waker, empty_event};
use crate::irq::{IrqLine, VIRTIO_INT_USED};
use crate::memory::GuestMemory;

const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const VIRTIO_BLK_F_RO: u64 = 1 << 5;
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const VIRTIO_BLK_F_DISCARD: u64 = 1 << 13;
const VIRTIO_BLK_F_WRITE_ZEROES: u64 = 1 << 14;

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const T_DISCARD: u32 = 11;
const T_WRITE_ZEROES: u32 = 13;

const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

const QUEUE_SIZE: u16 = 256;
const SEG_MAX: u32 = 126;
const HOLE_ALIGN: u64 = 4096;

pub struct Blk {
    sync: SyncMode,
    file: Option<File>,
    id: String,
    read_only: bool,
    capacity: u64,
    waker: Option<Waker>,
}

impl Blk {
    pub fn open(path: &std::path::Path, read_only: bool, id: &str) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new().read(true).write(!read_only).open(path)?;
        let len = file.metadata()?.len();
        Ok(Self { sync: SyncMode::default(), file: Some(file), id: id.into(), read_only, capacity: len / 512, waker: None })
    }

    pub fn with_sync(mut self, sync: SyncMode) -> Self {
        self.sync = sync;
        self
    }

    fn config(&self) -> [u8; 60] {
        let mut c = [0u8; 60];
        c[0..8].copy_from_slice(&self.capacity.to_le_bytes());
        c[12..16].copy_from_slice(&SEG_MAX.to_le_bytes());
        c[20..24].copy_from_slice(&512u32.to_le_bytes()); // blk_size
        // topology: physical_block_exp=3 (4 KiB), min_io 8 sectors
        c[24] = 3;
        c[26..28].copy_from_slice(&8u16.to_le_bytes());
        c[36..40].copy_from_slice(&(u32::MAX >> 9).to_le_bytes()); // max_discard_sectors
        c[40..44].copy_from_slice(&1u32.to_le_bytes()); // max_discard_seg
        c[44..48].copy_from_slice(&8u32.to_le_bytes()); // discard_sector_alignment
        c[48..52].copy_from_slice(&(u32::MAX >> 9).to_le_bytes()); // max_write_zeroes_sectors
        c[52..56].copy_from_slice(&1u32.to_le_bytes()); // max_write_zeroes_seg
        c[56] = 1; // write_zeroes_may_unmap
        c
    }
}

impl VirtioDevice for Blk {
    fn device_id(&self) -> u32 {
        2
    }
    fn name(&self) -> &'static str {
        "virtio-blk"
    }
    fn features(&self) -> u64 {
        let mut f = super::BASE_FEATURES | VIRTIO_BLK_F_SEG_MAX | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH;
        if self.read_only {
            f |= VIRTIO_BLK_F_RO;
        } else {
            f |= VIRTIO_BLK_F_DISCARD | VIRTIO_BLK_F_WRITE_ZEROES;
        }
        f
    }
    fn queue_sizes(&self) -> Vec<u16> {
        vec![QUEUE_SIZE]
    }
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        super::read_config_bytes(&self.config(), offset, data);
    }
    fn activate(&mut self, mut ctx: ActivateCtx) -> io::Result<()> {
        let file = self.file.take().ok_or_else(|| io::Error::other("virtio-blk re-activation unsupported"))?;
        let kq = Kqueue::new()?;
        let waker = Waker::new(kq.clone(), 1)?;
        let q = ctx.queues.remove(0);
        let mut w = Worker { sync: self.sync, file, mem: ctx.mem, q, irq: ctx.irq, id: self.id.clone(), read_only: self.read_only };
        std::thread::Builder::new().name(format!("blk-{}", self.id)).spawn(move || {
            let mut evs = [empty_event(); 4];
            let mem = w.mem.clone();
            loop {
                let gate = mem.enter();
                w.process();
                drop(gate);
                if kq.wait(&mut evs, None).is_err() {
                    break;
                }
            }
        })?;
        waker.wake();
        self.waker = Some(waker);
        Ok(())
    }
    fn notify(&mut self, _q: u16) {
        if let Some(w) = &self.waker {
            w.wake();
        }
    }
}

/// Flush statistics across all disks (for `cove ledger`).
pub static FLUSHES: AtomicU64 = AtomicU64::new(0);
pub static FLUSH_NS: AtomicU64 = AtomicU64::new(0);

/// What a guest flush does on the Mac.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncMode {
    /// F_BARRIERFSYNC: writes before the flush reach the drive before writes
    /// after it, so the guest file system survives a power cut.
    #[default]
    Barrier,
    /// fsync(): data leaves macOS, but the drive may reorder it. Faster; a
    /// sudden power cut can corrupt the disk image.
    Fsync,
    /// F_FULLFSYNC: the drive's cache is flushed too. Slowest, strictest.
    Full,
}

struct Worker {
    sync: SyncMode,
    file: File,
    mem: Arc<GuestMemory>,
    q: Queue,
    irq: Arc<IrqLine>,
    id: String,
    read_only: bool,
}

impl Worker {
    fn process(&mut self) {
        let mut used_any = false;
        loop {
            while let Some(chain) = self.q.pop(&self.mem) {
                let (status, written) = self.handle(&chain);
                // status byte is the last byte of the writable area
                let wlen = chain.writable_len();
                if wlen > 0 {
                    let _ = chain.write_at(&self.mem, wlen - 1, &[status]);
                }
                let _ = self.q.add_used(&self.mem, chain.head, written + 1);
                used_any = true;
            }
            if !self.q.enable_notification(&self.mem) {
                break;
            }
        }
        if used_any && self.q.needs_notification(&self.mem) {
            self.irq.raise(VIRTIO_INT_USED);
        }
    }

    fn handle(&self, chain: &Chain) -> (u8, u32) {
        let mut hdr = [0u8; 16];
        if chain.read_at(&self.mem, 0, &mut hdr).unwrap_or(0) != 16 || chain.writable_len() == 0 {
            return (S_IOERR, 0);
        }
        let ty = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let fd = self.file.as_raw_fd();
        let off = sector.saturating_mul(512) as i64;
        match ty {
            T_IN => {
                let len = chain.writable_len() - 1;
                let Ok(iov) = chain.iovecs(&self.mem, true, 0, len) else { return (S_IOERR, 0) };
                match rw_all(fd, &iov, off, false) {
                    Ok(n) => (S_OK, n as u32),
                    Err(_) => (S_IOERR, 0),
                }
            }
            T_OUT => {
                if self.read_only {
                    return (S_IOERR, 0);
                }
                let len = chain.readable_len() - 16;
                let Ok(iov) = chain.iovecs(&self.mem, false, 16, len) else { return (S_IOERR, 0) };
                match rw_all(fd, &iov, off, true) {
                    Ok(_) => (S_OK, 0),
                    Err(_) => (S_IOERR, 0),
                }
            }
            T_FLUSH => {
                FLUSHES.fetch_add(1, Ordering::Relaxed);
                let t = std::time::Instant::now();
                let r = match self.sync {
                    SyncMode::Barrier => unsafe { libc::fcntl(fd, 85 /* F_BARRIERFSYNC */) },
                    SyncMode::Full => unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) },
                    SyncMode::Fsync => -1,
                };
                let ok = r == 0 || unsafe { libc::fsync(fd) } == 0;
                FLUSH_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                if ok { (S_OK, 0) } else { (S_IOERR, 0) }
            }
            T_GET_ID => {
                let mut id = [0u8; 20];
                let b = self.id.as_bytes();
                id[..b.len().min(20)].copy_from_slice(&b[..b.len().min(20)]);
                let n = chain.write_at(&self.mem, 0, &id[..(chain.writable_len() - 1).min(20)]).unwrap_or(0);
                (S_OK, n as u32)
            }
            T_DISCARD | T_WRITE_ZEROES if !self.read_only => {
                let mut seg = [0u8; 16];
                let mut pos = 16;
                while chain.read_at(&self.mem, pos, &mut seg).unwrap_or(0) == 16 {
                    pos += 16;
                    let s = u64::from_le_bytes(seg[0..8].try_into().unwrap());
                    let n = u32::from_le_bytes(seg[8..12].try_into().unwrap()) as u64;
                    if punch_hole(fd, s * 512, n * 512, ty == T_WRITE_ZEROES).is_err() {
                        return (S_IOERR, 0);
                    }
                }
                (S_OK, 0)
            }
            _ => (S_UNSUPP, 0),
        }
    }
}

fn rw_all(fd: i32, iov: &[libc::iovec], mut off: i64, write: bool) -> io::Result<usize> {
    let mut iov: Vec<libc::iovec> = iov.to_vec();
    let mut total = 0usize;
    let mut idx = 0;
    while idx < iov.len() {
        let cnt = (iov.len() - idx).min(1024) as i32;
        let r = unsafe {
            if write {
                libc::pwritev(fd, iov[idx..].as_ptr(), cnt, off)
            } else {
                libc::preadv(fd, iov[idx..].as_ptr(), cnt, off)
            }
        };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if r == 0 {
            // reading past EOF: zero-fill the rest
            if !write {
                for v in &iov[idx..] {
                    unsafe { std::ptr::write_bytes(v.iov_base as *mut u8, 0, v.iov_len) };
                    total += v.iov_len;
                }
                return Ok(total);
            }
            return Err(io::Error::other("short write"));
        }
        let mut r = r as usize;
        total += r;
        off += r as i64;
        while r > 0 && idx < iov.len() {
            if r >= iov[idx].iov_len {
                r -= iov[idx].iov_len;
                idx += 1;
            } else {
                iov[idx].iov_base = unsafe { (iov[idx].iov_base as *mut u8).add(r) }.cast();
                iov[idx].iov_len -= r;
                r = 0;
            }
        }
    }
    Ok(total)
}

#[repr(C)]
struct FPunchhole {
    fp_flags: u32,
    reserved: u32,
    fp_offset: i64,
    fp_length: i64,
}

fn punch_hole(fd: i32, off: u64, len: u64, zero_edges: bool) -> io::Result<()> {
    let start = off.next_multiple_of(HOLE_ALIGN);
    let end = (off + len) / HOLE_ALIGN * HOLE_ALIGN;
    if zero_edges {
        // unaligned edges must read back as zero
        let zeros = vec![0u8; HOLE_ALIGN as usize];
        let head_end = start.min(off + len);
        if head_end > off {
            pwrite_all(fd, &zeros[..(head_end - off) as usize], off)?;
        }
        if end >= start && off + len > end {
            pwrite_all(fd, &zeros[..(off + len - end) as usize], end)?;
        }
    }
    if end > start {
        let ph = FPunchhole { fp_flags: 0, reserved: 0, fp_offset: start as i64, fp_length: (end - start) as i64 };
        let r = unsafe { libc::fcntl(fd, 99 /* F_PUNCHHOLE */, &ph) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if zero_edges {
                let zeros = vec![0u8; 1 << 20];
                let mut p = start;
                while p < end {
                    let n = (end - p).min(zeros.len() as u64) as usize;
                    pwrite_all(fd, &zeros[..n], p)?;
                    p += n as u64;
                }
            } else {
                log::debug!("punch hole failed: {e}");
            }
        }
    }
    Ok(())
}

fn pwrite_all(fd: i32, buf: &[u8], off: u64) -> io::Result<()> {
    let iov = [libc::iovec { iov_base: buf.as_ptr() as *mut _, iov_len: buf.len() }];
    rw_all(fd, &iov, off as i64, true).map(|_| ())
}
