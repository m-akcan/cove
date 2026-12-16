//! virtio-vsock with a host-side stream multiplexer.
//!
//! One thread, one kqueue: guest packets, host sockets and host commands are
//! all events. Host→guest data is `readv`'d straight from the host socket
//! into guest RX buffers (no intermediate copy). Credit-based flow control
//! follows the virtio spec, so neither side can overrun the other.
//!
//! Host code integrates through two hooks:
//! * [`VsockBackend::connect`]: the guest opened a stream to a host port
//!   (optionally preceded by a one-line header, e.g. `tcp 1.2.3.4:443`).
//! * [`VsockHandle::connect_to_guest`]: splice a host fd to a guest port.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};

use super::{ActivateCtx, Chain, Queue, VirtioDevice};
use crate::event::{Kqueue, empty_event};
use crate::irq::{IrqLine, VIRTIO_INT_USED};
use crate::memory::GuestMemory;

pub const HOST_CID: u64 = 2;
const HDR: usize = 44;
const TYPE_STREAM: u16 = 1;

const OP_REQUEST: u16 = 1;
const OP_RESPONSE: u16 = 2;
const OP_RST: u16 = 3;
const OP_SHUTDOWN: u16 = 4;
const OP_RW: u16 = 5;
const OP_CREDIT_UPDATE: u16 = 6;
const OP_CREDIT_REQUEST: u16 = 7;

const SHUT_RCV: u32 = 1;
const SHUT_SEND: u32 = 2;

const BUF_ALLOC: u32 = 1 << 20;
const MAX_HEADER: usize = 4096;

const EV_TX: usize = 1;
const EV_RX: usize = 2;
const EV_CMD: usize = 3;
const EV_EVQ: usize = 4;
const FD_TAG: usize = 1 << 40;

pub trait VsockBackend: Send + Sync + 'static {
    /// Whether streams to `port` start with a `\n`-terminated header line.
    fn wants_header(&self, port: u32) -> bool;
    /// The guest connected to host `port`. Runs on a helper thread and may
    /// block (e.g. while dialing out). Return the host fd to splice with.
    fn connect(&self, port: u32, header: Option<String>) -> io::Result<OwnedFd>;
}

enum Cmd {
    HostConnect { port: u32, fd: OwnedFd, preamble: Vec<u8> },
    Dialed { key: Key, result: io::Result<OwnedFd> },
}

struct Shared {
    cmds: Mutex<Vec<Cmd>>,
    kq: Mutex<Option<Arc<Kqueue>>>,
}

impl Shared {
    fn push(&self, c: Cmd) {
        self.cmds.lock().unwrap().push(c);
        if let Some(kq) = self.kq.lock().unwrap().as_ref() {
            kq.trigger(EV_CMD);
        }
    }
}

/// Cloneable handle used by host services.
#[derive(Clone)]
pub struct VsockHandle {
    shared: Arc<Shared>,
}

impl VsockHandle {
    /// Splice `fd` with a new stream to guest `port`. `preamble` is sent first.
    pub fn connect_to_guest(&self, port: u32, fd: OwnedFd, preamble: Vec<u8>) {
        self.shared.push(Cmd::HostConnect { port, fd, preamble });
    }
}

pub struct Vsock {
    cid: u64,
    backend: Arc<dyn VsockBackend>,
    shared: Arc<Shared>,
    kq: Option<Arc<Kqueue>>,
}

impl Vsock {
    pub fn new(cid: u64, backend: Arc<dyn VsockBackend>) -> (Self, VsockHandle) {
        let shared = Arc::new(Shared { cmds: Mutex::new(Vec::new()), kq: Mutex::new(None) });
        (Self { cid, backend, shared: shared.clone(), kq: None }, VsockHandle { shared })
    }
}

impl VirtioDevice for Vsock {
    fn device_id(&self) -> u32 {
        19
    }
    fn name(&self) -> &'static str {
        "virtio-vsock"
    }
    fn features(&self) -> u64 {
        super::BASE_FEATURES
    }
    fn queue_sizes(&self) -> Vec<u16> {
        vec![256, 256, 16]
    }
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        super::read_config_bytes(&self.cid.to_le_bytes(), offset, data);
    }
    fn activate(&mut self, ctx: ActivateCtx) -> io::Result<()> {
        let kq = Kqueue::new()?;
        for id in [EV_TX, EV_RX, EV_CMD, EV_EVQ] {
            kq.add_user(id)?;
        }
        let mut qs = ctx.queues.into_iter();
        let mut m = Muxer {
            cid: self.cid,
            mem: ctx.mem,
            rxq: qs.next().unwrap(),
            txq: qs.next().unwrap(),
            irq: ctx.irq,
            kq: kq.clone(),
            shared: self.shared.clone(),
            backend: self.backend.clone(),
            conns: HashMap::new(),
            ctrl: VecDeque::new(),
            rx_ready: VecDeque::new(),
            next_port: 49152,
            rx_irq: false,
            tx_irq: false,
        };
        *self.shared.kq.lock().unwrap() = Some(kq.clone());
        self.kq = Some(kq.clone());
        std::thread::Builder::new().name("vsock".into()).spawn(move || m.run())?;
        kq.trigger(EV_CMD);
        Ok(())
    }
    fn notify(&mut self, q: u16) {
        if let Some(kq) = &self.kq {
            kq.trigger(match q {
                0 => EV_RX,
                1 => EV_TX,
                _ => EV_EVQ,
            });
        }
    }
}

type Key = (u32, u32); // (host port, guest port)

#[derive(Debug, Clone, Copy)]
struct Hdr {
    src_cid: u64,
    dst_cid: u64,
    src_port: u32,
    dst_port: u32,
    len: u32,
    ty: u16,
    op: u16,
    flags: u32,
    buf_alloc: u32,
    fwd_cnt: u32,
}

impl Hdr {
    fn parse(b: &[u8; HDR]) -> Self {
        let u64_ = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let u32_ = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let u16_ = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
        Self {
            src_cid: u64_(0),
            dst_cid: u64_(8),
            src_port: u32_(16),
            dst_port: u32_(20),
            len: u32_(24),
            ty: u16_(28),
            op: u16_(30),
            flags: u32_(32),
            buf_alloc: u32_(36),
            fwd_cnt: u32_(40),
        }
    }
    fn bytes(&self) -> [u8; HDR] {
        let mut b = [0u8; HDR];
        b[0..8].copy_from_slice(&self.src_cid.to_le_bytes());
        b[8..16].copy_from_slice(&self.dst_cid.to_le_bytes());
        b[16..20].copy_from_slice(&self.src_port.to_le_bytes());
        b[20..24].copy_from_slice(&self.dst_port.to_le_bytes());
        b[24..28].copy_from_slice(&self.len.to_le_bytes());
        b[28..30].copy_from_slice(&self.ty.to_le_bytes());
        b[30..32].copy_from_slice(&self.op.to_le_bytes());
        b[32..36].copy_from_slice(&self.flags.to_le_bytes());
        b[36..40].copy_from_slice(&self.buf_alloc.to_le_bytes());
        b[40..44].copy_from_slice(&self.fwd_cnt.to_le_bytes());
        b
    }
}

#[derive(PartialEq, Eq, Debug)]
enum State {
    /// host-initiated, waiting for the guest's RESPONSE
    Connecting,
    /// guest-initiated, collecting the header line
    Header(Vec<u8>),
    /// guest-initiated, helper thread is dialing
    Dialing,
    Established,
}

struct Conn {
    state: State,
    fd: Option<OwnedFd>,
    peer_buf_alloc: u32,
    peer_fwd_cnt: u32,
    tx_cnt: u32,
    fwd_cnt: u32,
    fwd_cnt_sent: u32,
    /// guest → host bytes not yet written to fd
    to_fd: VecDeque<u8>,
    /// host → guest bytes queued before fd data (preamble)
    to_guest: Vec<u8>,
    readable: bool,
    host_eof: bool,
    guest_eof: bool,
    guest_no_recv: bool,
    /// in the muxer's `rx_ready` line
    queued: bool,
}

impl Conn {
    fn new(state: State) -> Self {
        Self {
            state,
            fd: None,
            peer_buf_alloc: 0,
            peer_fwd_cnt: 0,
            tx_cnt: 0,
            fwd_cnt: 0,
            fwd_cnt_sent: 0,
            to_fd: VecDeque::new(),
            to_guest: Vec::new(),
            readable: false,
            host_eof: false,
            guest_eof: false,
            guest_no_recv: false,
            queued: false,
        }
    }
    fn credit(&self) -> u32 {
        self.peer_buf_alloc.saturating_sub(self.tx_cnt.wrapping_sub(self.peer_fwd_cnt))
    }
    fn wants_rx(&self) -> bool {
        self.state == State::Established
            && !self.guest_no_recv
            && self.credit() > 0
            && (!self.to_guest.is_empty() || (self.readable && !self.host_eof && self.fd.is_some()))
    }
}

struct Muxer {
    cid: u64,
    mem: Arc<GuestMemory>,
    rxq: Queue,
    txq: Queue,
    irq: Arc<IrqLine>,
    kq: Arc<Kqueue>,
    shared: Arc<Shared>,
    backend: Arc<dyn VsockBackend>,
    conns: HashMap<Key, Conn>,
    ctrl: VecDeque<Hdr>,
    /// connections with data for the guest, served one RX buffer each in turn
    rx_ready: VecDeque<Key>,
    next_port: u32,
    rx_irq: bool,
    tx_irq: bool,
}

fn set_nonblocking(fd: RawFd) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        let one: libc::c_int = 1;
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, (&one as *const i32).cast(), 4);
    }
}

impl Muxer {
    fn run(&mut self) {
        let mut evs = [empty_event(); 64];
        let mem = self.mem.clone();
        loop {
            let gate = mem.enter();
            self.process_cmds();
            self.process_tx();
            self.pump_rx();
            self.flush_irq();
            drop(gate);
            let n = match self.kq.wait(&mut evs, None) {
                Ok(n) => n,
                Err(e) => {
                    log::error!("vsock: kevent: {e}");
                    return;
                }
            };
            let gate = mem.enter();
            for ev in &evs[..n] {
                let ud = ev.udata as usize;
                if ud & FD_TAG != 0 {
                    let fd = (ud & !FD_TAG) as RawFd;
                    self.fd_event(fd, ev.filter, ev.flags);
                }
            }
            drop(gate);
        }
    }

    fn key_for_fd(&self, fd: RawFd) -> Option<Key> {
        self.conns.iter().find(|(_, c)| c.fd.as_ref().map(|f| f.as_raw_fd()) == Some(fd)).map(|(k, _)| *k)
    }

    fn fd_event(&mut self, fd: RawFd, filter: i16, _flags: u16) {
        let Some(key) = self.key_for_fd(fd) else { return };
        if filter == libc::EVFILT_READ {
            if let Some(c) = self.conns.get_mut(&key) {
                c.readable = true;
            }
        } else if filter == libc::EVFILT_WRITE {
            self.flush_to_fd(key);
        }
    }

    fn hdr(&self, key: Key, op: u16, flags: u32, len: u32) -> Hdr {
        let c = self.conns.get(&key);
        Hdr {
            src_cid: HOST_CID,
            dst_cid: self.cid,
            src_port: key.0,
            dst_port: key.1,
            len,
            ty: TYPE_STREAM,
            op,
            flags,
            buf_alloc: BUF_ALLOC,
            fwd_cnt: c.map(|c| c.fwd_cnt).unwrap_or(0),
        }
    }

    fn send_ctrl(&mut self, key: Key, op: u16, flags: u32) {
        let h = self.hdr(key, op, flags, 0);
        if let Some(c) = self.conns.get_mut(&key) {
            c.fwd_cnt_sent = c.fwd_cnt;
        }
        self.ctrl.push_back(h);
    }

    fn rst_raw(&mut self, src_port: u32, dst_port: u32) {
        self.ctrl.push_back(Hdr {
            src_cid: HOST_CID,
            dst_cid: self.cid,
            src_port,
            dst_port,
            len: 0,
            ty: TYPE_STREAM,
            op: OP_RST,
            flags: 0,
            buf_alloc: 0,
            fwd_cnt: 0,
        });
    }

    fn close(&mut self, key: Key, send_rst: bool) {
        if let Some(c) = self.conns.remove(&key) {
            if let Some(fd) = &c.fd {
                self.kq.delete_fd(fd.as_raw_fd());
            }
        }
        if send_rst {
            self.rst_raw(key.0, key.1);
        }
    }

    fn attach_fd(&mut self, key: Key, fd: OwnedFd) {
        let raw = fd.as_raw_fd();
        set_nonblocking(raw);
        let _ = self.kq.add_read(raw, raw as usize | FD_TAG);
        let _ = self.kq.add_write(raw, raw as usize | FD_TAG);
        if let Some(c) = self.conns.get_mut(&key) {
            c.fd = Some(fd);
            c.readable = true;
        }
    }

    fn process_cmds(&mut self) {
        let cmds: Vec<Cmd> = std::mem::take(&mut *self.shared.cmds.lock().unwrap());
        for cmd in cmds {
            match cmd {
                Cmd::HostConnect { port, fd, preamble } => {
                    let mut local = self.next_port;
                    while self.conns.keys().any(|k| k.0 == local) {
                        local = local.wrapping_add(1).max(49152);
                    }
                    self.next_port = local.wrapping_add(1).max(49152);
                    let key = (local, port);
                    let mut c = Conn::new(State::Connecting);
                    c.to_guest = preamble;
                    self.conns.insert(key, c);
                    self.attach_fd(key, fd);
                    self.send_ctrl(key, OP_REQUEST, 0);
                }
                Cmd::Dialed { key, result } => match result {
                    Ok(fd) if self.conns.contains_key(&key) => {
                        let was_dialing = self.conns[&key].state == State::Dialing;
                        self.conns.get_mut(&key).unwrap().state = State::Established;
                        self.attach_fd(key, fd);
                        if was_dialing && !self.backend.wants_header(key.0) {
                            self.send_ctrl(key, OP_RESPONSE, 0);
                        }
                        self.flush_to_fd(key);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        log::debug!("vsock: connect to host port {} failed: {e}", key.0);
                        self.close(key, true);
                    }
                },
            }
        }
    }

    fn spawn_dial(&self, key: Key, header: Option<String>) {
        let backend = self.backend.clone();
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let result = backend.connect(key.0, header);
            shared.push(Cmd::Dialed { key, result });
        });
    }

    fn process_tx(&mut self) {
        let mem = self.mem.clone();
        loop {
            while let Some(chain) = self.txq.pop(&mem) {
                self.handle_tx(&mem, &chain);
                let _ = self.txq.add_used(&mem, chain.head, 0);
                self.tx_irq = true;
            }
            if !self.txq.enable_notification(&mem) {
                break;
            }
        }
    }

    fn handle_tx(&mut self, mem: &GuestMemory, chain: &Chain) {
        let mut hb = [0u8; HDR];
        if chain.read_at(mem, 0, &mut hb).unwrap_or(0) != HDR {
            return;
        }
        let h = Hdr::parse(&hb);
        if h.ty != TYPE_STREAM || h.dst_cid != HOST_CID {
            if h.op != OP_RST {
                self.rst_raw(h.dst_port, h.src_port);
            }
            return;
        }
        let key = (h.dst_port, h.src_port);
        if let Some(c) = self.conns.get_mut(&key) {
            c.peer_buf_alloc = h.buf_alloc;
            c.peer_fwd_cnt = h.fwd_cnt;
        }
        match h.op {
            OP_REQUEST => {
                if self.conns.contains_key(&key) {
                    self.close(key, true);
                    return;
                }
                let mut c = Conn::new(State::Dialing);
                c.peer_buf_alloc = h.buf_alloc;
                c.peer_fwd_cnt = h.fwd_cnt;
                if self.backend.wants_header(key.0) {
                    c.state = State::Header(Vec::new());
                    self.conns.insert(key, c);
                    self.send_ctrl(key, OP_RESPONSE, 0);
                } else {
                    self.conns.insert(key, c);
                    self.spawn_dial(key, None);
                }
            }
            OP_RESPONSE => {
                if let Some(c) = self.conns.get_mut(&key) {
                    if c.state == State::Connecting {
                        c.state = State::Established;
                    }
                } else {
                    self.rst_raw(key.0, key.1);
                }
            }
            OP_RW => {
                let len = (h.len as usize).min(chain.readable_len().saturating_sub(HDR));
                self.rx_payload(mem, chain, key, len);
            }
            OP_CREDIT_UPDATE => {}
            OP_CREDIT_REQUEST => {
                if self.conns.contains_key(&key) {
                    self.send_ctrl(key, OP_CREDIT_UPDATE, 0);
                }
            }
            OP_SHUTDOWN => {
                let Some(c) = self.conns.get_mut(&key) else { return };
                if h.flags & SHUT_RCV != 0 {
                    c.guest_no_recv = true;
                }
                if h.flags & SHUT_SEND != 0 {
                    c.guest_eof = true;
                }
                if h.flags & (SHUT_RCV | SHUT_SEND) == SHUT_RCV | SHUT_SEND {
                    // Guest is closing: finish writing what we have, then RST.
                    self.flush_to_fd(key);
                    self.close(key, true);
                    return;
                }
                self.flush_to_fd(key);
                self.maybe_finish(key);
            }
            OP_RST => self.close(key, false),
            _ => {}
        }
    }

    fn rx_payload(&mut self, mem: &GuestMemory, chain: &Chain, key: Key, len: usize) {
        let Some(c) = self.conns.get_mut(&key) else {
            self.rst_raw(key.0, key.1);
            return;
        };
        if len == 0 {
            return;
        }
        if let State::Header(buf) = &mut c.state {
            let mut tmp = vec![0u8; len];
            chain.read_at(mem, HDR, &mut tmp).ok();
            buf.extend_from_slice(&tmp);
            if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                let rest = buf.split_off(nl + 1);
                let line = String::from_utf8_lossy(&buf[..nl]).trim().to_string();
                c.to_fd.extend(rest);
                c.state = State::Dialing;
                // header bytes count as consumed
                c.fwd_cnt = c.fwd_cnt.wrapping_add((nl + 1) as u32);
                self.spawn_dial(key, Some(line));
            } else if buf.len() > MAX_HEADER {
                self.close(key, true);
            }
            return;
        }
        // Fast path: write straight from guest memory to the host fd.
        if c.to_fd.is_empty() {
            if let (Some(fd), State::Established) = (&c.fd, &c.state) {
                if let Ok(iov) = chain.iovecs(mem, false, HDR, len) {
                    let r = unsafe { libc::writev(fd.as_raw_fd(), iov.as_ptr(), iov.len() as i32) };
                    if r >= 0 {
                        let r = r as usize;
                        c.fwd_cnt = c.fwd_cnt.wrapping_add(r as u32);
                        if r < len {
                            let mut tmp = vec![0u8; len - r];
                            chain.read_at(mem, HDR + r, &mut tmp).ok();
                            c.to_fd.extend(tmp);
                        }
                        self.maybe_credit_update(key);
                        return;
                    }
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::WouldBlock {
                        self.close(key, true);
                        return;
                    }
                }
            }
        }
        let mut tmp = vec![0u8; len];
        chain.read_at(mem, HDR, &mut tmp).ok();
        c.to_fd.extend(tmp);
        self.flush_to_fd(key);
    }

    fn flush_to_fd(&mut self, key: Key) {
        let Some(c) = self.conns.get_mut(&key) else { return };
        let Some(fd) = c.fd.as_ref().map(|f| f.as_raw_fd()) else { return };
        while !c.to_fd.is_empty() {
            let (a, _) = c.to_fd.as_slices();
            let r = unsafe { libc::write(fd, a.as_ptr().cast(), a.len()) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                self.close(key, true);
                return;
            }
            c.to_fd.drain(..r as usize);
            c.fwd_cnt = c.fwd_cnt.wrapping_add(r as u32);
        }
        if c.to_fd.is_empty() && c.guest_eof {
            unsafe { libc::shutdown(fd, libc::SHUT_WR) };
        }
        self.maybe_credit_update(key);
        self.maybe_finish(key);
    }

    fn maybe_credit_update(&mut self, key: Key) {
        if let Some(c) = self.conns.get(&key) {
            if c.fwd_cnt.wrapping_sub(c.fwd_cnt_sent) >= BUF_ALLOC / 4 {
                self.send_ctrl(key, OP_CREDIT_UPDATE, 0);
            }
        }
    }

    fn maybe_finish(&mut self, key: Key) {
        if let Some(c) = self.conns.get(&key) {
            if c.host_eof && c.guest_eof && c.to_fd.is_empty() && c.to_guest.is_empty() {
                self.close(key, true);
            }
        }
    }

    fn pump_rx(&mut self) {
        let mem = self.mem.clone();
        self.queue_rx_ready();
        loop {
            let has_ctrl = !self.ctrl.is_empty();
            let next_conn = if has_ctrl { None } else { self.next_rx_conn() };
            if !has_ctrl && next_conn.is_none() {
                break;
            }
            let Some(chain) = self.rxq.pop(&mem) else {
                // out of RX buffers; ask to be notified when the guest adds more
                if self.rxq.enable_notification(&mem) {
                    continue;
                }
                break;
            };
            if has_ctrl {
                let h = self.ctrl.pop_front().unwrap();
                let n = chain.write_at(&mem, 0, &h.bytes()).unwrap_or(0);
                let _ = self.rxq.add_used(&mem, chain.head, n as u32);
                self.rx_irq = true;
                continue;
            }
            let key = next_conn.unwrap();
            let cap = chain.writable_len().saturating_sub(HDR);
            let c = self.conns.get_mut(&key).unwrap();
            let want = cap.min(c.credit() as usize);
            if want == 0 {
                self.rxq.undo_pop();
                break;
            }
            let n = if !c.to_guest.is_empty() {
                let n = want.min(c.to_guest.len());
                let data: Vec<u8> = c.to_guest.drain(..n).collect();
                chain.write_at(&mem, HDR, &data).unwrap_or(0)
            } else {
                let fd = c.fd.as_ref().unwrap().as_raw_fd();
                let Ok(iov) = chain.iovecs(&mem, true, HDR, want) else {
                    self.rxq.undo_pop();
                    break;
                };
                let r = unsafe { libc::readv(fd, iov.as_ptr(), iov.len() as i32) };
                if r < 0 {
                    let e = io::Error::last_os_error();
                    self.rxq.undo_pop();
                    if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted {
                        c.readable = e.kind() == io::ErrorKind::Interrupted;
                        continue;
                    }
                    self.close(key, true);
                    continue;
                }
                if r == 0 {
                    self.rxq.undo_pop();
                    c.readable = false;
                    c.host_eof = true;
                    self.send_ctrl(key, OP_SHUTDOWN, SHUT_SEND);
                    self.maybe_finish(key);
                    continue;
                }
                r as usize
            };
            let c = self.conns.get_mut(&key).unwrap();
            c.tx_cnt = c.tx_cnt.wrapping_add(n as u32);
            let h = self.hdr(key, OP_RW, 0, n as u32);
            if let Some(c) = self.conns.get_mut(&key) {
                c.fwd_cnt_sent = c.fwd_cnt;
            }
            chain.write_at(&mem, 0, &h.bytes()).ok();
            let _ = self.rxq.add_used(&mem, chain.head, (HDR + n) as u32);
            self.rx_irq = true;
            // served: to the back of the line, so one busy stream can't
            // starve the rest
            if self.rx_ready.front() == Some(&key) {
                self.rx_ready.pop_front();
                self.rx_ready.push_back(key);
            }
        }
    }

    /// The connection whose turn it is for an RX buffer. It stays at the
    /// front until it has been served (see `served`), so running out of
    /// buffers never costs it its turn.
    fn next_rx_conn(&mut self) -> Option<Key> {
        while let Some(&k) = self.rx_ready.front() {
            match self.conns.get_mut(&k) {
                Some(c) if c.wants_rx() => return Some(k),
                Some(c) => c.queued = false,
                None => {}
            }
            self.rx_ready.pop_front();
        }
        None
    }

    /// Put every connection that has data for the guest in the RX line.
    fn queue_rx_ready(&mut self) {
        for (k, c) in self.conns.iter_mut() {
            if !c.queued && c.wants_rx() {
                c.queued = true;
                self.rx_ready.push_back(*k);
            }
        }
    }

    fn flush_irq(&mut self) {
        let mem = self.mem.clone();
        let mut raise = false;
        if self.rx_irq {
            self.rx_irq = false;
            raise |= self.rxq.needs_notification(&mem);
        }
        if self.tx_irq {
            self.tx_irq = false;
            raise |= self.txq.needs_notification(&mem);
        }
        if raise {
            self.irq.raise(VIRTIO_INT_USED);
        }
    }
}
