pub mod banana;
pub mod banana_models;
pub mod cdn;
pub mod image_async;
pub mod oai;
pub mod video_adapter;

/// Safely finalizes an HTTP response builder without ever panicking on malformed upstream headers.
pub fn finalize_response(builder: axum::http::response::Builder, body: Body) -> Response {
    builder
        .body(body)
        .unwrap_or_else(|_| (StatusCode::BAD_GATEWAY, "Invalid upstream response headers").into_response())
}

use crate::config::{
    is_private_or_local_host, verify_secret_constant_time, AppConfig, RouteKind, SERVICE_NAME, SERVICE_VERSION,
};
use crate::media::{decode_base64_flexible, resolve_mime_and_ext};
use crate::ops::OpsState;
use crate::r2::MediaStorage;
use crate::tasks::TaskStore;
use anyhow::Result;
use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

pub const MAX_BODY_BYTES: usize = 96 * 1024 * 1024; // 96MB max request payload for multi-image/PDF/video

#[derive(Clone)]
pub struct GatewayState {
    pub cfg: Arc<AppConfig>,
    pub http: Client,
    pub storage: MediaStorage,
    pub tasks: TaskStore,
    pub ops: Arc<OpsState>,
}

#[derive(Debug, Clone)]
pub struct ResolvedMediaInput {
    pub bytes: Bytes,
    pub mime: String,
    pub ext: String,
}

/// Unforgeable Axum request extension inserted by `direct_peer_guard_middleware` on the dedicated
/// direct-peer TCP listener (`:18780`) after verifying the raw TCP peer `SocketAddr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedDirectPeer(pub std::net::IpAddr);

/// Harmless internal placeholder replacing validated `sk-aigate-...` secrets before entering
/// upstream relay handlers so virtual gateway keys can never leak to third-party origins.
pub const INTERNAL_GK_PLACEHOLDER_KEY: &str = "sk-aigate-local-internal";

/// Evaluates whether an unauthenticated (no `sk-aigate-...` Gateway Key) request came from a
/// genuinely trusted internal peer (direct-peer TCP listener, unproxied loopback/LAN socket,
/// or explicitly configured `DIRECT_PEER_ALLOW_IPS` via local reverse-proxy `$remote_addr`),
/// strictly rejecting spoofed `X-Forwarded-For: 127.0.0.1` / `CF-Connecting-IP` headers.
pub fn is_trusted_peer_request(req: &Request, cfg: &AppConfig) -> bool {
    if req.extensions().get::<TrustedDirectPeer>().is_some() {
        return true;
    }
    let headers = req.headers();
    let cf_ip = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let x_real = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let xff = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let fwd = headers
        .get("forwarded")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let has_proxy_headers = cf_ip.is_some() || x_real.is_some() || xff.is_some() || fwd.is_some();
    if !has_proxy_headers {
        if let Some(axum::extract::ConnectInfo(remote_addr)) =
            req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        {
            return cfg.is_allowed_direct_peer_ip(remote_addr.ip());
        }
        // In-process Router test harness without `into_make_service_with_connect_info` and zero proxy headers
        return true;
    }

    // Proxy headers present: NEVER trust loopback/private ranges in headers; every present edge IP
    // must match an explicitly configured peer IP in `direct_peer_allow_ips` / `dedicated_peer_ips`.
    if fwd.is_some() && x_real.is_none() && cf_ip.is_none() {
        return false;
    }
    let mut checked_any = false;
    for candidate in [x_real, cf_ip] {
        if let Some(raw_ip) = candidate {
            let Ok(parsed) = raw_ip.parse::<std::net::IpAddr>() else {
                return false;
            };
            if !cfg.is_explicitly_configured_peer_ip(parsed) {
                return false;
            }
            checked_any = true;
        }
    }
    if !checked_any {
        if let Some(xff_str) = xff {
            let Some(first_hop) = xff_str.split(',').next().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                return false;
            };
            let Ok(parsed) = first_hop.parse::<std::net::IpAddr>() else {
                return false;
            };
            return cfg.is_explicitly_configured_peer_ip(parsed);
        }
        return false;
    }
    true
}

pub fn is_root_standard_api_path(clean_path: &str) -> bool {
    clean_path == "/v1"
        || clean_path.starts_with("/v1/")
        || clean_path.starts_with("/v1beta/")
        || clean_path.starts_with("/v1alpha/")
        || clean_path.starts_with("/upload/v1beta/")
        || clean_path.starts_with("/upload/v1alpha/")
}

fn extract_model_from_url_path(path: &str) -> Option<String> {
    let idx = path.find("/models/")?;
    let after = &path[idx + "/models/".len()..];
    let raw = after
        .split([':', '/', '?'])
        .next()
        .unwrap_or("")
        .trim();
    if raw.is_empty() {
        None
    } else {
        Some(percent_decode_utf8(raw))
    }
}

fn scan_json_model_fast_slice(slice: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(slice);
    let mut rest = text.as_ref();
    while let Some(pos) = rest.find("\"model\"") {
        let after_key = &rest[pos + 7..];
        let trimmed = after_key.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let val_start = after_colon.trim_start();
            if let Some(after_quote) = val_start.strip_prefix('"') {
                let mut out = String::new();
                let mut chars = after_quote.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        if let Some(esc) = chars.next() {
                            out.push(esc);
                        }
                    } else if c == '"' {
                        let m = out.trim();
                        if !m.is_empty() && m.len() <= 160 {
                            return Some(m.to_string());
                        }
                        break;
                    } else {
                        out.push(c);
                        if out.len() > 160 {
                            break;
                        }
                    }
                }
            }
        }
        rest = after_key;
    }
    None
}

fn scan_multipart_model_fast(bytes: &[u8]) -> Option<String> {
    let window = &bytes[..bytes.len().min(64 * 1024)];
    let text = String::from_utf8_lossy(window);
    for marker in ["name=\"model\"", "name='model'"] {
        if let Some(idx) = text.find(marker) {
            let after = &text[idx + marker.len()..];
            if let Some(sep_pos) = after.find("\r\n\r\n").or_else(|| after.find("\n\n")) {
                let skip = if after[sep_pos..].starts_with("\r\n\r\n") { 4 } else { 2 };
                let val_region = &after[sep_pos + skip..];
                let line = val_region.lines().next().unwrap_or("").trim();
                if !line.is_empty() && !line.starts_with("--") && line.len() <= 160 {
                    return Some(line.to_string());
                }
            }
        }
    }
    if let Some(idx) = text.find("name=\"__payload\"") {
        let after = &text[idx..];
        if let Some(m) = scan_json_model_fast_slice(after.as_bytes()) {
            return Some(m);
        }
    }
    None
}

pub fn peek_request_model_hint(clean_path: &str, headers: &HeaderMap, body_opt: Option<&Bytes>) -> String {
    if let Some(m) = extract_model_from_url_path(clean_path) {
        return m;
    }
    let Some(bytes) = body_opt else {
        return String::new();
    };
    if bytes.is_empty() {
        return String::new();
    }
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ct.contains("multipart/form-data") {
        return scan_multipart_model_fast(bytes).unwrap_or_default();
    }
    if bytes.len() <= 256 * 1024 {
        if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
            if let Some(m) = v.get("model").and_then(|x| x.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                return m.to_string();
            }
        }
        return String::new();
    }
    let head_end = bytes.len().min(32 * 1024);
    if let Some(m) = scan_json_model_fast_slice(&bytes[..head_end]) {
        return m;
    }
    let tail_start = bytes.len().saturating_sub(32 * 1024);
    scan_json_model_fast_slice(&bytes[tail_start..]).unwrap_or_default()
}

fn strip_query_key_param(raw_query: Option<&str>) -> String {
    let Some(q) = raw_query else {
        return String::new();
    };
    let kept: Vec<&str> = q
        .trim_start_matches('?')
        .split('&')
        .filter(|kv| !kv.is_empty() && !kv.starts_with("key="))
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

async fn resolve_root_standard_route(
    state: &GatewayState,
    clean_path: &str,
    headers: &HeaderMap,
    model_hint: &str,
    gk_opt: Option<&crate::config::GatewayKeyEntry>,
) -> Result<crate::config::RouteConfig, Response> {
    let all_active = state.cfg.active_routes();
    let mut candidates: Vec<crate::config::RouteConfig> = all_active
        .iter()
        .filter(|r| !r.internal_alias && gk_opt.map_or(true, |gk| gk.allows_route(&r.prefix)))
        .cloned()
        .collect();
    if candidates.is_empty() {
        candidates = all_active
            .into_iter()
            .filter(|r| gk_opt.map_or(true, |gk| gk.allows_route(&r.prefix)))
            .collect();
    }
    if candidates.is_empty() {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "Gateway API key has no authorized routes",
            "permission_error",
        ));
    }

    // 1. Explicit caller route hint header (`X-Aigate-Route` / `X-Route-Prefix`)
    if let Some(exp_pfx) = headers
        .get("x-aigate-route")
        .or_else(|| headers.get("x-route-prefix"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
    {
        let norm_exp = if exp_pfx.starts_with('/') {
            exp_pfx.to_string()
        } else {
            format!("/{}", exp_pfx)
        };
        if let Some(found) = candidates.iter().find(|r| r.prefix.eq_ignore_ascii_case(&norm_exp)) {
            return Ok(found.clone());
        }
        return Err(json_error(
            StatusCode::FORBIDDEN,
            &format!("Route `{}` is not available or not authorized for this key", norm_exp),
            "permission_error",
        ));
    }

    // 2. Sticky task / operation ID lookup for prefix-less video, operation & interaction polling
    let sticky_id_opt = clean_path
        .strip_prefix("/v1beta/operations/")
        .or_else(|| clean_path.strip_prefix("/v1alpha/operations/"))
        .or_else(|| clean_path.strip_prefix("/v1beta/interactions/"))
        .or_else(|| clean_path.strip_prefix("/v1/interactions/"))
        .or_else(|| clean_path.strip_prefix("/v1/videos/"))
        .map(|rest| rest.split('/').next().unwrap_or("").trim())
        .filter(|s| !s.is_empty());
    if let Some(op_id) = sticky_id_opt {
        for rc in &candidates {
            if state.tasks.get_video_binding(&rc.prefix, op_id).await.is_some() {
                return Ok(rc.clone());
            }
        }
    }

    let low_path = clean_path.to_ascii_lowercase();
    let is_gemini_wire = low_path.starts_with("/v1beta/")
        || low_path.starts_with("/v1alpha/")
        || low_path.starts_with("/upload/v1beta/")
        || low_path.starts_with("/upload/v1alpha/");
    let is_video_wire = low_path == "/v1/videos"
        || low_path.starts_with("/v1/videos/")
        || low_path.contains("/video/")
        || low_path.contains("/operations/")
        || low_path.ends_with(":predictlongrunning");

    let route_supports_wire = |rc: &crate::config::RouteConfig| -> bool {
        let rule = state.cfg.resolve_route_rule(rc);
        let is_gem_vid_rule = matches!(
            rule.protocol.trim().to_ascii_lowercase().as_str(),
            "gemini_video" | "gemini-video"
        );
        if is_video_wire {
            return rule.video_async.is_active() || is_gem_vid_rule || matches!(rc.kind, RouteKind::GeminiDual);
        }
        if is_gemini_wire {
            return matches!(rc.kind, RouteKind::GeminiDual) || is_gem_vid_rule;
        }
        true
    };

    // 3. Key's configured `default_route` (if compatible with the request wire protocol)
    if let Some(gk) = gk_opt {
        if !gk.default_route.trim().is_empty() {
            if let Some(def_rc) = candidates
                .iter()
                .find(|r| r.prefix.eq_ignore_ascii_case(gk.default_route.trim()))
            {
                if route_supports_wire(def_rc)
                    && (model_hint.is_empty()
                        || state.ops.route_explicitly_matches_model(def_rc, model_hint)
                        || !candidates
                            .iter()
                            .any(|other| other.prefix != def_rc.prefix && route_supports_wire(other) && state.ops.route_explicitly_matches_model(other, model_hint)))
                {
                    return Ok(def_rc.clone());
                }
            }
        }
    }

    // 4. Single allowed route shortcut
    if candidates.len() == 1 {
        return Ok(candidates.remove(0));
    }

    // 5. Explicit model match across compatible routes
    if !model_hint.is_empty() {
        if let Some(matched) = candidates
            .iter()
            .find(|rc| route_supports_wire(rc) && state.ops.route_explicitly_matches_model(rc, model_hint))
        {
            return Ok(matched.clone());
        }
    }

    // 6. Protocol & model-family heuristic fallback
    let m_low = model_hint.trim().to_ascii_lowercase();
    let looks_gemini_model = m_low.starts_with("gemini-")
        || m_low.contains("banana")
        || m_low.contains("imagen")
        || m_low.starts_with("veo")
        || state.cfg.gemini_primary_model_map.contains_key(&m_low)
        || state.cfg.self_pool_model_map.contains_key(&m_low);

    if is_video_wire {
        if looks_gemini_model {
            if let Some(rc) = candidates.iter().find(|r| {
                let rule = state.cfg.resolve_route_rule(r);
                matches!(
                    rule.protocol.trim().to_ascii_lowercase().as_str(),
                    "gemini_video" | "gemini-video"
                ) || matches!(r.kind, RouteKind::GeminiDual)
            }) {
                return Ok(rc.clone());
            }
        }
        if let Some(rc) = candidates.iter().find(|r| route_supports_wire(r)) {
            return Ok(rc.clone());
        }
    }

    if is_gemini_wire || looks_gemini_model {
        if let Some(rc) = candidates
            .iter()
            .find(|r| matches!(r.kind, RouteKind::GeminiDual) && !r.is_self_pool)
        {
            return Ok(rc.clone());
        }
        if let Some(rc) = candidates.iter().find(|r| route_supports_wire(r)) {
            return Ok(rc.clone());
        }
    }

    if let Some(rc) = candidates.iter().find(|r| matches!(r.kind, RouteKind::OpenAi)) {
        return Ok(rc.clone());
    }
    Ok(candidates.remove(0))
}

pub fn percent_decode_utf8(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn percent_encode_ascii_header(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Extracts an optional inline group tag prefix `/@<group_name>/...` from the request path.
pub fn extract_inline_group_prefix(raw_path: &str) -> (Option<String>, String) {
    if let Some(after) = raw_path.strip_prefix("/@") {
        if let Some(slash_idx) = after.find('/') {
            let grp = percent_decode_utf8(&after[..slash_idx]).trim().to_string();
            let rest = after[slash_idx..].to_string();
            if !grp.is_empty() {
                return (Some(grp), rest);
            }
        }
    }
    (None, raw_path.to_string())
}

/// Reads the caller's explicit group tag from `/@<group>/...` inline prefix or `X-Fb-Group` / `X-Group` headers,
/// safely supporting both raw UTF-8 header bytes and percent-encoded UTF-8 strings.
pub fn extract_request_group_tag(headers: &HeaderMap, cfg: &AppConfig) -> Option<String> {
    let brand_fb = cfg.header_fb_group();
    let brand_grp = cfg.header_group();
    let candidates = [
        headers.get("x-aigate-inline-group"),
        headers.get(brand_fb.as_str()),
        headers.get("x-fb-group"),
        headers.get(brand_grp.as_str()),
        headers.get("x-group"),
    ];
    for hv_opt in candidates.into_iter().flatten() {
        let raw = String::from_utf8_lossy(hv_opt.as_bytes());
        let decoded = percent_decode_utf8(raw.trim()).trim().to_string();
        if !decoded.is_empty() {
            return Some(decoded);
        }
    }
    for suffix in ["-fb-group", "-group"] {
        for (hn, hv) in headers.iter() {
            let name = hn.as_str();
            if name.starts_with("x-") && name.ends_with(suffix) && name != "x-aigate-inline-group" {
                let mid = &name[2..name.len() - suffix.len()];
                if !mid.is_empty()
                    && mid.len() <= 32
                    && mid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    let raw = String::from_utf8_lossy(hv.as_bytes());
                    let decoded = percent_decode_utf8(raw.trim()).trim().to_string();
                    if !decoded.is_empty() {
                        return Some(decoded);
                    }
                }
            }
        }
    }
    None
}

pub fn detect_request_site(headers: &HeaderMap, cfg: &AppConfig) -> String {
    let brand_hdr = cfg.header_site();
    if let Some(explicit) = headers
        .get(brand_hdr.as_str())
        .or_else(|| headers.get("x-aigate-site"))
        .or_else(|| headers.get("x-gate2api-site"))
        .or_else(|| headers.get("x-site"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        return explicit;
    }
    for (hn, hv) in headers.iter() {
        let name = hn.as_str();
        if name.starts_with("x-") && name.ends_with("-site") && name.len() > 7 {
            let mid = &name[2..name.len() - 5];
            if mid.len() <= 32 && mid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                if let Some(s) = hv
                    .to_str()
                    .ok()
                    .map(|v| v.trim().to_ascii_lowercase())
                    .filter(|v| !v.is_empty())
                {
                    return s;
                }
            }
        }
    }

    // Dynamically match caller IP (CF-Connecting-IP / X-Real-IP / X-Forwarded-For) against configured monitorSites origins
    let forwarded_ip_str = headers
        .get("cf-connecting-ip")
        .or_else(|| headers.get("x-real-ip"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(',').next())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
        });

    if let Some(ip_raw) = forwarded_ip_str {
        for ms in cfg.active_monitor_sites() {
            if let Ok(u) = Url::parse(ms.origin.trim()) {
                if let Some(h) = u.host_str() {
                    if h.eq_ignore_ascii_case(ip_raw) && h != "127.0.0.1" && h != "localhost" {
                        return ms.id;
                    }
                }
            }
        }
        if let Ok(parsed_ip) = ip_raw.parse::<std::net::IpAddr>() {
            return cfg.classify_peer_site(parsed_ip).to_string();
        }
    }

    "dedicated".to_string()
}

pub fn extract_public_origin(headers: &HeaderMap, cfg: &AppConfig) -> String {
    let active_media = cfg.active_public_media_origin();
    if !active_media.is_empty() {
        return active_media;
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1");
    format!("{}://{}", proto, host)
}

pub fn resolve_dynamic_upstream_origin(
    headers: &HeaderMap,
    cfg: &AppConfig,
    default_origin: &str,
    allow_all_with_token: bool,
) -> Result<String, String> {
    let raw_override = headers
        .get("x-upstream-origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .trim_end_matches('/');

    if raw_override.is_empty() {
        if default_origin.trim().is_empty() {
            return Err("Upstream origin is not configured for this route".into());
        }
        return Ok(default_origin.trim().trim_end_matches('/').to_string());
    }

    if cfg.is_allowed_upstream_origin(raw_override) {
        return Ok(raw_override.to_string());
    }

    if allow_all_with_token {
        let provided_tok = headers
            .get("x-bridge-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim();
        if !verify_secret_constant_time(provided_tok, &cfg.bridge_secret) {
            return Err("Disallowed X-Upstream-Origin (provide valid X-Bridge-Token for custom origins)".into());
        }
        let parsed = Url::parse(raw_override).map_err(|_| "Malformed X-Upstream-Origin URL".to_string())?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err("Invalid X-Upstream-Origin scheme".into());
        }
        let host = parsed.host_str().unwrap_or("");
        if is_private_or_local_host(host) {
            return Err("Invalid or private X-Upstream-Origin".into());
        }
        let mut clean = format!("{}://{}", parsed.scheme(), host);
        if let Some(port) = parsed.port() {
            clean.push_str(&format!(":{}", port));
        }
        return Ok(clean);
    }

    Err("Disallowed X-Upstream-Origin".into())
}

pub fn parse_optional_model_map(headers: &HeaderMap) -> Option<HashMap<String, String>> {
    let raw = headers.get("x-model-map").and_then(|v| v.to_str().ok())?.trim();
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str::<HashMap<String, String>>(raw).ok()
}

pub fn build_effective_model_map(
    rule_map: &std::collections::BTreeMap<String, String>,
    route_map: &std::collections::BTreeMap<String, String>,
    headers: &HeaderMap,
) -> Option<HashMap<String, String>> {
    build_effective_model_map_with_pool(rule_map, None, route_map, headers)
}

/// Resolves effective model aliasing with clear precedence:
/// `rule.compat.model_map` < `primary_pool.model_map` < `route.model_map` < `X-Model-Map` header.
pub fn build_effective_model_map_with_pool(
    rule_map: &std::collections::BTreeMap<String, String>,
    pool_map: Option<&HashMap<String, String>>,
    route_map: &std::collections::BTreeMap<String, String>,
    headers: &HeaderMap,
) -> Option<HashMap<String, String>> {
    let mut merged = HashMap::new();
    for (k, v) in rule_map {
        let kt = k.trim();
        let vt = v.trim();
        if !kt.is_empty() && !vt.is_empty() {
            merged.insert(kt.to_string(), vt.to_string());
        }
    }
    if let Some(pm) = pool_map {
        for (k, v) in pm {
            let kt = k.trim();
            let vt = v.trim();
            if !kt.is_empty() && !vt.is_empty() {
                merged.insert(kt.to_string(), vt.to_string());
            }
        }
    }
    for (k, v) in route_map {
        let kt = k.trim();
        let vt = v.trim();
        if !kt.is_empty() && !vt.is_empty() {
            merged.insert(kt.to_string(), vt.to_string());
        }
    }
    if let Some(hdr_map) = parse_optional_model_map(headers) {
        for (k, v) in hdr_map {
            let kt = k.trim();
            let vt = v.trim();
            if !kt.is_empty() && !vt.is_empty() {
                merged.insert(kt.to_string(), vt.to_string());
            }
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}

pub fn lookup_model_map_ci(mm: Option<&HashMap<String, String>>, model: &str) -> Option<String> {
    let map = mm?;
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = map.get(trimmed) {
        let v = exact.trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    map.iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(trimmed))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn is_youtube_url(s: &str) -> bool {
    let Ok(u) = Url::parse(s.trim()) else {
        return false;
    };
    let Some(host) = u.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == "youtu.be" || h == "youtube.com" || h.ends_with(".youtube.com")
}

pub async fn safe_fetch_external_bytes(http: &Client, url_str: &str) -> Option<(Bytes, String)> {
    let parsed = Url::parse(url_str.trim()).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    if is_private_or_local_host(parsed.host_str().unwrap_or("")) {
        return None;
    }
    for attempt in 0..2 {
        let resp = match http
            .get(parsed.clone())
            .timeout(std::time::Duration::from_secs(30))
            .header(
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            )
            .header("Accept", "image/avif,image/webp,image/apng,image/svg+xml,image/*,application/pdf,video/*,*/*;q=0.8")
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                if attempt == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    continue;
                }
                return None;
            }
        };
        if !resp.status().is_success() {
            let st = resp.status().as_u16();
            if attempt == 0 && (st == 429 || st >= 500) {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                continue;
            }
            return None;
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if let Ok(data) = resp.bytes().await {
            if !data.is_empty() {
                return Some((data, ct));
            }
        }
        if attempt == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
    None
}

pub async fn resolve_input_media_bytes(raw_ref: &str, state: &GatewayState) -> Option<ResolvedMediaInput> {
    let s = raw_ref.trim();
    if s.is_empty() || is_youtube_url(s) {
        return None;
    }

    // 1. Direct internal /f/{key} zero-HTTP read (handles public_media_origin & direct internal peer URLs)
    let active_pub_media = state.cfg.active_public_media_origin();
    let direct_key_opt = s
        .strip_prefix(&format!("{}/f/", active_pub_media.trim_end_matches('/')))
        .or_else(|| {
            s.split_once("/f/")
                .map(|(_, tail)| tail.split('?').next().unwrap_or(tail))
                .filter(|k| crate::r2::MediaStorage::is_valid_media_key(k))
        });
    if let Some(key) = direct_key_opt {
        if let Ok(Some((bytes, ct))) = state.storage.get_media_bytes_direct(key).await {
            let sample = &bytes[..bytes.len().min(64)];
            let (mime, ext) = resolve_mime_and_ext(&ct, key, sample);
            return Some(ResolvedMediaInput {
                bytes,
                mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
                ext: if ext == "bin" { "png".into() } else { ext },
            });
        }
    }

    // 2. Data URI (data:<mime>;base64,...)
    if s.len() > 16 && (s.starts_with("data:") || s.starts_with("DATA:")) {
        let head = &s[..s.len().min(256)].to_ascii_lowercase();
        if let Some(semi_idx) = head.find(";base64,") {
            if semi_idx > 4 {
                let raw_mime = s[5..semi_idx].split(';').next().unwrap_or("").trim();
                let decoded = decode_base64_flexible(&s[semi_idx + 8..]).ok()?;
                let sample = &decoded[..decoded.len().min(64)];
                let (mime, ext) = resolve_mime_and_ext(raw_mime, "", sample);
                return Some(ResolvedMediaInput {
                    bytes: Bytes::from(decoded),
                    mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
                    ext: if ext == "bin" { "png".into() } else { ext },
                });
            }
        }
    }

    // 3. External HTTP/HTTPS URL
    if s.starts_with("http://") || s.starts_with("https://") {
        let (bytes, ct) = safe_fetch_external_bytes(&state.http, s).await?;
        let path_part = Url::parse(s).ok().map(|u| u.path().to_string()).unwrap_or_default();
        let sample = &bytes[..bytes.len().min(64)];
        let (mime, ext) = resolve_mime_and_ext(&ct, &path_part, sample);
        return Some(ResolvedMediaInput {
            bytes,
            mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
            ext: if ext == "bin" { "png".into() } else { ext },
        });
    }

    // 4. Raw Base64 string
    if s.len() >= 64 && !s.contains(' ') {
        let decoded = decode_base64_flexible(s).ok()?;
        let sample = &decoded[..decoded.len().min(64)];
        let (mime, ext) = resolve_mime_and_ext("", "", sample);
        return Some(ResolvedMediaInput {
            bytes: Bytes::from(decoded),
            mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
            ext: if ext == "bin" { "png".into() } else { ext },
        });
    }

    None
}

pub fn collect_json_ref_candidates(payload: &Value) -> Vec<String> {
    collect_json_ref_candidates_with_compat(payload, true)
}

pub fn collect_json_ref_candidates_with_compat(payload: &Value, accept_extended_aliases: bool) -> Vec<String> {
    let mut out = Vec::new();
    let Some(obj) = payload.as_object() else {
        return out;
    };
    let mut push_val = |v: &Value| {
        match v {
            Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
            Value::Array(arr) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        if !s.trim().is_empty() {
                            out.push(s.trim().to_string());
                        }
                    } else if let Some(u) = item
                        .get("image_url")
                        .or_else(|| item.get("url"))
                        .or_else(|| item.get("file_url"))
                        .or_else(|| item.get("video_url"))
                        .and_then(|x| x.as_str())
                    {
                        if !u.trim().is_empty() {
                            out.push(u.trim().to_string());
                        }
                    }
                }
            }
            Value::Object(m) => {
                if let Some(u) = m
                    .get("image_url")
                    .or_else(|| m.get("url"))
                    .or_else(|| m.get("file_url"))
                    .or_else(|| m.get("video_url"))
                    .and_then(|x| x.as_str())
                {
                    if !u.trim().is_empty() {
                        out.push(u.trim().to_string());
                    }
                }
            }
            _ => {}
        }
    };

    let keys: &[&str] = if accept_extended_aliases {
        &[
            "image",
            "images",
            "image_url",
            "reference_images",
            "file",
            "files",
            "file_url",
            "video",
            "video_url",
            "youtube_url",
        ]
    } else {
        &["image"]
    };
    for key in keys {
        if let Some(val) = obj.get(*key) {
            push_val(val);
        }
    }
    out
}

pub fn extract_readable_error(raw_text: &str, status: u16) -> String {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return format!("Image generation failed ({})", status);
    }
    if let Ok(j) = serde_json::from_str::<Value>(trimmed) {
        if let Some(err) = j.get("error") {
            if let Some(s) = err.as_str() {
                if !s.trim().is_empty() {
                    return truncate_chars(s.trim(), 500);
                }
            }
            if let Some(m) = err.get("message").and_then(|v| v.as_str()) {
                if !m.trim().is_empty() {
                    return truncate_chars(m.trim(), 500);
                }
            }
        }
        for k in ["public_error", "message"] {
            if let Some(m) = j.get(k).and_then(|v| v.as_str()) {
                if !m.trim().is_empty() {
                    return truncate_chars(m.trim(), 500);
                }
            }
        }
    }
    truncate_chars(trimmed, 500)
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Parses JSON inline for normal payloads (< 256 KB) and offloads multi-megabyte base64 image JSON
/// payloads onto Tokio's blocking CPU thread pool so async socket workers never stall under 500+ concurrency.
pub async fn parse_json_str_nonblocking(raw: String) -> (String, Option<Value>) {
    if raw.len() < 256 * 1024 {
        let parsed = serde_json::from_str::<Value>(&raw).ok();
        return (raw, parsed);
    }
    match tokio::task::spawn_blocking(move || {
        let parsed = serde_json::from_str::<Value>(&raw).ok();
        (raw, parsed)
    })
    .await
    {
        Ok(pair) => pair,
        Err(_) => (String::new(), None),
    }
}

pub fn fresh_relay_http_client() -> &'static reqwest::Client {
    static FRESH_HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    FRESH_HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .http1_only()
            .no_gzip()
            .pool_max_idle_per_host(0)
            .tcp_nodelay(true)
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(1800))
            .build()
            .expect("failed to build fresh_relay_http_client")
    })
}

pub fn is_reqwest_timeout(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.to_string().to_ascii_lowercase().contains("timed out")
}

/// Classifies a transport-level failure into a clean, desensitized `(StatusCode, message)` pair
/// without exposing internal upstream URLs, IPs, ports, or paths.
pub fn classify_transport_error_str(
    raw: &str,
    is_timeout_hint: bool,
    is_connect_hint: bool,
) -> (StatusCode, &'static str) {
    let low = raw.to_ascii_lowercase();
    if low.contains("too many open files") || low.contains("os error 24") {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Gateway busy (socket descriptor limit reached), please retry",
        );
    }
    if is_connect_hint && (is_timeout_hint || low.contains("timed out")) {
        return (
            StatusCode::GATEWAY_TIMEOUT,
            "Upstream TCP connect timed out, please retry",
        );
    }
    if is_timeout_hint || low.contains("timed out") || low.contains("deadline has elapsed") {
        return (
            StatusCode::GATEWAY_TIMEOUT,
            "Upstream generation timed out, please retry",
        );
    }
    if low.contains("connection refused") || low.contains("os error 111") || low.contains("os error 61") {
        return (
            StatusCode::BAD_GATEWAY,
            "Upstream service connection refused, please retry",
        );
    }
    if low.contains("dns error")
        || low.contains("failed to lookup address")
        || low.contains("name or service not known")
        || low.contains("nodename nor servname")
    {
        return (
            StatusCode::BAD_GATEWAY,
            "Upstream DNS resolution failed, please retry",
        );
    }
    if low.contains("tls")
        || low.contains("ssl")
        || low.contains("certificate")
        || low.contains("handshake")
    {
        return (
            StatusCode::BAD_GATEWAY,
            "Upstream TLS handshake failed, please retry",
        );
    }
    if low.contains("connection reset")
        || low.contains("broken pipe")
        || low.contains("connection closed before message")
        || low.contains("unexpected eof")
        || low.contains("channel closed")
        || low.contains("body write aborted")
    {
        return (
            StatusCode::BAD_GATEWAY,
            "Upstream connection closed unexpectedly before response completed, please retry",
        );
    }
    if is_connect_hint {
        return (
            StatusCode::BAD_GATEWAY,
            "Upstream TCP connection failed, please retry",
        );
    }
    (
        StatusCode::BAD_GATEWAY,
        "Upstream network transport error, please retry",
    )
}

pub fn classify_reqwest_transport_error(err: &reqwest::Error) -> (StatusCode, &'static str) {
    let mut full = err.to_string();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    while let Some(src) = cur {
        full.push_str(": ");
        full.push_str(&src.to_string());
        cur = src.source();
    }
    classify_transport_error_str(&full, err.is_timeout(), err.is_connect())
}

pub fn build_oai_net_error_response(err: &reqwest::Error) -> Response {
    let (st, msg) = classify_reqwest_transport_error(err);
    let err_type = if st == StatusCode::SERVICE_UNAVAILABLE {
        "server_error"
    } else {
        "api_error"
    };
    (
        st,
        Json(json!({
            "error": {
                "message": msg,
                "type": err_type,
            }
        })),
    )
        .into_response()
}

pub fn json_error(status: StatusCode, msg: &str, err_type: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": msg,
                "type": err_type,
            }
        })),
    )
        .into_response()
}

pub fn extract_embedded_upstream_error(parsed: &Value) -> Option<(u16, String)> {
    let obj = parsed.as_object()?;
    let is_async_task_envelope = obj.get("object").and_then(|v| v.as_str()) == Some("video")
        || (obj.contains_key("name") && obj.get("done").and_then(|v| v.as_bool()).is_some());
    if is_async_task_envelope {
        return None;
    }
    if let Some(err) = obj.get("error") {
        let non_empty_err = match err {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::String(s) => !s.trim().is_empty(),
            Value::Object(m) => !m.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Number(_) => true,
        };
        if non_empty_err {
            let code = err
                .get("code")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok())))
                .unwrap_or(502) as u16;
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .or_else(|| err.as_str())
                .unwrap_or("Upstream returned embedded error")
                .to_string();
            let st = if (400..600).contains(&code) { code } else { 502 };
            return Some((st, msg));
        }
    }
    if let Some(code) = obj.get("code").and_then(|v| v.as_i64()) {
        if (400..600).contains(&code) && !obj.contains_key("candidates") && !obj.contains_key("data") {
            let msg = obj
                .get("message")
                .or_else(|| obj.get("msg"))
                .and_then(|v| v.as_str())
                .unwrap_or("Upstream error")
                .to_string();
            return Some((code as u16, msg));
        }
    }
    None
}

pub fn classify_metric_route_group(pathname: &str, cfg: &AppConfig) -> String {
    if pathname == "/async-image/submit"
        || pathname == "/v1/images/tasks"
        || pathname.ends_with("/v1/images/tasks")
    {
        return "async_submit".into();
    }
    if pathname.starts_with("/async-image/") || pathname.contains("/v1/images/tasks/") {
        return "async_poll".into();
    }
    if pathname.starts_with("/f/") {
        return "media_cdn".into();
    }
    if pathname == "/relay" || pathname == "/media/ingest" {
        return "relay".into();
    }
    for r in cfg.active_routes() {
        if !r.asset_proxy_prefix.trim().is_empty() && pathname.starts_with(r.asset_proxy_prefix.trim()) {
            return "media_cdn".into();
        }
        if pathname == r.prefix || pathname.starts_with(&format!("{}/", r.prefix)) {
            if r.dual_protocol {
                let low = pathname.to_ascii_lowercase();
                if r.is_self_pool {
                    return if !r.metric_route_id.is_empty() { r.metric_route_id } else { "banana_as".into() };
                }
                if !r.metric_route_id.is_empty() && r.metric_route_id != "banana_b64" {
                    return r.metric_route_id;
                }
                return if low.ends_with(":generatecontent") || low.ends_with(":streamgeneratecontent") {
                    "banana_b64".into()
                } else {
                    "banana_url".into()
                };
            }
            if !r.metric_route_id.is_empty() {
                return r.metric_route_id;
            }
            return r.id;
        }
    }
    "other".into()
}

pub(crate) fn canonicalize_group_tag(tag: &str, cfg: &AppConfig) -> String {
    let t = tag.trim();
    if let Some(mapped) = cfg.resolve_group_alias("", t) {
        return mapped;
    }
    for fg in &cfg.fallback_group_defs {
        if fg.key.eq_ignore_ascii_case(t) && !fg.label.trim().is_empty() {
            return fg.label.trim().to_string();
        }
    }
    t.to_string()
}

/// Resolves the canonical `New-API` group name for live gateway in-flight concurrency attribution.
pub fn resolve_request_native_group(
    headers: &HeaderMap,
    pathname: &str,
    _site: &str,
    route_group: &str,
    cfg: &AppConfig,
) -> Option<String> {
    if matches!(
        route_group,
        "async_submit" | "async_poll" | "media_cdn" | "relay" | "other"
    ) {
        return None;
    }
    if let Some(tag) = extract_request_group_tag(headers, cfg) {
        let canon = canonicalize_group_tag(&tag, cfg);
        if !canon.is_empty() {
            return Some(canon);
        }
    }
    for r in cfg.active_routes() {
        if pathname == r.prefix || pathname.starts_with(&format!("{}/", r.prefix)) {
            let sub = &pathname[r.prefix.len()..];
            let is_oai_sub = sub.contains("/images/") || sub.contains("/chat/completions") || sub.contains("/responses");
            let grp = if is_oai_sub && !r.oai_fallback_group.trim().is_empty() {
                canonicalize_group_tag(&r.oai_fallback_group, cfg)
            } else if !r.fallback_group.trim().is_empty() {
                canonicalize_group_tag(&r.fallback_group, cfg)
            } else if !r.label.trim().is_empty() {
                r.label
                    .split(" - ")
                    .next()
                    .unwrap_or(&r.label)
                    .trim()
                    .trim_end_matches(" 分组")
                    .to_string()
            } else {
                String::new()
            };
            if !grp.is_empty() {
                return Some(grp);
            }
        }
    }
    None
}

pub async fn handle_gateway_entry(State(state): State<GatewayState>, mut req: Request) -> Response {
    let raw_path = req.uri().path().to_string();
    if raw_path == "/healthz" {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "service": SERVICE_NAME,
                "version": SERVICE_VERSION,
                "buildId": crate::ops::BUILD_ID,
                "instanceId": crate::ops::instance_id(),
                "runtime": "rust-tokio",
            })),
        )
            .into_response();
    }

    // Never allow external callers to spoof internal GatewayKey state headers
    req.headers_mut().remove("x-aigate-gk-authed");
    req.headers_mut().remove("x-aigate-gk-id");
    req.headers_mut().remove("x-aigate-caller-hash");

    let (inline_grp, mut path) = extract_inline_group_prefix(&raw_path);
    if let Some(grp) = inline_grp {
        let enc = percent_encode_ascii_header(&grp);
        if let Ok(hv) = axum::http::HeaderValue::from_str(&enc) {
            req.headers_mut().insert("x-aigate-inline-group", hv);
        }
    }

    let is_public_or_bridge_bypass = path.starts_with("/f/")
        || path == "/relay"
        || path == "/media/ingest"
        || state
            .cfg
            .active_routes()
            .iter()
            .any(|r| !r.asset_proxy_prefix.trim().is_empty() && path.starts_with(r.asset_proxy_prefix.trim()));

    let mut gk_lease_opt: Option<crate::ops::GatewayKeyLeaseGuard> = None;

    if !is_public_or_bridge_bypass {
        let method = req.method().clone();
        let raw_query_str = req.uri().query().map(|q| format!("?{}", q)).unwrap_or_default();
        let creds_opt = crate::relay::video_adapter::extract_unified_caller_credentials(req.headers(), &raw_query_str);
        let matched_gk = creds_opt
            .as_ref()
            .and_then(|(_, raw_key)| state.cfg.find_matching_gateway_key(raw_key));

        let is_async_img_root = path == "/async-image/submit"
            || path == "/v1/images/tasks"
            || path.starts_with("/async-image/tasks/")
            || path.starts_with("/v1/images/tasks/");

        let explicit_route_opt = state
            .cfg
            .active_routes()
            .into_iter()
            .find(|r| path == r.prefix || path.starts_with(&format!("{}/", r.prefix)));

        let is_root_std = explicit_route_opt.is_none() && !is_async_img_root && is_root_standard_api_path(&path);

        if explicit_route_opt.is_some() || is_async_img_root || is_root_std {
            // Validate GatewayKey enabled status first before touching request body
            if let Some(ref gk) = matched_gk {
                if !gk.enabled {
                    return json_error(
                        StatusCode::UNAUTHORIZED,
                        "Gateway API key is disabled",
                        "authentication_error",
                    );
                }
                if let Some(ref rc) = explicit_route_opt {
                    if !gk.allows_route(&rc.prefix) {
                        return json_error(
                            StatusCode::FORBIDDEN,
                            &format!("Gateway API key is not authorized for route `{}`", rc.prefix),
                            "permission_error",
                        );
                    }
                }
            } else {
                // Caller did NOT present a configured Gateway Key
                let requires_key = if let Some(ref rc) = explicit_route_opt {
                    state.cfg.active_require_gateway_key() && state.ops.route_is_managed(rc)
                } else {
                    state.cfg.active_require_gateway_key() && state.ops.any_route_is_managed()
                };
                if requires_key {
                    let trusted_compat = state.cfg.active_allow_trusted_peers_compat()
                        && is_trusted_peer_request(&req, &state.cfg);
                    if !trusted_compat {
                        return json_error(
                            StatusCode::UNAUTHORIZED,
                            "Invalid or missing gateway API key",
                            "authentication_error",
                        );
                    }
                }
            }

            // Handle root `GET /v1/models` and `GET /v1beta/models` aggregated model discovery directly
            if is_root_std && (method == Method::GET || method == Method::HEAD) {
                let norm_p = path.trim_end_matches('/');
                if norm_p == "/v1/models" {
                    let models = state.ops.aggregated_models_for_gateway_key(matched_gk.as_ref());
                    let owned_by = state.cfg.brand_slug.clone();
                    let data: Vec<Value> = models
                        .into_iter()
                        .map(|m| {
                            json!({
                                "id": m,
                                "object": "model",
                                "created": 1735689600,
                                "owned_by": owned_by,
                            })
                        })
                        .collect();
                    return (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({ "object": "list", "data": data })),
                    )
                        .into_response();
                }
                if norm_p == "/v1beta/models" || norm_p == "/v1alpha/models" {
                    let models = state.ops.aggregated_models_for_gateway_key(matched_gk.as_ref());
                    let data: Vec<Value> = models
                        .into_iter()
                        .map(|m| {
                            json!({
                                "name": format!("models/{}", m),
                                "version": "001",
                                "displayName": m,
                                "supportedGenerationMethods": ["generateContent", "streamGenerateContent"],
                            })
                        })
                        .collect();
                    return (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({ "models": data })),
                    )
                        .into_response();
                }
            }

            // Peek model hint (reading body once in O(1) Bytes only when needed for model ACL or root auto-routing)
            let needs_body_model_peek = extract_model_from_url_path(&path).is_none()
                && !is_async_img_root
                && matches!(method, Method::POST | Method::PUT | Method::PATCH)
                && (is_root_std || matched_gk.as_ref().map_or(false, |gk| !gk.allowed_models.is_empty()));

            let model_hint = if needs_body_model_peek {
                let (parts, body) = req.into_parts();
                match to_bytes(body, MAX_BODY_BYTES).await {
                    Ok(bytes) => {
                        let m = peek_request_model_hint(&path, &parts.headers, Some(&bytes));
                        req = Request::from_parts(parts, Body::from(bytes));
                        m
                    }
                    Err(_) => {
                        return json_error(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "Request body exceeds maximum allowed size",
                            "invalid_request_error",
                        );
                    }
                }
            } else {
                peek_request_model_hint(&path, req.headers(), None)
            };

            if let Some(ref gk) = matched_gk {
                if !model_hint.is_empty() && !gk.allows_model(&model_hint) {
                    return json_error(
                        StatusCode::FORBIDDEN,
                        &format!("Gateway API key is not authorized for model `{}`", model_hint),
                        "permission_error",
                    );
                }
            }

            // Resolve prefix-less root `/v1/*` / `/v1beta/*` to concrete target route prefix
            if is_root_std {
                match resolve_root_standard_route(&state, &path, req.headers(), &model_hint, matched_gk.as_ref()).await
                {
                    Ok(target_rc) => {
                        path = format!("{}{}", target_rc.prefix, path);
                    }
                    Err(err_resp) => return err_resp,
                }
            }

            // Acquire per-key concurrency lease, apply site attribution, and scrub virtual key before upstream relay
            if let Some(gk) = matched_gk {
                match state.ops.try_acquire_gateway_key_lease(&gk) {
                    Ok(lease) => gk_lease_opt = Some(lease),
                    Err(_) => {
                        return json_error(
                            StatusCode::TOO_MANY_REQUESTS,
                            &format!(
                                "Gateway API key concurrency limit reached (max_inflight={})",
                                gk.max_inflight
                            ),
                            "rate_limit_error",
                        );
                    }
                }

                if !gk.site.trim().is_empty() {
                    let resolved_site = state.ops.resolve_site_id(&gk.site);
                    let site_val = if resolved_site == "all" {
                        gk.site.trim().to_ascii_lowercase()
                    } else {
                        resolved_site
                    };
                    if let Ok(hv) = axum::http::HeaderValue::from_str(&site_val) {
                        if let Ok(hn) = axum::http::header::HeaderName::from_bytes(state.cfg.header_site().as_bytes()) {
                            req.headers_mut().insert(hn, hv.clone());
                        }
                        req.headers_mut().insert("x-site", hv);
                    }
                }

                let caller_hash = TaskStore::hash_auth(&gk.key);
                req.headers_mut()
                    .insert("x-aigate-gk-authed", axum::http::HeaderValue::from_static("1"));
                if let Ok(hv) = axum::http::HeaderValue::from_str(&gk.id) {
                    req.headers_mut().insert("x-aigate-gk-id", hv);
                }
                if let Ok(hv) = axum::http::HeaderValue::from_str(&caller_hash) {
                    req.headers_mut().insert("x-aigate-caller-hash", hv);
                }
                req.headers_mut().remove("x-goog-api-key");
                if let Ok(hv) = axum::http::HeaderValue::from_str(&format!("Bearer {}", INTERNAL_GK_PLACEHOLDER_KEY)) {
                    req.headers_mut().insert(header::AUTHORIZATION, hv);
                }
                if req.uri().query().map_or(false, |q| q.contains("key=")) {
                    let clean_q = strip_query_key_param(req.uri().query());
                    let next_uri_str = format!("{}{}", req.uri().path(), clean_q);
                    if let Ok(next_uri) = next_uri_str.parse::<axum::http::Uri>() {
                        *req.uri_mut() = next_uri;
                    }
                }
            }
        }
    }

    let site = detect_request_site(req.headers(), &state.cfg);
    let route_group = classify_metric_route_group(&path, &state.cfg);
    let native_grp = resolve_request_native_group(req.headers(), &path, &site, &route_group, &state.cfg);
    let mut tracker = state
        .ops
        .begin_request_with_group(&site, &route_group, native_grp.as_deref());
    let resp = dispatch_gateway_inner(&state, req, &path, &site, &mut tracker).await;
    let metric_status = if resp.headers().contains_key("x-aigate-safety") {
        451
    } else {
        resp.status().as_u16()
    };
    if let Some(mut gk_lease) = gk_lease_opt {
        gk_lease.finish(metric_status);
    }
    tracker.complete(metric_status);
    resp
}

pub async fn dispatch_internal_subrequest(
    state: &GatewayState,
    method: Method,
    path_and_query: &str,
    mut headers: HeaderMap,
    body_bytes: Bytes,
    site: &str,
) -> Response {
    let (raw_p, q_part) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, format!("?{}", q)),
        None => (path_and_query, String::new()),
    };
    let (inline_grp, clean_path) = extract_inline_group_prefix(raw_p);
    if let Some(grp) = inline_grp {
        let enc = percent_encode_ascii_header(&grp);
        if let Ok(hv) = axum::http::HeaderValue::from_str(&enc) {
            headers.insert("x-aigate-inline-group", hv);
        }
    }
    let clean_uri = format!("{}{}", clean_path, q_part);
    let route_group = classify_metric_route_group(&clean_path, &state.cfg);
    let native_grp = resolve_request_native_group(&headers, &clean_path, site, &route_group, &state.cfg);
    let mut req_builder = Request::builder().method(method).uri(&clean_uri);
    if let Some(hmap) = req_builder.headers_mut() {
        *hmap = headers;
    }
    let req = req_builder
        .body(Body::from(body_bytes))
        .unwrap_or_else(|_| Request::new(Body::empty()));
    let mut tracker = state
        .ops
        .begin_request_with_group(site, &route_group, native_grp.as_deref());
    let resp = dispatch_route_prefixes(state, req, &clean_path, &q_part, site, &mut tracker).await;
    let metric_status = if resp.headers().contains_key("x-aigate-safety") {
        451
    } else {
        resp.status().as_u16()
    };
    tracker.complete(metric_status);
    resp
}

async fn dispatch_route_prefixes(
    state: &GatewayState,
    req: Request,
    path: &str,
    query: &str,
    site: &str,
    tracker: &mut crate::ops::RequestTracker,
) -> Response {
    for route_cfg in state.cfg.active_routes() {
        let pfx_slash = format!("{}/", route_cfg.prefix);
        if path.starts_with(&pfx_slash) {
            let sub_path = &path[route_cfg.prefix.len()..];
            let ch_guard = state.ops.begin_channel_attempt(&route_cfg.prefix);
            let resp = match route_cfg.kind {
                RouteKind::GeminiDual => {
                    banana::handle_banana_relay(state, req, route_cfg, sub_path, query, site, tracker, false).await
                }
                RouteKind::OpenAi => {
                    oai::handle_oai_relay(state, req, &route_cfg, sub_path, query, site, tracker).await
                }
            };
            let ch_status = if resp.headers().contains_key("x-aigate-safety") {
                451
            } else {
                resp.status().as_u16()
            };
            ch_guard.finish(ch_status, "");
            return resp;
        }
    }
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

async fn dispatch_gateway_inner(
    state: &GatewayState,
    req: Request,
    clean_path: &str,
    site: &str,
    tracker: &mut crate::ops::RequestTracker,
) -> Response {
    let method = req.method().clone();
    let path = clean_path.to_string();
    let query = req.uri().query().map(|q| format!("?{}", q)).unwrap_or_default();

    if (path == "/async-image/submit" || path == "/v1/images/tasks") && method == Method::POST {
        return cdn::handle_async_image_submit(state, req, site, tracker, None).await;
    }
    if let Some(task_id) = path
        .strip_prefix("/async-image/tasks/")
        .or_else(|| path.strip_prefix("/v1/images/tasks/"))
    {
        if method == Method::GET || method == Method::HEAD {
            return cdn::handle_async_image_query(state, req.headers(), task_id).await;
        }
    }
    for route_cfg in state.cfg.active_routes() {
        let pfx_slash = format!("{}/", route_cfg.prefix);
        if path.starts_with(&pfx_slash) {
            let sub_path = &path[route_cfg.prefix.len()..];
            if sub_path == "/v1/images/tasks" && method == Method::POST {
                return cdn::handle_async_image_submit(state, req, site, tracker, Some(&route_cfg.prefix)).await;
            }
            if let Some(task_id) = sub_path.strip_prefix("/v1/images/tasks/") {
                if method == Method::GET || method == Method::HEAD {
                    return cdn::handle_async_image_query(state, req.headers(), task_id).await;
                }
            }
            break;
        }
    }
    if let Some(key) = path.strip_prefix("/f/") {
        if method != Method::GET && method != Method::HEAD {
            return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")], "Method Not Allowed").into_response();
        }
        return state.storage.serve_media_http(method == Method::HEAD, key, req.headers()).await;
    }
    if let Some(resp) = cdn::try_handle_route_asset_proxy(state, &method, &path, &query).await {
        return resp;
    }
    if path == "/relay" {
        return cdn::handle_authenticated_relay(state, req).await;
    }
    if path == "/media/ingest" {
        return cdn::handle_authenticated_media_ingest(state, req).await;
    }

    dispatch_route_prefixes(state, req, &path, &query, site, tracker).await
}

pub async fn read_body_bytes(req: Request) -> Result<(HeaderMap, Method, Bytes), Response> {
    let method = req.method().clone();
    let headers = req.headers().clone();
    match to_bytes(req.into_body(), MAX_BODY_BYTES).await {
        Ok(b) => Ok((headers, method, b)),
        Err(_) => Err(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body exceeds maximum allowed size",
            "invalid_request_error",
        )),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeminiUsageTokens {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub text_tokens: u64,
    pub image_tokens: u64,
}

impl GeminiUsageTokens {
    pub fn add_assign(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.text_tokens += other.text_tokens;
        self.image_tokens += other.image_tokens;
    }

    pub fn is_non_zero(self) -> bool {
        self.input_tokens > 0 || self.output_tokens > 0
    }

    pub fn to_openai_usage_json(self) -> Value {
        json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "total_tokens": self.input_tokens + self.output_tokens,
            "input_tokens_details": {
                "text_tokens": self.text_tokens,
                "image_tokens": self.image_tokens,
            }
        })
    }
}

/// Extracts real Gemini `usageMetadata` into OpenAI Images `usage` token counts.
pub fn extract_gemini_usage_tokens(gemini_json: &Value) -> Option<GeminiUsageTokens> {
    let meta = gemini_json.get("usageMetadata").or_else(|| gemini_json.get("usage_metadata"))?;
    let prompt = meta
        .get("promptTokenCount")
        .or_else(|| meta.get("prompt_token_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let mut cands = meta
        .get("candidatesTokenCount")
        .or_else(|| meta.get("candidates_token_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total = meta
        .get("totalTokenCount")
        .or_else(|| meta.get("total_token_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if cands == 0 && total > prompt {
        cands = total - prompt;
    }
    if prompt == 0 && cands == 0 {
        return None;
    }

    let mut text_tokens = 0u64;
    let mut image_tokens = 0u64;
    if let Some(details) = meta
        .get("promptTokensDetails")
        .or_else(|| meta.get("prompt_tokens_details"))
        .and_then(|v| v.as_array())
    {
        for d in details {
            let cnt = d
                .get("tokenCount")
                .or_else(|| d.get("token_count"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let modality = d
                .get("modality")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_uppercase();
            if modality == "TEXT" {
                text_tokens += cnt;
            } else if cnt > 0 {
                image_tokens += cnt;
            }
        }
    }
    if text_tokens == 0 && image_tokens == 0 {
        text_tokens = prompt;
    }

    Some(GeminiUsageTokens {
        input_tokens: prompt,
        output_tokens: cands,
        text_tokens,
        image_tokens,
    })
}

/// Checks whether estimated OpenAI Images `usage` backfill is enabled for this request.
pub fn should_backfill_image_usage(headers: &HeaderMap, cfg: &AppConfig) -> bool {
    if let Some(hv) = headers
        .get("x-backfill-usage")
        .or_else(|| headers.get("x-aigate-backfill-usage"))
        .or_else(|| headers.get("x-gate2api-backfill-usage"))
        .and_then(|v| v.to_str().ok())
    {
        let s = hv.trim().to_ascii_lowercase();
        if matches!(s.as_str(), "1" | "true" | "yes") {
            return true;
        }
        if matches!(s.as_str(), "0" | "false" | "no") {
            return false;
        }
    }
    cfg.active_backfill_image_usage()
}

/// Preserves or normalizes upstream `usage` on OpenAI `/v1/images/*` JSON responses, and optionally
/// backfills deterministic estimated token counts when the upstream omits `usage` altogether.
pub fn ensure_openai_images_usage(
    parsed: &mut Value,
    prompt_hint: &str,
    input_media_count: usize,
    allow_estimate: bool,
) {
    let out_count = parsed
        .get("data")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(1)
        .max(1);

    let Some(obj) = parsed.as_object_mut() else {
        return;
    };

    if let Some(u_obj) = obj.get_mut("usage").and_then(|v| v.as_object_mut()) {
        let in_tok = u_obj
            .get("input_tokens")
            .or_else(|| u_obj.get("prompt_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let out_tok = u_obj
            .get("output_tokens")
            .or_else(|| u_obj.get("completion_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let tot_tok = u_obj.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0);

        if in_tok > 0 || out_tok > 0 || tot_tok > 0 {
            if !u_obj.contains_key("input_tokens") && in_tok > 0 {
                u_obj.insert("input_tokens".into(), json!(in_tok));
            }
            if !u_obj.contains_key("output_tokens") && out_tok > 0 {
                u_obj.insert("output_tokens".into(), json!(out_tok));
            }
            if tot_tok == 0 {
                u_obj.insert("total_tokens".into(), json!(in_tok + out_tok));
            }
            return;
        }
    }

    if !allow_estimate {
        return;
    }

    let text_tokens = if prompt_hint.trim().is_empty() {
        0u64
    } else {
        (prompt_hint.trim().chars().count() as u64).div_ceil(3).max(1)
    };
    let image_tokens = (input_media_count as u64) * 258;
    let input_tokens = (text_tokens + image_tokens).max(1);
    let output_tokens = (out_count as u64) * 1056;
    obj.insert(
        "usage".into(),
        json!({
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens,
            "input_tokens_details": {
                "text_tokens": text_tokens.max(if image_tokens == 0 { 1 } else { 0 }),
                "image_tokens": image_tokens,
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_gemini_usage_and_backfill() {
        let gem = json!({
            "usageMetadata": {
                "promptTokenCount": 278,
                "candidatesTokenCount": 1290,
                "totalTokenCount": 1568,
                "promptTokensDetails": [
                    { "modality": "TEXT", "tokenCount": 20 },
                    { "modality": "IMAGE", "tokenCount": 258 }
                ]
            }
        });
        let u = extract_gemini_usage_tokens(&gem).expect("should parse usageMetadata");
        assert_eq!(u.input_tokens, 278);
        assert_eq!(u.output_tokens, 1290);
        assert_eq!(u.text_tokens, 20);
        assert_eq!(u.image_tokens, 258);

        let mut resp_no_usage = json!({
            "created": 1700000000,
            "data": [{ "url": "https://media.example.com/img.png" }]
        });
        ensure_openai_images_usage(&mut resp_no_usage, "draw a cute dinosaur in 4k", 1, false);
        assert!(resp_no_usage.get("usage").is_none());

        ensure_openai_images_usage(&mut resp_no_usage, "draw a cute dinosaur in 4k", 1, true);
        let backfilled = resp_no_usage.get("usage").expect("should backfill usage");
        assert!(backfilled["input_tokens"].as_u64().unwrap() > 258);
        assert_eq!(backfilled["output_tokens"].as_u64().unwrap(), 1056);
    }

    #[test]
    fn test_classify_transport_error_str_desensitized_and_specific() {
        let (st1, m1) = classify_transport_error_str(
            "error sending request for url (http://127.0.0.1:8080/v1beta/models/gemini-3-pro-image:generateContent): Too many open files (os error 24)",
            false,
            true,
        );
        assert_eq!(st1, StatusCode::SERVICE_UNAVAILABLE);
        assert!(m1.contains("descriptor limit"));
        assert!(!m1.contains("8080"));

        let (st2, m2) = classify_transport_error_str(
            "tcp connect error: Connection refused (os error 111)",
            false,
            true,
        );
        assert_eq!(st2, StatusCode::BAD_GATEWAY);
        assert!(m2.contains("connection refused"));

        let (st3, m3) = classify_transport_error_str("operation timed out", true, false);
        assert_eq!(st3, StatusCode::GATEWAY_TIMEOUT);
        assert!(m3.contains("generation timed out"));

        let (st4, m4) = classify_transport_error_str("connect timed out", true, true);
        assert_eq!(st4, StatusCode::GATEWAY_TIMEOUT);
        assert!(m4.contains("TCP connect timed out"));

        let (st5, m5) = classify_transport_error_str(
            "connection closed before message completed",
            false,
            false,
        );
        assert_eq!(st5, StatusCode::BAD_GATEWAY);
        assert!(m5.contains("closed unexpectedly"));
    }
}
