//! dockerd supervision, the docker.sock bridge, and port discovery driven by
//! Docker's event stream (no polling).

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::sys::{self, log};

pub const SOCK: &str = "/var/run/docker.sock";
pub const GUEST_PORT_DOCKER: u32 = 2375;

fn gogc() -> String {
    std::fs::read_to_string("/proc/cmdline")
        .ok()
        .and_then(|c| c.split_whitespace().find_map(|w| w.strip_prefix("cove.gogc=").map(str::to_owned)))
        .unwrap_or_else(|| "100".into())
}

pub fn spawn_dockerd() -> std::io::Result<Child> {
    Command::new("/usr/bin/dockerd")
        .args(["--host", "unix:///var/run/docker.sock", "--log-level", "warn"])
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .env("DOCKER_RAMDISK", "false")
        // Go GC target for dockerd, containerd and every container's shim
        // (they inherit it): a lower value keeps less garbage resident.
        .env("GOGC", gogc())
        .spawn()
}

/// Simple HTTP/1.1 request over the docker socket; returns (status, body).
pub fn request(method: &str, path: &str) -> std::io::Result<(u16, Vec<u8>)> {
    let mut s = UnixStream::connect(SOCK)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(s, "{method} {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n")?;
    let mut r = BufReader::new(s);
    let (status, chunked, len) = read_head(&mut r)?;
    let body = if chunked {
        let mut out = Vec::new();
        while let Some(c) = read_chunk(&mut r)? {
            out.extend_from_slice(&c);
        }
        out
    } else if let Some(n) = len {
        let mut b = vec![0u8; n];
        r.read_exact(&mut b)?;
        b
    } else {
        let mut b = Vec::new();
        r.read_to_end(&mut b)?;
        b
    };
    Ok((status, body))
}

fn read_head(r: &mut impl BufRead) -> std::io::Result<(u16, bool, Option<usize>)> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let (mut chunked, mut len) = (false, None);
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        let l = line.to_ascii_lowercase();
        if l.starts_with("transfer-encoding:") && l.contains("chunked") {
            chunked = true;
        }
        if let Some(v) = l.strip_prefix("content-length:") {
            len = v.trim().parse().ok();
        }
    }
    Ok((status, chunked, len))
}

fn read_chunk(r: &mut impl BufRead) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let n = usize::from_str_radix(line.trim(), 16).unwrap_or(0);
    if n == 0 {
        return Ok(None);
    }
    let mut b = vec![0u8; n + 2];
    r.read_exact(&mut b)?;
    b.truncate(n);
    Ok(Some(b))
}

pub fn wait_ready(timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok((200, _)) = request("GET", "/_ping") {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

/// vsock:2375 <-> /var/run/docker.sock
pub fn socket_bridge() {
    let l = match sys::VsockListener::bind(GUEST_PORT_DOCKER) {
        Ok(l) => l,
        Err(e) => return log(&format!("docker bridge: {e}")),
    };
    while let Ok(c) = l.accept() {
        std::thread::spawn(move || {
            if let Ok(u) = UnixStream::connect(SOCK) {
                sys::splice_bidi(c, sys::file_from_fd(u.into_raw_fd()));
            }
        });
    }
}

pub type Port = (String, u16, String);

/// What the Mac needs to know about running containers: published ports,
/// and the Mac folders they bind-mount (for file change events).
#[derive(Default, PartialEq, Clone)]
pub struct State {
    pub ports: BTreeSet<Port>,
    pub binds: BTreeSet<String>,
}

fn published_ports() -> State {
    let mut st = State::default();
    let Ok((200, body)) = request("GET", "/containers/json") else { return st };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else { return st };
    let set = &mut st.ports;
    for c in v.as_array().into_iter().flatten() {
        for m in c["Mounts"].as_array().into_iter().flatten() {
            if m["Type"] == "bind" {
                if let Some(src) = m["Source"].as_str() {
                    st.binds.insert(src.to_string());
                }
            }
        }
        for p in c["Ports"].as_array().into_iter().flatten() {
            if let (Some(pub_port), Some(ty)) = (p["PublicPort"].as_u64(), p["Type"].as_str()) {
                let ip = p["IP"].as_str().unwrap_or("0.0.0.0").to_string();
                if ip.contains(':') {
                    continue; // IPv6 duplicate of the IPv4 binding
                }
                set.insert((ip, pub_port as u16, ty.to_string()));
            }
        }
    }
    st
}

/// Follow docker events; push the full state on every change.
pub fn watch_ports(tx: Sender<State>) {
    let mut last = State::default();
    loop {
        let current = published_ports();
        if current != last {
            last = current.clone();
            let _ = tx.send(current);
        }
        let s = match UnixStream::connect(SOCK) {
            Ok(s) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let filter = "%7B%22type%22%3A%5B%22container%22%5D%7D";
        let mut w = s.try_clone().unwrap();
        if write!(w, "GET /events?filters={filter} HTTP/1.1\r\nHost: docker\r\n\r\n").is_err() {
            continue;
        }
        let mut r = BufReader::new(s);
        if read_head(&mut r).is_err() {
            continue;
        }
        while let Ok(Some(chunk)) = read_chunk(&mut r) {
            let Ok(ev) = serde_json::from_slice::<serde_json::Value>(&chunk) else { continue };
            let action = ev["Action"].as_str().unwrap_or("");
            if matches!(action, "start" | "die" | "stop" | "destroy" | "pause" | "unpause" | "restart") {
                let current = published_ports();
                if current != last {
                    last = current.clone();
                    let _ = tx.send(current);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
