//! Small syscall helpers: mounts, vsock sockets, splicing, commands.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::collections::BTreeSet;
use std::process::{Child, Command};
use std::sync::Mutex;

pub const HOST_CID: u32 = 2;

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

pub fn mount(src: &str, target: &str, fstype: &str, flags: libc::c_ulong, data: &str) -> io::Result<()> {
    let _ = std::fs::create_dir_all(target);
    let (s, t, f, d) = (cstr(src), cstr(target), cstr(fstype), cstr(data));
    let r = unsafe {
        libc::mount(
            s.as_ptr(),
            t.as_ptr(),
            f.as_ptr(),
            flags,
            if data.is_empty() { std::ptr::null() } else { d.as_ptr().cast() },
        )
    };
    if r == 0 {
        Ok(())
    } else {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EBUSY) { Ok(()) } else { Err(e) }
    }
}

pub fn write_file(path: &str, s: &str) {
    if let Err(e) = std::fs::write(path, s) {
        log(&format!("write {path}: {e}"));
    }
}

pub fn log(msg: &str) {
    // the console is the VMM's UART; keep it short
    let _ = writeln!(io::stderr(), "cove-agent: {msg}");
}

/// Children some thread waits for itself. PID 1's reaper leaves these alone;
/// otherwise its waitpid(-1) could collect them first and the owner's wait
/// would fail (and lose the exit status).
static OWNED: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());

pub fn is_owned(pid: i32) -> bool {
    OWNED.lock().unwrap().contains(&pid)
}

/// Spawn `cmd` and hand the child to `f`, which must wait for it.
pub fn owned<T>(cmd: &mut Command, f: impl FnOnce(Child) -> io::Result<T>) -> io::Result<T> {
    let child = {
        // registered before the reaper can see it exit
        let mut g = OWNED.lock().unwrap();
        let c = cmd.spawn()?;
        g.insert(c.id() as i32);
        c
    };
    let pid = child.id() as i32;
    let r = f(child);
    OWNED.lock().unwrap().remove(&pid);
    r
}

/// Run a command and return its stdout (None if it could not start).
pub fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let mut c = Command::new(cmd);
    c.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    owned(&mut c, |ch| ch.wait_with_output()).ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub fn run(cmd: &str, args: &[&str]) -> bool {
    match owned(Command::new(cmd).args(args), |mut c| c.wait()) {
        Ok(s) if s.success() => true,
        Ok(s) => {
            log(&format!("{cmd} {args:?} exited with {s}"));
            false
        }
        Err(e) => {
            log(&format!("{cmd}: {e}"));
            false
        }
    }
}

#[repr(C)]
struct SockaddrVm {
    family: libc::sa_family_t,
    reserved1: u16,
    port: u32,
    cid: u32,
    flags: u8,
    zero: [u8; 3],
}

fn vsock_addr(cid: u32, port: u32) -> SockaddrVm {
    SockaddrVm { family: libc::AF_VSOCK as _, reserved1: 0, port, cid, flags: 0, zero: [0; 3] }
}

pub fn vsock_connect(port: u32) -> io::Result<File> {
    unsafe {
        let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let f = File::from_raw_fd(fd);
        let a = vsock_addr(HOST_CID, port);
        if libc::connect(fd, (&a as *const SockaddrVm).cast(), std::mem::size_of::<SockaddrVm>() as u32) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(f)
    }
}

pub struct VsockListener(OwnedFd);

impl VsockListener {
    pub fn bind(port: u32) -> io::Result<Self> {
        unsafe {
            let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let o = OwnedFd::from_raw_fd(fd);
            let a = vsock_addr(libc::VMADDR_CID_ANY, port);
            if libc::bind(fd, (&a as *const SockaddrVm).cast(), std::mem::size_of::<SockaddrVm>() as u32) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::listen(fd, 128) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(o))
        }
    }
    pub fn accept(&self) -> io::Result<File> {
        loop {
            let fd = unsafe { libc::accept4(self.0.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
            if fd >= 0 {
                return Ok(unsafe { File::from_raw_fd(fd) });
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

/// Copy both directions between two sockets until both sides are done.
pub fn splice_bidi(a: File, b: File) {
    let a2 = a.try_clone().expect("dup");
    let b2 = b.try_clone().expect("dup");
    let t = std::thread::spawn(move || pump(a2, b2));
    pump(b, a);
    let _ = t.join();
}

fn pump(mut from: File, mut to: File) {
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    unsafe { libc::shutdown(to.as_raw_fd(), libc::SHUT_WR) };
}

pub fn file_from_fd(fd: RawFd) -> File {
    unsafe { File::from_raw_fd(fd) }
}

pub fn read_line(f: &mut File, max: usize) -> io::Result<String> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    while out.len() < max {
        match f.read(&mut b)? {
            0 => break,
            _ if b[0] == b'\n' => break,
            _ => out.push(b[0]),
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub fn meminfo() -> std::collections::HashMap<String, u64> {
    let mut m = std::collections::HashMap::new();
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        for l in s.lines() {
            let mut it = l.split_whitespace();
            if let (Some(k), Some(v)) = (it.next(), it.next()) {
                if let Ok(v) = v.parse::<u64>() {
                    m.insert(k.trim_end_matches(':').to_string(), v * 1024);
                }
            }
        }
    }
    m
}
