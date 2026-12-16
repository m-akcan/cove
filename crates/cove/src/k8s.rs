//! Opt-in Kubernetes, Mac side: fetch and verify k3s, remember whether it
//! is on, and give kubectl a `cove` context.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::paths;

pub const VERSION: &str = "v1.37.3+k3s1";
/// sha256 of k3s-arm64 for VERSION, from the release's sha256sum-arm64.txt
const SHA256: &str = "7bbdc4f00188922273a26ab6309a9faa5ae197bd9665a2c30f9449a51693af84";
const URL: &str = "https://github.com/k3s-io/k3s/releases/download/v1.37.3%2Bk3s1/k3s-arm64";

fn flag() -> PathBuf {
    paths::home().join("k8s-on")
}

/// Whether the user turned Kubernetes on (it then starts with the engine).
pub fn wanted() -> bool {
    flag().exists()
}

pub fn set_wanted(on: bool) {
    if on {
        let _ = std::fs::write(flag(), "on\n");
    } else {
        let _ = std::fs::remove_file(flag());
    }
}

pub fn kubeconfig_path() -> PathBuf {
    paths::home().join("kubeconfig")
}

fn sha256(p: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(p).output().ok()?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(str::to_owned)
}

/// The verified k3s binary, downloading it once (~74 MB). The guest reads it
/// through the shared /Users mount, so it must live under the home folder.
pub fn binary() -> Result<PathBuf, String> {
    let dir = paths::home().join("k3s").join(VERSION);
    let bin = dir.join("k3s-arm64");
    let ok = dir.join("verified");
    if bin.exists() && ok.exists() {
        return Ok(bin);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !bin.exists() || sha256(&bin).as_deref() != Some(SHA256) {
        let part = dir.join("k3s-arm64.part");
        log::info!("downloading k3s {VERSION}");
        let st = Command::new("/usr/bin/curl")
            .args(["-fsSL", "--retry", "3", "--connect-timeout", "20", "-o"])
            .arg(&part)
            .arg(URL)
            .status()
            .map_err(|e| format!("curl: {e}"))?;
        if !st.success() {
            let _ = std::fs::remove_file(&part);
            return Err(format!("downloading k3s failed ({st}); check the network"));
        }
        if sha256(&part).as_deref() != Some(SHA256) {
            let _ = std::fs::remove_file(&part);
            return Err("downloaded k3s does not match its published checksum".into());
        }
        std::fs::rename(&part, &bin).map_err(|e| e.to_string())?;
    }
    let _ = std::fs::write(ok, SHA256);
    Ok(bin)
}

/// k3s names everything "default"; call it "cove" on the Mac.
fn rename(yaml: &str) -> String {
    yaml.lines()
        .map(|l| {
            let t = l.trim_start();
            let indent = &l[..l.len() - t.len()];
            for key in ["name", "cluster", "user", "current-context"] {
                if t == format!("{key}: default") || t == format!("- {key}: default") {
                    return format!("{indent}{}", t.replace(": default", ": cove"));
                }
            }
            l.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn kubectl() -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .map(PathBuf::from)
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
        .map(|d| d.join("kubectl"))
        .find(|p| p.is_file())
}

fn write_private(p: &Path, s: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = p.with_extension("cove-tmp");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(s.as_bytes())?;
    }
    std::fs::rename(tmp, p)
}

/// Save the cluster's kubeconfig as ~/.cove/kubeconfig and add a `cove`
/// context to ~/.kube/config. The current context changes only if there
/// was none. Returns what was done, for the log.
pub fn install_kubeconfig(k3s_yaml: &str) -> Result<String, String> {
    let ours = rename(k3s_yaml);
    let own = kubeconfig_path();
    write_private(&own, &ours).map_err(|e| format!("{}: {e}", own.display()))?;
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    let kube_dir = Path::new(&home).join(".kube");
    let target = kube_dir.join("config");
    if !target.exists() {
        std::fs::create_dir_all(&kube_dir).map_err(|e| e.to_string())?;
        write_private(&target, &ours).map_err(|e| e.to_string())?;
        return Ok(format!("wrote {}", target.display()));
    }
    let Some(kubectl) = kubectl() else {
        return Ok(format!("kubectl not found; use KUBECONFIG={}", own.display()));
    };
    let backup = kube_dir.join("config.before-cove");
    if !backup.exists() {
        std::fs::copy(&target, &backup).map_err(|e| format!("backup: {e}"))?;
    }
    // drop an older cove entry, then merge (the first file's current context wins)
    for (verb, name) in [("delete-context", "cove"), ("delete-cluster", "cove"), ("delete-user", "cove")] {
        let _ = Command::new(&kubectl).args(["config", verb, name, "--kubeconfig"]).arg(&target).output();
    }
    let merged = Command::new(&kubectl)
        .args(["config", "view", "--flatten", "--raw"])
        .env("KUBECONFIG", format!("{}:{}", target.display(), own.display()))
        .output()
        .map_err(|e| format!("kubectl: {e}"))?;
    if !merged.status.success() || merged.stdout.is_empty() {
        return Err(format!("merging kubeconfig failed: {}", String::from_utf8_lossy(&merged.stderr).trim()));
    }
    write_private(&target, &String::from_utf8_lossy(&merged.stdout)).map_err(|e| e.to_string())?;
    Ok(format!("added context cove to {}", target.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn renames_default() {
        let y = "clusters:\n- cluster:\n    server: https://127.0.0.1:6443\n  name: default\ncontexts:\n- context:\n    cluster: default\n    user: default\n  name: default\ncurrent-context: default\nusers:\n- name: default\n  user:\n    token: x\n";
        let r = super::rename(y);
        assert!(!r.contains("default"), "{r}");
        assert_eq!(r.matches("cove").count(), 6);
    }
}
