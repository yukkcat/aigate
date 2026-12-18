use crate::config::AppConfig;
use crate::ops::feishu::now_unix_ms;
use crate::ops::parse_semver_tuple;
use parking_lot::Mutex;
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

const DEFAULT_DOCKER_SOCKET: &str = "/var/run/docker.sock";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfUpdateCapability {
    pub enabled: bool,
    pub docker_socket_available: bool,
    pub ready: bool,
    pub mode: String,
    pub reason_code: String,
    pub container_name: String,
    pub container_id: String,
    pub network_mode: String,
    pub image_repo: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfUpdateJobStatus {
    pub state: String,
    pub step_index: u8,
    pub target_tag: String,
    pub target_image: String,
    pub progress_pct: u8,
    pub message: String,
    pub logs: Vec<String>,
    pub error: String,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
}

impl Default for SelfUpdateJobStatus {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            step_index: 0,
            target_tag: String::new(),
            target_image: String::new(),
            progress_pct: 0,
            message: String::new(),
            logs: Vec::new(),
            error: String::new(),
            started_at_ms: 0,
            finished_at_ms: 0,
        }
    }
}

pub struct SelfUpdaterState {
    job: Mutex<SelfUpdateJobStatus>,
}

impl Default for SelfUpdaterState {
    fn default() -> Self {
        Self::new()
    }
}

impl SelfUpdaterState {
    pub fn new() -> Self {
        Self {
            job: Mutex::new(SelfUpdateJobStatus::default()),
        }
    }

    pub fn snapshot(&self) -> SelfUpdateJobStatus {
        self.job.lock().clone()
    }

    fn is_active(&self) -> bool {
        let s = &self.job.lock().state;
        matches!(
            s.as_str(),
            "pulling" | "preparing" | "renaming" | "starting_new" | "verifying" | "draining"
        )
    }

    fn update_step(&self, state: &str, step_index: u8, pct: u8, msg: &str, log_line: Option<String>) {
        let mut g = self.job.lock();
        g.state = state.into();
        g.step_index = step_index;
        g.progress_pct = pct.min(100);
        g.message = msg.into();
        if let Some(line) = log_line {
            if g.logs.len() >= 80 {
                g.logs.remove(0);
            }
            g.logs.push(line);
        }
        if matches!(state, "completed" | "failed") {
            g.finished_at_ms = now_unix_ms();
        }
    }

    fn fail(&self, err: &str) {
        let mut g = self.job.lock();
        g.state = "failed".into();
        g.error = err.into();
        g.message = err.into();
        g.finished_at_ms = now_unix_ms();
        if g.logs.len() >= 80 {
            g.logs.remove(0);
        }
        g.logs.push(format!("ERROR: {}", err));
    }
}

fn env_flag_enabled(keys: &[&str]) -> bool {
    for k in keys {
        if let Ok(v) = std::env::var(k) {
            match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => return true,
                "0" | "false" | "no" | "off" => return false,
                _ => {}
            }
        }
    }
    false
}

pub fn docker_socket_path() -> String {
    std::env::var("DOCKER_SOCKET_PATH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_DOCKER_SOCKET.to_string())
}

pub fn resolve_image_repo(github_repo: &str) -> String {
    if let Ok(custom) = std::env::var("SELF_UPDATE_IMAGE_REPO") {
        let c = custom.trim().trim_end_matches('/').to_ascii_lowercase();
        if is_valid_image_repo(&c) {
            return c;
        }
    }
    format!("ghcr.io/{}", github_repo.trim().to_ascii_lowercase())
}

pub fn is_valid_image_repo(repo: &str) -> bool {
    !repo.is_empty()
        && repo.len() <= 160
        && !repo.contains("..")
        && repo
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-' | '/' | ':'))
}

pub fn validate_update_tag(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("latest") {
        return Ok("latest".to_string());
    }
    if t.is_empty() || t.len() > 48 {
        return Err("Invalid image tag".into());
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err("Image tag contains disallowed characters".into());
    }
    if parse_semver_tuple(t).is_none() {
        return Err("Image tag must be 'latest' or a semantic version (e.g. v0.16.0)".into());
    }
    Ok(t.to_string())
}

pub(crate) fn extract_container_id_from_cgroup_text(text: &str) -> Option<String> {
    for line in text.lines() {
        for seg in line.split(['/', ':', '-', '.']) {
            if seg.len() == 64 && seg.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(seg.to_string());
            }
        }
    }
    None
}

pub(crate) fn decode_http_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < raw.len() {
        let Some(rel_end) = raw[idx..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[idx..idx + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        idx += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        let end = (idx + chunk_len).min(raw.len());
        out.extend_from_slice(&raw[idx..end]);
        idx = (end + 2).min(raw.len());
    }
    out
}

pub(crate) fn parse_raw_http_response(buf: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("Incomplete HTTP response from Docker Engine".into());
    };
    let hdr_txt = String::from_utf8_lossy(&buf[..hdr_end]);
    let mut lines = hdr_txt.lines();
    let status_line = lines.next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("Invalid Docker HTTP status line: {}", status_line))?;
    let is_chunked = lines.any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    let raw_body = &buf[hdr_end + 4..];
    let body = if is_chunked {
        decode_http_chunked_body(raw_body)
    } else {
        raw_body.to_vec()
    };
    Ok((code, body))
}

#[cfg(unix)]
async fn docker_http_request(
    sock_path: &str,
    method: &str,
    path: &str,
    body_json: Option<&str>,
    timeout_secs: u64,
) -> Result<(u16, String), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    let fut = async {
        let mut stream = UnixStream::connect(sock_path)
            .await
            .map_err(|e| format!("Docker socket connect failed: {}", e))?;
        let payload = body_json.unwrap_or("");
        let req = if body_json.is_some() {
            format!(
                "{} {} HTTP/1.1\r\nHost: docker\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                method,
                path,
                payload.len(),
                payload
            )
        } else {
            format!(
                "{} {} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n",
                method, path
            )
        };
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("Docker socket write failed: {}", e))?;
        let mut buf = Vec::with_capacity(4096);
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(|e| format!("Docker socket read failed: {}", e))?;
        let (code, body_bytes) = parse_raw_http_response(&buf)?;
        Ok((code, String::from_utf8_lossy(&body_bytes).to_string()))
    };

    tokio::time::timeout(Duration::from_secs(timeout_secs), fut)
        .await
        .map_err(|_| format!("Docker Engine request timed out after {}s", timeout_secs))?
}

#[cfg(not(unix))]
async fn docker_http_request(
    _sock_path: &str,
    _method: &str,
    _path: &str,
    _body_json: Option<&str>,
    _timeout_secs: u64,
) -> Result<(u16, String), String> {
    Err("Docker Unix socket self-update is only supported on Unix hosts".into())
}

pub(crate) fn parse_local_image_tags_json(images_json: &str, image_repo: &str) -> Vec<String> {
    let repo_prefix = format!("{}:", image_repo.trim().trim_end_matches('/').to_ascii_lowercase());
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(images_json) else {
        return Vec::new();
    };
    let mut found: Vec<((u64, u64, u64), String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in arr {
        let Some(repo_tags) = item.get("RepoTags").and_then(|v| v.as_array()) else {
            continue;
        };
        for rt in repo_tags.iter().filter_map(|v| v.as_str()) {
            let low = rt.trim().to_ascii_lowercase();
            let Some(rest) = low.strip_prefix(&repo_prefix) else {
                continue;
            };
            let orig_tag = rt.trim().rsplit_once(':').map(|(_, t)| t.trim()).unwrap_or(rest);
            if orig_tag.is_empty() || orig_tag.eq_ignore_ascii_case("latest") || orig_tag == "<none>" {
                continue;
            }
            if let Some(tup) = parse_semver_tuple(orig_tag) {
                let norm = format!("v{}", orig_tag.trim_start_matches(['v', 'V']));
                if seen.insert(tup) {
                    found.push((tup, norm));
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(6).map(|(_, tag)| tag).collect()
}

pub async fn list_local_image_tags(image_repo: &str) -> Vec<String> {
    let sock_path = docker_socket_path();
    if !Path::new(&sock_path).exists() {
        return Vec::new();
    }
    match docker_http_request(&sock_path, "GET", "/images/json", None, 4).await {
        Ok((200, body)) => parse_local_image_tags_json(&body, image_repo),
        _ => Vec::new(),
    }
}

#[cfg(unix)]
async fn docker_pull_image_stream(
    sock_path: &str,
    from_image: &str,
    tag: &str,
    updater: &SelfUpdaterState,
) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let mut stream = tokio::time::timeout(Duration::from_secs(10), UnixStream::connect(sock_path))
        .await
        .map_err(|_| "Docker socket connect timeout".to_string())?
        .map_err(|e| format!("Docker socket connect failed: {}", e))?;

    let encoded_img = from_image.replace('/', "%2F");
    let path = format!("/images/create?fromImage={}&tag={}", encoded_img, tag);
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: docker\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        path
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("Docker pull write failed: {}", e))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .await
        .map_err(|e| format!("Docker pull header read failed: {}", e))?;
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);

    loop {
        let mut hdr = String::new();
        let n = reader
            .read_line(&mut hdr)
            .await
            .map_err(|e| format!("Docker pull header error: {}", e))?;
        if n == 0 || hdr == "\r\n" || hdr == "\n" {
            break;
        }
    }

    if !(200..300).contains(&code) {
        let mut err_tail = String::new();
        let _ = reader.read_line(&mut err_tail).await;
        return Err(format!("Docker image pull failed (HTTP {}): {}", code, err_tail.trim()));
    }

    let mut layer_done = 0u32;
    let mut layer_total = 0u32;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    loop {
        let mut line = String::new();
        let read_res = tokio::time::timeout_at(deadline, reader.read_line(&mut line)).await;
        let Ok(Ok(n)) = read_res else {
            return Err("Docker image pull timed out".into());
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if let Some(err) = v
                .get("error")
                .or_else(|| v.pointer("/errorDetail/message"))
                .and_then(|x| x.as_str())
            {
                return Err(err.to_string());
            }
            let st = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
            if st.contains("Pulling fs layer") {
                layer_total += 1;
            } else if st.contains("Pull complete") || st.contains("Already exists") {
                layer_done += 1;
            }
            let pct = if layer_total > 0 {
                let ratio = (layer_done.min(layer_total) as f64 / layer_total as f64) * 50.0;
                (10.0 + ratio).round() as u8
            } else {
                25
            };
            if !st.is_empty() {
                let id_part = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
                let msg = if id_part.is_empty() {
                    format!("Pulling {}:{} ({})", from_image, tag, st)
                } else {
                    format!("Pulling {}:{} [{}] {}", from_image, tag, id_part, st)
                };
                updater.update_step("pulling", 1, pct.clamp(10, 60), &msg, None);
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
async fn docker_pull_image_stream(
    _sock_path: &str,
    _from_image: &str,
    _tag: &str,
    _updater: &SelfUpdaterState,
) -> Result<(), String> {
    Err("Docker Unix socket self-update is only supported on Unix hosts".into())
}

async fn resolve_self_container_inspect(sock_path: &str) -> Result<(String, Value), String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = std::env::var("SELF_UPDATE_CONTAINER_NAME") {
        let t = explicit.trim();
        if !t.is_empty() {
            candidates.push(t.to_string());
        }
    }
    if let Ok(cgroup) = std::fs::read_to_string("/proc/self/cgroup") {
        if let Some(cid) = extract_container_id_from_cgroup_text(&cgroup) {
            if !candidates.contains(&cid) {
                candidates.push(cid);
            }
        }
    }
    if let Ok(minfo) = std::fs::read_to_string("/proc/self/mountinfo") {
        if let Some(cid) = extract_container_id_from_cgroup_text(&minfo) {
            if !candidates.contains(&cid) {
                candidates.push(cid);
            }
        }
    }
    if let Ok(hn) = std::fs::read_to_string("/etc/hostname") {
        let t = hn.trim();
        if !t.is_empty() && !candidates.iter().any(|c| c == t) {
            candidates.push(t.to_string());
        }
    }
    if !candidates.iter().any(|c| c == "aigate") {
        candidates.push("aigate".to_string());
    }

    for cand in candidates {
        let path = format!("/containers/{}/json", cand);
        if let Ok((200, body)) = docker_http_request(sock_path, "GET", &path, None, 5).await {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                let id = v.get("Id").and_then(|x| x.as_str()).unwrap_or(&cand).to_string();
                let running = v.pointer("/State/Running").and_then(|x| x.as_bool()).unwrap_or(false);
                if running {
                    return Ok((id, v));
                }
            }
        }
    }
    Err("Could not locate running self container via Docker Engine".into())
}

pub fn is_strong_ops_password(secret: &str) -> bool {
    let s = secret.trim();
    if s.len() < 8 {
        return false;
    }
    !matches!(
        s.to_ascii_lowercase().as_str(),
        "change_me_ops_password" | "change_me" | "changeme" | "password" | "12345678" | "admin123" | "aigate123"
    )
}

pub async fn probe_self_update_capability(github_repo: &str, ops_secret: &str) -> SelfUpdateCapability {
    let enabled = env_flag_enabled(&["SELF_UPDATE_ENABLED"]);
    let sock_path = docker_socket_path();
    let image_repo = resolve_image_repo(github_repo);
    let sock_exists = Path::new(&sock_path).exists();
    let ping_ok = if sock_exists {
        matches!(docker_http_request(&sock_path, "GET", "/_ping", None, 3).await, Ok((200, _)))
    } else {
        false
    };

    if !enabled {
        return SelfUpdateCapability {
            enabled: false,
            docker_socket_available: ping_ok,
            ready: false,
            mode: "manual".into(),
            reason_code: "disabled".into(),
            container_name: String::new(),
            container_id: String::new(),
            network_mode: String::new(),
            image_repo,
        };
    }

    if !is_strong_ops_password(ops_secret) {
        return SelfUpdateCapability {
            enabled: true,
            docker_socket_available: ping_ok,
            ready: false,
            mode: "manual".into(),
            reason_code: "weak_password".into(),
            container_name: String::new(),
            container_id: String::new(),
            network_mode: String::new(),
            image_repo,
        };
    }

    if !ping_ok {
        return SelfUpdateCapability {
            enabled: true,
            docker_socket_available: false,
            ready: false,
            mode: "manual".into(),
            reason_code: "no_socket".into(),
            container_name: String::new(),
            container_id: String::new(),
            network_mode: String::new(),
            image_repo,
        };
    }

    match resolve_self_container_inspect(&sock_path).await {
        Ok((cid, info)) => {
            let cname = info
                .get("Name")
                .and_then(|v| v.as_str())
                .unwrap_or("aigate")
                .trim_start_matches('/')
                .to_string();
            let net_mode = info
                .pointer("/HostConfig/NetworkMode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_host = net_mode.eq_ignore_ascii_case("host");
            SelfUpdateCapability {
                enabled: true,
                docker_socket_available: true,
                ready: is_host,
                mode: if is_host { "docker_reuseport".into() } else { "manual".into() },
                reason_code: if is_host { "ok".into() } else { "not_host_network".into() },
                container_name: cname,
                container_id: cid.chars().take(12).collect(),
                network_mode: net_mode,
                image_repo,
            }
        }
        Err(_) => SelfUpdateCapability {
            enabled: true,
            docker_socket_available: true,
            ready: false,
            mode: "manual".into(),
            reason_code: "not_docker".into(),
            container_name: String::new(),
            container_id: String::new(),
            network_mode: String::new(),
            image_repo,
        },
    }
}

pub fn spawn_old_container_sweeper() {
    if !env_flag_enabled(&["SELF_UPDATE_ENABLED"]) {
        return;
    }
    let sock_path = docker_socket_path();
    if !Path::new(&sock_path).exists() {
        return;
    }
    tokio::spawn(async move {
        for wait_sec in [12u64, 320u64] {
            tokio::time::sleep(Duration::from_secs(wait_sec)).await;
            let Ok((_self_id, info)) = resolve_self_container_inspect(&sock_path).await else {
                continue;
            };
            let base_name = info
                .get("Name")
                .and_then(|v| v.as_str())
                .unwrap_or("aigate")
                .trim_start_matches('/')
                .to_string();
            let prefix = format!("/{}-old-", base_name);
            let Ok((200, list_txt)) = docker_http_request(&sock_path, "GET", "/containers/json?all=1", None, 8).await else {
                continue;
            };
            let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&list_txt) else {
                continue;
            };
            for item in items {
                let state = item.get("State").and_then(|v| v.as_str()).unwrap_or("");
                if state == "running" {
                    continue;
                }
                let matched = item
                    .get("Names")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().any(|n| n.as_str().map(|s| s.starts_with(&prefix)).unwrap_or(false)))
                    .unwrap_or(false);
                if matched {
                    if let Some(cid) = item.get("Id").and_then(|v| v.as_str()) {
                        let _ = docker_http_request(&sock_path, "DELETE", &format!("/containers/{}", cid), None, 10).await;
                        info!("[self-update] Cleaned up drained container {}", &cid[..cid.len().min(12)]);
                    }
                }
            }
        }
    });
}

fn build_cloned_container_create_payload(self_info: &Value, target_image: &str, base_name: &str, slot_ts: i64) -> Value {
    let cfg = self_info.get("Config").cloned().unwrap_or_else(|| json!({}));
    let mut host_cfg = self_info.get("HostConfig").cloned().unwrap_or_else(|| json!({}));
    if let Some(hc_obj) = host_cfg.as_object_mut() {
        let mut ulimits = hc_obj
            .get("Ulimits")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut has_high_nofile = false;
        for u in &mut ulimits {
            let is_nofile = u
                .get("Name")
                .and_then(|v| v.as_str())
                .map(|s| s.eq_ignore_ascii_case("nofile"))
                .unwrap_or(false);
            if is_nofile {
                let soft = u.get("Soft").and_then(|v| v.as_i64()).unwrap_or(0);
                let hard = u.get("Hard").and_then(|v| v.as_i64()).unwrap_or(0);
                if soft < 262_144 || hard < 262_144 {
                    *u = json!({
                        "Name": "nofile",
                        "Soft": soft.max(262_144),
                        "Hard": hard.max(524_288),
                    });
                }
                has_high_nofile = true;
            }
        }
        if !has_high_nofile {
            ulimits.push(json!({
                "Name": "nofile",
                "Soft": 262_144,
                "Hard": 524_288,
            }));
        }
        hc_obj.insert("Ulimits".into(), Value::Array(ulimits));
    }

    let mut labels = cfg
        .get("Labels")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if labels.contains_key("com.docker.compose.project") {
        labels.insert(
            "com.docker.compose.project".into(),
            Value::String(format!("{}-slot-{}", base_name, slot_ts)),
        );
    }
    labels.insert("io.aigate.self_updated_at".into(), Value::String(slot_ts.to_string()));

    let mut out = json!({
        "Image": target_image,
        "Env": cfg.get("Env").cloned().unwrap_or_else(|| json!([])),
        "Labels": Value::Object(labels),
        "HostConfig": host_cfg,
    });
    if let Some(obj) = out.as_object_mut() {
        for field in ["Cmd", "Entrypoint", "WorkingDir", "User", "ExposedPorts", "Volumes", "Healthcheck"] {
            if let Some(v) = cfg.get(field) {
                if !v.is_null() {
                    obj.insert(field.into(), v.clone());
                }
            }
        }
    }
    out
}

pub async fn start_zero_drop_self_update(
    updater: Arc<SelfUpdaterState>,
    cfg: Arc<AppConfig>,
    _http: Client,
    github_repo: String,
    requested_tag: String,
) -> Result<SelfUpdateJobStatus, String> {
    let clean_tag = validate_update_tag(&requested_tag)?;
    let ops_secret = cfg.active_ops_secret();
    let cap = probe_self_update_capability(&github_repo, &ops_secret).await;
    if !cap.ready {
        return Err(match cap.reason_code.as_str() {
            "disabled" => "Self-update is disabled (set SELF_UPDATE_ENABLED=true and mount /var/run/docker.sock)".into(),
            "weak_password" => "Self-update requires a strong non-default OPS_PASSWORD (at least 8 characters)".into(),
            "no_socket" => "Docker socket (/var/run/docker.sock) is not accessible inside container".into(),
            "not_host_network" => format!(
                "Zero-drop SO_REUSEPORT self-update requires network_mode: host (current: {})",
                cap.network_mode
            ),
            _ => "Running process could not be matched to a Docker container".into(),
        });
    }

    if updater.is_active() {
        return Err("An update is already in progress".into());
    }

    let image_repo = cap.image_repo.clone();
    let expected_ver = parse_semver_tuple(&clean_tag).map(|(a, b, c)| format!("{}.{}.{}", a, b, c));
    let initial_target_image = format!("{}:{}", image_repo, clean_tag);
    {
        let mut g = updater.job.lock();
        *g = SelfUpdateJobStatus {
            state: "pulling".into(),
            step_index: 1,
            target_tag: clean_tag.clone(),
            target_image: initial_target_image.clone(),
            progress_pct: 5,
            message: format!("Starting zero-drop update to {}...", clean_tag),
            logs: vec![format!("Target image: {}", initial_target_image)],
            error: String::new(),
            started_at_ms: now_unix_ms(),
            finished_at_ms: 0,
        };
    }

    let snap = updater.snapshot();
    let upd_bg = updater.clone();
    let sock_path = docker_socket_path();
    let health_port = if cfg.monitor_port > 0 { cfg.monitor_port } else { cfg.port };

    tokio::spawn(async move {
        let mut effective_tag = clean_tag.clone();
        // 1. Pull target image (try exact tag first; if vX.Y.Z is 404 on GHCR, fallback to X.Y.Z)
        if let Err(e1) = docker_pull_image_stream(&sock_path, &image_repo, &effective_tag, &upd_bg).await {
            let stripped = effective_tag.trim_start_matches(['v', 'V']).to_string();
            if stripped != effective_tag {
                upd_bg.update_step(
                    "pulling",
                    1,
                    12,
                    &format!("Tag {} unavailable, trying {}...", effective_tag, stripped),
                    Some(format!("Fallback pull tag: {}", stripped)),
                );
                if let Err(e2) = docker_pull_image_stream(&sock_path, &image_repo, &stripped, &upd_bg).await {
                    upd_bg.fail(&format!("Image pull failed: {} / {}", e1, e2));
                    return;
                }
                effective_tag = stripped;
            } else {
                upd_bg.fail(&format!("Image pull failed: {}", e1));
                return;
            }
        }
        let final_image = format!("{}:{}", image_repo, effective_tag);
        {
            let mut g = upd_bg.job.lock();
            g.target_image = final_image.clone();
        }
        upd_bg.update_step(
            "preparing",
            2,
            65,
            "Image pulled. Inspecting live container configuration...",
            Some(format!("Pulled {}", final_image)),
        );

        // 2. Inspect live self container and double-check network_mode: host
        let (self_id, self_info) = match resolve_self_container_inspect(&sock_path).await {
            Ok(pair) => pair,
            Err(e) => {
                upd_bg.fail(&e);
                return;
            }
        };
        let net_mode = self_info
            .pointer("/HostConfig/NetworkMode")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !net_mode.eq_ignore_ascii_case("host") {
            upd_bg.fail(&format!(
                "Aborted: SO_REUSEPORT zero-drop handoff requires network_mode: host (got {})",
                net_mode
            ));
            return;
        }
        let base_name = self_info
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or("aigate")
            .trim_start_matches('/')
            .to_string();
        let slot_ts = (now_unix_ms() / 1000).max(1);
        let old_name = format!("{}-old-{}", base_name, slot_ts);
        let create_payload = build_cloned_container_create_payload(&self_info, &final_image, &base_name, slot_ts);
        let create_body = serde_json::to_string(&create_payload).unwrap_or_default();

        // 3. Rename live self WITHOUT stopping
        upd_bg.update_step(
            "renaming",
            3,
            72,
            &format!("Renaming live container {} -> {} (zero interruption)...", base_name, old_name),
            Some(format!("Renaming {} -> {}", base_name, old_name)),
        );
        match docker_http_request(
            &sock_path,
            "POST",
            &format!("/containers/{}/rename?name={}", self_id, old_name),
            None,
            10,
        )
        .await
        {
            Ok((204, _)) | Ok((200, _)) => {}
            Ok((code, txt)) => {
                upd_bg.fail(&format!("Failed to rename live container (HTTP {}): {}", code, txt));
                return;
            }
            Err(e) => {
                upd_bg.fail(&format!("Failed to rename live container: {}", e));
                return;
            }
        }

        // Helper closure for automatic rollback
        let rollback = |sock: String, old_id: String, orig_name: String, maybe_new_id: Option<String>| async move {
            if let Some(nid) = maybe_new_id {
                let _ = docker_http_request(&sock, "POST", &format!("/containers/{}/stop?t=5", nid), None, 10).await;
                let _ = docker_http_request(&sock, "DELETE", &format!("/containers/{}?force=1", nid), None, 10).await;
            }
            let _ = docker_http_request(
                &sock,
                "POST",
                &format!("/containers/{}/rename?name={}", old_id, orig_name),
                None,
                10,
            )
            .await;
        };

        // 4. Create & Start new container under base_name alongside running old container
        upd_bg.update_step(
            "starting_new",
            4,
            80,
            &format!("Starting new container {} alongside {}...", base_name, old_name),
            Some(format!("Creating new slot {}", base_name)),
        );
        let new_id = match docker_http_request(
            &sock_path,
            "POST",
            &format!("/containers/create?name={}", base_name),
            Some(&create_body),
            15,
        )
        .await
        {
            Ok((201, body)) | Ok((200, body)) => match serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("Id").and_then(|x| x.as_str()).map(|s| s.to_string()))
            {
                Some(id) => id,
                None => {
                    rollback(sock_path.clone(), self_id.clone(), base_name.clone(), None).await;
                    upd_bg.fail("Docker create returned no container Id (rolled back cleanly)");
                    return;
                }
            },
            Ok((code, txt)) => {
                rollback(sock_path.clone(), self_id.clone(), base_name.clone(), None).await;
                upd_bg.fail(&format!("Create new container failed (HTTP {}): {} (rolled back)", code, txt));
                return;
            }
            Err(e) => {
                rollback(sock_path.clone(), self_id.clone(), base_name.clone(), None).await;
                upd_bg.fail(&format!("Create new container failed: {} (rolled back)", e));
                return;
            }
        };

        match docker_http_request(&sock_path, "POST", &format!("/containers/{}/start", new_id), None, 15).await {
            Ok((204, _)) | Ok((200, _)) | Ok((304, _)) => {}
            Ok((code, txt)) => {
                rollback(sock_path.clone(), self_id.clone(), base_name.clone(), Some(new_id)).await;
                upd_bg.fail(&format!("Start new container failed (HTTP {}): {} (rolled back)", code, txt));
                return;
            }
            Err(e) => {
                rollback(sock_path.clone(), self_id.clone(), base_name.clone(), Some(new_id)).await;
                upd_bg.fail(&format!("Start new container failed: {} (rolled back)", e));
                return;
            }
        }

        // 5. Verify dual-active overlap (old_running=true && new_running=true), reuseport=true, and /healthz version
        upd_bg.update_step(
            "verifying",
            5,
            88,
            "Verifying SO_REUSEPORT overlap and /healthz on new container...",
            Some(format!("Started new container {}, verifying overlap...", &new_id[..new_id.len().min(12)])),
        );

        let mut verified = false;
        let mut seen_reuseport = false;
        let mut seen_health_ver = false;
        let mut verified_old_running = false;
        let mut new_instance_id = String::new();
        let mut total_self_hits = 0usize;
        let mut total_other_ver_hits = 0usize;
        let mut total_req_errors = 0usize;
        let my_instance_id = crate::ops::instance_id();
        let health_url = format!("http://127.0.0.1:{}/healthz", health_port);
        // Must NOT reuse a keep-alive HTTP connection pool when probing a shared SO_REUSEPORT port:
        // if the first socket hashes onto `self`, pooling would pin all subsequent probes to `self`
        // for the entire 20s verification window instead of opening new TCP 4-tuples to hit the new slot.
        let probe_http = build_fresh_health_probe_client();

        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let new_running = match docker_http_request(&sock_path, "GET", &format!("/containers/{}/json", new_id), None, 5).await {
                Ok((200, b)) => serde_json::from_str::<Value>(&b)
                    .ok()
                    .and_then(|v| v.pointer("/State/Running").and_then(|x| x.as_bool()))
                    .unwrap_or(false),
                _ => false,
            };
            if !new_running {
                continue;
            }
            if !seen_reuseport {
                if let Ok((200, logs)) = docker_http_request(
                    &sock_path,
                    "GET",
                    &format!("/containers/{}/logs?stdout=1&stderr=1&tail=60", new_id),
                    None,
                    5,
                )
                .await
                {
                    if logs.contains("reuseport=true") {
                        seen_reuseport = true;
                    }
                }
            }
            if seen_reuseport && !seen_health_ver {
                let probe_res = probe_new_reuseport_instance(
                    &probe_http,
                    &health_url,
                    &my_instance_id,
                    expected_ver.as_deref(),
                    16,
                )
                .await;
                total_self_hits += probe_res.self_hits;
                total_other_ver_hits += probe_res.other_ver_hits;
                total_req_errors += probe_res.req_errors;
                if let Some(hid) = probe_res.matched_instance_id {
                    seen_health_ver = true;
                    new_instance_id = hid;
                }
            }
            if seen_reuseport && seen_health_ver {
                verified_old_running = match docker_http_request(&sock_path, "GET", &format!("/containers/{}/json", self_id), None, 5).await {
                    Ok((200, b)) => serde_json::from_str::<Value>(&b)
                        .ok()
                        .and_then(|v| v.pointer("/State/Running").and_then(|x| x.as_bool()))
                        .unwrap_or(false),
                    _ => false,
                };
                if verified_old_running {
                    verified = true;
                    break;
                }
            }
        }

        if !verified {
            rollback(sock_path.clone(), self_id.clone(), base_name.clone(), Some(new_id)).await;
            upd_bg.fail(&format!(
                "New container failed reuseport/healthz/instance overlap verification within 20s (reuseport={}, healthz_new={}, old_running={}, self_hits={}, other_ver={}, err={}; rolled back cleanly, 0ms downtime)",
                seen_reuseport,
                seen_health_ver,
                verified_old_running,
                total_self_hits,
                total_other_ver_hits,
                total_req_errors
            ));
            return;
        }

        // 6. Overlap verified! Mark completed so UI receives confirmation, disable restart policy on old, and drain old cleanly
        let inst_tag = if new_instance_id.is_empty() {
            "legacy".to_string()
        } else {
            new_instance_id.clone()
        };
        upd_bg.update_step(
            "completed",
            6,
            100,
            &format!(
                "Overlap verified (old_running={}, new_running=true, instance={}). Draining old container cleanly...",
                verified_old_running, inst_tag
            ),
            Some(format!(
                "Overlap verified (old_running={}, new_running=true, new_instance={}). Initiating 300s graceful drain...",
                verified_old_running, inst_tag
            )),
        );
        info!(
            "[self-update] Overlap verified for {} (old_running={}, new_instance={}). Draining old container {}...",
            final_image, verified_old_running, inst_tag, old_name
        );

        // Give browser poll enough time to receive `completed` before old container enters graceful drain
        tokio::time::sleep(Duration::from_millis(1800)).await;
        let _ = docker_http_request(
            &sock_path,
            "POST",
            &format!("/containers/{}/update", self_id),
            Some(r#"{"RestartPolicy":{"Name":"no"}}"#),
            8,
        )
        .await;
        if let Err(e) = docker_http_request(&sock_path, "POST", &format!("/containers/{}/stop?t=300", self_id), None, 310).await {
            warn!("[self-update] Stop old container returned: {}", e);
        }
    });

    Ok(snap)
}

fn build_fresh_health_probe_client() -> Client {
    Client::builder()
        .http1_only()
        .no_gzip()
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| Client::new())
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ReuseportProbeResult {
    matched_instance_id: Option<String>,
    self_hits: usize,
    other_ver_hits: usize,
    req_errors: usize,
}

async fn probe_new_reuseport_instance(
    probe_client: &Client,
    health_url: &str,
    my_instance_id: &str,
    expected_ver: Option<&str>,
    attempts: usize,
) -> ReuseportProbeResult {
    let mut res = ReuseportProbeResult::default();
    for _ in 0..attempts {
        match probe_client
            .get(health_url)
            .header(reqwest::header::CONNECTION, "close")
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(v) = resp.json::<Value>().await {
                    let hv = v.get("version").and_then(|x| x.as_str()).unwrap_or("");
                    let hid = v.get("instanceId").and_then(|x| x.as_str()).unwrap_or("");
                    // Reject our own process on the shared SO_REUSEPORT port.
                    // Older target images without `instanceId` report "" which is also != my_instance_id.
                    if hid == my_instance_id {
                        res.self_hits += 1;
                        continue;
                    }
                    let ver_ok = match expected_ver {
                        Some(exp) => hv == exp,
                        None => !hv.is_empty(),
                    };
                    if ver_ok {
                        res.matched_instance_id = Some(hid.to_string());
                        break;
                    } else {
                        res.other_ver_hits += 1;
                    }
                } else {
                    res.req_errors += 1;
                }
            }
            _ => {
                res.req_errors += 1;
            }
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_update_tag_and_cgroup_parser() {
        assert_eq!(validate_update_tag("latest").unwrap(), "latest");
        assert_eq!(validate_update_tag("v0.16.0").unwrap(), "v0.16.0");
        assert_eq!(validate_update_tag("0.16.1-rc1").unwrap(), "0.16.1-rc1");
        assert!(validate_update_tag("v0.16.0; rm -rf /").is_err());
        assert!(validate_update_tag("../evil").is_err());
        assert!(validate_update_tag("").is_err());

        let cgroup = "0::/system.slice/docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope\n";
        assert_eq!(
            extract_container_id_from_cgroup_text(cgroup).as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
    }

    #[test]
    fn test_parse_raw_http_chunked_and_plain() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nOK";
        let (code, body) = parse_raw_http_response(plain).unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, b"OK");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (code2, body2) = parse_raw_http_response(chunked).unwrap();
        assert_eq!(code2, 200);
        assert_eq!(body2, b"hello world");
    }

    #[test]
    fn test_is_strong_ops_password_guard() {
        assert!(!is_strong_ops_password(""));
        assert!(!is_strong_ops_password("short7"));
        assert!(!is_strong_ops_password("change_me_ops_password"));
        assert!(!is_strong_ops_password("PASSWORD"));
        assert!(!is_strong_ops_password("12345678"));
        assert!(is_strong_ops_password("Aigate#Prod2026!"));
    }

    #[test]
    fn test_parse_local_image_tags_json() {
        let raw = r#"[
            {"RepoTags":["ghcr.io/yukkcat/aigate:v0.16.3","ghcr.io/yukkcat/aigate:latest"]},
            {"RepoTags":["ghcr.io/yukkcat/aigate:v0.16.5","other/repo:v9.9.9"]},
            {"RepoTags":["ghcr.io/yukkcat/aigate:0.16.4","ghcr.io/yukkcat/aigate:v0.16.2"]},
            {"RepoTags":["ghcr.io/yukkcat/aigate:<none>"]}
        ]"#;
        let tags = parse_local_image_tags_json(raw, "ghcr.io/yukkcat/aigate");
        assert_eq!(tags, vec!["v0.16.5", "v0.16.4", "v0.16.3", "v0.16.2"]);
    }

    #[test]
    fn test_cloned_container_payload_injects_high_nofile_ulimit() {
        let info = json!({
            "Config": {
                "Env": ["PORT=18780"],
                "Labels": {"com.docker.compose.project": "aigate"}
            },
            "HostConfig": {
                "NetworkMode": "host"
            }
        });
        let payload = build_cloned_container_create_payload(&info, "ghcr.io/yukkcat/aigate:v0.1.3", "aigate", 12345);
        let ulimits = payload["HostConfig"]["Ulimits"].as_array().expect("ulimits array");
        assert_eq!(ulimits.len(), 1);
        assert_eq!(ulimits[0]["Name"], "nofile");
        assert_eq!(ulimits[0]["Soft"], 262_144);
        assert_eq!(ulimits[0]["Hard"], 524_288);
    }

    #[tokio::test]
    async fn test_probe_new_reuseport_instance_forces_fresh_tcp_connections() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local test listener");
        let addr = listener.local_addr().unwrap();

        let srv = tokio::spawn(async move {
            let mut accepted_conns = 0usize;
            let mut saw_close_headers = 0usize;
            while accepted_conns < 3 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                accepted_conns += 1;
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_txt = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                if req_txt.contains("connection: close") {
                    saw_close_headers += 1;
                }
                let body = if accepted_conns < 3 {
                    r#"{"ok":true,"version":"0.1.3","instanceId":"p1-oldslot"}"#
                } else {
                    r#"{"ok":true,"version":"0.1.4","instanceId":"p1-newslot"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            (accepted_conns, saw_close_headers)
        });

        let client = build_fresh_health_probe_client();
        let url = format!("http://{}/healthz", addr);
        let res = probe_new_reuseport_instance(&client, &url, "p1-oldslot", Some("0.1.4"), 10).await;
        let (accepted_conns, saw_close_headers) = srv.await.expect("join test server");

        assert_eq!(accepted_conns, 3, "each probe must open a distinct TCP connection");
        assert_eq!(saw_close_headers, 3, "each probe must send Connection: close");
        assert_eq!(res.self_hits, 2);
        assert_eq!(res.matched_instance_id.as_deref(), Some("p1-newslot"));
        assert_eq!(res.req_errors, 0);
    }
}
