//! `cove mcp`: a Model Context Protocol server on stdin/stdout, so AI agents
//! (Claude Code, other MCP clients) can work with containers on Cove.
//!
//! It talks to the Cove engine's Docker socket directly: no docker CLI, and
//! the user's docker context is left alone. JSON-RPC 2.0, one message per line.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::{Value, json};

use crate::paths;

const PROTOCOL: &str = "2025-06-18";

pub fn serve() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            reply(&mut out, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}));
            continue;
        };
        let Some(id) = msg.get("id").cloned() else { continue }; // notifications need no answer
        let method = msg["method"].as_str().unwrap_or("");
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "cove", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Containers here run on the Cove engine (a Docker engine in a lightweight VM on this Mac), \
                                 separate from any other Docker the user runs. Prefer engine_status first if a call fails.",
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => Ok(call(&msg["params"])),
            _ => Err(json!({"code": -32601, "message": format!("unknown method {method}")})),
        };
        match result {
            Ok(r) => reply(&mut out, json!({"jsonrpc": "2.0", "id": id, "result": r})),
            Err(e) => reply(&mut out, json!({"jsonrpc": "2.0", "id": id, "error": e})),
        }
    }
}

fn reply(out: &mut impl Write, v: Value) {
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn tool(name: &str, description: &str, props: Value, required: &[&str], read_only: bool, destructive: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required},
        "annotations": {"readOnlyHint": read_only, "destructiveHint": destructive},
    })
}

fn tools() -> Vec<Value> {
    let id = json!({"type": "string", "description": "container name or ID"});
    vec![
        tool("engine_status", "Whether the Cove engine is running, and its memory and CPU use on the Mac.", json!({}), &[], true, false),
        tool("list_containers", "List containers with image, state, status and published ports.",
             json!({"all": {"type": "boolean", "description": "include stopped containers (default true)"}}), &[], true, false),
        tool("list_images", "List local images with tags and sizes.", json!({}), &[], true, false),
        tool("container_logs", "Recent output of a container (stdout and stderr).",
             json!({"container": id, "tail": {"type": "integer", "description": "lines from the end (default 200)"}}), &["container"], true, false),
        tool("inspect_container", "Configuration and state of a container: command, env, mounts, ports, health, exit code.",
             json!({"container": id}), &["container"], true, false),
        tool("run_container",
             "Create and start a container in the background. Pulls the image if it is missing. Returns its ID.",
             json!({
                 "image": {"type": "string"},
                 "name": {"type": "string"},
                 "command": {"type": "array", "items": {"type": "string"}, "description": "overrides the image's command"},
                 "env": {"type": "object", "additionalProperties": {"type": "string"}},
                 "ports": {"type": "object", "additionalProperties": {"type": "integer"},
                           "description": "container port (e.g. \"80/tcp\" or \"80\") to host port on 127.0.0.1"},
                 "remove_on_exit": {"type": "boolean"},
             }), &["image"], false, false),
        tool("exec", "Run a command in a running container and return its output and exit code (no TTY, no stdin).",
             json!({"container": id, "command": {"type": "array", "items": {"type": "string"}},
                    "workdir": {"type": "string"}, "timeout_s": {"type": "integer", "description": "default 60"}}),
             &["container", "command"], false, false),
        tool("start_container", "Start a stopped container.", json!({"container": id}), &["container"], false, false),
        tool("stop_container", "Stop a running container.", json!({"container": id}), &["container"], false, false),
        tool("remove_container", "Remove a container (forcing a stop if it runs). Its volumes are kept.",
             json!({"container": id}), &["container"], false, true),
    ]
}

fn call(p: &Value) -> Value {
    let args = &p["arguments"];
    let name = p["name"].as_str().unwrap_or("");
    match run_tool(name, args) {
        Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
    }
}

fn s(v: &Value) -> Result<String, String> {
    v.as_str().map(enc).ok_or_else(|| "missing string argument".to_string())
}

/// Percent-encode a path segment (container names are simple, but be safe).
fn enc(v: &str) -> String {
    v.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn run_tool(name: &str, a: &Value) -> Result<String, String> {
    match name {
        "engine_status" => {
            let Ok(mut c) = UnixStream::connect(paths::control_sock()) else {
                return Ok("The Cove engine is not running. Start it with `cove start` or from Cove.app.".into());
            };
            let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = writeln!(c, "status");
            let mut line = String::new();
            let _ = BufReader::new(c).read_line(&mut line);
            let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            Ok(format!(
                "running: {}\nmemory on the Mac: {} MiB\nguest RAM ceiling: {} MiB\ncpu time: {:.1} s\nuptime: {} s\npublished ports: {}",
                v["ready"],
                v["footprint_bytes"].as_u64().unwrap_or(0) >> 20,
                v["guest_ram_bytes"].as_u64().unwrap_or(0) >> 20,
                v["cpu_seconds"].as_f64().unwrap_or(0.0),
                v["uptime_s"],
                v["ports"]
            ))
        }
        "list_containers" => {
            let all = a["all"].as_bool().unwrap_or(true);
            let v = docker_json("GET", &format!("/containers/json?all={all}"), None)?;
            let rows: Vec<String> = v
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let ports: Vec<String> = c["Ports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p["PublicPort"].as_u64().map(|pp| format!("{pp}->{}/{}", p["PrivatePort"], p["Type"].as_str().unwrap_or(""))))
                        .collect();
                    format!(
                        "{}  {}  image={}  state={}  status={}  ports=[{}]",
                        &c["Id"].as_str().unwrap_or("")[..12.min(c["Id"].as_str().unwrap_or("").len())],
                        c["Names"][0].as_str().unwrap_or("").trim_start_matches('/'),
                        c["Image"].as_str().unwrap_or(""),
                        c["State"].as_str().unwrap_or(""),
                        c["Status"].as_str().unwrap_or(""),
                        ports.join(", ")
                    )
                })
                .collect();
            Ok(if rows.is_empty() { "no containers".into() } else { rows.join("\n") })
        }
        "list_images" => {
            let v = docker_json("GET", "/images/json", None)?;
            let rows: Vec<String> = v
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| {
                    let tags: Vec<&str> = i["RepoTags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).collect();
                    format!("{}  {} MB", if tags.is_empty() { "<none>".to_string() } else { tags.join(", ") }, i["Size"].as_u64().unwrap_or(0) / 1_000_000)
                })
                .collect();
            Ok(if rows.is_empty() { "no images".into() } else { rows.join("\n") })
        }
        "container_logs" => {
            let tail = a["tail"].as_u64().unwrap_or(200);
            let (_, body) = docker("GET", &format!("/containers/{}/logs?stdout=1&stderr=1&tail={tail}", s(&a["container"])?), None, 30)?;
            let tty = docker_json("GET", &format!("/containers/{}/json", s(&a["container"])?), None)?["Config"]["Tty"].as_bool().unwrap_or(false);
            let text = if tty { String::from_utf8_lossy(&body).into_owned() } else { demux(&body).0 };
            Ok(if text.is_empty() { "(no output)".into() } else { text })
        }
        "inspect_container" => {
            let v = docker_json("GET", &format!("/containers/{}/json", s(&a["container"])?), None)?;
            let brief = json!({
                "id": v["Id"], "name": v["Name"], "image": v["Config"]["Image"], "state": v["State"],
                "command": v["Config"]["Cmd"], "entrypoint": v["Config"]["Entrypoint"], "env": v["Config"]["Env"],
                "workdir": v["Config"]["WorkingDir"], "mounts": v["Mounts"], "ports": v["NetworkSettings"]["Ports"],
                "restart_policy": v["HostConfig"]["RestartPolicy"], "labels": v["Config"]["Labels"],
            });
            Ok(serde_json::to_string_pretty(&brief).unwrap())
        }
        "run_container" => {
            let image = a["image"].as_str().ok_or("missing image")?;
            let mut body = json!({"Image": image, "HostConfig": {"AutoRemove": a["remove_on_exit"].as_bool().unwrap_or(false)}});
            if let Some(cmd) = a["command"].as_array() {
                body["Cmd"] = json!(cmd);
            }
            if let Some(env) = a["env"].as_object() {
                body["Env"] = json!(env.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect::<Vec<_>>());
            }
            if let Some(ports) = a["ports"].as_object() {
                let mut exposed = serde_json::Map::new();
                let mut bindings = serde_json::Map::new();
                for (cport, hport) in ports {
                    let key = if cport.contains('/') { cport.clone() } else { format!("{cport}/tcp") };
                    exposed.insert(key.clone(), json!({}));
                    bindings.insert(key, json!([{"HostIp": "127.0.0.1", "HostPort": hport.as_u64().map(|p| p.to_string()).unwrap_or_default()}]));
                }
                body["ExposedPorts"] = Value::Object(exposed);
                body["HostConfig"]["PortBindings"] = Value::Object(bindings);
            }
            let q = a["name"].as_str().map(|n| format!("?name={}", enc(n))).unwrap_or_default();
            let created = match docker_json("POST", &format!("/containers/create{q}"), Some(&body)) {
                Ok(v) => v,
                Err(e) if e.contains("No such image") => {
                    let (repo, tag) = split_image(image);
                    docker("POST", &format!("/images/create?fromImage={}&tag={}", enc(repo), enc(tag)), None, 600)?;
                    docker_json("POST", &format!("/containers/create{q}"), Some(&body))?
                }
                Err(e) => return Err(e),
            };
            let id = created["Id"].as_str().ok_or("create returned no ID")?.to_string();
            docker("POST", &format!("/containers/{id}/start"), None, 60)?;
            Ok(format!("started {}", &id[..12]))
        }
        "exec" => {
            let c = s(&a["container"])?;
            let cmd = a["command"].as_array().ok_or("command must be an array of strings")?;
            let mut body = json!({"AttachStdout": true, "AttachStderr": true, "Cmd": cmd});
            if let Some(w) = a["workdir"].as_str() {
                body["WorkingDir"] = json!(w);
            }
            let id = docker_json("POST", &format!("/containers/{c}/exec"), Some(&body))?["Id"].as_str().ok_or("exec create failed")?.to_string();
            let timeout = a["timeout_s"].as_u64().unwrap_or(60);
            let (_, raw) = docker("POST", &format!("/exec/{id}/start"), Some(&json!({"Detach": false, "Tty": false})), timeout)?;
            let (stdout, stderr) = demux(&raw);
            let code = docker_json("GET", &format!("/exec/{id}/json"), None)?["ExitCode"].clone();
            let mut text = format!("exit code: {code}\n");
            if !stdout.is_empty() {
                text += &format!("--- stdout\n{stdout}");
            }
            if !stderr.is_empty() {
                text += &format!("--- stderr\n{stderr}");
            }
            Ok(text)
        }
        "start_container" | "stop_container" => {
            let verb = if name == "start_container" { "start" } else { "stop" };
            let (code, _) = docker("POST", &format!("/containers/{}/{verb}", s(&a["container"])?), None, 60)?;
            Ok(match (code, verb) {
                (304, "start") => "already running".into(),
                (304, _) => "already stopped".into(),
                (_, "start") => "started".into(),
                _ => "stopped".into(),
            })
        }
        "remove_container" => {
            docker("DELETE", &format!("/containers/{}?force=1", s(&a["container"])?), None, 60)?;
            Ok("removed".into())
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

fn split_image(image: &str) -> (&str, &str) {
    // the tag is after the last ':' that comes after the last '/'
    match image.rfind(':') {
        Some(i) if !image[i..].contains('/') => (&image[..i], &image[i + 1..]),
        _ => (image, "latest"),
    }
}

fn docker_json(method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let (_, b) = docker(method, path, body, 60)?;
    if b.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&b).map_err(|e| format!("bad response from Docker: {e}"))
}

/// One HTTP/1.1 request to the Cove Docker socket. Errors carry Docker's message.
fn docker(method: &str, path: &str, body: Option<&Value>, timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
    let mut s = UnixStream::connect(paths::docker_sock()).map_err(|_| "The Cove engine is not running. Start it with `cove start` or from Cove.app.".to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(timeout_s)));
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: docker\r\nUser-Agent: cove-mcp\r\nConnection: close\r\n");
    if body.is_some() || method == "POST" {
        req += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len());
    }
    req += "\r\n";
    req += &payload;
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| if e.kind() == std::io::ErrorKind::WouldBlock { "timed out".into() } else { e.to_string() })?;
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("malformed response from Docker")?;
    let head = String::from_utf8_lossy(&raw[..end]).to_string();
    let mut body = raw[end + 4..].to_vec();
    let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    if code >= 400 {
        let msg = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["message"].as_str().map(str::to_owned));
        return Err(msg.unwrap_or_else(|| format!("Docker returned {code}")));
    }
    Ok((code, body))
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[..i]).split(';').next().unwrap_or("0").trim(), 16).unwrap_or(0);
        if size == 0 || b.len() < i + 2 + size {
            break;
        }
        out.extend_from_slice(&b[i + 2..i + 2 + size]);
        b = &b[(i + 4 + size).min(b.len())..];
    }
    out
}

/// Split Docker's multiplexed stream (8-byte frame headers) into stdout and stderr.
fn demux(mut b: &[u8]) -> (String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    while b.len() >= 8 {
        let n = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as usize;
        let end = (8 + n).min(b.len());
        if b[0] == 2 { &mut err } else { &mut out }.extend_from_slice(&b[8..end]);
        b = &b[end..];
    }
    (String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_split() {
        assert_eq!(split_image("nginx"), ("nginx", "latest"));
        assert_eq!(split_image("nginx:1.27"), ("nginx", "1.27"));
        assert_eq!(split_image("localhost:5000/app"), ("localhost:5000/app", "latest"));
        assert_eq!(split_image("localhost:5000/app:v2"), ("localhost:5000/app", "v2"));
    }

    #[test]
    fn demux_frames() {
        let mut b = vec![1, 0, 0, 0, 0, 0, 0, 3];
        b.extend_from_slice(b"hi\n");
        b.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 4]);
        b.extend_from_slice(b"err\n");
        assert_eq!(demux(&b), ("hi\n".into(), "err\n".into()));
    }

    #[test]
    fn chunked() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), b"abcde");
    }
}
