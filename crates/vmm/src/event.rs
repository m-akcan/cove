//! Thin kqueue wrapper: the only event mechanism in Skiff. Device workers
//! block in `kevent` until there is work; nothing ever polls on a timer.

use std::io;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::time::Duration;

pub struct Kqueue {
    fd: RawFd,
}

pub type Event = libc::kevent;

impl Kqueue {
    pub fn new() -> io::Result<Arc<Self>> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        Ok(Arc::new(Self { fd }))
    }

    fn change(&self, ident: usize, filter: i16, flags: u16, fflags: u32, udata: usize) -> io::Result<()> {
        let ev = libc::kevent { ident, filter, flags, fflags, data: 0, udata: udata as *mut _ };
        let r = unsafe { libc::kevent(self.fd, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Register a user event; trigger it from any thread with [`Kqueue::trigger`].
    pub fn add_user(&self, ident: usize) -> io::Result<()> {
        self.change(ident, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0, ident)
    }

    pub fn trigger(&self, ident: usize) {
        let _ = self.change(ident, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, ident);
    }

    /// Edge-triggered readability.
    pub fn add_read(&self, fd: RawFd, udata: usize) -> io::Result<()> {
        self.change(fd as usize, libc::EVFILT_READ, libc::EV_ADD | libc::EV_CLEAR, 0, udata)
    }

    /// Edge-triggered writability.
    pub fn add_write(&self, fd: RawFd, udata: usize) -> io::Result<()> {
        self.change(fd as usize, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_CLEAR, 0, udata)
    }

    pub fn add_timer_ms(&self, ident: usize, ms: i64) -> io::Result<()> {
        let ev = libc::kevent {
            ident,
            filter: libc::EVFILT_TIMER,
            flags: libc::EV_ADD,
            fflags: 0,
            data: ms as isize,
            udata: ident as *mut _,
        };
        let r = unsafe { libc::kevent(self.fd, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    pub fn delete_fd(&self, fd: RawFd) {
        let _ = self.change(fd as usize, libc::EVFILT_READ, libc::EV_DELETE, 0, 0);
        let _ = self.change(fd as usize, libc::EVFILT_WRITE, libc::EV_DELETE, 0, 0);
    }

    pub fn wait(&self, events: &mut [Event], timeout: Option<Duration>) -> io::Result<usize> {
        let ts;
        let tp = match timeout {
            Some(d) => {
                ts = libc::timespec { tv_sec: d.as_secs() as _, tv_nsec: d.subsec_nanos() as _ };
                &ts as *const _
            }
            None => std::ptr::null(),
        };
        loop {
            let r = unsafe {
                libc::kevent(self.fd, std::ptr::null(), 0, events.as_mut_ptr(), events.len() as i32, tp)
            };
            if r >= 0 {
                return Ok(r as usize);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

impl Drop for Kqueue {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

pub fn empty_event() -> Event {
    libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: std::ptr::null_mut() }
}

/// A handle that wakes a worker blocked in [`Kqueue::wait`].
#[derive(Clone)]
pub struct Waker {
    kq: Arc<Kqueue>,
    ident: usize,
}

impl Waker {
    pub fn new(kq: Arc<Kqueue>, ident: usize) -> io::Result<Self> {
        kq.add_user(ident)?;
        Ok(Self { kq, ident })
    }
    #[inline]
    pub fn wake(&self) {
        self.kq.trigger(self.ident);
    }
}
