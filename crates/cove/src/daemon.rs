//! `cove daemon`: the VM plus every host-side service, in one process.

use std::collections::{BTreeSet, HashMap};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use vmm::event::{Kqueue, empty_event};
use vmm::virtio::balloon::{Balloon, BalloonStats};
use vmm::virtio::blk::Blk;
use vmm::virtio::fs::{Fs, FsShare};
use vmm::virtio::rng::Rng;
use vmm::virtio::vsock::{Vsock, VsockBackend, VsockHandle};
use vmm::{Vm, VmConfig};

use crate::{dns, k8s, paths, relay, watch};

const GUEST_CID: u64 = 3;
const PORT_CONTROL: u32 = 1;
const PORT_TCP: u32 = 2;
const PORT_DNS: u32 = 3;
const PORT_UDP: u32 = 4;
const PORT_ICMP: u32 = 5;
const GUEST_PORT_DOCKER: u32 = 2375;
const GUEST_PORT_FORWARD: u32 = 2376;

pub struct Options {
    pub cpus: usize,
    pub mem_mb: u64,
    pub disk_gb: u64,
    /// `--fast-disk`: flushes use fsync() instead of F_BARRIERFSYNC
    pub fast_disk: bool,
}

#[derive(Default)]
struct Status {
    ready: bool,
    boot_ms: u64,
    ports: BTreeSet<(String, u16, String)>,
    guest_stats: Option<Value>,
    /// off | downloading | starting | running | stopping | error
    k8s: String,
    k8s_error: Option<String>,
    k8s_note: Option<String>,
    /// Mac port for the Kubernetes API: 6443, or a free one if that is taken
    k8s_api_port: Option<u16>,
}

struct Shared {
    started: Instant,
    fast_disk: bool,
    status: Mutex<Status>,
    control: Mutex<Option<UnixStream>>,
    stats_waiters: Mutex<Vec<std::sync::mpsc::Sender<Value>>>,
    balloon: Arc<BalloonStats>,
    mem: Mutex<Option<Arc<vmm::memory::GuestMemory>>>,
    fs: Mutex<Option<Arc<FsShare>>>,
    tcp_conns: AtomicU64,
    trims: AtomicU64,
    ports_kq: Arc<Kqueue>,
    resident: Mutex<Option<(Instant, u64)>>,
}

impl Shared {
    /// Guest RAM resident on the Mac. mincore over all guest RAM costs tens
    /// of ms, and the GUI asks every 2 s while visible, so reuse a recent value.
    fn guest_resident(&self) -> u64 {
        let mut c = self.resident.lock().unwrap();
        if let Some((at, v)) = *c {
            if at.elapsed() < Duration::from_secs(10) {
                return v;
            }
        }
        let v = self.mem.lock().unwrap().as_ref().map(|m| m.resident_bytes()).unwrap_or(0);
        *c = Some((Instant::now(), v));
        v
    }

    fn send(&self, v: Value) -> bool {
        let mut g = self.control.lock().unwrap();
        if let Some(s) = g.as_mut() {
            let mut line = v.to_string();
            line.push('\n');
            if s.write_all(line.as_bytes()).is_ok() {
                return true;
            }
            *g = None;
        }
        false
    }
}

fn unix_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64
}

static WATCHER: std::sync::OnceLock<watch::Watcher> = std::sync::OnceLock::new();

/// A huge batch (a checkout, an npm install) becomes its folders: watchers
/// rescan a folder whose entry changed, and thousands of single nudges
/// would cost more than they help.
fn coarsen(mut paths: Vec<String>) -> Vec<String> {
    const MAX: usize = 512;
    paths.sort();
    paths.dedup();
    if paths.len() <= MAX {
        return paths;
    }
    let mut dirs: Vec<String> = paths.iter().filter_map(|p| p.rsplit_once('/').map(|(d, _)| d.to_string())).collect();
    dirs.sort();
    dirs.dedup();
    dirs.truncate(MAX);
    dirs
}

/// Answers the guest's connections to host vsock ports.
struct Backend {
    shared: Arc<Shared>,
}

impl VsockBackend for Backend {
    fn wants_header(&self, port: u32) -> bool {
        matches!(port, PORT_TCP | PORT_UDP | PORT_ICMP)
    }

    fn connect(&self, port: u32, header: Option<String>) -> io::Result<OwnedFd> {
        log::debug!("guest connect port={port} header={header:?}");
        match port {
            PORT_CONTROL => {
                let (a, b) = UnixStream::pair()?;
                let shared = self.shared.clone();
                std::thread::Builder::new().name("control".into()).spawn(move || control_loop(shared, b))?;
                Ok(a.into())
            }
            PORT_DNS => {
                let (a, b) = UnixStream::pair()?;
                std::thread::spawn(move || dns::serve(b));
                Ok(a.into())
            }
            PORT_TCP => {
                let h = header.unwrap_or_default();
                let addr = h.strip_prefix("tcp ").ok_or_else(|| io::Error::other("bad header"))?;
                let mut sa: SocketAddr = addr.parse().map_err(|_| io::Error::other("bad address"))?;
                if sa.ip() == std::net::IpAddr::V4(dns::HOST_ALIAS_IP) {
                    sa.set_ip([127, 0, 0, 1].into());
                }
                let s = TcpStream::connect_timeout(&sa, Duration::from_secs(15))?;
                let _ = s.set_nodelay(true);
                self.shared.tcp_conns.fetch_add(1, Ordering::Relaxed);
                Ok(s.into())
            }
            PORT_UDP => {
                let h = header.unwrap_or_default();
                relay::udp(h.strip_prefix("udp ").ok_or_else(|| io::Error::other("bad header"))?)
            }
            PORT_ICMP => {
                let h = header.unwrap_or_default();
                relay::icmp(h.strip_prefix("icmp ").ok_or_else(|| io::Error::other("bad header"))?)
            }
            _ => Err(io::Error::new(io::ErrorKind::ConnectionRefused, "no such service")),
        }
    }
}

fn control_loop(shared: Arc<Shared>, s: UnixStream) {
    *shared.control.lock().unwrap() = Some(s.try_clone().unwrap());
    shared.send(json!({"t": "time", "unix_ns": unix_ns()}));
    for line in BufReader::new(s).lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        match msg["t"].as_str() {
            Some("hello") => log::debug!("agent hello {}", msg["version"]),
            Some("ready") => {
                let mut st = shared.status.lock().unwrap();
                st.ready = msg["docker"].as_bool().unwrap_or(false);
                st.boot_ms = msg["boot_ms"].as_u64().unwrap_or(0);
                log::info!(
                    "docker ready={} (guest boot {} ms, {} ms since start)",
                    st.ready,
                    st.boot_ms,
                    shared.started.elapsed().as_millis()
                );
                drop(st);
                if k8s::wanted() {
                    k8s_on(shared.clone());
                }
            }
            Some("k8s") => {
                let state = msg["state"].as_str().unwrap_or("error").to_string();
                log::info!("kubernetes: {state}{}", msg["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default());
                {
                    let mut st = shared.status.lock().unwrap();
                    st.k8s_error = msg["error"].as_str().map(str::to_owned);
                    st.k8s = state.clone();
                }
                if state == "running" {
                    let yaml = msg["kubeconfig"].as_str().unwrap_or_default().to_string();
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        // the API's listener on the Mac is set up when the guest
                        // reports its ports, normally well before the node is ready
                        let mut port = None;
                        for _ in 0..100 {
                            port = shared.status.lock().unwrap().k8s_api_port;
                            if port.is_some() {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        let yaml = k8s::with_api_port(&yaml, port.unwrap_or(k8s::API_PORT));
                        let note = k8s::install_kubeconfig(&yaml).unwrap_or_else(|e| format!("kubeconfig: {e}"));
                        log::info!("kubernetes: {note}");
                        shared.status.lock().unwrap().k8s_note = Some(note);
                    });
                }
            }
            Some("binds") => {
                // Mac folders bind-mounted into running containers
                let paths = msg["paths"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_owned)).collect();
                if let Some(w) = WATCHER.get() {
                    w.set(paths);
                }
            }
            Some("ports") => {
                let mut set = BTreeSet::new();
                for p in msg["ports"].as_array().into_iter().flatten() {
                    if let (Some(ip), Some(port), Some(ty)) = (p[0].as_str(), p[1].as_u64(), p[2].as_str()) {
                        set.insert((ip.to_string(), port as u16, ty.to_string()));
                    }
                }
                shared.status.lock().unwrap().ports = set;
                shared.ports_kq.trigger(1);
            }
            Some("stats") => {
                shared.status.lock().unwrap().guest_stats = Some(msg.clone());
                for w in shared.stats_waiters.lock().unwrap().drain(..) {
                    let _ = w.send(msg.clone());
                }
            }
            _ => {}
        }
    }
    *shared.control.lock().unwrap() = None;
}

/// Fetch k3s if needed, then have the guest start it.
fn k8s_on(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        {
            let mut st = shared.status.lock().unwrap();
            if matches!(st.k8s.as_str(), "starting" | "running" | "downloading") {
                return;
            }
            st.k8s = if k8s::cached() { "starting" } else { "downloading" }.into();
            st.k8s_error = None;
            // `cove k8s on` waits for this note; one from an earlier run
            // would let it return before the new kubeconfig is written
            st.k8s_note = None;
        }
        match k8s::binary() {
            Ok(_) if !k8s::wanted() => shared.status.lock().unwrap().k8s = "off".into(),
            Ok(bin) => {
                if !shared.send(json!({"t": "k8s", "on": true, "bin": bin.to_string_lossy()})) {
                    shared.status.lock().unwrap().k8s = "off".into();
                }
            }
            Err(e) => {
                log::warn!("kubernetes: {e}");
                let mut st = shared.status.lock().unwrap();
                st.k8s = "error".into();
                st.k8s_error = Some(e);
            }
        }
    });
}

/// Keeps host listeners in sync with the guest's published ports.
fn port_forwarder(shared: Arc<Shared>, vsock: VsockHandle) {
    let kq = shared.ports_kq.clone();
    let mut active: HashMap<(String, u16, String), Vec<TcpListener>> = HashMap::new();
    let mut udp_active: HashMap<(String, u16, String), Vec<relay::UdpForward>> = HashMap::new();
    const UDP_TAG: usize = 1 << 41;
    let mut evs = [empty_event(); 32];
    let mut last = BTreeSet::new();
    loop {
        let want = shared.status.lock().unwrap().ports.clone();
        if want != last {
            active.retain(|k, ls| {
                let keep = want.contains(k);
                if !keep {
                    for l in ls.iter() {
                        kq.delete_fd(l.as_raw_fd());
                    }
                    if k.0 == "127.0.0.1" && k.1 == k8s::API_PORT {
                        shared.status.lock().unwrap().k8s_api_port = None;
                    }
                    log::info!("port forward removed: {}:{}", k.0, k.1);
                }
                keep
            });
            udp_active.retain(|k, fs| {
                let keep = want.contains(k);
                if !keep {
                    for f in fs.iter() {
                        kq.delete_fd(f.fd());
                    }
                    log::info!("port forward removed: {}:{}/udp", k.0, k.1);
                }
                keep
            });
            for k in want.iter() {
                let binds: Vec<String> = if k.0 == "127.0.0.1" {
                    vec![format!("127.0.0.1:{}", k.1), format!("[::1]:{}", k.1)]
                } else {
                    vec![format!("0.0.0.0:{}", k.1), format!("[::]:{}", k.1)]
                };
                if k.2 == "udp" && !udp_active.contains_key(k) {
                    let fs: Vec<relay::UdpForward> = binds
                        .iter()
                        .filter_map(|b| relay::UdpForward::bind(b, k.1).map_err(|e| log::warn!("port forward {b}/udp: {e}")).ok())
                        .collect();
                    for f in &fs {
                        let _ = kq.add_read(f.fd(), f.fd() as usize | UDP_TAG);
                    }
                    log::info!("port forward added: {}:{}/udp ({} sockets)", k.0, k.1, fs.len());
                    udp_active.insert(k.clone(), fs);
                }
                if active.contains_key(k) || k.2 != "tcp" {
                    continue;
                }
                let is_api = k.0 == "127.0.0.1" && k.1 == k8s::API_PORT;
                let ls = if is_api {
                    // something else (another Kubernetes, often) may hold 6443;
                    // then use a free port and put it in the kubeconfig
                    let (port, ls) = bind_api_port(k8s::API_PORT);
                    shared.status.lock().unwrap().k8s_api_port = Some(port);
                    if port != k8s::API_PORT {
                        log::info!("port {} is in use; the Kubernetes API is on 127.0.0.1:{port}", k8s::API_PORT);
                    }
                    ls
                } else {
                    binds.iter().filter_map(|b| bind_listener(b)).collect()
                };
                for l in &ls {
                    let _ = kq.add_read(l.as_raw_fd(), l.as_raw_fd() as usize | (1 << 40));
                }
                log::info!("port forward added: {}:{} ({} listeners)", k.0, k.1, ls.len());
                active.insert(k.clone(), ls);
            }
            last = want;
        }
        let n = kq.wait(&mut evs, None).unwrap_or(0);
        for ev in &evs[..n] {
            let ud = ev.udata as usize;
            if ud & UDP_TAG != 0 {
                let fd = (ud & !UDP_TAG) as i32;
                for f in udp_active.values_mut().flatten().filter(|f| f.fd() == fd) {
                    f.on_readable(&|s, header| vsock.connect_to_guest(GUEST_PORT_FORWARD, s, header));
                }
                continue;
            }
            if ud & (1 << 40) == 0 {
                continue;
            }
            let fd = (ud & !(1 << 40)) as i32;
            for (k, ls) in active.iter() {
                for l in ls.iter().filter(|l| l.as_raw_fd() == fd) {
                    while let Ok((s, _)) = l.accept() {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_nodelay(true);
                        vsock.connect_to_guest(GUEST_PORT_FORWARD, s.into(), format!("tcp 127.0.0.1:{}\n", k.1).into_bytes());
                    }
                }
            }
        }
    }
}

fn bind_listener(addr: &str) -> Option<TcpListener> {
    match TcpListener::bind(addr) {
        Ok(l) => {
            let _ = l.set_nonblocking(true);
            Some(l)
        }
        Err(e) => {
            log::warn!("port forward {addr}: {e}");
            None
        }
    }
}

/// Listeners on 127.0.0.1 and ::1 for the Kubernetes API: `want` if both
/// are free, otherwise the first port from 16443 that is.
fn bind_api_port(want: u16) -> (u16, Vec<TcpListener>) {
    for port in std::iter::once(want).chain(16443..16543) {
        let Ok(v4) = TcpListener::bind(("127.0.0.1", port)) else { continue };
        let v6 = TcpListener::bind(("::1", port));
        if let Err(e) = &v6 {
            // no IPv6 loopback at all is fine; a taken one is not
            if e.kind() == io::ErrorKind::AddrInUse {
                continue;
            }
        }
        let ls: Vec<TcpListener> = std::iter::once(v4).chain(v6.ok()).collect();
        for l in &ls {
            let _ = l.set_nonblocking(true);
        }
        return (port, ls);
    }
    log::warn!("no free port for the Kubernetes API");
    (want, Vec::new())
}

fn exec_sock_listener(vsock: VsockHandle) -> io::Result<()> {
    let p = paths::run_dir().join("exec.sock");
    let _ = std::fs::remove_file(&p);
    let l = UnixListener::bind(&p)?;
    std::thread::Builder::new().name("exec.sock".into()).spawn(move || {
        for s in l.incoming().flatten() {
            vsock.connect_to_guest(2377, s.into(), Vec::new());
        }
    })?;
    Ok(())
}

fn docker_sock_listener(vsock: VsockHandle) -> io::Result<()> {
    let p = paths::docker_sock();
    let _ = std::fs::remove_file(&p);
    let l = UnixListener::bind(&p)?;
    std::thread::Builder::new().name("docker.sock".into()).spawn(move || {
        for s in l.incoming().flatten() {
            vsock.connect_to_guest(GUEST_PORT_DOCKER, s.into(), Vec::new());
        }
    })?;
    Ok(())
}

/// virtio-fs caches host fds and every forwarded connection is an fd: lift
/// the default 256-fd soft limit.
fn raise_nofile() {
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) };
    rl.rlim_cur = rl.rlim_max.min(10240); // OPEN_MAX
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rl) };
}

/// Raw task_vm_info ledger fields (debugging memory accounting).
pub fn vm_ledger() -> Value {
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: u32, info: *mut u8, count: *mut u32) -> i32;
    }
    let mut d = [0u8; 512];
    let mut count: u32 = 128;
    unsafe { task_info(mach_task_self(), 22, d.as_mut_ptr(), &mut count) };
    let f = |o: usize| u64::from_ne_bytes(d[o..o + 8].try_into().unwrap()) >> 20;
    json!({
        "resident_mib": f(16), "device_mib": f(32), "internal_mib": f(48), "external_mib": f(64),
        "reusable_mib": f(80), "compressed_mib": f(120), "phys_footprint_mib": f(144),
        "purgeable_nonvolatile_mib": f(176),
        "tag_network_mib": f(208), "tag_media_mib": f(240), "tag_graphics_mib": f(272), "tag_neural_mib": f(304),
        "count": count,
    })
}

/// phys_footprint and the part of it macOS holds compressed.
fn footprint_and_compressed() -> (u64, u64) {
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: u32, info: *mut u8, count: *mut u32) -> i32;
    }
    let mut d = [0u8; 512];
    let mut count: u32 = 128;
    unsafe { task_info(mach_task_self(), 22, d.as_mut_ptr(), &mut count) };
    let f = |o: usize| u64::from_ne_bytes(d[o..o + 8].try_into().unwrap());
    (f(144), f(120))
}

/// Process-wide resource usage for `cove status`.
pub fn self_usage() -> (u64, f64) {
    #[repr(C)]
    struct TaskVmInfo {
        data: [u8; 512],
    }
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: u32, info: *mut u8, count: *mut u32) -> i32;
    }
    let mut info = TaskVmInfo { data: [0; 512] };
    let mut count: u32 = 128;
    unsafe { task_info(mach_task_self(), 22, info.data.as_mut_ptr(), &mut count) };
    let footprint = u64::from_ne_bytes(info.data[144..152].try_into().unwrap());
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let cpu = ru.ru_utime.tv_sec as f64 + ru.ru_utime.tv_usec as f64 / 1e6 + ru.ru_stime.tv_sec as f64 + ru.ru_stime.tv_usec as f64 / 1e6;
    (footprint, cpu)
}

fn control_socket(shared: Arc<Shared>, stop: Arc<AtomicBool>) -> io::Result<()> {
    let p = paths::control_sock();
    let _ = std::fs::remove_file(&p);
    let l = UnixListener::bind(&p)?;
    std::thread::Builder::new().name("cove.sock".into()).spawn(move || {
        for s in l.incoming().flatten() {
            let shared = shared.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut w = s.try_clone().unwrap();
                let mut line = String::new();
                if BufReader::new(s).read_line(&mut line).is_err() {
                    return;
                }
                let reply = match line.trim() {
                    "ledger" => {
                        let mut v = vm_ledger();
                        if let Some(m) = shared.mem.lock().unwrap().as_ref() {
                            v["guest_resident_mib"] = json!(m.resident_bytes() >> 20);
                        }
                        {
                            use std::sync::atomic::Ordering::Relaxed;
                            use vmm::virtio::blk;
                            v["disk_flushes"] = json!(blk::FLUSHES.load(Relaxed));
                            v["disk_flush_ms"] = json!(blk::FLUSH_NS.load(Relaxed) / 1_000_000);
                            use vmm::virtio::fs;
                            v["fs_wakeups"] = json!(fs::FS_WAKEUPS.load(Relaxed));
                            v["fs_batches"] = json!(fs::FS_BATCHES.load(Relaxed));
                            v["fs_poll_hits"] = json!(fs::FS_POLL_HITS.load(Relaxed));
                        }
                        if let Some(f) = shared.fs.lock().unwrap().as_ref() {
                            v["fs_ops"] = json!(f.op_histogram().into_iter().collect::<std::collections::BTreeMap<_, _>>());
                            v["fs_op_us"] = json!(f.op_micros().into_iter().collect::<std::collections::BTreeMap<_, _>>());
                        }
                        v
                    }
                    "status" => {
                        let st = shared.status.lock().unwrap();
                        let (fp, cpu) = self_usage();
                        json!({
                            "ready": st.ready,
                            "boot_ms": st.boot_ms,
                            "uptime_s": shared.started.elapsed().as_secs(),
                            "pid": std::process::id(),
                            "footprint_bytes": fp,
                            "cpu_seconds": cpu,
                            "returned_bytes": shared.balloon.reported_bytes.load(Ordering::Relaxed),
                            "guest_resident_bytes": shared.guest_resident(),
                            "ports": st.ports.iter().map(|p| format!("{}:{}/{}", p.0, p.1, p.2)).collect::<Vec<_>>(),
                            "tcp_connections": shared.tcp_conns.load(Ordering::Relaxed),
                            "guest_ram_bytes": shared.mem.lock().unwrap().as_ref().map(|m| m.size()),
                            "fast_disk": shared.fast_disk,
                            "k8s": if st.k8s.is_empty() { "off" } else { st.k8s.as_str() },
                            "k8s_error": st.k8s_error,
                            "k8s_note": st.k8s_note,
                            "k8s_wanted": k8s::wanted(),
                            "kubeconfig": k8s::kubeconfig_path(),
                        })
                    }
                    "stats" => {
                        let (tx, rx) = std::sync::mpsc::channel();
                        shared.stats_waiters.lock().unwrap().push(tx);
                        shared.send(json!({"t": "stats"}));
                        rx.recv_timeout(Duration::from_secs(3)).unwrap_or(json!({"error": "timeout"}))
                    }
                    "reclaim" => json!({"ok": shared.send(json!({"t": "reclaim"}))}),
                    "k8s on" => {
                        k8s::set_wanted(true);
                        if shared.status.lock().unwrap().ready {
                            k8s_on(shared.clone());
                        }
                        json!({"ok": true})
                    }
                    "k8s off" => {
                        k8s::set_wanted(false);
                        json!({"ok": shared.send(json!({"t": "k8s", "on": false}))})
                    }
                    "stop" => {
                        stop.store(true, Ordering::SeqCst);
                        json!({"ok": shared.send(json!({"t": "shutdown"}))})
                    }
                    other => json!({"error": format!("unknown command {other}")}),
                };
                let _ = writeln!(w, "{reply}");
            });
        }
    })?;
    Ok(())
}

/// Resync the guest clock after the Mac sleeps (mach_absolute_time pauses
/// during sleep, so the guest clock falls behind).
fn clock_watch(shared: Arc<Shared>) {
    let sleep_offset = || unsafe { hvf::mach_continuous_time() - hvf::mach_absolute_time() };
    let mut last = sleep_offset();
    let mut tick = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(30));
        tick += 1;
        let now = sleep_offset();
        if now.abs_diff(last) > hvf::timebase_hz() {
            log::info!("host woke from sleep; resyncing guest clock");
            shared.send(json!({"t": "time", "unix_ns": unix_ns()}));
        } else if tick % 4 == 0 {
            // every 2 minutes: the guest slews toward the Mac's NTP-disciplined clock
            shared.send(json!({"t": "time", "unix_ns": unix_ns()}));
        }
        last = now;
    }
}

fn ensure_disk(path: &Path, gb: u64) -> io::Result<()> {
    let f = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)?;
    let want = gb << 30;
    if f.metadata()?.len() < want {
        f.set_len(want)?; // sparse on APFS
    }
    Ok(())
}

pub fn run(opts: Options, foreground: bool) -> io::Result<()> {
    raise_nofile();
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    std::fs::create_dir_all(paths::run_dir())?;
    std::fs::create_dir_all(paths::log_dir())?;
    std::fs::write(paths::pid_file(), std::process::id().to_string())?;

    let assets = paths::assets();
    let kernel = assets.join("Image");
    let rootfs = assets.join("rootfs.erofs");
    if !kernel.exists() || !rootfs.exists() {
        return Err(io::Error::other(format!("guest assets not found in {} (run `make guest`)", assets.display())));
    }
    ensure_disk(&paths::data_disk(), opts.disk_gb)?;

    let (balloon, balloon_stats) = Balloon::new();
    let shared = Arc::new(Shared {
        started: Instant::now(),
        fast_disk: opts.fast_disk,
        status: Mutex::new(Status::default()),
        control: Mutex::new(None),
        stats_waiters: Mutex::new(Vec::new()),
        balloon: balloon_stats,
        mem: Mutex::new(None),
        fs: Mutex::new(None),
        tcp_conns: AtomicU64::new(0),
        trims: AtomicU64::new(0),
        ports_kq: {
            let kq = Kqueue::new()?;
            kq.add_user(1)?;
            kq
        },
        resident: Mutex::new(None),
    });
    {
        // file events for bind mounts: changed paths go to the agent
        let weak = Arc::downgrade(&shared);
        let _ = WATCHER.set(watch::Watcher::new(move |paths| {
            if let Some(shared) = weak.upgrade() {
                shared.send(json!({"t": "changed", "paths": coarsen(paths)}));
            }
        }));
    }

    let console: Box<dyn Write + Send> = if foreground {
        Box::new(io::stdout())
    } else {
        Box::new(std::fs::File::create(paths::log_dir().join("console.log"))?)
    };
    let cmdline = format!(
        "console=ttyS0 root=/dev/vda rootfstype=erofs ro init=/sbin/cove-agent quiet loglevel=4 \
         panic=-1 cgroup_no_v1=all transparent_hugepage=madvise workqueue.power_efficient=1 \
         page_reporting.page_reporting_order=5{}",
        // COVE_KERNEL_ARGS: test knob, appended as-is (e.g. cove.gogc=50)
        std::env::var("COVE_KERNEL_ARGS").map(|a| format!(" {a}")).unwrap_or_default()
    );
    let mut vm = Vm::new(VmConfig { cpus: opts.cpus, mem_bytes: opts.mem_mb << 20, cmdline }, console)?;
    *shared.mem.lock().unwrap() = Some(vm.memory());
    vm.add_virtio(Box::new(Blk::open(&rootfs, true, "cove-root")?));
    let sync = if opts.fast_disk { vmm::virtio::blk::SyncMode::Fsync } else { vmm::virtio::blk::SyncMode::Barrier };
    if opts.fast_disk {
        log::warn!("--fast-disk: guest disk flushes use fsync(); a sudden power cut can corrupt the data disk");
    }
    vm.add_virtio(Box::new(Blk::open(&paths::data_disk(), false, "cove-data")?.with_sync(sync)));
    let (vsock, handle) = Vsock::new(GUEST_CID, Arc::new(Backend { shared: shared.clone() }));
    vm.add_virtio(Box::new(vsock));
    if std::env::var_os("COVE_NO_BALLOON").is_none() {
        vm.add_virtio(Box::new(balloon));
    }
    vm.add_virtio(Box::new(Rng::default()));
    let share = Arc::new(FsShare::new("/", &["Users", "Volumes", "private"])?);
    *shared.fs.lock().unwrap() = Some(share.clone());
    vm.add_virtio(Box::new(Fs::new("mac", share, 4)));

    let stop = Arc::new(AtomicBool::new(false));
    docker_sock_listener(handle.clone())?;
    exec_sock_listener(handle.clone())?;
    control_socket(shared.clone(), stop.clone())?;
    {
        let (s, h) = (shared.clone(), handle.clone());
        std::thread::Builder::new().name("ports".into()).spawn(move || port_forwarder(s, h))?;
    }
    {
        let s = shared.clone();
        std::thread::Builder::new().name("clock".into()).spawn(move || clock_watch(s))?;
    }
    // Ctrl-C / SIGTERM: graceful guest shutdown, then a hard stop.
    {
        let shared = shared.clone();
        let state = vm.state();
        std::thread::spawn(move || {
            let mut set: libc::sigset_t = 0;
            unsafe {
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGINT);
                libc::sigaddset(&mut set, libc::SIGTERM);
                let mut sig = 0;
                libc::sigwait(&set, &mut sig);
            }
            log::info!("stopping");
            shared.send(json!({"t": "shutdown"}));
            std::thread::sleep(Duration::from_secs(20));
            state.request_exit(vmm::ExitKind::PowerOff);
        });
        let mut set: libc::sigset_t = 0;
        unsafe {
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGINT);
            libc::sigaddset(&mut set, libc::SIGTERM);
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
    }

    log::info!(
        "starting VM: {} vCPUs, {} MiB RAM, assets {}",
        opts.cpus,
        opts.mem_mb,
        assets.display()
    );
    // Guest pages touched by both the guest and virtio DMA are charged twice
    // to our footprint; drop the host-side half when it's worth it.
    {
        let trimmer = vm.trimmer();
        let m = vm.memory();
        let stats = shared.clone();
        // COVE_TRIM_SECS: test knob (e.g. 1 = stress the trim path)
        let every: u64 = std::env::var("COVE_TRIM_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
        let threshold: u64 = if every < 30 { 0 } else { 96 << 20 };
        std::thread::Builder::new().name("trim".into()).spawn(move || {
            let mut wait = every;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                // Buffers that grew during a burst (virtio-fs, vsock) stay in
                // malloc's free lists and go cold; hand those pages back.
                unsafe extern "C" {
                    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
                }
                let relieved = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
                if relieved > 0 {
                    log::debug!("malloc pressure relief: {} KiB", relieved >> 10);
                }
                let (before, compressed) = footprint_and_compressed();
                // pages macOS compressed are charged but not resident: not ours to trim
                if before < m.resident_bytes() + compressed + threshold {
                    wait = every;
                    continue;
                }
                let t = Instant::now();
                let ok = trimmer.trim();
                let after = footprint_and_compressed().0;
                stats.trims.fetch_add(1, Ordering::Relaxed);
                log::debug!("trim ok={ok} {} -> {} MiB in {:?}", before >> 20, after >> 20, t.elapsed());
                // nothing recovered: back off (up to 10 min) instead of retrying
                wait = if before.saturating_sub(after) < (16 << 20) && threshold > 0 { (wait * 2).min(600) } else { every };
            }
        })?;
    }
    if std::env::var_os("COVE_TRACE_MEM").is_some() {
        let m = vm.memory();
        std::thread::spawn(move || {
            let t = Instant::now();
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                log::info!("mem @{:>4}ms: footprint {} MiB, guest resident {} MiB", t.elapsed().as_millis(), self_usage().0 >> 20, m.resident_bytes() >> 20);
            }
        });
    }
    let exit = vm.run(&kernel)?;
    log::info!("VM exited: {exit:?}");
    let _ = std::fs::remove_file(paths::docker_sock());
    let _ = std::fs::remove_file(paths::control_sock());
    let _ = std::fs::remove_file(paths::pid_file());
    let _ = stop;
    Ok(())
}
