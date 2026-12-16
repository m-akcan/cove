//! UDP and ping for the guest, on the Mac side.
//!
//! The guest agent opens one vsock stream per flow (see guest/agent/src/tun.rs)
//! carrying frames of `[u16 length][body]`. Each flow gets a thread that
//! waits in poll(2) on the stream and a macOS socket, so nothing runs while a
//! flow is quiet; it ends when the guest closes the stream or the flow has
//! been idle for a while, as a NAT would forget it.
//!
//! Published UDP ports (`-p 5353:5353/udp`) use the same framing in the
//! other direction: one stream to the guest per client address.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::dns;

/// UDP flows: about what conntrack keeps for a flow that has seen replies.
const UDP_IDLE: Duration = Duration::from_secs(120);
/// Ping: a flow stays while pings keep coming (one a second, normally).
const ICMP_IDLE: Duration = Duration::from_secs(15);

fn host_ip(ip: IpAddr) -> IpAddr {
    if ip == IpAddr::V4(dns::HOST_ALIAS_IP) { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { ip }
}

/// Readable fds among `fds`, or none after `idle`.
fn wait(fds: &[RawFd], idle: Duration) -> io::Result<Vec<bool>> {
    let mut p: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    loop {
        let r = unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, idle.as_millis() as i32) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        return Ok(p.iter().map(|x| x.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0).collect());
    }
}

fn read_frame(s: &mut UnixStream, buf: &mut [u8]) -> io::Result<usize> {
    let mut len = [0u8; 2];
    s.read_exact(&mut len)?;
    let n = u16::from_be_bytes(len) as usize;
    s.read_exact(&mut buf[..n])?;
    Ok(n)
}

fn write_frame(s: &mut UnixStream, body: &[&[u8]]) -> io::Result<()> {
    let n: usize = body.iter().map(|b| b.len()).sum();
    let mut f = Vec::with_capacity(2 + n);
    f.extend_from_slice(&(n as u16).to_be_bytes());
    for b in body {
        f.extend_from_slice(b);
    }
    s.write_all(&f)
}

/// A guest UDP flow to `dst`: returns the stream end for the guest.
pub fn udp(dst: &str) -> io::Result<OwnedFd> {
    let mut dst: SocketAddr = dst.parse().map_err(|_| io::Error::other("bad address"))?;
    dst.set_ip(host_ip(dst.ip()));
    let sock = UdpSocket::bind(if dst.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.connect(dst)?;
    let (guest, mut ours) = UnixStream::pair()?;
    std::thread::Builder::new().name("udp".into()).spawn(move || {
        let mut buf = vec![0u8; 65536];
        while let Ok(ready) = wait(&[ours.as_raw_fd(), sock.as_raw_fd()], UDP_IDLE) {
            if !ready.iter().any(|r| *r) {
                break; // idle
            }
            if ready[0] {
                let Ok(n) = read_frame(&mut ours, &mut buf) else { break };
                let _ = sock.send(&buf[..n]); // a full send buffer drops it, like a network
            }
            if ready[1] {
                // ICMP errors (port unreachable) show up here; ignore them
                if let Ok(n) = sock.recv(&mut buf) {
                    if write_frame(&mut ours, &[&buf[..n]]).is_err() {
                        break;
                    }
                }
            }
        }
    })?;
    Ok(guest.into())
}

/// A guest ping flow to `dst` (echo requests with one identifier).
pub fn icmp(dst: &str) -> io::Result<OwnedFd> {
    let dst: Ipv4Addr = dst.parse().map_err(|_| io::Error::other("bad address"))?;
    let dst = match host_ip(IpAddr::V4(dst)) {
        IpAddr::V4(a) => a,
        IpAddr::V6(_) => unreachable!(),
    };
    // unprivileged ICMP: macOS allows SOCK_DGRAM echo sockets for any user
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let sock = unsafe { UdpSocket::from_raw_fd(fd) }; // only for send_to/recv_from on the fd
    let id: u16 = (std::process::id() as u16) ^ (fd as u16).rotate_left(8) ^ (unix_nanos() as u16);
    let (guest, mut ours) = UnixStream::pair()?;
    std::thread::Builder::new().name("icmp".into()).spawn(move || {
        let mut buf = vec![0u8; 65536];
        while let Ok(ready) = wait(&[ours.as_raw_fd(), sock.as_raw_fd()], ICMP_IDLE) {
            if !ready.iter().any(|r| *r) {
                break;
            }
            if ready[0] {
                // [u16 sequence][payload] → echo request with our identifier
                let Ok(n) = read_frame(&mut ours, &mut buf) else { break };
                if n < 2 {
                    continue;
                }
                let mut pkt = vec![8u8, 0, 0, 0];
                pkt.extend_from_slice(&id.to_be_bytes());
                pkt.extend_from_slice(&buf[..n]);
                let c = checksum(&pkt);
                pkt[2..4].copy_from_slice(&c.to_be_bytes());
                let _ = sock.send_to(&pkt, (dst, 0));
            }
            if ready[1] {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                if from.ip() != IpAddr::V4(dst) {
                    continue;
                }
                // macOS hands echo sockets the IP header too
                let p = &buf[..n];
                let off = if !p.is_empty() && p[0] >> 4 == 4 { ((p[0] & 0x0f) as usize) * 4 } else { 0 };
                let Some(icmp) = p.get(off..) else { continue };
                if icmp.len() < 8 || icmp[0] != 0 || u16::from_be_bytes([icmp[4], icmp[5]]) != id {
                    continue; // not our echo reply
                }
                if write_frame(&mut ours, &[&icmp[6..]]).is_err() {
                    break;
                }
            }
        }
    })?;
    Ok(guest.into())
}

fn unix_nanos() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

fn checksum(b: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for c in b.chunks(2) {
        sum += u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// A published UDP port on the Mac: datagrams from each client address go
/// to the guest over their own stream, and replies come back to that client.
pub struct UdpForward {
    sock: Arc<UdpSocket>,
    port: u16,
    clients: Clients,
    next_id: u64,
}

struct Client {
    id: u64,
    stream: UnixStream,
    /// when the client last sent, in ms since the Unix epoch
    last_sent: Arc<AtomicU64>,
}

type Clients = Arc<Mutex<HashMap<SocketAddr, Client>>>;

fn now_ms() -> u64 {
    (unix_nanos() / 1_000_000) as u64
}

impl UdpForward {
    pub fn bind(addr: &str, guest_port: u16) -> io::Result<Self> {
        let sock = UdpSocket::bind(addr)?;
        sock.set_nonblocking(true)?;
        Ok(Self { sock: Arc::new(sock), port: guest_port, clients: Arc::default(), next_id: 0 })
    }

    pub fn fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    /// Drain readable datagrams. `connect` opens a stream to the guest's
    /// port forwarder, sending the header first.
    pub fn on_readable(&mut self, connect: &dyn Fn(OwnedFd, Vec<u8>)) {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, addr)) = self.sock.recv_from(&mut buf) {
            let mut clients = self.clients.lock().unwrap();
            if !clients.contains_key(&addr) {
                let Ok((guest, ours)) = UnixStream::pair() else { continue };
                let Ok(reader) = ours.try_clone() else { continue };
                self.next_id += 1;
                let (id, last_sent) = (self.next_id, Arc::new(AtomicU64::new(now_ms())));
                let (sock, map, last) = (self.sock.clone(), self.clients.clone(), last_sent.clone());
                if std::thread::Builder::new()
                    .name("udp-fwd".into())
                    .spawn(move || forward_replies(reader, addr, id, last, sock, map))
                    .is_err()
                {
                    continue;
                }
                connect(guest.into(), format!("udp 127.0.0.1:{}\n", self.port).into_bytes());
                clients.insert(addr, Client { id, stream: ours, last_sent });
            }
            if let Some(c) = clients.get_mut(&addr) {
                c.last_sent.store(now_ms(), Ordering::Relaxed);
                if write_frame(&mut c.stream, &[&buf[..n]]).is_err() {
                    let _ = c.stream.shutdown(std::net::Shutdown::Both);
                    clients.remove(&addr);
                }
            }
        }
    }
}

impl Drop for UdpForward {
    fn drop(&mut self) {
        // ends every client's stream, and with it its reply thread
        for (_, c) in self.clients.lock().unwrap().drain() {
            let _ = c.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Replies for one client, until its stream ends or neither side has sent
/// anything for UDP_IDLE.
fn forward_replies(mut from: UnixStream, client: SocketAddr, id: u64, last_sent: Arc<AtomicU64>, sock: Arc<UdpSocket>, clients: Clients) {
    let mut buf = vec![0u8; 65536];
    let mut last_reply = now_ms();
    loop {
        let quiet = now_ms().saturating_sub(last_reply.max(last_sent.load(Ordering::Relaxed)));
        let left = UDP_IDLE.saturating_sub(Duration::from_millis(quiet));
        if left.is_zero() {
            break;
        }
        match wait(&[from.as_raw_fd()], left) {
            Ok(r) if r[0] => {}
            Ok(_) => continue, // timed out: check again how long it has been quiet
            Err(_) => break,
        }
        let Ok(n) = read_frame(&mut from, &mut buf) else { break };
        last_reply = now_ms();
        let _ = sock.send_to(&buf[..n], client);
    }
    let _ = from.shutdown(std::net::Shutdown::Both);
    let mut c = clients.lock().unwrap();
    if c.get(&client).is_some_and(|c| c.id == id) {
        c.remove(&client);
    }
}
