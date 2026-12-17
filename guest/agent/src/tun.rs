//! UDP and ping, relayed to the Mac.
//!
//! `eth0` is a TUN device. TCP and DNS never reach it (nftables redirects
//! them to the agent before routing), so what arrives here is the rest of
//! the VM's outbound traffic, already masqueraded by Docker to eth0's
//! address. UDP datagrams and ICMP echo requests are sent to the Mac over
//! vsock, one stream per flow; replies come back as packets written into the
//! TUN, where conntrack maps them back to the container. Anything else is
//! dropped, as the old dummy device did.
//!
//! A flow's stream carries frames of `[u16 length][body]`. UDP bodies are
//! datagram payloads; ICMP bodies are `[u16 sequence][echo payload]`. The
//! Mac closes a stream after its flow has been idle, so no timers run here.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sys::{self, log};

pub const HOST_PORT_UDP: u32 = 4;
pub const HOST_PORT_ICMP: u32 = 5;
const MTU: usize = 65520;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    Udp { src: SocketAddrV4, dst: SocketAddrV4 },
    Icmp { src: Ipv4Addr, dst: Ipv4Addr, id: u16 },
}

type Flows = Arc<Mutex<HashMap<Key, Arc<Mutex<File>>>>>;

/// Create `name` as a TUN device (no packet info header).
pub fn create(name: &str) -> std::io::Result<File> {
    const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
    let f = std::fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun")?;
    #[repr(C)]
    struct IfReq {
        name: [u8; 16],
        flags: libc::c_short,
        _pad: [u8; 22],
    }
    let mut req = IfReq { name: [0; 16], flags: (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short, _pad: [0; 22] };
    req.name[..name.len()].copy_from_slice(name.as_bytes());
    if unsafe { libc::ioctl(f.as_raw_fd(), TUNSETIFF as _, &mut req) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

pub fn mtu() -> usize {
    MTU
}

/// Read packets from the TUN for the life of the VM.
pub fn run(tun: File) {
    let flows: Flows = Arc::new(Mutex::new(HashMap::new()));
    let out = Arc::new(Mutex::new(tun.try_clone().expect("dup tun")));
    let mut tun = tun;
    let mut buf = vec![0u8; MTU + 64];
    let mut frags = Reassembly::default();
    loop {
        let n = match tun.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return log(&format!("tun read: {e}")),
        };
        // datagrams over the containers' MTU leave the VM in fragments
        let whole;
        let pkt = if is_fragment(&buf[..n]) {
            match frags.add(&buf[..n]) {
                Some(p) => {
                    whole = p;
                    &whole[..]
                }
                None => continue,
            }
        } else {
            &buf[..n]
        };
        let Some((key, body)) = parse(pkt) else { continue };
        let existing = flows.lock().unwrap().get(&key).cloned();
        let stream = match existing {
            Some(s) => s,
            None => match open(key) {
                Ok(s) => {
                    let Ok(reader) = s.try_clone() else { continue };
                    let s = Arc::new(Mutex::new(s));
                    let (flows2, out, mine) = (flows.clone(), out.clone(), s.clone());
                    // PID 1 aborts on a panic, so a failed spawn must not panic
                    let spawned = std::thread::Builder::new()
                        .stack_size(64 * 1024)
                        .spawn(move || replies(key, reader, mine, out, flows2));
                    if spawned.is_err() {
                        continue;
                    }
                    flows.lock().unwrap().insert(key, s.clone());
                    s
                }
                Err(_) => continue, // the Mac is unreachable; the packet is lost, as on a real network
            },
        };
        let mut frame = (body.len() as u16).to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        if stream.lock().unwrap().write_all(&frame).is_err() {
            flows.lock().unwrap().remove(&key);
        }
    }
}

/// The flow a packet belongs to and the frame body to send for it.
fn parse(p: &[u8]) -> Option<(Key, Vec<u8>)> {
    if p.len() < 20 || p[0] >> 4 != 4 {
        return None;
    }
    let ihl = ((p[0] & 0x0f) as usize) * 4;
    let total = (u16::from_be_bytes([p[2], p[3]]) as usize).min(p.len());
    // fragments: rare for UDP sent from containers, dropped
    if ihl < 20 || total < ihl || is_fragment(p) {
        return None;
    }
    let src = Ipv4Addr::new(p[12], p[13], p[14], p[15]);
    let dst = Ipv4Addr::new(p[16], p[17], p[18], p[19]);
    let l4 = &p[ihl..total];
    match p[9] {
        17 if l4.len() >= 8 => {
            let sport = u16::from_be_bytes([l4[0], l4[1]]);
            let dport = u16::from_be_bytes([l4[2], l4[3]]);
            let key = Key::Udp { src: SocketAddrV4::new(src, sport), dst: SocketAddrV4::new(dst, dport) };
            Some((key, l4[8..].to_vec()))
        }
        // echo request
        1 if l4.len() >= 8 && l4[0] == 8 && l4[1] == 0 => {
            let id = u16::from_be_bytes([l4[4], l4[5]]);
            let mut body = l4[6..8].to_vec(); // sequence
            body.extend_from_slice(&l4[8..]);
            Some((Key::Icmp { src, dst, id }, body))
        }
        _ => None,
    }
}

fn open(key: Key) -> std::io::Result<File> {
    let (port, header) = match key {
        Key::Udp { dst, .. } => (HOST_PORT_UDP, format!("udp {dst}\n")),
        Key::Icmp { dst, .. } => (HOST_PORT_ICMP, format!("icmp {dst}\n")),
    };
    let mut v = sys::vsock_connect(port)?;
    v.write_all(header.as_bytes())?;
    Ok(v)
}

/// Turn the Mac's frames for one flow into packets on the TUN until the
/// Mac closes the stream.
fn replies(key: Key, mut from: File, mine: Arc<Mutex<File>>, tun: Arc<Mutex<File>>, flows: Flows) {
    let mut len = [0u8; 2];
    let mut body = vec![0u8; 65535];
    while from.read_exact(&mut len).is_ok() {
        let n = u16::from_be_bytes(len) as usize;
        if from.read_exact(&mut body[..n]).is_err() {
            break;
        }
        let pkt = match key {
            Key::Udp { src, dst } => udp_packet(dst, src, &body[..n]),
            Key::Icmp { src, dst, id } if n >= 2 => echo_reply(dst, src, id, &body[..n]),
            _ => continue,
        };
        let _ = tun.lock().unwrap().write_all(&pkt);
    }
    let mut f = flows.lock().unwrap();
    // only if it is still this stream (a new one may have replaced it)
    if f.get(&key).is_some_and(|s| Arc::ptr_eq(s, &mine)) {
        f.remove(&key);
    }
}

fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum: u32 = 0;
    let mut odd: Option<u8> = None;
    for part in parts {
        for &b in *part {
            match odd.take() {
                Some(hi) => sum += u32::from(u16::from_be_bytes([hi, b])),
                None => odd = Some(b),
            }
        }
    }
    if let Some(hi) = odd {
        sum += u32::from(u16::from_be_bytes([hi, 0]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn is_fragment(p: &[u8]) -> bool {
    p.len() >= 20 && u16::from_be_bytes([p[6], p[7]]) & 0x3fff != 0
}

/// IPv4 fragments waiting for the rest of their datagram. Bounded, and
/// cleaned up as packets arrive, so no timer runs.
#[derive(Default)]
struct Reassembly {
    pending: HashMap<(u32, u32, u8, u16), Partial>,
}

struct Partial {
    started: Instant,
    header: Vec<u8>,
    parts: Vec<(usize, Vec<u8>)>,
    total: Option<usize>,
}

impl Reassembly {
    const MAX: usize = 64;
    const TIMEOUT: Duration = Duration::from_secs(30);

    fn add(&mut self, p: &[u8]) -> Option<Vec<u8>> {
        let ihl = ((p[0] & 0x0f) as usize) * 4;
        let len = (u16::from_be_bytes([p[2], p[3]]) as usize).min(p.len());
        if ihl < 20 || len < ihl {
            return None;
        }
        let frag = u16::from_be_bytes([p[6], p[7]]);
        let off = ((frag & 0x1fff) as usize) * 8;
        let more = frag & 0x2000 != 0;
        let key = (
            u32::from_be_bytes([p[12], p[13], p[14], p[15]]),
            u32::from_be_bytes([p[16], p[17], p[18], p[19]]),
            p[9],
            u16::from_be_bytes([p[4], p[5]]),
        );
        let now = Instant::now();
        self.pending.retain(|_, v| now.duration_since(v.started) < Self::TIMEOUT);
        if !self.pending.contains_key(&key) && self.pending.len() >= Self::MAX {
            return None;
        }
        let e = self.pending.entry(key).or_insert_with(|| Partial { started: now, header: p[..ihl].to_vec(), parts: Vec::new(), total: None });
        if off == 0 {
            e.header = p[..ihl].to_vec();
        }
        if !more {
            e.total = Some(off + len - ihl);
        }
        e.parts.push((off, p[ihl..len].to_vec()));
        let total = e.total?;
        e.parts.sort_by_key(|x| x.0);
        let mut have = 0;
        for (o, d) in &e.parts {
            if *o > have {
                return None; // a hole
            }
            have = have.max(o + d.len());
        }
        if have < total || total > 65515 {
            return None;
        }
        let e = self.pending.remove(&key)?;
        let mut payload = vec![0u8; total];
        for (o, d) in &e.parts {
            let end = (o + d.len()).min(total);
            payload[*o..end].copy_from_slice(&d[..end - o]);
        }
        let mut whole = e.header;
        let hl = whole.len();
        whole[2..4].copy_from_slice(&((hl + total) as u16).to_be_bytes());
        whole[6..8].copy_from_slice(&[0, 0]);
        whole.extend_from_slice(&payload);
        Some(whole)
    }
}

static IP_ID: AtomicU16 = AtomicU16::new(1);

fn ipv4_header(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, payload_len: usize) -> [u8; 20] {
    let mut h = [0u8; 20];
    h[0] = 0x45;
    h[2..4].copy_from_slice(&((20 + payload_len) as u16).to_be_bytes());
    // no don't-fragment: replies over the containers' 1500-byte MTU are
    // fragmented on the way to them, which needs an ID
    h[4..6].copy_from_slice(&IP_ID.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    h[8] = 64; // TTL
    h[9] = proto;
    h[12..16].copy_from_slice(&src.octets());
    h[16..20].copy_from_slice(&dst.octets());
    let c = checksum(&[&h]);
    h[10..12].copy_from_slice(&c.to_be_bytes());
    h
}

fn udp_packet(from: SocketAddrV4, to: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
    let len = 8 + payload.len();
    let mut udp = Vec::with_capacity(len);
    udp.extend_from_slice(&from.port().to_be_bytes());
    udp.extend_from_slice(&to.port().to_be_bytes());
    udp.extend_from_slice(&(len as u16).to_be_bytes());
    udp.extend_from_slice(&[0, 0]);
    udp.extend_from_slice(payload);
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&from.ip().octets());
    pseudo[4..8].copy_from_slice(&to.ip().octets());
    pseudo[9] = 17;
    pseudo[10..12].copy_from_slice(&(len as u16).to_be_bytes());
    let mut c = checksum(&[&pseudo, &udp]);
    if c == 0 {
        c = 0xffff;
    }
    udp[6..8].copy_from_slice(&c.to_be_bytes());
    let mut p = ipv4_header(*from.ip(), *to.ip(), 17, len).to_vec();
    p.extend_from_slice(&udp);
    p
}

/// body: [u16 sequence][payload]
fn echo_reply(from: Ipv4Addr, to: Ipv4Addr, id: u16, body: &[u8]) -> Vec<u8> {
    let mut icmp = vec![0u8, 0, 0, 0];
    icmp.extend_from_slice(&id.to_be_bytes());
    icmp.extend_from_slice(body);
    let c = checksum(&[&icmp]);
    icmp[2..4].copy_from_slice(&c.to_be_bytes());
    let mut p = ipv4_header(from, to, 1, icmp.len()).to_vec();
    p.extend_from_slice(&icmp);
    p
}
