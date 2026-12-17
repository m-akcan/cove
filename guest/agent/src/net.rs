//! Guest networking without a virtual NIC.
//!
//! The guest has only a TUN `eth0` with a default route. nftables
//! redirects every outbound TCP connection (from the VM and from containers)
//! to this agent, which tunnels it over vsock to the host, where a normal
//! macOS socket dials the destination. DNS (UDP/53) is forwarded the same way
//! and resolved by macOS itself, so VPNs and split DNS just work. Other UDP
//! and ping go out through the TUN to the agent and on to the Mac (tun.rs).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, UdpSocket};
use std::os::fd::{AsRawFd, IntoRawFd};

use crate::sys::{self, log};

pub const GW: &str = "192.168.252.1";
pub const ADDR: &str = "192.168.252.2/24";
pub const TCP_PROXY_PORT: u16 = 15001;
pub const DNS_PORT: u16 = 15053;

pub const HOST_PORT_TCP: u32 = 2;
pub const HOST_PORT_DNS: u32 = 3;

pub fn setup() {
    sys::run("/sbin/ip", &["link", "set", "lo", "up"]);
    // a TUN rather than a dummy device: UDP and ping that reach it are
    // relayed to the Mac (see tun.rs); TCP and DNS are redirected before
    let tun = match crate::tun::create("eth0") {
        Ok(t) => Some(t),
        Err(e) => {
            log(&format!("tun: {e}; UDP and ping won't work"));
            sys::run("/sbin/ip", &["link", "add", "eth0", "type", "dummy"]);
            None
        }
    };
    sys::run("/sbin/ip", &["addr", "add", ADDR, "dev", "eth0"]);
    sys::run("/sbin/ip", &["link", "set", "eth0", "mtu", &crate::tun::mtu().to_string(), "up"]);
    sys::run("/sbin/ip", &["route", "add", "default", "via", GW, "dev", "eth0"]);
    apply_rules(false);
    sys::write_file("/etc/resolv.conf", &format!("nameserver {GW}\noptions ndots:0 timeout:5 attempts:2\n"));

    std::thread::spawn(tcp_proxy);
    std::thread::spawn(dns_proxy);
    if let Some(t) = tun {
        std::thread::spawn(move || crate::tun::run(t));
    }
}

/// Kubernetes pod and service ranges (k3s defaults). While Kubernetes runs
/// they stay inside the VM instead of being tunnelled to the Mac.
pub const K8S_CIDRS: &str = "10.42.0.0/16, 10.43.0.0/16";

/// (Re)load the `cove` nftables table. With `k8s`, cluster traffic is exempt.
pub fn apply_rules(k8s: bool) {
    let exempt = if k8s { format!("ip daddr {{ {K8S_CIDRS} }} return") } else { String::new() };
    let rules = format!(
        r#"table ip cove
delete table ip cove
table ip cove {{
  chain prerouting {{
    type nat hook prerouting priority dstnat - 10; policy accept;
    fib daddr type local return
    {exempt}
    meta l4proto tcp fib daddr oif "eth0" redirect to :{TCP_PROXY_PORT}
    udp dport 53 fib daddr oif "eth0" dnat to 127.0.0.1:{DNS_PORT}
  }}
  chain output {{
    type nat hook output priority dstnat - 10; policy accept;
    oifname != "eth0" return
    {exempt}
    meta l4proto tcp redirect to :{TCP_PROXY_PORT}
    udp dport 53 dnat to 127.0.0.1:{DNS_PORT}
  }}
}}
"#
    );
    sys::write_file("/run/cove.nft", &rules);
    if !sys::run("/usr/sbin/nft", &["-f", "/run/cove.nft"]) {
        log("nft: loading rules failed");
    }
}

fn original_dst(fd: i32) -> Option<SocketAddrV4> {
    let mut a: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd, libc::SOL_IP, 80 /* SO_ORIGINAL_DST */, (&mut a as *mut libc::sockaddr_in).cast(), &mut len) };
    if r != 0 {
        return None;
    }
    Some(SocketAddrV4::new(Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)), u16::from_be(a.sin_port)))
}

fn tcp_proxy() {
    let l = match TcpListener::bind(("0.0.0.0", TCP_PROXY_PORT)) {
        Ok(l) => l,
        Err(e) => return log(&format!("tcp proxy bind: {e}")),
    };
    for s in l.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = s.set_nodelay(true);
            let Some(dst) = original_dst(s.as_raw_fd()) else { return };
            let mut v = match sys::vsock_connect(HOST_PORT_TCP) {
                Ok(v) => v,
                Err(e) => return log(&format!("tcp proxy: vsock: {e}")),
            };
            if v.write_all(format!("tcp {dst}\n").as_bytes()).is_err() {
                return;
            }
            sys::splice_bidi(sys::file_from_fd(s.into_raw_fd()), v);
        });
    }
}

fn dns_proxy() {
    let sock = match UdpSocket::bind(("127.0.0.1", DNS_PORT)) {
        Ok(s) => s,
        Err(e) => return log(&format!("dns bind: {e}")),
    };
    let mut buf = [0u8; 4096];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        let q = buf[..n].to_vec();
        let reply = sock.try_clone().unwrap();
        std::thread::spawn(move || {
            let Ok(mut v) = sys::vsock_connect(HOST_PORT_DNS) else { return };
            let mut msg = (q.len() as u16).to_be_bytes().to_vec();
            msg.extend_from_slice(&q);
            if v.write_all(&msg).is_err() {
                return;
            }
            let mut lb = [0u8; 2];
            if v.read_exact(&mut lb).is_err() {
                return;
            }
            let mut r = vec![0u8; u16::from_be_bytes(lb) as usize];
            if v.read_exact(&mut r).is_ok() {
                let _ = reply.send_to(&r, from);
            }
        });
    }
}

/// vsock port the host uses to reach guest-local TCP services (port forwards).
pub const GUEST_PORT_FORWARD: u32 = 2376;

pub fn forward_listener() {
    let l = match sys::VsockListener::bind(GUEST_PORT_FORWARD) {
        Ok(l) => l,
        Err(e) => return log(&format!("forward listener: {e}")),
    };
    while let Ok(mut c) = l.accept() {
        std::thread::spawn(move || {
            let Ok(line) = sys::read_line(&mut c, 256) else { return };
            // "udp 127.0.0.1:5353": a published UDP port, one client
            if let Some(addr) = line.strip_prefix("udp ") {
                return udp_forward(c, addr.trim());
            }
            // "tcp 127.0.0.1:8080"
            let Some(addr) = line.strip_prefix("tcp ") else { return };
            match std::net::TcpStream::connect(addr.trim()) {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    sys::splice_bidi(c, sys::file_from_fd(s.into_raw_fd()));
                }
                Err(_) => {}
            }
        });
    }
}

/// Datagrams framed as `[u16 length][payload]` on `c`, to and from `addr`.
/// Ends when the Mac closes the stream (it tracks idleness).
fn udp_forward(mut c: std::fs::File, addr: &str) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return };
    if sock.connect(addr).is_err() {
        return;
    }
    let Ok(mut out) = c.try_clone() else { return };
    let Ok(reply) = sock.try_clone() else { return };
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done2 = done.clone();
    // replies: until the socket is shut down below (Builder: PID 1 aborts
    // on a panic, so a failed spawn just ends this client)
    let t = std::thread::Builder::new().spawn(move || {
        let mut buf = vec![0u8; 65536];
        while let Ok(n) = reply.recv(&mut buf) {
            if done2.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let mut f = (n as u16).to_be_bytes().to_vec();
            f.extend_from_slice(&buf[..n]);
            if out.write_all(&f).is_err() {
                break;
            }
        }
    });
    let Ok(t) = t else { return };
    let mut len = [0u8; 2];
    let mut buf = vec![0u8; 65536];
    while c.read_exact(&mut len).is_ok() {
        let n = u16::from_be_bytes(len) as usize;
        if c.read_exact(&mut buf[..n]).is_err() {
            break;
        }
        let _ = sock.send(&buf[..n]);
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    unsafe { libc::shutdown(sock.as_raw_fd(), libc::SHUT_RDWR) };
    let _ = t.join();
}
