//! Guest RAM: one anonymous host mapping, mapped into the VM at RAM_BASE.
//!
//! Untouched guest pages cost nothing on the host. Pages the guest frees and
//! reports (virtio-balloon free page reporting) are handed back with
//! [`GuestMemory::discard`], which swaps in fresh zero-fill pages so the
//! process footprint really drops (and is honestly accounted when re-touched).

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::layout::HOST_PAGE;

pub struct GuestMemory {
    base: u64,
    size: u64,
    host: *mut u8,
    discarded_bytes: AtomicU64,
    gate: Gate,
}

/// Host threads that touch guest RAM (device workers, MMIO handling) hold
/// the gate while they do; `trim_host_view` waits for them to drain.
#[derive(Default)]
struct Gate {
    active: std::sync::atomic::AtomicU32,
    trimming: std::sync::atomic::AtomicBool,
    mu: std::sync::Mutex<()>,
    cv: std::sync::Condvar,
}

pub struct GateGuard<'a>(&'a Gate);

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::SeqCst) == 1 && self.0.trimming.load(Ordering::SeqCst) {
            let _g = self.0.mu.lock().unwrap();
            self.0.cv.notify_all();
        }
    }
}

// Raw guest memory is shared between vCPU and device threads by design; all
// accesses go through bounds-checked helpers.
unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

const PROT_RWX: u64 = hvf::HV_MEMORY_READ | hvf::HV_MEMORY_WRITE | hvf::HV_MEMORY_EXEC;

impl GuestMemory {
    pub fn new(base: u64, size: u64) -> io::Result<Self> {
        assert!(size % HOST_PAGE == 0);
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { base, size, host: p.cast(), discarded_bytes: AtomicU64::new(0), gate: Gate::default() })
    }

    pub fn map_into_vm(&self) -> hvf::Result<()> {
        unsafe { hvf::vm_map(self.host, self.base, self.size as usize, PROT_RWX) }
    }

    #[inline]
    pub fn base(&self) -> u64 {
        self.base
    }
    #[inline]
    pub fn size(&self) -> u64 {
        self.size
    }
    #[inline]
    pub fn end(&self) -> u64 {
        self.base + self.size
    }

    /// Host pointer for `[gpa, gpa+len)`, or None if out of range.
    #[inline]
    pub fn ptr(&self, gpa: u64, len: usize) -> Option<*mut u8> {
        let off = gpa.checked_sub(self.base)?;
        let end = off.checked_add(len as u64)?;
        if end > self.size {
            return None;
        }
        Some(unsafe { self.host.add(off as usize) })
    }

    /// Mutable byte slice over guest memory. The guest may concurrently
    /// modify it; callers treat contents as untrusted.
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub fn slice(&self, gpa: u64, len: usize) -> Option<&mut [u8]> {
        self.ptr(gpa, len).map(|p| unsafe { std::slice::from_raw_parts_mut(p, len) })
    }

    pub fn read(&self, gpa: u64, buf: &mut [u8]) -> io::Result<()> {
        let p = self.ptr(gpa, buf.len()).ok_or_else(oob)?;
        unsafe { std::ptr::copy_nonoverlapping(p, buf.as_mut_ptr(), buf.len()) };
        Ok(())
    }

    pub fn write(&self, gpa: u64, buf: &[u8]) -> io::Result<()> {
        let p = self.ptr(gpa, buf.len()).ok_or_else(oob)?;
        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), p, buf.len()) };
        Ok(())
    }

    #[inline]
    pub fn read_obj<T: Copy>(&self, gpa: u64) -> io::Result<T> {
        let p = self.ptr(gpa, std::mem::size_of::<T>()).ok_or_else(oob)?;
        Ok(unsafe { std::ptr::read_unaligned(p as *const T) })
    }

    #[inline]
    pub fn write_obj<T: Copy>(&self, gpa: u64, v: T) -> io::Result<()> {
        let p = self.ptr(gpa, std::mem::size_of::<T>()).ok_or_else(oob)?;
        unsafe { std::ptr::write_unaligned(p as *mut T, v) };
        Ok(())
    }

    /// Volatile u16 load (virtqueue indices; naturally aligned => single-copy atomic).
    #[inline]
    pub fn load_u16(&self, gpa: u64) -> io::Result<u16> {
        let p = self.ptr(gpa, 2).ok_or_else(oob)?;
        Ok(unsafe { std::ptr::read_volatile(p as *const u16) })
    }

    #[inline]
    pub fn store_u16(&self, gpa: u64, v: u16) -> io::Result<()> {
        let p = self.ptr(gpa, 2).ok_or_else(oob)?;
        unsafe { std::ptr::write_volatile(p as *mut u16, v) };
        Ok(())
    }

    /// Give `[gpa, gpa+len)` back to macOS. The range is shrunk to host-page
    /// alignment. The guest must not be using the range (free page reporting
    /// guarantees this until the report is completed).
    pub fn discard(&self, gpa: u64, len: u64) -> io::Result<u64> {
        let start = gpa.next_multiple_of(HOST_PAGE);
        let end = (gpa + len) / HOST_PAGE * HOST_PAGE;
        if end <= start || start < self.base || end > self.end() {
            return Ok(0);
        }
        let n = (end - start) as usize;
        let host = self.ptr(start, n).ok_or_else(oob)?;
        hvf::vm_unmap(start, n).map_err(io::Error::other)?;
        let p = unsafe {
            libc::mmap(
                host.cast(),
                n,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        let remap = unsafe { hvf::vm_map(host, start, n, PROT_RWX) };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        remap.map_err(io::Error::other)?;
        self.discarded_bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n as u64)
    }

    /// Enter the DMA gate: hold the guard while touching guest RAM from a
    /// host thread. Never nest guards on one thread.
    pub fn enter(&self) -> GateGuard<'_> {
        let g = &self.gate;
        loop {
            g.active.fetch_add(1, Ordering::SeqCst);
            if !g.trimming.load(Ordering::SeqCst) {
                return GateGuard(g);
            }
            // a trim is in progress: back out and wait for it
            g.active.fetch_sub(1, Ordering::SeqCst);
            let mut l = g.mu.lock().unwrap();
            g.cv.notify_all();
            while g.trimming.load(Ordering::SeqCst) {
                l = g.cv.wait(l).unwrap();
            }
        }
    }

    /// macOS charges a guest page twice in phys_footprint once both the
    /// guest (stage 2) and the host (virtio DMA) have touched it. Cycling
    /// the host mapping through PROT_NONE drops the host-side pmap entries
    /// (contents are kept) and with them the double charge. vCPUs must be
    /// paused; device threads are drained via the gate. Gives up (returns
    /// false) if host-side guest-RAM users don't drain within `timeout`.
    pub fn trim_host_view(&self, timeout: std::time::Duration) -> bool {
        let g = &self.gate;
        let deadline = std::time::Instant::now() + timeout;
        let mut l = g.mu.lock().unwrap();
        g.trimming.store(true, Ordering::SeqCst);
        while g.active.load(Ordering::SeqCst) != 0 {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                g.trimming.store(false, Ordering::SeqCst);
                g.cv.notify_all();
                return false;
            }
            l = g.cv.wait_timeout(l, left.min(std::time::Duration::from_millis(1))).unwrap().0;
        }
        unsafe {
            libc::mprotect(self.host.cast(), self.size as usize, libc::PROT_NONE);
            libc::mprotect(self.host.cast(), self.size as usize, libc::PROT_READ | libc::PROT_WRITE);
        }
        g.trimming.store(false, Ordering::SeqCst);
        g.cv.notify_all();
        drop(l);
        true
    }

    /// Guest RAM pages currently resident on the host (mincore).
    pub fn resident_bytes(&self) -> u64 {
        let pages = (self.size / HOST_PAGE) as usize;
        let mut v = vec![0 as libc::c_char; pages];
        if unsafe { libc::mincore(self.host.cast(), self.size as usize, v.as_mut_ptr()) } != 0 {
            return 0;
        }
        v.iter().filter(|&&b| b & 1 != 0).count() as u64 * HOST_PAGE
    }

    pub fn discarded_bytes(&self) -> u64 {
        self.discarded_bytes.load(Ordering::Relaxed)
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.host.cast(), self.size as usize) };
    }
}

fn oob() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "guest address out of range")
}
