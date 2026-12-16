//! Guest DNS, answered by macOS itself.
//!
//! A/AAAA queries go through `getaddrinfo`, which honours scoped resolvers,
//! VPN split DNS and /etc/hosts exactly like native apps. Other query types
//! are relayed to the system nameserver.

use std::ffi::CString;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub const HOST_ALIAS_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 252, 254);
const HOST_NAMES: &[&str] = &["host.docker.internal", "gateway.docker.internal", "host.cove.internal"];

/// Serve one vsock stream of length-prefixed DNS messages.
pub fn serve(mut s: UnixStream) {
    loop {
        let mut lb = [0u8; 2];
        if s.read_exact(&mut lb).is_err() {
            return;
        }
        let mut q = vec![0u8; u16::from_be_bytes(lb) as usize];
        if s.read_exact(&mut q).is_err() {
            return;
        }
        let r = answer(&q).unwrap_or_else(|| error_reply(&q, 2));
        let mut out = (r.len() as u16).to_be_bytes().to_vec();
        out.extend_from_slice(&r);
        if s.write_all(&out).is_err() {
            return;
        }
    }
}

fn parse_question(q: &[u8]) -> Option<(String, u16, usize)> {
    if q.len() < 12 || u16::from_be_bytes([q[4], q[5]]) != 1 {
        return None;
    }
    let mut i = 12;
    let mut labels = Vec::new();
    loop {
        let l = *q.get(i)? as usize;
        i += 1;
        if l == 0 {
            break;
        }
        if l & 0xc0 != 0 {
            return None;
        }
        labels.push(String::from_utf8_lossy(q.get(i..i + l)?).to_string());
        i += l;
    }
    let qtype = u16::from_be_bytes([*q.get(i)?, *q.get(i + 1)?]);
    Some((labels.join("."), qtype, i + 4))
}

fn error_reply(q: &[u8], rcode: u8) -> Vec<u8> {
    let mut r = q.to_vec();
    if r.len() >= 12 {
        r[2] = 0x81 | (q[2] & 0x01); // QR, RD copied
        r[3] = 0x80 | rcode; // RA
        r[6..12].fill(0);
    }
    r
}

fn answer(q: &[u8]) -> Option<Vec<u8>> {
    let (name, qtype, qend) = parse_question(q)?;
    if qtype != 1 && qtype != 28 {
        return relay(q);
    }
    let lname = name.to_ascii_lowercase();
    let ips: Vec<IpAddr> = if HOST_NAMES.contains(&lname.as_str()) {
        vec![IpAddr::V4(HOST_ALIAS_IP)]
    } else {
        match resolve(&name, if qtype == 1 { libc::AF_INET } else { libc::AF_INET6 }) {
            Ok(v) => v,
            Err(true) => return Some(error_reply(&q[..qend], 3)), // NXDOMAIN
            Err(false) => Vec::new(),
        }
    };
    let mut r = q[..qend].to_vec();
    r[2] = 0x81 | (q[2] & 0x01);
    r[3] = 0x80;
    let ans: Vec<&IpAddr> = ips
        .iter()
        .filter(|ip| matches!((ip, qtype), (IpAddr::V4(_), 1) | (IpAddr::V6(_), 28)))
        .collect();
    r[6..8].copy_from_slice(&(ans.len() as u16).to_be_bytes());
    r[8..12].fill(0);
    for ip in ans {
        r.extend_from_slice(&[0xc0, 0x0c]); // pointer to the question name
        r.extend_from_slice(&qtype.to_be_bytes());
        r.extend_from_slice(&1u16.to_be_bytes());
        r.extend_from_slice(&30u32.to_be_bytes());
        match ip {
            IpAddr::V4(a) => {
                r.extend_from_slice(&4u16.to_be_bytes());
                r.extend_from_slice(&a.octets());
            }
            IpAddr::V6(a) => {
                r.extend_from_slice(&16u16.to_be_bytes());
                r.extend_from_slice(&a.octets());
            }
        }
    }
    Some(r)
}

/// Err(true) = name does not exist, Err(false) = no data / temporary failure
fn resolve(name: &str, family: i32) -> Result<Vec<IpAddr>, bool> {
    let c = CString::new(name).map_err(|_| true)?;
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = family;
    hints.ai_socktype = libc::SOCK_STREAM;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    let rc = unsafe { libc::getaddrinfo(c.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 {
        return Err(rc == libc::EAI_NONAME);
    }
    let mut out = Vec::new();
    let mut p = res;
    while !p.is_null() {
        let ai = unsafe { &*p };
        unsafe {
            if ai.ai_family == libc::AF_INET {
                let sa = &*(ai.ai_addr as *const libc::sockaddr_in);
                out.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr))));
            } else if ai.ai_family == libc::AF_INET6 {
                let sa = &*(ai.ai_addr as *const libc::sockaddr_in6);
                let a = std::net::Ipv6Addr::from(sa.sin6_addr.s6_addr);
                // without IPv6, macOS answers AAAA lookups with IPv4-mapped
                // addresses (::ffff:a.b.c.d); those aren't IPv6 addresses
                if a.to_ipv4_mapped().is_none() {
                    out.push(IpAddr::V6(a));
                }
            }
        }
        p = ai.ai_next;
    }
    unsafe { libc::freeaddrinfo(res) };
    out.dedup();
    Ok(out)
}

fn system_nameserver() -> Option<String> {
    let s = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    s.lines().find_map(|l| l.strip_prefix("nameserver").map(|v| v.trim().to_string()))
}

fn relay(q: &[u8]) -> Option<Vec<u8>> {
    let ns = system_nameserver()?;
    let addr: IpAddr = ns.parse().ok()?;
    let sock = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(4))).ok()?;
    sock.send_to(q, (addr, 53)).ok()?;
    let mut buf = vec![0u8; 4096];
    let (n, _) = sock.recv_from(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}
