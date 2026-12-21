//! Starting the engine in the background, as a launchd job.
//!
//! macOS groups an app with every process it starts (a "coalition"; setsid
//! doesn't leave it), and Force Quit kills the whole group. A child of
//! Cove.app or of a terminal would take the running containers down with it.
//! launchd puts a job in a group of its own.

use crate::paths;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The background engine, as `cove start` waits for it.
pub enum Engine {
    Job,
    Child(Child),
}

/// Start `<exe> daemon <args>` with its output in `log`. Without a login
/// session (over ssh) there is no launchd domain for the job: then the
/// engine is a plain detached child.
pub fn spawn(exe: &Path, args: &[String], log: &Path) -> std::io::Result<Engine> {
    // `cove start` twice at once: one starts the job, the other one follows
    // it. Two engines must never share a disk image.
    let _lock = lock()?;
    if job_info().is_some_and(|i| exit_reason(&i).is_none()) {
        return Ok(Engine::Job);
    }
    let file = std::fs::File::create(log)?;
    if bootstrap(exe, args, log) {
        return Ok(Engine::Job);
    }
    let mut cmd = Command::new(exe);
    cmd.arg("daemon").args(args).stdin(Stdio::null()).stdout(file.try_clone()?).stderr(file);
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(Engine::Child)
}

impl Engine {
    /// Why the engine is gone, or None while it runs (or is being started).
    pub fn exited(&mut self) -> Option<String> {
        match self {
            Engine::Child(c) => c.try_wait().ok().flatten().map(|st| st.to_string()),
            Engine::Job => match job_info() {
                None => Some("its launchd job is gone".into()),
                Some(info) => exit_reason(&info),
            },
        }
    }
}

/// Forget the job of an engine that has exited (launchd keeps it listed).
/// A job that hasn't come up yet has no pid either, but isn't over.
pub fn cleanup() {
    if let Ok(_lock) = lock() {
        remove_exited_job();
    }
}

fn remove_exited_job() {
    if job_info().is_some_and(|i| exit_reason(&i).is_some()) {
        launchctl(&["bootout", &target()]);
    }
}

/// Held (until dropped) while looking at the job and changing it.
fn lock() -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(paths::home())?;
    let f = std::fs::File::create(paths::home().join("start.lock"))?;
    f.lock()?;
    Ok(f)
}

fn bootstrap(exe: &Path, args: &[String], log: &Path) -> bool {
    remove_exited_job();
    let file = paths::run_dir().join("engine.plist");
    let mut argv = vec![exe.display().to_string(), "daemon".into()];
    argv.extend_from_slice(args);
    let _ = std::fs::create_dir_all(paths::run_dir());
    let _ = std::fs::remove_file(&file);
    let written = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file).and_then(|mut f| {
        use std::io::Write;
        f.write_all(plist(&label(), &argv, &environment(), &absolute(log)).as_bytes())
    });
    let ok = written.is_ok() && launchctl(&["bootstrap", &domain(), &file.display().to_string()]);
    // launchd has read it; nothing should load it a second time
    let _ = std::fs::remove_file(&file);
    ok
}

/// A job starts with launchd's environment, not the caller's: pass on what
/// the engine reads (relative paths too: a job runs in /).
fn environment() -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(k, _)| k.starts_with("COVE_") || matches!(k.as_str(), "HOME" | "PATH" | "KUBECONFIG" | "DOCKER_CONFIG"))
        .map(|(k, v)| {
            let v = if k == "COVE_HOME" || k == "COVE_ASSETS" { absolute(Path::new(&v)).display().to_string() } else { v };
            (k, v)
        })
        .collect()
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn plist(label: &str, argv: &[String], env: &[(String, String)], log: &Path) -> String {
    let argv: String = argv.iter().map(|a| format!("<string>{}</string>", escape(a))).collect();
    let env: String = env.iter().map(|(k, v)| format!("<key>{}</key><string>{}</string>", escape(k), escape(v))).collect();
    let (label, log) = (escape(label), escape(&log.display().to_string()));
    // Interactive: launchd throttles the CPU and disk of other jobs.
    // ExitTimeOut: at logout, time to shut the guest down before SIGKILL.
    // No KeepAlive: a stopped engine stays stopped.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>{argv}</array>
<key>EnvironmentVariables</key><dict>{env}</dict>
<key>StandardOutPath</key><string>{log}</string>
<key>StandardErrorPath</key><string>{log}</string>
<key>RunAtLoad</key><true/>
<key>ProcessType</key><string>Interactive</string>
<key>ExitTimeOut</key><integer>30</integer>
</dict></plist>
"#
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn domain() -> String {
    format!("gui/{}", unsafe { libc::getuid() })
}

fn target() -> String {
    format!("{}/{}", domain(), label())
}

/// One job per COVE_HOME, so a second engine doesn't collide with the first.
fn label() -> String {
    let home = absolute(&paths::home());
    let default = std::env::var("HOME").map(|h| Path::new(&h).join(".cove")).ok();
    if default.as_deref() == Some(home.as_path()) {
        return "dev.cove.engine".into();
    }
    // FNV-1a: the same label from every version of cove
    let hash = home.as_os_str().as_encoded_bytes().iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    format!("dev.cove.engine.{hash:016x}")
}

fn launchctl(args: &[&str]) -> bool {
    Command::new("/bin/launchctl").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// `launchctl print` for the job, or None when there is none.
fn job_info() -> Option<String> {
    let out = Command::new("/bin/launchctl").args(["print", &target()]).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A top-level `key = value` of the job (nested blocks are indented deeper).
fn field<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    info.lines().find_map(|l| l.strip_prefix('\t')?.strip_prefix(key)?.strip_prefix(" = "))
}

fn is_running(info: &str) -> bool {
    field(info, "pid").is_some()
}

fn exit_reason(info: &str) -> Option<String> {
    if is_running(info) {
        return None;
    }
    if let Some(sig) = field(info, "last terminating signal") {
        return Some(format!("signal: {sig}"));
    }
    // "(never exited)": launchd hasn't started it yet
    field(info, "last exit code").filter(|c| !c.starts_with('(')).map(|c| format!("exit status: {c}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_job_state() {
        let running = "gui/501/x = {\n\tstate = running\n\tpid = 42\n\tlast exit code = (never exited)\n}";
        assert!(is_running(running));
        assert_eq!(exit_reason(running), None);
        let scheduled = "gui/501/x = {\n\tstate = spawn scheduled\n\tlast exit code = (never exited)\n}";
        assert_eq!(exit_reason(scheduled), None);
        let failed = "gui/501/x = {\n\tstate = not running\n\tlast exit code = 1\n\tjetsam = {\n\t\tpid = 9\n\t}\n}";
        assert!(!is_running(failed));
        assert_eq!(exit_reason(failed).as_deref(), Some("exit status: 1"));
        let killed = "gui/501/x = {\n\tstate = not running\n\tlast terminating signal = Killed: 9\n}";
        assert_eq!(exit_reason(killed).as_deref(), Some("signal: Killed: 9"));
    }

    #[test]
    fn escapes_plist_values() {
        let p = plist("l", &["/a & b/<cove>".into()], &[("COVE_HOME".into(), "/x&y".into())], Path::new("/log"));
        assert!(p.contains("<string>/a &amp; b/&lt;cove&gt;</string>"));
        assert!(p.contains("<key>COVE_HOME</key><string>/x&amp;y</string>"));
    }
}
