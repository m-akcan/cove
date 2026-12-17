//! virtio-fs: a FUSE server that shares macOS directories with the guest.
//!
//! * Inodes are addressed through macOS volfs (`/.vol/<dev>/<ino>`), so the
//!   server keeps no per-inode file descriptors and no path bookkeeping;
//!   renames on either side are transparent.
//! * READ/WRITE use `preadv`/`pwritev` straight into/out of guest memory.
//! * Several request queues, one worker thread each, for parallel I/O.
//! * Only an allow-list of top-level directories is reachable.
//! * Ownership is presented as root:root (the host user's files look like
//!   the container's own); permission checks are done by macOS as the user.

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use super::{ActivateCtx, Chain, Queue, VirtioDevice};
use crate::event::{Kqueue, empty_event};
use crate::irq::{IrqLine, VIRTIO_INT_USED};
use crate::memory::GuestMemory;

const IN_HDR: usize = 40;
const OUT_HDR: usize = 16;
const ROOT_ID: u64 = 1;

const ENTRY_TIMEOUT_S: u64 = 1;
const ATTR_TIMEOUT_S: u64 = 1;
/// mtime (seconds, nanoseconds) the guest agent sets to say "this file
/// changed on the Mac"; setattr never applies it. Chosen so nothing sets it
/// for real (reproducible builds use exactly 1.000000000 or 0).
pub const NUDGE_MTIME: (u64, u32) = (1, 777_777_777);
const MAX_WRITE: u32 = 1 << 20;
const MAX_PAGES: u16 = 256;
const FOPEN_KEEP_CACHE: u32 = 1 << 1;
const FOPEN_NOFLUSH: u32 = 1 << 5;
const FD_CACHE: usize = 1024;

// opcodes
const LOOKUP: u32 = 1;
const FORGET: u32 = 2;
const GETATTR: u32 = 3;
const SETATTR: u32 = 4;
const READLINK: u32 = 5;
const SYMLINK: u32 = 6;
const MKNOD: u32 = 8;
const MKDIR: u32 = 9;
const UNLINK: u32 = 10;
const RMDIR: u32 = 11;
const RENAME: u32 = 12;
const LINK: u32 = 13;
const OPEN: u32 = 14;
const READ: u32 = 15;
const WRITE: u32 = 16;
const STATFS: u32 = 17;
const RELEASE: u32 = 18;
const FSYNC: u32 = 20;
const FLUSH: u32 = 25;
const INIT: u32 = 26;
const OPENDIR: u32 = 27;
const READDIR: u32 = 28;
const RELEASEDIR: u32 = 29;
const FSYNCDIR: u32 = 30;
const CREATE: u32 = 35;
const INTERRUPT: u32 = 36;
const DESTROY: u32 = 38;
const BATCH_FORGET: u32 = 42;
const READDIRPLUS: u32 = 44;
const RENAME2: u32 = 45;

// Linux errno values
mod lerr {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const EIO: i32 = 5;
    pub const EBADF: i32 = 9;
    pub const ENOTDIR: i32 = 20;
    pub const EISDIR: i32 = 21;
    pub const EINVAL: i32 = 22;
    pub const ENAMETOOLONG: i32 = 36;
    pub const ENOSYS: i32 = 38;
    pub const ENOTEMPTY: i32 = 39;
    pub const ELOOP: i32 = 40;
    pub const EAGAIN: i32 = 11;
    pub const EDEADLK: i32 = 35;
    pub const EOPNOTSUPP: i32 = 95;
    pub const ETIMEDOUT: i32 = 110;
    pub const EDQUOT: i32 = 122;
    pub const ESTALE: i32 = 116;
}

/// macOS errno → Linux errno.
fn to_linux(e: &io::Error) -> i32 {
    let Some(m) = e.raw_os_error() else { return lerr::EIO };
    match m {
        1..=10 | 12..=34 => m, // identical range (except 11)
        11 => lerr::EDEADLK,
        35 => lerr::EAGAIN,
        62 => lerr::ELOOP,
        63 => lerr::ENAMETOOLONG,
        66 => lerr::ENOTEMPTY,
        69 => lerr::EDQUOT,
        70 => lerr::ESTALE,
        60 => lerr::ETIMEDOUT,
        78 => lerr::ENOSYS,
        45 | 102 => lerr::EOPNOTSUPP,
        _ => lerr::EIO,
    }
}

#[derive(Clone, Copy)]
struct Node {
    dev: u64,
    ino: u64,
    nlookup: u64,
}

enum Handle {
    File(Arc<OwnedFd>),
    Dir(Vec<(u64, u32, Vec<u8>)>), // (ino, type, name)
}

pub struct FsShare {
    root: String,
    allow_top: Vec<String>,
    root_dev: u64,
    root_ino: u64,
    nodes: Mutex<(HashMap<u64, Node>, HashMap<(u64, u64), u64>)>,
    next_node: AtomicU64,
    handles: RwLock<HashMap<u64, Arc<Handle>>>,
    next_fh: AtomicU64,
    /// FUSE "no open" mode: the guest sends no OPEN/RELEASE for files, so
    /// READ/WRITE arrive without a handle and use these cached host fds.
    no_open: std::sync::atomic::AtomicBool,
    fds: Mutex<HashMap<(u64, bool), Arc<OwnedFd>>>,
    /// fds of files unlinked/replaced while the guest still holds the inode
    /// (open-then-unlink); never evicted, dropped on FORGET.
    pinned: Mutex<HashMap<u64, Arc<OwnedFd>>>,
    pub ops: AtomicU64,
    pub op_counts: [AtomicU64; 64],
    /// Host time spent in each opcode's handler, in nanoseconds.
    pub op_ns: [AtomicU64; 64],
}

const FUSE_NAMES: [(u32, &str); 24] = [(1, "lookup"), (2, "forget"), (3, "getattr"), (4, "setattr"), (5, "readlink"), (6, "symlink"), (9, "mkdir"), (10, "unlink"), (11, "rmdir"), (12, "rename"), (14, "open"), (15, "read"), (16, "write"), (17, "statfs"), (18, "release"), (20, "fsync"), (25, "flush"), (27, "opendir"), (28, "readdir"), (29, "releasedir"), (35, "create"), (42, "batch_forget"), (44, "readdirplus"), (45, "rename2")];

impl FsShare {
    /// Request counts by FUSE opcode name (for `cove stats`).
    pub fn op_histogram(&self) -> Vec<(&'static str, u64)> {
        FUSE_NAMES.iter().map(|&(o, n)| (n, self.op_counts[o as usize].load(Ordering::Relaxed))).filter(|x| x.1 > 0).collect()
    }

    /// Mean host handler time per request, in microseconds, by opcode name.
    pub fn op_micros(&self) -> Vec<(&'static str, f64)> {
        FUSE_NAMES
            .iter()
            .filter_map(|&(o, n)| {
                let c = self.op_counts[o as usize].load(Ordering::Relaxed);
                (c > 0).then(|| (n, (self.op_ns[o as usize].load(Ordering::Relaxed) as f64 / c as f64 / 100.0).round() / 10.0))
            })
            .collect()
    }

    /// Share `root`; if `allow_top` is non-empty only those names are
    /// visible directly under the root.
    pub fn new(root: &str, allow_top: &[&str]) -> io::Result<Self> {
        let st = lstat(root)?;
        let mut nodes = HashMap::new();
        let mut rev = HashMap::new();
        nodes.insert(ROOT_ID, Node { dev: st.st_dev as u64, ino: st.st_ino, nlookup: 1 << 40 });
        rev.insert((st.st_dev as u64, st.st_ino), ROOT_ID);
        Ok(Self {
            root: root.into(),
            allow_top: allow_top.iter().map(|s| s.to_string()).collect(),
            root_dev: st.st_dev as u64,
            root_ino: st.st_ino,
            nodes: Mutex::new((nodes, rev)),
            next_node: AtomicU64::new(2),
            handles: RwLock::new(HashMap::new()),
            next_fh: AtomicU64::new(1),
            no_open: std::sync::atomic::AtomicBool::new(false),
            fds: Mutex::new(HashMap::new()),
            pinned: Mutex::new(HashMap::new()),
            ops: AtomicU64::new(0),
            op_counts: [const { AtomicU64::new(0) }; 64],
            op_ns: [const { AtomicU64::new(0) }; 64],
        })
    }

    fn node(&self, id: u64) -> Result<Node, i32> {
        self.nodes.lock().unwrap().0.get(&id).copied().ok_or(lerr::ESTALE)
    }

    fn node_path(&self, id: u64) -> Result<String, i32> {
        if id == ROOT_ID {
            return Ok(self.root.clone());
        }
        let n = self.node(id)?;
        Ok(format!("/.vol/{}/{}", n.dev, n.ino))
    }

    fn child_path(&self, parent: u64, name: &[u8]) -> Result<String, i32> {
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') || name.contains(&0) {
            return Err(lerr::EINVAL);
        }
        let name = std::str::from_utf8(name).map_err(|_| lerr::EINVAL)?;
        if parent == ROOT_ID && !self.allow_top.is_empty() && !self.allow_top.iter().any(|a| a == name) {
            return Err(lerr::ENOENT);
        }
        if name.len() > 255 {
            return Err(lerr::ENAMETOOLONG);
        }
        let base = self.node_path(parent)?;
        Ok(format!("{}/{}", base.trim_end_matches('/'), name))
    }

    /// Register a lookup of (dev, ino) and return its node id.
    fn intern(&self, st: &libc::stat) -> u64 {
        let key = (st.st_dev as u64, st.st_ino);
        if key == (self.root_dev, self.root_ino) {
            return ROOT_ID;
        }
        let mut g = self.nodes.lock().unwrap();
        if let Some(&id) = g.1.get(&key) {
            if let Some(n) = g.0.get_mut(&id) {
                n.nlookup += 1;
            }
            return id;
        }
        let id = self.next_node.fetch_add(1, Ordering::Relaxed);
        g.0.insert(id, Node { dev: key.0, ino: key.1, nlookup: 1 });
        g.1.insert(key, id);
        id
    }

    fn forget(&self, id: u64, n: u64) {
        if id == ROOT_ID {
            return;
        }
        let mut g = self.nodes.lock().unwrap();
        let remove = match g.0.get_mut(&id) {
            Some(node) => {
                node.nlookup = node.nlookup.saturating_sub(n);
                node.nlookup == 0
            }
            None => false,
        };
        if remove {
            if let Some(node) = g.0.remove(&id) {
                g.1.remove(&(node.dev, node.ino));
            }
            drop(g);
            let mut f = self.fds.lock().unwrap();
            f.remove(&(id, false));
            f.remove(&(id, true));
            drop(f);
            self.pinned.lock().unwrap().remove(&id);
        }
    }

    fn add_handle(&self, h: Handle) -> u64 {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        self.handles.write().unwrap().insert(fh, Arc::new(h));
        fh
    }

    /// The host fd for READ/WRITE: the request's handle if it has one (files
    /// made by CREATE), else a cached fd for the inode (no-open mode).
    fn file_fd(&self, fh: u64, nodeid: u64, write: bool) -> Result<Arc<OwnedFd>, i32> {
        if fh != 0 {
            if let Ok(h) = self.handle(fh) {
                return match &*h {
                    Handle::File(fd) => Ok(fd.clone()),
                    Handle::Dir(_) => Err(lerr::EISDIR),
                };
            }
        }
        if let Some(fd) = self.fds.lock().unwrap().get(&(nodeid, write)) {
            return Ok(fd.clone());
        }
        if let Some(fd) = self.pinned.lock().unwrap().get(&nodeid) {
            return Ok(fd.clone());
        }
        // (the inode may have been unlinked on the host side: the reopen
        // below then fails with ENOENT, as a cache miss on Linux NFS would)
        let p = cpath(&self.node_path(nodeid)?)?;
        let flags = if write { libc::O_RDWR } else { libc::O_RDONLY };
        let mut fd = unsafe { libc::open(p.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
        if fd < 0 && write {
            fd = unsafe { libc::open(p.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
        }
        if fd < 0 {
            return Err(to_linux(&io::Error::last_os_error()));
        }
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut cache = self.fds.lock().unwrap();
        if cache.len() >= FD_CACHE {
            cache.clear(); // in-flight users keep their Arc
        }
        cache.insert((nodeid, write), fd.clone());
        Ok(fd)
    }

    /// In no-open mode the guest may hold an open file we never saw opened.
    /// Before its name goes away, keep a host fd so reads/writes still work.
    fn pin_before_unlink(&self, path: &str) {
        if !self.no_open.load(Ordering::Relaxed) {
            return;
        }
        let Ok(st) = lstat(path) else { return };
        if st.st_mode & libc::S_IFMT != libc::S_IFREG {
            return;
        }
        let Some(id) = self.nodes.lock().unwrap().1.get(&(st.st_dev as u64, st.st_ino)).copied() else { return };
        if self.pinned.lock().unwrap().len() >= FD_CACHE {
            return; // bounded: FORGETs drain this quickly in practice
        }
        // a fresh read-write fd: a cached one may be write-only (from CREATE)
        let c = match CString::new(path) {
            Ok(c) => c,
            Err(_) => return,
        };
        let mut raw = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
        if raw < 0 {
            raw = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
        }
        let fd = (raw >= 0).then(|| Arc::new(unsafe { OwnedFd::from_raw_fd(raw) }));
        log::debug!("pin node {id} ({path}): {}", fd.is_some());
        if let Some(fd) = fd {
            self.pinned.lock().unwrap().insert(id, fd);
        }
    }

    fn handle(&self, fh: u64) -> Result<Arc<Handle>, i32> {
        self.handles.read().unwrap().get(&fh).cloned().ok_or(lerr::EBADF)
    }
}

fn cpath(p: &str) -> Result<CString, i32> {
    CString::new(p).map_err(|_| lerr::EINVAL)
}

fn lstat(p: &str) -> io::Result<libc::stat> {
    let c = CString::new(p).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

fn sys(r: i32) -> Result<(), i32> {
    if r == 0 { Ok(()) } else { Err(to_linux(&io::Error::last_os_error())) }
}

/// Ownership presented to the guest: the most recent non-root caller's
/// uid/gid (root otherwise). The guest kernel enforces mode bits against it
/// (virtio-fs mounts use default_permissions), so non-root containers can
/// use their bind mounts while root needs no ownership; macOS still checks
/// real access as the Mac user. Packed as gid << 32 | uid.
static OWNER: AtomicU64 = AtomicU64::new(0);

fn attr_bytes(st: &libc::stat) -> [u8; 88] {
    let owner = OWNER.load(Ordering::Relaxed);
    let mut b = [0u8; 88];
    let mut w = W(&mut b, 0);
    w.u64(st.st_ino);
    w.u64(st.st_size as u64);
    w.u64(st.st_blocks as u64);
    w.u64(st.st_atime as u64);
    w.u64(st.st_mtime as u64);
    w.u64(st.st_ctime as u64);
    w.u32(st.st_atime_nsec as u32);
    w.u32(st.st_mtime_nsec as u32);
    w.u32(st.st_ctime_nsec as u32);
    w.u32(st.st_mode as u32);
    w.u32(st.st_nlink as u32);
    w.u32(owner as u32); // uid
    w.u32((owner >> 32) as u32); // gid
    w.u32(st.st_rdev as u32);
    w.u32(4096);
    w.u32(0);
    b
}

struct W<'a>(&'a mut [u8], usize);
impl W<'_> {
    fn u32(&mut self, v: u32) {
        self.0[self.1..self.1 + 4].copy_from_slice(&v.to_le_bytes());
        self.1 += 4;
    }
    fn u64(&mut self, v: u64) {
        self.0[self.1..self.1 + 8].copy_from_slice(&v.to_le_bytes());
        self.1 += 8;
    }
}

fn entry_out(id: u64, st: &libc::stat) -> Vec<u8> {
    let mut b = vec![0u8; 40];
    let mut w = W(&mut b, 0);
    w.u64(id);
    w.u64(0);
    w.u64(ENTRY_TIMEOUT_S);
    w.u64(ATTR_TIMEOUT_S);
    w.u32(0);
    w.u32(0);
    b.extend_from_slice(&attr_bytes(st));
    b
}

fn attr_out(st: &libc::stat) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[0..8].copy_from_slice(&ATTR_TIMEOUT_S.to_le_bytes());
    b.extend_from_slice(&attr_bytes(st));
    b
}

/// Linux open flags (arm64) → macOS open flags.
fn open_flags(l: u32) -> i32 {
    let mut f = (l & 3) as i32; // O_RDONLY/O_WRONLY/O_RDWR identical
    if l & 0o100 != 0 {
        f |= libc::O_CREAT;
    }
    if l & 0o200 != 0 {
        f |= libc::O_EXCL;
    }
    if l & 0o1000 != 0 {
        f |= libc::O_TRUNC;
    }
    // O_APPEND is not passed through: the guest kernel computes the append
    // offset itself and every WRITE carries an explicit position.
    f | libc::O_CLOEXEC | libc::O_NOFOLLOW
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn cstr_at(b: &[u8], o: usize) -> &[u8] {
    let s = b.get(o..).unwrap_or(&[]);
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

enum Reply {
    Data(Vec<u8>),
    /// READ: payload already written into the chain after the out header
    Raw(usize),
    Err(i32),
    None,
}

impl FsShare {
    fn handle_req(&self, mem: &GuestMemory, chain: &Chain, hdr: &[u8; IN_HDR], body: &[u8]) -> Reply {
        self.ops.fetch_add(1, Ordering::Relaxed);
        let opcode = u32_at(hdr, 4);
        let nodeid = u64_at(hdr, 16);
        let (uid, gid) = (u32_at(hdr, 24), u32_at(hdr, 28));
        if uid != 0 && uid != u32::MAX {
            let v = (gid as u64) << 32 | uid as u64;
            if OWNER.load(Ordering::Relaxed) != v {
                OWNER.store(v, Ordering::Relaxed);
            }
        }
        self.op_counts[(opcode as usize).min(63)].fetch_add(1, Ordering::Relaxed);
        let started = std::time::Instant::now();
        let r: Result<Reply, i32> = (|| match opcode {
            INIT => {
                let minor = u32_at(body, 4).min(41);
                let flags_in = u32_at(body, 12) as u64 | ((u32_at(body, 16) as u64) << 32);
                let want: u64 = (1 << 0)   // ASYNC_READ
                    // no ATOMIC_O_TRUNC: in no-open mode O_TRUNC must arrive as SETATTR
                    | (1 << 5)              // BIG_WRITES
                    | (1 << 12)             // AUTO_INVAL_DATA
                    | (1 << 13)             // DO_READDIRPLUS
                    | (1 << 14)             // READDIRPLUS_AUTO
                    | (1 << 18)             // PARALLEL_DIROPS
                    | (1 << 22)             // MAX_PAGES
                    | (1 << 23)             // CACHE_SYMLINKS
                    | (1 << 30); // INIT_EXT
                let flags = want & flags_in;
                // kernel offers NO_OPEN_SUPPORT (bit 17): we answer OPEN with ENOSYS
                self.no_open.store(flags_in & (1 << 17) != 0, Ordering::Relaxed);
                let mut b = vec![0u8; 64];
                let mut w = W(&mut b, 0);
                w.u32(7);
                w.u32(minor);
                w.u32(u32_at(body, 8)); // max_readahead as offered
                w.u32(flags as u32);
                // max_background u16, congestion_threshold u16
                b[16..18].copy_from_slice(&64u16.to_le_bytes());
                b[18..20].copy_from_slice(&48u16.to_le_bytes());
                b[20..24].copy_from_slice(&MAX_WRITE.to_le_bytes());
                b[24..28].copy_from_slice(&1u32.to_le_bytes()); // time_gran (ns)
                b[28..30].copy_from_slice(&MAX_PAGES.to_le_bytes());
                b[32..36].copy_from_slice(&((flags >> 32) as u32).to_le_bytes());
                Ok(Reply::Data(b))
            }
            DESTROY => Ok(Reply::Data(Vec::new())),
            LOOKUP => {
                let p = self.child_path(nodeid, cstr_at(body, 0))?;
                match lstat(&p) {
                    Ok(st) => Ok(Reply::Data(entry_out(self.intern(&st), &st))),
                    // negative entry (nodeid 0) lets the guest cache "does not exist"
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                        let zero: libc::stat = unsafe { std::mem::zeroed() };
                        Ok(Reply::Data(entry_out(0, &zero)))
                    }
                    Err(e) => Err(to_linux(&e)),
                }
            }
            FORGET => {
                self.forget(nodeid, u64_at(body, 0));
                Ok(Reply::None)
            }
            BATCH_FORGET => {
                let n = u32_at(body, 0) as usize;
                for i in 0..n {
                    self.forget(u64_at(body, 8 + i * 16), u64_at(body, 16 + i * 16));
                }
                Ok(Reply::None)
            }
            GETATTR => {
                let st = lstat(&self.node_path(nodeid)?).map_err(|e| to_linux(&e))?;
                Ok(Reply::Data(attr_out(&st)))
            }
            SETATTR => self.setattr(nodeid, body).map(Reply::Data),
            READLINK => {
                let p = cpath(&self.node_path(nodeid)?)?;
                let mut buf = vec![0u8; 4096];
                let n = unsafe { libc::readlink(p.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    return Err(to_linux(&io::Error::last_os_error()));
                }
                buf.truncate(n as usize);
                Ok(Reply::Data(buf))
            }
            SYMLINK => {
                let name = cstr_at(body, 0);
                let target = cstr_at(body, name.len() + 1);
                let p = self.child_path(nodeid, name)?;
                let t = CString::new(target).map_err(|_| lerr::EINVAL)?;
                sys(unsafe { libc::symlink(t.as_ptr(), cpath(&p)?.as_ptr()) })?;
                self.entry_for(&p)
            }
            MKNOD => {
                let mode = u32_at(body, 0);
                let p = self.child_path(nodeid, cstr_at(body, 16))?;
                let c = cpath(&p)?;
                if mode & libc::S_IFMT as u32 == libc::S_IFREG as u32 {
                    let fd = unsafe { libc::open(c.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC, (mode & 0o7777) as libc::c_uint) };
                    if fd < 0 {
                        return Err(to_linux(&io::Error::last_os_error()));
                    }
                    unsafe { libc::close(fd) };
                } else if mode & libc::S_IFMT as u32 == libc::S_IFIFO as u32 {
                    sys(unsafe { libc::mkfifo(c.as_ptr(), (mode & 0o7777) as libc::mode_t) })?;
                } else {
                    return Err(lerr::EPERM);
                }
                self.entry_for(&p)
            }
            MKDIR => {
                let mode = u32_at(body, 0);
                let p = self.child_path(nodeid, cstr_at(body, 8))?;
                sys(unsafe { libc::mkdir(cpath(&p)?.as_ptr(), (mode & 0o7777) as libc::mode_t) })?;
                self.entry_for(&p)
            }
            UNLINK => {
                let p = self.child_path(nodeid, cstr_at(body, 0))?;
                self.pin_before_unlink(&p);
                sys(unsafe { libc::unlink(cpath(&p)?.as_ptr()) })?;
                Ok(Reply::Data(Vec::new()))
            }
            RMDIR => {
                let p = self.child_path(nodeid, cstr_at(body, 0))?;
                sys(unsafe { libc::rmdir(cpath(&p)?.as_ptr()) })?;
                Ok(Reply::Data(Vec::new()))
            }
            RENAME | RENAME2 => {
                let (newdir, off) = if opcode == RENAME { (u64_at(body, 0), 8) } else { (u64_at(body, 0), 16) };
                let flags = if opcode == RENAME2 { u32_at(body, 8) } else { 0 };
                let old = cstr_at(body, off);
                let new = cstr_at(body, off + old.len() + 1);
                let from = cpath(&self.child_path(nodeid, old)?)?;
                let to = cpath(&self.child_path(newdir, new)?)?;
                // Linux RENAME_NOREPLACE=1, RENAME_EXCHANGE=2 → macOS RENAME_EXCL=4, RENAME_SWAP=2
                let mut mf = 0u32;
                if flags & 1 != 0 {
                    mf |= 0x4;
                }
                if flags & 2 != 0 {
                    mf |= 0x2;
                }
                if flags & !3 != 0 {
                    return Err(lerr::EINVAL);
                }
                unsafe extern "C" {
                    fn renamex_np(from: *const libc::c_char, to: *const libc::c_char, flags: u32) -> i32;
                }
                if mf & 0x4 == 0 {
                    self.pin_before_unlink(to.to_str().unwrap_or_default());
                }
                sys(unsafe { renamex_np(from.as_ptr(), to.as_ptr(), mf) })?;
                Ok(Reply::Data(Vec::new()))
            }
            LINK => {
                let old = cpath(&self.node_path(u64_at(body, 0))?)?;
                let p = self.child_path(nodeid, cstr_at(body, 8))?;
                sys(unsafe { libc::link(old.as_ptr(), cpath(&p)?.as_ptr()) })?;
                self.entry_for(&p)
            }
            OPEN if self.no_open.load(Ordering::Relaxed) => Err(lerr::ENOSYS),
            OPEN => {
                let flags = u32_at(body, 0);
                let p = cpath(&self.node_path(nodeid)?)?;
                let fd = unsafe { libc::open(p.as_ptr(), open_flags(flags) & !libc::O_CREAT) };
                if fd < 0 {
                    return Err(to_linux(&io::Error::last_os_error()));
                }
                let fh = self.add_handle(Handle::File(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) })));
                Ok(Reply::Data(open_out(fh, FOPEN_KEEP_CACHE | FOPEN_NOFLUSH)))
            }
            CREATE => {
                let flags = u32_at(body, 0);
                let mode = u32_at(body, 4);
                let p = self.child_path(nodeid, cstr_at(body, 16))?;
                let c = cpath(&p)?;
                let fd = unsafe { libc::open(c.as_ptr(), open_flags(flags) | libc::O_CREAT, (mode & 0o7777) as libc::c_uint) };
                if fd < 0 {
                    return Err(to_linux(&io::Error::last_os_error()));
                }
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                sys(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
                let id = self.intern(&st);
                let fh = if self.no_open.load(Ordering::Relaxed) {
                    // no-open mode: the kernel may never send RELEASE for this
                    // handle, so park the fd in the bounded per-inode cache
                    let fd = Arc::new(fd);
                    let mut cache = self.fds.lock().unwrap();
                    if cache.len() >= FD_CACHE {
                        cache.clear();
                    }
                    let acc = flags & 3;
                    if acc != 1 {
                        cache.insert((id, false), fd.clone()); // O_RDONLY / O_RDWR
                    }
                    if acc != 0 {
                        cache.insert((id, true), fd); // O_WRONLY / O_RDWR
                    }
                    0
                } else {
                    self.add_handle(Handle::File(Arc::new(fd)))
                };
                let mut b = entry_out(id, &st);
                b.extend_from_slice(&open_out(fh, FOPEN_NOFLUSH));
                Ok(Reply::Data(b))
            }
            READ => {
                let fh = u64_at(body, 0);
                let off = u64_at(body, 8) as i64;
                let size = u32_at(body, 16) as usize;
                let fd = self.file_fd(fh, nodeid, false)?;
                let cap = chain.writable_len().saturating_sub(OUT_HDR).min(size);
                let iov = chain.iovecs(mem, true, OUT_HDR, cap).map_err(|_| lerr::EIO)?;
                let mut done = 0usize;
                let mut idx = 0usize;
                let mut iov = iov;
                while idx < iov.len() {
                    let r = unsafe { libc::preadv(fd.as_raw_fd(), iov[idx..].as_ptr(), (iov.len() - idx).min(1024) as i32, off + done as i64) };
                    if r < 0 {
                        let e = io::Error::last_os_error();
                        if e.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(to_linux(&e));
                    }
                    if r == 0 {
                        break;
                    }
                    let mut r = r as usize;
                    done += r;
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
                Ok(Reply::Raw(done))
            }
            WRITE => {
                let fh = u64_at(body, 0);
                let off = u64_at(body, 8) as i64;
                let size = u32_at(body, 16) as usize;
                let fd = self.file_fd(fh, nodeid, true)?;
                let mut iov = chain.iovecs(mem, false, IN_HDR + 40, size).map_err(|_| lerr::EIO)?;
                let mut written = 0usize;
                let mut idx = 0usize;
                while idx < iov.len() {
                    let r = unsafe { libc::pwritev(fd.as_raw_fd(), iov[idx..].as_ptr(), (iov.len() - idx).min(1024) as i32, off + written as i64) };
                    if r < 0 {
                        let e = io::Error::last_os_error();
                        if e.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        if written > 0 {
                            break; // short write: report what landed
                        }
                        return Err(to_linux(&e));
                    }
                    let mut r = r as usize;
                    written += r;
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
                let mut b = vec![0u8; 8];
                b[0..4].copy_from_slice(&(written as u32).to_le_bytes());
                Ok(Reply::Data(b))
            }
            STATFS => {
                let p = cpath(&self.node_path(nodeid)?)?;
                let mut s: libc::statfs = unsafe { std::mem::zeroed() };
                sys(unsafe { libc::statfs(p.as_ptr(), &mut s) })?;
                let mut b = vec![0u8; 80];
                let mut w = W(&mut b, 0);
                w.u64(s.f_blocks);
                w.u64(s.f_bfree);
                w.u64(s.f_bavail);
                w.u64(s.f_files);
                w.u64(s.f_ffree);
                w.u32(s.f_bsize);
                w.u32(255);
                w.u32(s.f_bsize);
                Ok(Reply::Data(b))
            }
            RELEASE | RELEASEDIR => {
                self.handles.write().unwrap().remove(&u64_at(body, 0));
                Ok(Reply::Data(Vec::new()))
            }
            FLUSH => Err(lerr::ENOSYS), // kernel then stops sending FLUSH
            FSYNC => {
                let fd = self.file_fd(u64_at(body, 0), nodeid, true).or_else(|_| self.file_fd(0, nodeid, false))?;
                sys(unsafe { libc::fsync(fd.as_raw_fd()) })?;
                Ok(Reply::Data(Vec::new()))
            }
            FSYNCDIR => Ok(Reply::Data(Vec::new())),
            OPENDIR => {
                let p = self.node_path(nodeid)?;
                let entries = read_dir(&p, nodeid == ROOT_ID, &self.allow_top)?;
                let fh = self.add_handle(Handle::Dir(entries));
                Ok(Reply::Data(open_out(fh, 0)))
            }
            READDIR | READDIRPLUS => {
                let fh = u64_at(body, 0);
                let off = u64_at(body, 8) as usize;
                let size = u32_at(body, 16) as usize;
                let h = self.handle(fh)?;
                let Handle::Dir(entries) = &*h else { return Err(lerr::ENOTDIR) };
                let dir = self.node_path(nodeid)?;
                let mut out = Vec::with_capacity(size.min(64 * 1024));
                for (i, (ino, ty, name)) in entries.iter().enumerate().skip(off) {
                    let namelen = name.len();
                    let dirent_len = (24 + namelen).next_multiple_of(8);
                    let plus = opcode == READDIRPLUS;
                    let rec = if plus { 128 + dirent_len } else { dirent_len };
                    if out.len() + rec > size {
                        break;
                    }
                    if plus {
                        let is_dot = name.as_slice() == b"." || name.as_slice() == b"..";
                        let st = if is_dot { None } else { lstat(&format!("{}/{}", dir.trim_end_matches('/'), String::from_utf8_lossy(name))).ok() };
                        match st {
                            Some(st) => out.extend_from_slice(&entry_out(self.intern(&st), &st)),
                            None => out.extend_from_slice(&[0u8; 128]),
                        }
                    }
                    let start = out.len();
                    out.extend_from_slice(&ino.to_le_bytes());
                    out.extend_from_slice(&((i + 1) as u64).to_le_bytes());
                    out.extend_from_slice(&(namelen as u32).to_le_bytes());
                    out.extend_from_slice(&ty.to_le_bytes());
                    out.extend_from_slice(name);
                    out.resize(start + dirent_len, 0);
                }
                Ok(Reply::Data(out))
            }
            INTERRUPT => Ok(Reply::None),
            _ => Err(lerr::ENOSYS),
        })();
        self.op_ns[(opcode as usize).min(63)].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        match r {
            Ok(r) => r,
            Err(e) => {
                log::debug!("fuse op {opcode} node {nodeid} -> errno {e}");
                Reply::Err(e)
            }
        }
    }

    fn entry_for(&self, p: &str) -> Result<Reply, i32> {
        let st = lstat(p).map_err(|e| to_linux(&e))?;
        Ok(Reply::Data(entry_out(self.intern(&st), &st)))
    }

    fn setattr(&self, nodeid: u64, b: &[u8]) -> Result<Vec<u8>, i32> {
        let valid = u32_at(b, 0);
        let fh = u64_at(b, 8);
        let p = self.node_path(nodeid)?;
        // The agent's nudge for a file changed on the Mac: never applied, so
        // the Mac file is untouched; the reply's fresh attributes plus the
        // guest's own IN_MODIFY are the point.
        const FATTR_MTIME: u32 = 32;
        const IGNORABLE: u32 = 512 | 1024; // LOCKOWNER, CTIME
        if valid & FATTR_MTIME != 0
            && valid & !(FATTR_MTIME | IGNORABLE) == 0
            && u64_at(b, 40) == NUDGE_MTIME.0
            && u32_at(b, 60) == NUDGE_MTIME.1
        {
            let st = lstat(&p).map_err(|e| to_linux(&e))?;
            return Ok(attr_out(&st));
        }
        let c = cpath(&p)?;
        if valid & 1 != 0 {
            sys(unsafe { libc::chmod(c.as_ptr(), (u32_at(b, 68) & 0o7777) as libc::mode_t) })?;
        }
        // uid/gid changes (valid & 2|4) are accepted and ignored: files stay
        // owned by the macOS user.
        if valid & 8 != 0 {
            let size = u64_at(b, 16) as i64;
            match self.file_fd(if valid & 64 != 0 { fh } else { 0 }, nodeid, true) {
                Ok(fd) => sys(unsafe { libc::ftruncate(fd.as_raw_fd(), size) })?,
                Err(_) => sys(unsafe { libc::truncate(c.as_ptr(), size) })?,
            }
        }
        if valid & (16 | 32) != 0 {
            let omit = libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT };
            let now = libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW };
            let at = if valid & 128 != 0 {
                now
            } else if valid & 16 != 0 {
                libc::timespec { tv_sec: u64_at(b, 32) as _, tv_nsec: u32_at(b, 56) as _ }
            } else {
                omit
            };
            let mt = if valid & 256 != 0 {
                now
            } else if valid & 32 != 0 {
                libc::timespec { tv_sec: u64_at(b, 40) as _, tv_nsec: u32_at(b, 60) as _ }
            } else {
                omit
            };
            let ts = [at, mt];
            sys(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), ts.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) })?;
        }
        let st = lstat(&p).map_err(|e| to_linux(&e))?;
        Ok(attr_out(&st))
    }
}

fn open_out(fh: u64, flags: u32) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[0..8].copy_from_slice(&fh.to_le_bytes());
    b[8..12].copy_from_slice(&flags.to_le_bytes());
    b
}

fn read_dir(p: &str, is_root: bool, allow: &[String]) -> Result<Vec<(u64, u32, Vec<u8>)>, i32> {
    let c = cpath(p)?;
    let d = unsafe { libc::opendir(c.as_ptr()) };
    if d.is_null() {
        return Err(to_linux(&io::Error::last_os_error()));
    }
    let mut out = Vec::new();
    loop {
        let e = unsafe { libc::readdir(d) };
        if e.is_null() {
            break;
        }
        let e = unsafe { &*e };
        let name: Vec<u8> = e.d_name[..e.d_namlen as usize].iter().map(|&c| c as u8).collect();
        if is_root && !allow.is_empty() && name != b"." && name != b".." && !allow.iter().any(|a| a.as_bytes() == name.as_slice()) {
            continue;
        }
        out.push((e.d_ino, e.d_type as u32, name));
    }
    unsafe { libc::closedir(d) };
    Ok(out)
}

/// The virtio device: one hiprio queue + `queues` request queues.
pub struct Fs {
    tag: String,
    share: Arc<FsShare>,
    request_queues: u16,
    workers: Vec<Arc<Kqueue>>,
}

impl Fs {
    pub fn new(tag: &str, share: Arc<FsShare>, request_queues: u16) -> Self {
        Self { tag: tag.into(), share, request_queues: request_queues.max(1), workers: Vec::new() }
    }
}

impl VirtioDevice for Fs {
    fn device_id(&self) -> u32 {
        26
    }
    fn name(&self) -> &'static str {
        "virtio-fs"
    }
    fn features(&self) -> u64 {
        super::BASE_FEATURES
    }
    fn queue_sizes(&self) -> Vec<u16> {
        vec![128; 1 + self.request_queues as usize]
    }
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        let mut cfg = [0u8; 40];
        let t = self.tag.as_bytes();
        cfg[..t.len().min(36)].copy_from_slice(&t[..t.len().min(36)]);
        cfg[36..40].copy_from_slice(&(self.request_queues as u32).to_le_bytes());
        super::read_config_bytes(&cfg, offset, data);
    }
    fn activate(&mut self, ctx: ActivateCtx) -> io::Result<()> {
        // One worker thread per queue, each blocked on its own kqueue.
        for (i, q) in ctx.queues.into_iter().enumerate() {
            let kq = Kqueue::new()?;
            kq.add_user(1)?;
            let (mem, irq, share, wkq) = (ctx.mem.clone(), ctx.irq.clone(), self.share.clone(), kq.clone());
            std::thread::Builder::new()
                .name(format!("fs-{}-q{i}", self.tag))
                .spawn(move || worker(share, mem, q, irq, wkq))?;
            kq.trigger(1);
            self.workers.push(kq);
        }
        Ok(())
    }
    fn notify(&mut self, q: u16) {
        if let Some(kq) = self.workers.get(q as usize) {
            kq.trigger(1);
        }
    }
}

/// Worker scheduling counters (for `cove ledger`): wakeups from sleep,
/// batches processed, and follow-up requests caught by the poll window.
pub static FS_WAKEUPS: AtomicU64 = AtomicU64::new(0);
pub static FS_BATCHES: AtomicU64 = AtomicU64::new(0);
pub static FS_POLL_HITS: AtomicU64 = AtomicU64::new(0);

fn worker(share: Arc<FsShare>, mem: Arc<GuestMemory>, mut q: Queue, irq: Arc<IrqLine>, kq: Arc<Kqueue>) {
    // FUSE traffic is bursty and latency-bound (lookup → open → read → release):
    // after a batch, signal the guest at once, then poll briefly for the
    // follow-up request instead of paying a kick exit + thread wakeup for it.
    const POLL: std::time::Duration = std::time::Duration::from_micros(40);
    let mut evs = [empty_event(); 4];
    loop {
        let gate = mem.enter();
        loop {
            let mut used = false;
            while let Some(chain) = q.pop(&mem) {
                let len = process(&share, &mem, &chain);
                let _ = q.add_used(&mem, chain.head, len);
                used = true;
            }
            if used {
                FS_BATCHES.fetch_add(1, Ordering::Relaxed);
                if q.needs_notification(&mem) {
                    irq.raise(VIRTIO_INT_USED);
                }
                let t = std::time::Instant::now();
                let mut more = false;
                while t.elapsed() < POLL {
                    if q.has_pending(&mem) {
                        more = true;
                        break;
                    }
                    std::hint::spin_loop();
                }
                if more {
                    FS_POLL_HITS.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }
            if q.enable_notification(&mem) {
                continue; // raced with the driver
            }
            break;
        }
        drop(gate);
        if kq.wait(&mut evs, None).is_err() {
            return;
        }
        FS_WAKEUPS.fetch_add(1, Ordering::Relaxed);
    }
}

fn process(share: &FsShare, mem: &GuestMemory, chain: &Chain) -> u32 {
    let mut hdr = [0u8; IN_HDR];
    if chain.read_at(mem, 0, &mut hdr).unwrap_or(0) != IN_HDR {
        return 0;
    }
    let opcode = u32_at(&hdr, 4);
    let unique = u64_at(&hdr, 8);
    // WRITE payload is consumed in place; only read its 40-byte header.
    let body_len = if opcode == WRITE { 40 } else { (u32_at(&hdr, 0) as usize).saturating_sub(IN_HDR).min(64 * 1024) };
    let mut body = vec![0u8; body_len];
    chain.read_at(mem, IN_HDR, &mut body).ok();
    let reply = share.handle_req(mem, chain, &hdr, &body);
    let (err, payload_len) = match &reply {
        Reply::None => return 0,
        Reply::Data(d) => {
            let cap = chain.writable_len().saturating_sub(OUT_HDR);
            if d.len() > cap {
                (-lerr::EIO, 0)
            } else {
                chain.write_at(mem, OUT_HDR, d).ok();
                (0, d.len())
            }
        }
        Reply::Raw(n) => (0, *n),
        Reply::Err(e) => (-e, 0),
    };
    let total = OUT_HDR + payload_len;
    let mut out = [0u8; OUT_HDR];
    out[0..4].copy_from_slice(&(total as u32).to_le_bytes());
    out[4..8].copy_from_slice(&err.to_le_bytes());
    out[8..16].copy_from_slice(&unique.to_le_bytes());
    chain.write_at(mem, 0, &out).ok();
    total as u32
}

