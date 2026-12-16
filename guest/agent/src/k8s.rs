//! Opt-in Kubernetes: k3s running on Cove's own dockerd (`--docker`), so pods
//! can use images from `docker build` without a registry. Nothing runs until
//! the host asks; "off" stops k3s and removes everything it left in Docker
//! and in the firewall, keeping the cluster's data for the next "on".

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};

use crate::docker::{self, Port};
use crate::sys::{self, log};

const DIR: &str = "/var/lib/cove/k3s";
const BIN: &str = "/var/lib/cove/k3s/k3s";
const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
const LOG: &str = "/var/log/k3s.log";
pub const API_PORT: u16 = 6443;
const PATH: &str = "/var/lib/rancher/k3s/data/current/bin:/var/lib/rancher/k3s/data/current/bin/aux:\
/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

static PID: AtomicI32 = AtomicI32::new(0);
static WATCH_PID: AtomicI32 = AtomicI32::new(0);
static WANTED: AtomicBool = AtomicBool::new(false);
/// bumped on every on/off, so stale background threads stop
static GEN: AtomicU32 = AtomicU32::new(0);
static LOCK: Mutex<()> = Mutex::new(());
/// ports to forward from the Mac while Kubernetes runs
pub static PORTS: Mutex<BTreeSet<Port>> = Mutex::new(BTreeSet::new());

fn report(state: &str, extra: serde_json::Value) {
    let mut m = serde_json::json!({"t": "k8s", "state": state});
    if let (Some(o), Some(e)) = (m.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    crate::report(m);
}

fn kubectl(args: &[&str]) -> Option<String> {
    let mut a = vec!["kubectl"];
    a.extend_from_slice(args);
    sys::output(BIN, &a)
}

/// Turn Kubernetes on. `src` is the k3s binary the Mac downloaded and
/// verified, seen through the shared /Users mount.
pub fn on(src: String) {
    let _g = LOCK.lock().unwrap();
    WANTED.store(true, SeqCst);
    if PID.load(SeqCst) > 0 {
        return;
    }
    report("starting", serde_json::json!({}));
    if let Err(e) = install(&src) {
        WANTED.store(false, SeqCst);
        return report("error", serde_json::json!({"error": format!("installing k3s: {e}")}));
    }
    persist_etc();
    crate::net::apply_rules(true);
    let generation = GEN.fetch_add(1, SeqCst) + 1;
    spawn();
    std::thread::spawn(move || wait_ready(generation));
}

/// Copy the binary to the data disk unless the same one is already there.
fn install(src: &str) -> std::io::Result<()> {
    let stamp = format!("{DIR}/source");
    let size = std::fs::metadata(src)?.len();
    let want = format!("{src} {size}");
    if std::fs::read_to_string(&stamp).ok().as_deref() == Some(want.as_str()) && std::path::Path::new(BIN).exists() {
        return Ok(());
    }
    std::fs::create_dir_all(DIR)?;
    let tmp = format!("{BIN}.tmp");
    std::fs::copy(src, &tmp)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, BIN)?;
    std::fs::write(stamp, want)
}

/// /etc is in RAM in Cove's guest. k3s keeps its node password and
/// kubeconfig in /etc/rancher; a new password each boot no longer matches
/// the one the cluster stored, so keep the folder on the data disk.
fn persist_etc() {
    let keep = format!("{DIR}/etc-rancher");
    let _ = std::fs::create_dir_all(&keep);
    let link = std::path::Path::new("/etc/rancher");
    if link.is_symlink() {
        return;
    }
    let _ = std::fs::remove_dir_all(link);
    if let Err(e) = std::os::unix::fs::symlink(&keep, link) {
        log(&format!("/etc/rancher: {e}"));
    }
}

fn spawn() {
    let _ = std::fs::rename(LOG, format!("{LOG}.1"));
    let Ok(log_file) = std::fs::File::create(LOG) else { return };
    let child = Command::new(BIN)
        .args([
            "server",
            "--docker",
            "--node-name", "cove",
            "--disable", "traefik",
            "--disable", "metrics-server",
            "--write-kubeconfig-mode", "644",
            // Pods share Docker's image store with the user. Disk-based
            // eviction and image GC would delete the user's own images, so
            // only memory pressure may evict, and image GC never runs.
            "--kubelet-arg", "eviction-hard=memory.available<100Mi",
            "--kubelet-arg", "image-gc-high-threshold=100",
            "--kubelet-arg", "image-gc-low-threshold=99",
        ])
        .env("PATH", PATH)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone().unwrap())
        .stderr(log_file)
        .spawn();
    match child {
        Ok(c) => PID.store(c.id() as i32, SeqCst),
        Err(e) => report("error", serde_json::json!({"error": format!("starting k3s: {e}")})),
    }
}

/// UTC now, in the format Kubernetes uses for times (compares as text)
fn now_utc() -> String {
    sys::output("/bin/date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_default().trim().to_string()
}

fn wait_ready(generation: u32) {
    let start = Instant::now();
    // A node keeps its last Ready status across restarts: require a
    // heartbeat from this run.
    let since = now_utc();
    let ready = r#"jsonpath={.items[0].status.conditions[?(@.type=="Ready")].status} {.items[0].status.conditions[?(@.type=="Ready")].lastHeartbeatTime}"#;
    while GEN.load(SeqCst) == generation && start.elapsed() < Duration::from_secs(300) {
        let out = kubectl(&["get", "nodes", "-o", ready]).unwrap_or_default();
        let mut it = out.split_whitespace();
        if it.next() == Some("True") && it.next().is_some_and(|beat| beat >= since.as_str()) {
            let kubeconfig = std::fs::read_to_string(KUBECONFIG).unwrap_or_default();
            log(&format!("kubernetes ready after {:?}", start.elapsed()));
            report("running", serde_json::json!({"kubeconfig": kubeconfig, "ready_ms": start.elapsed().as_millis() as u64}));
            watch_services(generation);
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if GEN.load(SeqCst) == generation {
        report("error", serde_json::json!({"error": format!("k3s not ready after 5 minutes; see {LOG} in the VM")}));
    }
}

/// LoadBalancer services: forward their ports from the Mac, like Docker's
/// published ports. A `kubectl get -w` stream says when to look again.
fn watch_services(generation: u32) {
    while GEN.load(SeqCst) == generation {
        refresh_ports();
        let mut cmd = Command::new(BIN);
        cmd.args(["kubectl", "get", "services", "--all-namespaces", "--watch", "--output", "name"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let _ = sys::owned(&mut cmd, |mut c| {
            WATCH_PID.store(c.id() as i32, SeqCst);
            if let Some(out) = c.stdout.take() {
                for _ in BufReader::new(out).lines() {
                    if GEN.load(SeqCst) != generation {
                        break;
                    }
                    refresh_ports();
                }
            }
            let _ = c.kill();
            c.wait()
        });
        WATCH_PID.store(0, SeqCst);
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn refresh_ports() {
    let mut set = BTreeSet::from([("127.0.0.1".to_string(), API_PORT, "tcp".to_string())]);
    let tmpl = r#"{range .items[?(@.spec.type=="LoadBalancer")]}{range .spec.ports[*]}{.port}/{.protocol}{"\n"}{end}{end}"#;
    let jsonpath = format!("jsonpath={tmpl}");
    for line in kubectl(&["get", "services", "--all-namespaces", "-o", &jsonpath]).unwrap_or_default().lines() {
        if let Some((port, proto)) = line.split_once('/') {
            if let Ok(p) = port.parse::<u16>() {
                set.insert(("0.0.0.0".to_string(), p, proto.to_ascii_lowercase()));
            }
        }
    }
    let changed = {
        let mut g = PORTS.lock().unwrap();
        let changed = *g != set;
        *g = set;
        changed
    };
    if changed {
        crate::publish_ports();
    }
}

/// Turn Kubernetes off and leave Docker and the network as they were.
pub fn off() {
    let _g = LOCK.lock().unwrap();
    WANTED.store(false, SeqCst);
    GEN.fetch_add(1, SeqCst);
    report("stopping", serde_json::json!({}));
    stop_processes(Duration::from_secs(20));
    remove_pod_containers();
    unmount_pod_volumes();
    clean_network();
    PORTS.lock().unwrap().clear();
    crate::publish_ports();
    report("off", serde_json::json!({}));
}

fn stop_processes(grace: Duration) {
    let w = WATCH_PID.load(SeqCst);
    if w > 0 {
        unsafe { libc::kill(w, libc::SIGTERM) };
    }
    let pid = PID.load(SeqCst);
    if pid <= 0 {
        return;
    }
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let start = Instant::now();
    // the reaper clears PID once k3s is gone
    while PID.load(SeqCst) == pid && start.elapsed() < grace {
        std::thread::sleep(Duration::from_millis(50));
    }
    if PID.load(SeqCst) == pid {
        unsafe { libc::kill(pid, libc::SIGKILL) };
        while PID.load(SeqCst) == pid && start.elapsed() < grace + Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Pod containers outlive k3s in Docker; remove them.
fn remove_pod_containers() {
    let filter = "%7B%22label%22%3A%5B%22io.kubernetes.pod.namespace%22%5D%7D";
    let Ok((200, body)) = docker::request("GET", &format!("/containers/json?all=1&filters={filter}")) else { return };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else { return };
    let ids: Vec<&str> = v.as_array().into_iter().flatten().filter_map(|c| c["Id"].as_str()).collect();
    for id in &ids {
        let _ = docker::request("DELETE", &format!("/containers/{id}?force=1"));
    }
    log(&format!("kubernetes off: removed {} pod containers", ids.len()));
}

/// The kubelet mounts each pod's secrets and tokens (tmpfs) and network
/// namespaces; unmount them like k3s-killall.sh, deepest first.
fn unmount_pod_volumes() {
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut points: Vec<&str> = mounts
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|m| m.starts_with("/var/lib/kubelet/") || m.starts_with("/run/k3s/") || m.starts_with("/run/netns/cni-"))
        .collect();
    points.sort_by_key(|m| std::cmp::Reverse(m.len()));
    for m in &points {
        let c = std::ffi::CString::new(m.replace("\\040", " ")).unwrap();
        unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
    }
    if !points.is_empty() {
        log(&format!("kubernetes off: unmounted {} pod mounts", points.len()));
    }
}

/// kube-proxy, flannel and the CNI plugins leave firewall rules and
/// interfaces behind (a hostPort rule would keep grabbing that port).
/// Same cleanup as k3s-killall.sh, keeping Docker's rules.
fn clean_network() {
    for (save, restore) in [("iptables-save", "iptables-restore"), ("ip6tables-save", "ip6tables-restore")] {
        let script = format!("{save} | grep -viE 'KUBE-|CNI-|flannel' | {restore}");
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &script]).env("PATH", PATH).stdin(Stdio::null());
        let _ = sys::owned(&mut c, |mut ch| ch.wait());
    }
    for link in ["cni0", "flannel.1", "flannel-v6.1", "kube-ipvs0"] {
        if std::path::Path::new(&format!("/sys/class/net/{link}")).exists() {
            sys::run("/sbin/ip", &["link", "delete", link]);
        }
    }
    let _ = std::fs::remove_dir_all("/var/lib/cni");
    crate::net::apply_rules(false);
}

/// Called by PID 1's reaper. Returns true if `pid` was k3s.
pub fn reaped(pid: i32, status: i32) -> bool {
    if pid != PID.load(SeqCst) || pid <= 0 {
        return false;
    }
    PID.store(0, SeqCst);
    if WANTED.load(SeqCst) && !crate::shutting_down() {
        log(&format!("k3s exited (status {status}); restarting"));
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(2));
            let _g = LOCK.lock().unwrap();
            if WANTED.load(SeqCst) && PID.load(SeqCst) == 0 {
                let generation = GEN.fetch_add(1, SeqCst) + 1;
                spawn();
                std::thread::spawn(move || wait_ready(generation));
            }
        });
    }
    true
}

/// VM shutdown: give k3s a moment to stop before dockerd goes.
pub fn shutdown() {
    WANTED.store(false, SeqCst);
    GEN.fetch_add(1, SeqCst);
    stop_processes(Duration::from_secs(5));
}
