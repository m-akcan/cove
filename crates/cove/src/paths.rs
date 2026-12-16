//! Filesystem locations.

use std::path::{Path, PathBuf};

/// A path for people to read: the home folder shown as ~.
pub fn tilde(p: &Path) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && p.starts_with(&h) => format!("~/{}", p.strip_prefix(&h).unwrap().display()),
        _ => p.display().to_string(),
    }
}

pub fn home() -> PathBuf {
    if let Ok(h) = std::env::var("COVE_HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(std::env::var("HOME").expect("HOME")).join(".cove")
}
pub fn run_dir() -> PathBuf {
    home().join("run")
}
pub fn docker_sock() -> PathBuf {
    run_dir().join("docker.sock")
}
pub fn control_sock() -> PathBuf {
    run_dir().join("cove.sock")
}
pub fn pid_file() -> PathBuf {
    run_dir().join("cove.pid")
}
pub fn log_dir() -> PathBuf {
    home().join("logs")
}
pub fn data_disk() -> PathBuf {
    home().join("data.img")
}

/// Kernel + rootfs location: $COVE_ASSETS, <exe>/../share/cove, or the
/// repository's guest/out when running from a dev build.
pub fn assets() -> PathBuf {
    if let Ok(a) = std::env::var("COVE_ASSETS") {
        return PathBuf::from(a);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let exe = exe.canonicalize().unwrap_or(exe);
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for c in [dir.join("../share/cove"), dir.join("../../guest/out"), dir.join("../Resources")] {
        if c.join("Image").exists() {
            return c.canonicalize().unwrap_or(c);
        }
    }
    dir.join("../share/cove")
}
