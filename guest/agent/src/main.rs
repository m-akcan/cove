//! cove-agent: PID 1 of the Cove VM.
//!
//! Boot path (target: dockerd answering well under a second after power-on):
//! mounts → writable overlays → data disk → time from host → network →
//! dockerd. Afterwards it supervises dockerd, bridges docker.sock and port
//! forwards over vsock, and gives idle memory back to the host.

mod docker;
mod k8s;
mod net;
mod sys;
mod tun;

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sys::log;

const HOST_PORT_CONTROL: u32 = 1;
const MS_NOSUID: libc::c_ulong = libc::MS_NOSUID;
const MS_NODEV: libc::c_ulong = libc::MS_NODEV;
const MS_NOEXEC: libc::c_ulong = libc::MS_NOEXEC;

type Control = Arc<Mutex<Option<File>>>;

static CTRL: std::sync::OnceLock<Control> = std::sync::OnceLock::new();
/// Docker's published ports (Kubernetes' are in k8s::PORTS)
static DOCKER_PORTS: Mutex<std::collections::BTreeSet<docker::Port>> = Mutex::new(std::collections::BTreeSet::new());

/// Send a message to the host from anywhere in the agent.
pub fn report(msg: serde_json::Value) {
    if let Some(c) = CTRL.get() {
        send(c, &msg);
    }
}

/// Tell the host every port to forward: Docker's plus Kubernetes'.
pub fn publish_ports() {
    let mut all = DOCKER_PORTS.lock().unwrap().clone();
    all.extend(k8s::PORTS.lock().unwrap().iter().cloned());
    let list: Vec<_> = all.iter().map(|(ip, p, ty)| serde_json::json!([ip, p, ty])).collect();
    report(serde_json::json!({"t": "ports", "ports": list}));
}

pub fn shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst)
}

fn send(ctrl: &Control, msg: &serde_json::Value) {
    let mut g = ctrl.lock().unwrap();
    if let Some(f) = g.as_mut() {
        let mut s = msg.to_string();
        s.push('\n');
        if f.write_all(s.as_bytes()).is_err() {
            *g = None;
        }
    }
}

fn mount_basics() {
    let _ = sys::mount("proc", "/proc", "proc", MS_NOSUID | MS_NODEV | MS_NOEXEC, "");
    let _ = sys::mount("sysfs", "/sys", "sysfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, "");
    let _ = sys::mount("devtmpfs", "/dev", "devtmpfs", MS_NOSUID, "mode=0755");
    let _ = sys::mount("devpts", "/dev/pts", "devpts", MS_NOSUID | MS_NOEXEC, "newinstance,ptmxmode=0666,mode=620,gid=5");
    let _ = sys::mount("tmpfs", "/dev/shm", "tmpfs", MS_NOSUID | MS_NODEV, "mode=1777");
    let _ = sys::mount("tmpfs", "/run", "tmpfs", MS_NOSUID | MS_NODEV, "mode=0755");
    let _ = sys::mount("tmpfs", "/tmp", "tmpfs", MS_NOSUID | MS_NODEV, "mode=1777");
    let _ = sys::mount("cgroup2", "/sys/fs/cgroup", "cgroup2", MS_NOSUID | MS_NODEV | MS_NOEXEC, "nsdelegate,memory_recursiveprot");
    for (l, t) in [("/proc/self/fd", "/dev/fd"), ("/proc/self/fd/0", "/dev/stdin"), ("/proc/self/fd/1", "/dev/stdout"), ("/proc/self/fd/2", "/dev/stderr")] {
        let _ = std::os::unix::fs::symlink(l, t);
    }
    // writable /etc on top of the read-only EROFS root
    let _ = std::fs::create_dir_all("/run/ov/etc/upper");
    let _ = std::fs::create_dir_all("/run/ov/etc/work");
    if let Err(e) = sys::mount("overlay", "/etc", "overlay", 0, "lowerdir=/etc,upperdir=/run/ov/etc/upper,workdir=/run/ov/etc/work") {
        log(&format!("/etc overlay: {e}"));
    }
    let _ = sys::mount("tmpfs", "/root", "tmpfs", 0, "mode=0700");
    let _ = sys::mount("tmpfs", "/mnt", "tmpfs", 0, "mode=0755");
    let _ = sys::mount("tmpfs", "/opt", "tmpfs", 0, "mode=0755");
}

fn has_ext4(dev: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = File::open(dev) else { return false };
    let mut m = [0u8; 2];
    f.seek(SeekFrom::Start(1080)).is_ok() && f.read_exact(&mut m).is_ok() && m == [0x53, 0xef]
}

fn mount_data() {
    let dev = "/dev/vdb";
    if !std::path::Path::new(dev).exists() {
        log("no data disk; using tmpfs for /var");
        let _ = sys::mount("tmpfs", "/var", "tmpfs", 0, "mode=0755");
    } else {
        if !has_ext4(dev) {
            log("formatting data disk");
            sys::run("/sbin/mkfs.ext4", &["-q", "-F", "-L", "cove-data", "-O", "fast_commit", "-J", "size=128", "-m", "0", "-E", "lazy_itable_init=1,lazy_journal_init=1,nodiscard", dev]);
        }
        if let Err(e) = sys::mount(dev, "/var", "ext4", libc::MS_NOATIME, "commit=30") {
            log(&format!("mount data disk: {e}"));
        }
    }
    // macOS file sharing (virtio-fs): same paths as on the Mac so bind mounts just work
    match sys::mount("mac", "/mnt/mac", "virtiofs", MS_NODEV, "") {
        Ok(()) => {
            for d in ["Users", "Volumes", "private"] {
                if let Err(e) = sys::mount(&format!("/mnt/mac/{d}"), &format!("/{d}"), "", libc::MS_BIND | libc::MS_REC, "") {
                    log(&format!("bind /{d}: {e}"));
                }
            }
        }
        Err(e) => log(&format!("virtiofs: {e}")),
    }
    for d in ["/var/lib/docker", "/var/log", "/var/tmp", "/var/lib/containerd", "/var/cache"] {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::remove_dir("/var/run");
    let _ = std::os::unix::fs::symlink("/run", "/var/run");
}

/// mtime that tells the Mac's file server "changed on the Mac, don't
/// apply" (vmm::virtio::fs::NUDGE_MTIME).
const NUDGE_MTIME: (i64, i64) = (1, 777_777_777);

/// `path` changed on the Mac. Drop its cached pages, so the next read gets
/// the new contents, then set the nudge mtime: the Mac's file server ignores
/// it and answers with the file's real attributes, and the kernel raises
/// IN_MODIFY for every inotify watch on the file.
///
/// After an atomic save (write a temp file, rename it over the original) or
/// a new file, the guest may still have the old entry, or "no such file",
/// cached for a second. Listing the folder makes the FUSE driver replace
/// stale entries, so on ENOENT the folder is read once and the nudge tried
/// again. A path that is really gone nudges its folder instead.
fn nudge(path: &str) {
    let shared = ["/Users/", "/Volumes/", "/private/"];
    if !shared.iter().any(|s| path.starts_with(s)) {
        return;
    }
    if try_nudge(path).is_ok() {
        return;
    }
    let Some((dir, _)) = path.rsplit_once('/') else { return };
    if dir.is_empty() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        entries.for_each(drop);
    }
    if try_nudge(path).is_err() {
        let _ = try_nudge(dir);
    }
}

/// Err when `path` doesn't exist (as far as the guest knows).
fn try_nudge(path: &str) -> Result<(), ()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let md = std::fs::symlink_metadata(path).map_err(|_| ())?;
    if md.file_type().is_file() {
        if let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path) {
            unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        }
    } else if !md.is_dir() {
        return Ok(()); // symlinks, sockets, fifos: nothing to tell
    }
    let c = std::ffi::CString::new(path).map_err(|_| ())?;
    let ts = [
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
        libc::timespec { tv_sec: NUDGE_MTIME.0, tv_nsec: NUDGE_MTIME.1 },
    ];
    let r = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), ts.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    if r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
        return Err(()); // the guest's entry was stale: the file was replaced or removed
    }
    Ok(())
}

/// Run x86-64 (amd64) programs through qemu user-mode emulation. Rosetta for
/// Linux only works inside Virtualization.framework VMs, so this is the
/// fallback: correct for most programs, several times slower than native.
/// F opens the static emulator now, so containers don't need their own copy;
/// P keeps argv[0] (busybox-style multi-call binaries need it); C runs
/// setuid programs with their own credentials.
fn register_x86_64() {
    const QEMU: &str = "/usr/bin/qemu-x86_64";
    if !std::path::Path::new(QEMU).exists() {
        return;
    }
    if let Err(e) = sys::mount("binfmt_misc", "/proc/sys/fs/binfmt_misc", "binfmt_misc", MS_NOSUID | MS_NODEV | MS_NOEXEC, "") {
        return log(&format!("binfmt_misc: {e}"));
    }
    let magic = r"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00";
    let mask = r"\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff";
    let rule = format!(":qemu-x86_64:M::{magic}:{mask}:{QEMU}:POCF");
    if std::fs::write("/proc/sys/fs/binfmt_misc/register", rule).is_err() {
        log("binfmt_misc: registering qemu-x86_64 failed");
    }
}

fn tune() {
    for (k, v) in [
        ("/proc/sys/net/ipv4/ip_forward", "1"),
        ("/proc/sys/net/ipv4/conf/all/route_localnet", "1"),
        ("/proc/sys/net/core/somaxconn", "4096"),
        ("/proc/sys/fs/inotify/max_user_watches", "1048576"),
        ("/proc/sys/fs/inotify/max_user_instances", "8192"),
        ("/proc/sys/vm/max_map_count", "262144"),
        ("/proc/sys/vm/compaction_proactiveness", "0"),
        ("/proc/sys/vm/swappiness", "100"),
        ("/proc/sys/vm/page-cluster", "0"),
        ("/proc/sys/kernel/printk", "4 4 1 7"),
        ("/sys/kernel/mm/transparent_hugepage/enabled", "madvise"),
        ("/sys/kernel/mm/lru_gen/enabled", "y"),
        // idle: fewer per-CPU housekeeping wakeups
        ("/proc/sys/vm/stat_interval", "10"),
        ("/proc/sys/vm/dirty_writeback_centisecs", "1500"),
    ] {
        sys::write_file(k, v);
    }
    sys::write_file("/proc/sys/kernel/hostname", "cove");
    sys::write_file("/etc/hostname", "cove\n");
    sys::write_file("/etc/hosts", "127.0.0.1 localhost cove\n::1 localhost\n");
    // compressed swap in RAM: cold anonymous pages shrink ~3x instead of
    // pinning host memory
    let mem = sys::meminfo().get("MemTotal").copied().unwrap_or(0);
    if mem > 0 && std::path::Path::new("/sys/block/zram0").exists() {
        sys::write_file("/sys/block/zram0/comp_algorithm", "zstd");
        sys::write_file("/sys/block/zram0/disksize", &(mem / 2).to_string());
        if sys::run("/sbin/mkswap", &["/dev/zram0"]) {
            let p = std::ffi::CString::new("/dev/zram0").unwrap();
            unsafe { libc::swapon(p.as_ptr(), 0) };
        }
    }
}

/// Follow the host's clock. The guest counter runs off the same crystal as
/// the Mac, but macOS also applies NTP corrections, so the two drift apart
/// by up to a few hundred ppm. Small offsets are slewed (the BSD adjtime(2)
/// way: the clock runs up to 0.05% fast or slow until it catches up, never
/// backwards); large ones (boot, host sleep) are stepped.
fn set_time(unix_ns: u64) {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) };
    let guest_ns = now.tv_sec as i128 * 1_000_000_000 + now.tv_nsec as i128;
    let offset_us = ((unix_ns as i128 - guest_ns) / 1000) as i64;
    if offset_us.abs() < 500_000 {
        // ADJ_OFFSET_SINGLESHOT: the kernel slews at most 500 us per second
        let mut tx: libc::timex = unsafe { std::mem::zeroed() };
        tx.modes = 0x8001;
        tx.offset = offset_us as _;
        if unsafe { libc::adjtimex(&mut tx) } >= 0 {
            return;
        }
    }
    let ts = libc::timespec { tv_sec: (unix_ns / 1_000_000_000) as _, tv_nsec: (unix_ns % 1_000_000_000) as _ };
    unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
}

/// Connect the control channel and process host requests.
fn control_loop(ctrl: Control, time_tx: mpsc::Sender<()>, shutdown_tx: mpsc::Sender<()>) {
    let mut first = Some(time_tx);
    loop {
        let f = match sys::vsock_connect(HOST_PORT_CONTROL) {
            Ok(f) => f,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        *ctrl.lock().unwrap() = Some(f.try_clone().unwrap());
        send(&ctrl, &serde_json::json!({"t": "hello", "version": env!("CARGO_PKG_VERSION")}));
        for line in BufReader::new(f).lines() {
            let Ok(line) = line else { break };
            let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            match msg["t"].as_str() {
                Some("time") => {
                    if let Some(ns) = msg["unix_ns"].as_u64() {
                        set_time(ns);
                    }
                    if let Some(tx) = first.take() {
                        let _ = tx.send(());
                    }
                }
                Some("changed") => {
                    let paths: Vec<String> = msg["paths"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_owned)).collect();
                    let _ = std::thread::Builder::new().spawn(move || paths.iter().for_each(|p| nudge(p)));
                }
                Some("shutdown") => {
                    let _ = shutdown_tx.send(());
                }
                Some("k8s") => {
                    if msg["on"].as_bool() == Some(true) {
                        let bin = msg["bin"].as_str().unwrap_or_default().to_string();
                        std::thread::spawn(move || k8s::on(bin));
                    } else {
                        std::thread::spawn(k8s::off);
                    }
                }
                Some("reclaim") => {
                    std::thread::spawn(|| reclaim(true));
                }
                Some("stats") => {
                    let m = sys::meminfo();
                    send(&ctrl, &serde_json::json!({
                        "t": "stats",
                        "mem_total": m.get("MemTotal"), "mem_free": m.get("MemFree"),
                        "mem_available": m.get("MemAvailable"), "cached": m.get("Cached"),
                        "swap_used": m.get("SwapTotal").unwrap_or(&0) - m.get("SwapFree").unwrap_or(&0),
                    }));
                }
                _ => {}
            }
        }
        *ctrl.lock().unwrap() = None;
    }
}

/// Proactively drop cold page cache so free page reporting can return it to
/// macOS. Runs rarely and only when the VM is quiet.
fn reclaim(force: bool) {
    let m = sys::meminfo();
    let inactive = m.get("Inactive(file)").copied().unwrap_or(0);
    let keep = 32 << 20;
    if inactive > keep + (16 << 20) || force {
        let amount = inactive.saturating_sub(if force { 0 } else { keep });
        if amount > 0 {
            sys::write_file("/sys/fs/cgroup/memory.reclaim", &format!("{amount} swappiness=0"));
        }
        sys::write_file("/proc/sys/vm/compact_memory", "1");
    } else if fragmented_free() > 32 << 20 {
        // Free memory left in pieces smaller than the reporting size can't be
        // handed back; compaction joins it into reportable blocks.
        sys::write_file("/proc/sys/vm/compact_memory", "1");
    }
}

/// Free bytes in blocks below the free-page-reporting order (5 = 128 KiB).
fn fragmented_free() -> u64 {
    let Ok(s) = std::fs::read_to_string("/proc/buddyinfo") else { return 0 };
    s.lines()
        .flat_map(|l| l.split_whitespace().skip(4).take(5).enumerate().map(|(o, n)| n.parse::<u64>().unwrap_or(0) * (4096 << o)))
        .sum()
}

fn cpu_idle() -> bool {
    // PSI: "some avg10=0.12 ..." — treat < 1% as idle
    std::fs::read_to_string("/proc/pressure/cpu")
        .ok()
        .and_then(|s| s.split_whitespace().find_map(|w| w.strip_prefix("avg10=").map(|v| v.parse::<f32>().unwrap_or(100.0))))
        .map(|v| v < 1.0)
        .unwrap_or(false)
        && std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f32>().ok()))
            .map(|v| v < 0.3)
            .unwrap_or(false)
}

/// vsock:2377 — run one shell command, stream its combined output back.
fn exec_listener() {
    let l = match sys::VsockListener::bind(2377) {
        Ok(l) => l,
        Err(e) => return log(&format!("exec listener: {e}")),
    };
    while let Ok(mut c) = l.accept() {
        std::thread::spawn(move || {
            let Ok(cmd) = sys::read_line(&mut c, 64 * 1024) else { return };
            use std::os::fd::AsRawFd;
            let out = c.try_clone().unwrap();
            let err = c.try_clone().unwrap();
            let mut sh = std::process::Command::new("/bin/sh");
            sh.args(["-c", &cmd])
                .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
                .stdin(std::process::Stdio::null())
                .stdout(out)
                .stderr(err);
            let status = sys::owned(&mut sh, |mut c| c.wait());
            let code = status.ok().and_then(|s| s.code()).unwrap_or(127);
            let _ = writeln!(c, "\u{1}exit:{code}");
            unsafe { libc::shutdown(c.as_raw_fd(), libc::SHUT_WR) };
        });
    }
}

static DOCKERD_PID: AtomicI32 = AtomicI32::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn shutdown() -> ! {
    log("shutting down");
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    k8s::shutdown();
    let pid = DOCKERD_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let start = Instant::now();
        // the reaper thread collects it; kill(pid, 0) fails once it is gone
        while start.elapsed() < Duration::from_secs(15) && unsafe { libc::kill(pid, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    unsafe {
        libc::kill(-1, libc::SIGTERM);
    }
    std::thread::sleep(Duration::from_millis(300));
    unsafe {
        libc::kill(-1, libc::SIGKILL);
        libc::sync();
    }
    // return unused blocks to the host before powering off
    if let Ok(f) = File::open("/var") {
        #[repr(C)]
        struct FstrimRange {
            start: u64,
            len: u64,
            minlen: u64,
        }
        let mut r = FstrimRange { start: 0, len: u64::MAX, minlen: 0 };
        use std::os::fd::AsRawFd;
        unsafe { libc::ioctl(f.as_raw_fd(), 0xc0185879u32 as _ /* FITRIM */, &mut r) };
    }
    let t = std::ffi::CString::new("/var").unwrap();
    unsafe {
        libc::umount2(t.as_ptr(), 0);
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn start_dockerd() {
    match docker::spawn_dockerd() {
        Ok(c) => DOCKERD_PID.store(c.id() as i32, Ordering::SeqCst),
        Err(e) => log(&format!("dockerd: {e}")),
    }
}

fn main() {
    let t0 = Instant::now();
    if std::process::id() != 1 {
        eprintln!("cove-agent must run as PID 1 inside the Cove VM");
        std::process::exit(1);
    }
    unsafe { libc::setsid() };
    mount_basics();
    // Console: kernel UART
    if let Ok(c) = std::fs::OpenOptions::new().write(true).open("/dev/console") {
        use std::os::fd::AsRawFd;
        unsafe {
            libc::dup2(c.as_raw_fd(), 1);
            libc::dup2(c.as_raw_fd(), 2);
        }
    }

    let ctrl: Control = Arc::new(Mutex::new(None));
    let _ = CTRL.set(ctrl.clone());
    let (time_tx, time_rx) = mpsc::channel();
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>();
    {
        let ctrl = ctrl.clone();
        std::thread::spawn(move || control_loop(ctrl, time_tx, shutdown_tx));
    }

    mount_data();
    tune();
    register_x86_64();
    net::setup();
    std::thread::spawn(docker::socket_bridge);
    std::thread::spawn(net::forward_listener);
    std::thread::spawn(exec_listener);

    // TLS needs a correct clock before dockerd talks to registries.
    if time_rx.recv_timeout(Duration::from_secs(3)).is_err() {
        log("no time from host yet");
    }

    start_dockerd();
    {
        let ctrl = ctrl.clone();
        std::thread::spawn(move || {
            let ok = docker::wait_ready(Duration::from_secs(60));
            log(&format!("dockerd ready={ok} after {:?}", t0.elapsed()));
            send(&ctrl, &serde_json::json!({"t": "ready", "docker": ok, "boot_ms": t0.elapsed().as_millis() as u64}));
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || docker::watch_ports(tx));
            let mut binds = std::collections::BTreeSet::new();
            for st in rx {
                if *DOCKER_PORTS.lock().unwrap() != st.ports {
                    *DOCKER_PORTS.lock().unwrap() = st.ports;
                    publish_ports();
                }
                if binds != st.binds {
                    binds = st.binds;
                    report(serde_json::json!({"t": "binds", "paths": binds}));
                }
            }
        });
    }
    // idle memory reclaim: one wakeup per minute
    // (first pass shortly after boot: boot-time page cache is the biggest chunk)
    std::thread::spawn(|| {
        let mut delay = 10;
        loop {
            std::thread::sleep(Duration::from_secs(delay));
            delay = 60;
            if cpu_idle() {
                reclaim(false);
            }
        }
    });

    std::thread::spawn(move || {
        let _ = shutdown_rx.recv();
        shutdown();
    });

    // PID 1 duty: reap every child nobody else waits for (blocking, zero
    // idle wakeups); restart dockerd and k3s.
    let mut restarts = 0u32;
    loop {
        // peek first: a child some thread waits for itself is left to it
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::waitid(libc::P_ALL, 0, &mut info, libc::WEXITED | libc::WNOWAIT) } < 0 {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let peeked = unsafe { info.si_pid() };
        if sys::is_owned(peeked) {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let mut status = 0;
        let pid = unsafe { libc::waitpid(peeked, &mut status, 0) };
        if pid < 0 {
            continue;
        }
        if k8s::reaped(pid, status) {
            continue;
        }
        if pid == DOCKERD_PID.load(Ordering::SeqCst) && !SHUTTING_DOWN.load(Ordering::SeqCst) {
            log(&format!("dockerd exited (status {status}); restarting"));
            restarts += 1;
            std::thread::sleep(Duration::from_millis((200 * restarts.min(25)) as u64));
            start_dockerd();
        }
    }
}
