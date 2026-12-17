//! cove — a tiny, fast, free Docker engine for macOS.

mod daemon;
mod dns;
mod k8s;
mod logger;
mod mcp;
mod paths;
mod relay;
mod watch;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "\
cove — a tiny, fast, free Docker engine for macOS

USAGE:
    cove start [--cpus N] [--memory MiB] [--disk GiB] [--fast-disk]
                                                        start the engine in the background
    cove stop                                           shut the engine down gracefully
    cove status                                         show state and resource usage
    cove run   [--cpus N] [--memory MiB] [--disk GiB] [--fast-disk]
                                                        run in the foreground (console attached)
    cove reclaim                                        return idle guest memory to macOS now
    cove stats                                          guest memory statistics
    cove context                                        create the `cove` docker context
    cove env                                            print DOCKER_HOST for this shell
    cove exec <cmd>                                     run a shell command inside the VM
    cove mcp                                            MCP server on stdio, for AI agents
    cove k8s on|off|status                              Kubernetes (k3s) on Cove's Docker engine

Then:  docker --context cove run --rm hello-world
";

fn host_cpus() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
}

fn parse_opts(args: &[String]) -> daemon::Options {
    let mut o = daemon::Options { cpus: host_cpus(), mem_mb: 4096, disk_gb: 128, fast_disk: false };
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--fast-disk" {
            o.fast_disk = true;
            i += 1;
            continue;
        }
        let v = args.get(i + 1).and_then(|s| s.parse::<u64>().ok());
        match (args[i].as_str(), v) {
            ("--cpus", Some(v)) => o.cpus = v as usize,
            ("--memory", Some(v)) => o.mem_mb = v,
            ("--disk", Some(v)) => o.disk_gb = v,
            (a, _) => {
                eprintln!("unknown option {a}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
        i += 2;
    }
    o.cpus = o.cpus.clamp(1, 64);
    o.mem_mb = o.mem_mb.clamp(512, 1 << 20).next_multiple_of(16);
    o
}

fn warn_fast_disk() {
    eprintln!(
        "warning: --fast-disk makes container starts about 20-35% faster, but if your Mac\n\
         loses power suddenly (not a crash or restart), Docker's disk can be damaged and\n\
         images, containers and volumes stored in Cove may be lost. Keep backups of\n\
         volume data you care about."
    );
}

fn opts_to_args(o: &daemon::Options) -> Vec<String> {
    let mut a = vec!["--cpus".into(), o.cpus.to_string(), "--memory".into(), o.mem_mb.to_string(), "--disk".into(), o.disk_gb.to_string()];
    if o.fast_disk {
        a.push("--fast-disk".into());
    }
    a
}

fn ctl(cmd: &str) -> Option<serde_json::Value> {
    let mut s = UnixStream::connect(paths::control_sock()).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    writeln!(s, "{cmd}").ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// The engine's pid, from cove.pid. The file outlives the engine when it is
/// killed or the Mac loses power, and after a reboot its pid can belong to
/// any other process: then the file is stale, so remove it.
fn running_pid() -> Option<i32> {
    let file = paths::pid_file();
    let pid: i32 = std::fs::read_to_string(&file).ok()?.trim().parse().ok()?;
    if unsafe { libc::kill(pid, 0) } != 0 {
        return None;
    }
    let written = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    if is_engine(pid, written) {
        return Some(pid);
    }
    let _ = std::fs::remove_file(&file);
    None
}

/// Whether `pid` is a cove engine that wrote cove.pid at `written`: its
/// executable is named `cove` (the app itself is `Cove`), and it started no
/// later than the file was written (the daemon writes it after starting).
fn is_engine(pid: i32, written: Option<std::time::SystemTime>) -> bool {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 {
        return false;
    }
    let exe = std::path::Path::new(std::str::from_utf8(&path[..n as usize]).unwrap_or(""));
    if exe.file_name().and_then(|f| f.to_str()) != Some("cove") {
        return false;
    }
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
    let (true, Some(written)) = (got == size, written) else {
        return true; // named cove; can't tell when it started
    };
    let started = std::time::UNIX_EPOCH + Duration::from_secs(info.pbi_start_tvsec);
    // whole seconds: allow the second the daemon started in
    started <= written + Duration::from_secs(1)
}

fn mib(b: u64) -> String {
    format!("{:.1} MiB", b as f64 / 1048576.0)
}

fn start(args: &[String]) {
    if running_pid().is_some() {
        println!("cove is already running");
        return;
    }
    let o = parse_opts(args);
    if o.fast_disk {
        warn_fast_disk();
    }
    std::fs::create_dir_all(paths::log_dir()).expect("log dir");
    let log = std::fs::File::create(paths::log_dir().join("cove.log")).expect("log file");
    let exe = std::env::current_exe().expect("exe");
    let t = Instant::now();
    let mut cmd = Command::new(exe);
    cmd.arg("daemon").args(opts_to_args(&o)).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log);
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn daemon");
    print!("starting cove ({} vCPUs, {} MiB) ", o.cpus, o.mem_mb);
    let _ = std::io::stdout().flush();
    loop {
        if let Ok(Some(st)) = child.try_wait() {
            println!("\ncove exited early ({st}); see {}", paths::tilde(&paths::log_dir().join("cove.log")));
            std::process::exit(1);
        }
        if let Some(s) = ctl("status") {
            if s["ready"].as_bool() == Some(true) {
                println!("— ready in {:.2}s", t.elapsed().as_secs_f64());
                println!("docker socket: {}", paths::tilde(&paths::docker_sock()));
                println!("try:  docker --context cove run --rm hello-world   (create the context with `cove context`)");
                return;
            }
        }
        if t.elapsed() > Duration::from_secs(90) {
            println!("\ntimed out waiting for docker; see logs in {}", paths::log_dir().display());
            std::process::exit(1);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop() {
    let Some(pid) = running_pid() else {
        println!("cove is not running");
        return;
    };
    let t = Instant::now();
    ctl("stop");
    while unsafe { libc::kill(pid, 0) } == 0 {
        if t.elapsed() > Duration::from_secs(25) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            println!("forced stop");
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("stopped in {:.2}s", t.elapsed().as_secs_f64());
}

fn status() {
    match ctl("status") {
        None => println!("cove is not running"),
        Some(s) => {
            println!("state:        {}", if s["ready"].as_bool() == Some(true) { "running" } else { "starting" });
            println!("pid:          {}", s["pid"]);
            println!("uptime:       {}s", s["uptime_s"]);
            println!("guest boot:   {} ms to docker ready", s["boot_ms"]);
            println!("memory:       {} host footprint ({} guest RAM ceiling)", mib(s["footprint_bytes"].as_u64().unwrap_or(0)), mib(s["guest_ram_bytes"].as_u64().unwrap_or(0)));
            println!("guest RAM:    {} resident on the Mac", mib(s["guest_resident_bytes"].as_u64().unwrap_or(0)));
            println!("returned:     {} handed back to macOS by free page reporting (cumulative)", mib(s["returned_bytes"].as_u64().unwrap_or(0)));
            println!("cpu time:     {:.2}s total", s["cpu_seconds"].as_f64().unwrap_or(0.0));
            let ports: Vec<String> = s["ports"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect();
            println!("ports:        {}", if ports.is_empty() { "-".into() } else { ports.join(", ") });
            println!("docker:       unix://{}", paths::docker_sock().display());
            if s["fast_disk"].as_bool() == Some(true) {
                println!("disk sync:    fast (--fast-disk): a sudden power cut can damage Docker's disk");
            }
            let k = s["k8s"].as_str().unwrap_or("off");
            if k != "off" || s["k8s_wanted"].as_bool() == Some(true) {
                let err = s["k8s_error"].as_str().map(|e| format!(": {e}")).unwrap_or_default();
                println!("kubernetes:   {k}{err}");
            }
        }
    }
}

fn kubernetes(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    if !matches!(sub, "on" | "off" | "status") {
        eprintln!("usage: cove k8s on|off|status");
        std::process::exit(2);
    }
    if ctl("status").is_none() {
        eprintln!("cove is not running (start it with `cove start`)");
        std::process::exit(1);
    }
    if sub != "status" {
        ctl(&format!("k8s {sub}"));
    }
    let want = match sub {
        "on" => "running",
        "off" => "off",
        _ => "",
    };
    let t = Instant::now();
    let mut last = String::new();
    while let Some(s) = ctl("status") {
        let state = s["k8s"].as_str().unwrap_or("off").to_string();
        if state != last {
            match state.as_str() {
                "downloading" => println!("downloading k3s {} (about 74 MB, once)…", k8s::VERSION),
                "starting" => println!("starting Kubernetes…"),
                "stopping" => println!("stopping Kubernetes and removing its containers…"),
                "error" => {
                    println!("error: {}", s["k8s_error"].as_str().unwrap_or("unknown"));
                    std::process::exit(1);
                }
                _ => {}
            }
            last = state.clone();
        }
        if want.is_empty() || state == want {
            match state.as_str() {
                "running" => {
                    if !want.is_empty() {
                        println!("Kubernetes is running ({:.1}s).", t.elapsed().as_secs_f64());
                    } else {
                        println!("kubernetes: running");
                    }
                    // the kubeconfig is written right after the node is ready
                    for _ in 0..40 {
                        if let Some(note) = ctl("status").and_then(|s| s["k8s_note"].as_str().map(String::from)) {
                            println!("{note}");
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    println!("try:  kubectl --context cove get pods -A");
                    println!("pods can use images from `docker build` directly (imagePullPolicy: IfNotPresent or Never);");
                    println!("LoadBalancer services are reachable on localhost.");
                }
                "off" => println!("kubernetes: off"),
                other => println!("kubernetes: {other}"),
            }
            return;
        }
        if t.elapsed() > Duration::from_secs(600) {
            println!("timed out; see `cove status` and {}", paths::log_dir().join("cove.log").display());
            std::process::exit(1);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn context() {
    let host = format!("host=unix://{}", paths::docker_sock().display());
    let ok = Command::new("docker").args(["context", "create", "cove", "--description", "Cove", "--docker", &host]).status();
    match ok {
        Ok(s) if s.success() => println!("created docker context `cove` — use `docker --context cove …` or `docker context use cove`"),
        _ => println!("(context may already exist) — `docker context inspect cove`"),
    }
}

/// Run a shell command inside the VM (debugging aid).
fn exec(args: &[String]) {
    use std::io::Read;
    let cmd = args.iter().skip_while(|a| *a == "--").cloned().collect::<Vec<_>>().join(" ");
    let mut s = match UnixStream::connect(paths::run_dir().join("exec.sock")) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("cove is not running");
            std::process::exit(1);
        }
    };
    // The agent reads one line: send multi-line scripts base64-encoded.
    let line = if cmd.contains('\n') { format!("eval \"$(echo {} | base64 -d)\"", base64(cmd.as_bytes())) } else { cmd };
    let _ = writeln!(s, "{line}");
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out);
    let (body, code) = match text.rfind("\u{1}exit:") {
        Some(i) => (&text[..i], text[i + 6..].trim().parse().unwrap_or(1)),
        None => (&text[..], 1),
    };
    print!("{body}");
    std::process::exit(code);
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

fn main() {
    logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = args.split_first().map(|(c, r)| (c.as_str(), r)).unwrap_or(("help", &[]));
    match cmd {
        "start" => start(rest),
        "stop" => stop(),
        "status" => status(),
        "k8s" | "kubernetes" => kubernetes(rest),
        "daemon" | "run" => {
            let o = parse_opts(rest);
            if let Err(e) = daemon::run(o, cmd == "run") {
                log::error!("{e}");
                std::process::exit(1);
            }
        }
        "reclaim" => println!("{}", ctl("reclaim").unwrap_or_default()),
        "stats" | "ledger" => println!("{}", serde_json::to_string_pretty(&ctl(cmd).unwrap_or_default()).unwrap()),
        "context" => context(),
        "exec" => exec(rest),
        "mcp" => mcp::serve(),
        "env" => println!("export DOCKER_HOST=unix://{}", paths::docker_sock().display()),
        _ => print!("{USAGE}"),
    }
}
