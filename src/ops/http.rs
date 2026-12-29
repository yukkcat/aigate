//! HTTP router and endpoint handlers for the Ops dashboard, public status page,
//! anti-SEO `/robots.txt`, self-update API, and internal bridge endpoints.

use super::{guest, instance_id, updater, OpsState, BUILD_ID, DEFAULT_GITHUB_REPO};
use crate::config::{SERVICE_NAME, SERVICE_VERSION};
use crate::ops::feishu::{decrypt_feishu_payload, format_cst_time, now_unix_ms};
use crate::ops::poller::validate_pool_origin_url;
use crate::ops::ui::{default_logo_svg, render_dashboard_html, render_login_html, render_status_disabled_html};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;

const X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");
const ROBOTS_NOINDEX: &str = "noindex, nofollow, noarchive, nosnippet, noimageindex";

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
        if proto
            .split(',')
            .next()
            .map(|p| p.trim().eq_ignore_ascii_case("https"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    if let Some(ssl) = headers.get("x-forwarded-ssl").and_then(|v| v.to_str().ok()) {
        if ssl.trim().eq_ignore_ascii_case("on") {
            return true;
        }
    }
    if let Some(fwd) = headers.get("forwarded").and_then(|v| v.to_str().ok()) {
        if fwd.to_ascii_lowercase().contains("proto=https") {
            return true;
        }
    }
    false
}

#[derive(Debug, Default, Deserialize)]
pub struct OpsQueryParams {
    pub token: Option<String>,
    pub site: Option<String>,
    pub tail: Option<usize>,
    pub send: Option<String>,
    pub login: Option<u8>,
    pub guest: Option<u8>,
    pub force: Option<u8>,
}

pub fn build_ops_router(ops: Arc<OpsState>) -> Router {
    Router::new()
        .route("/robots.txt", get(handle_robots_txt))
        .route("/healthz", get(handle_ops_healthz))
        .route("/ops/healthz", get(handle_ops_healthz))
        .route("/ops/logo.png", get(handle_ops_logo))
        .route("/ops/logo.svg", get(handle_ops_logo_svg))
        .route("/ops/feishu-webhook", post(handle_feishu_webhook))
        .route("/ops/login", get(handle_ops_login_get).post(handle_ops_login_post))
        .route("/ops/logout", post(handle_ops_logout_post))
        .route("/status", get(handle_public_status))
        .route("/ops/dashboard", get(handle_ops_dashboard))
        .route("/ops/stats", get(handle_ops_stats))
        .route("/ops/check-update", get(handle_ops_check_update))
        .route("/ops/self-update", post(handle_ops_self_update_post))
        .route("/ops/self-update/status", get(handle_ops_self_update_status))
        .route("/ops/pools", get(handle_ops_pools_get).post(handle_ops_pools_post))
        .route("/ops/keys", get(handle_ops_keys_get).post(handle_ops_keys_post))
        .route("/ops/rules", post(handle_ops_rules_post))
        .route("/ops/settings", get(handle_ops_settings_get).post(handle_ops_settings_post))
        .route("/ops/storage/test", post(handle_ops_storage_test))
        .route("/ops/guard/test", post(handle_ops_guard_test))
        .route("/ops/config", post(handle_ops_config_post))
        .route("/ops/circuit-breaker/reset", post(handle_ops_circuit_breaker_reset))
        .route("/ops/reload", post(handle_ops_reload_post))
        .route("/ops/notify", get(handle_ops_notify).post(handle_ops_notify))
        .route("/ops/internal/bridge-config", get(handle_internal_bridge_config))
        .route("/ops/internal/reload", post(handle_internal_reload))
        .route("/ops/internal/fb-slot/acquire", post(handle_internal_fb_acquire))
        .route("/ops/internal/fb-slot/release", post(handle_internal_fb_release))
        .route("/ops/internal/bridge-shrink", post(handle_internal_shrink))
        .layer(CompressionLayer::new().gzip(true))
        .with_state(ops)
}

async fn handle_robots_txt() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
        ],
        "User-agent: *\nDisallow: /\n",
    )
}

async fn handle_ops_healthz() -> impl IntoResponse {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
        ],
        Json(json!({
            "ok": true,
            "service": SERVICE_NAME,
            "version": SERVICE_VERSION,
            "buildId": BUILD_ID,
            "instanceId": instance_id(),
            "runtime": "rust-tokio",
        })),
    )
}

async fn handle_ops_logo(State(ops): State<Arc<OpsState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
        ],
        ops.logo_bytes.clone(),
    )
}

async fn handle_ops_logo_svg() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
        ],
        default_logo_svg(),
    )
}

pub(crate) fn sanitize_github_repo_slug(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches("https://github.com/")
        .trim_start_matches("http://github.com/")
        .trim_end_matches(".git")
        .trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 2
        && parts
            .iter()
            .all(|seg| seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
    {
        format!("{}/{}", parts[0], parts[1])
    } else {
        DEFAULT_GITHUB_REPO.to_string()
    }
}

pub(crate) fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .trim();
    let mut parts = cleaned.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn extract_cargo_toml_version(toml_text: &str) -> Option<String> {
    let mut in_pkg = false;
    for line in toml_text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_pkg = t == "[package]";
            continue;
        }
        if in_pkg && t.starts_with("version") {
            if let Some((_, rhs)) = t.split_once('=') {
                let ver = rhs.trim().trim_matches('"').trim_matches('\'').trim();
                if parse_semver_tuple(ver).is_some() {
                    return Some(ver.to_string());
                }
            }
        }
    }
    None
}

pub(crate) fn filter_stale_local_tags(
    local_tags: &[String],
    cur_tuple: Option<(u64, u64, u64)>,
    lat_tuple: Option<(u64, u64, u64)>,
    releases: &[Value],
) -> Vec<String> {
    let anchor = match (cur_tuple, lat_tuple) {
        (Some(c), Some(l)) => Some(if l > c { l } else { c }),
        (Some(c), None) => Some(c),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    };
    let Some(anc) = anchor else {
        return local_tags.to_vec();
    };
    let rel_tuples: Vec<(u64, u64, u64)> = releases
        .iter()
        .filter_map(|r| r.get("tag").and_then(|v| v.as_str()).and_then(parse_semver_tuple))
        .collect();
    local_tags
        .iter()
        .filter(|lt| {
            let Some(t) = parse_semver_tuple(lt) else {
                return false;
            };
            if rel_tuples.contains(&t) {
                return true;
            }
            t.0 < anc.0 || (t.0 == anc.0 && t.1 <= anc.1.saturating_add(1))
        })
        .cloned()
        .collect()
}

async fn handle_ops_check_update(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let now = now_unix_ms();
    let force = q.force == Some(1);
    let repo_raw = std::env::var("GITHUB_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
    let repo = sanitize_github_repo_slug(&repo_raw);
    let ops_secret = ops.cfg.active_ops_secret();
    let cap = updater::probe_self_update_capability(&repo, &ops_secret).await;
    let local_tags = if cap.docker_socket_available {
        updater::list_local_image_tags(&cap.image_repo).await
    } else {
        Vec::new()
    };
    let job_snap = ops.self_updater.snapshot();

    if !force {
        if let Some((ts, cached)) = ops.update_check_cache.lock().as_ref() {
            if now - *ts < 60_000 {
                let mut out = cached.clone();
                let cur_t = parse_semver_tuple(BUILD_ID).or_else(|| parse_semver_tuple(SERVICE_VERSION));
                let lat_t = out
                    .get("latestVersion")
                    .and_then(|v| v.as_str())
                    .and_then(parse_semver_tuple);
                let rel_arr = out
                    .get("releases")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let clean_local = filter_stale_local_tags(&local_tags, cur_t, lat_t, &rel_arr);
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("localTags".into(), serde_json::to_value(&clean_local).unwrap_or(Value::Null));
                    obj.insert("selfUpdate".into(), serde_json::to_value(&cap).unwrap_or(Value::Null));
                    obj.insert("selfUpdateJob".into(), serde_json::to_value(&job_snap).unwrap_or(Value::Null));
                }
                return ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response();
            }
        }
    }

    let repo_url = format!("https://github.com/{}", repo);
    let releases_url = format!("{}/releases", repo_url);
    let gh_token = std::env::var("GITHUB_TOKEN").ok().filter(|s| !s.trim().is_empty());
    let ua = format!("AIGate/{}", SERVICE_VERSION);

    let mut latest_ver: Option<String> = None;
    let mut latest_tag = String::new();
    let mut release_name = String::new();
    let mut release_notes = String::new();
    let mut target_url = releases_url.clone();
    let mut source = "";
    let mut published_at = String::new();
    let mut releases_list: Vec<Value> = Vec::new();
    let mut last_err = String::new();

    // 1. Fetch recent GitHub Releases (includes release notes/changelog + history)
    let mut rb_rels = ops
        .http
        .get(format!("https://api.github.com/repos/{}/releases?per_page=6", repo))
        .timeout(std::time::Duration::from_secs(6))
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json");
    if let Some(tok) = &gh_token {
        rb_rels = rb_rels.header("Authorization", format!("Bearer {}", tok.trim()));
    }
    match rb_rels.send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(Value::Array(arr)) = resp.json::<Value>().await {
                for item in arr {
                    if item.get("draft").and_then(|x| x.as_bool()).unwrap_or(false) {
                        continue;
                    }
                    let tag = item.get("tag_name").and_then(|x| x.as_str()).unwrap_or("").trim();
                    if tag.is_empty() {
                        continue;
                    }
                    let name = item.get("name").and_then(|x| x.as_str()).unwrap_or(tag).trim();
                    let body = item.get("body").and_then(|x| x.as_str()).unwrap_or("").trim();
                    let html_url = item.get("html_url").and_then(|x| x.as_str()).unwrap_or(&releases_url);
                    let pub_at = item.get("published_at").and_then(|x| x.as_str()).unwrap_or("");
                    let prerelease = item.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false);
                    releases_list.push(json!({
                        "tag": tag,
                        "name": name,
                        "body": body,
                        "htmlUrl": html_url,
                        "publishedAt": pub_at,
                        "prerelease": prerelease,
                    }));
                    if latest_ver.is_none() && !prerelease && parse_semver_tuple(tag).is_some() {
                        latest_ver = Some(tag.trim_start_matches(['v', 'V']).to_string());
                        latest_tag = tag.to_string();
                        release_name = name.to_string();
                        release_notes = body.to_string();
                        target_url = html_url.to_string();
                        published_at = pub_at.to_string();
                        source = "release";
                    }
                }
                if latest_ver.is_none() {
                    if let Some(first) = releases_list.first() {
                        let tag = first.get("tag").and_then(|x| x.as_str()).unwrap_or("");
                        if parse_semver_tuple(tag).is_some() {
                            latest_ver = Some(tag.trim_start_matches(['v', 'V']).to_string());
                            latest_tag = tag.to_string();
                            release_name = first.get("name").and_then(|x| x.as_str()).unwrap_or(tag).to_string();
                            release_notes = first.get("body").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            target_url = first
                                .get("htmlUrl")
                                .and_then(|x| x.as_str())
                                .unwrap_or(&releases_url)
                                .to_string();
                            published_at = first
                                .get("publishedAt")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            source = "release";
                        }
                    }
                }
            }
        }
        Ok(resp) => {
            last_err = format!("HTTP {}", resp.status().as_u16());
        }
        Err(e) => {
            last_err = e.to_string();
        }
    }

    // 2. Fallback to GitHub tags
    if latest_ver.is_none() {
        let mut rb_tag = ops
            .http
            .get(format!("https://api.github.com/repos/{}/tags?per_page=6", repo))
            .timeout(std::time::Duration::from_secs(6))
            .header("User-Agent", &ua)
            .header("Accept", "application/vnd.github+json");
        if let Some(tok) = &gh_token {
            rb_tag = rb_tag.header("Authorization", format!("Bearer {}", tok.trim()));
        }
        if let Ok(resp) = rb_tag.send().await {
            if resp.status().is_success() {
                if let Ok(Value::Array(arr)) = resp.json::<Value>().await {
                    for item in arr {
                        if let Some(name) = item.get("name").and_then(|x| x.as_str()) {
                            if parse_semver_tuple(name).is_some() {
                                if latest_ver.is_none() {
                                    latest_ver = Some(name.trim().trim_start_matches(['v', 'V']).to_string());
                                    latest_tag = name.trim().to_string();
                                    release_name = name.trim().to_string();
                                    target_url = format!("{}/releases/tag/{}", repo_url, name.trim());
                                    source = "tag";
                                }
                                releases_list.push(json!({
                                    "tag": name.trim(),
                                    "name": name.trim(),
                                    "body": "",
                                    "htmlUrl": format!("{}/releases/tag/{}", repo_url, name.trim()),
                                    "publishedAt": "",
                                    "prerelease": false,
                                }));
                            }
                        }
                    }
                }
            }
        }
    }

    let cur_tuple = parse_semver_tuple(BUILD_ID).or_else(|| parse_semver_tuple(SERVICE_VERSION));
    let lat_tuple_opt = latest_ver.as_deref().and_then(parse_semver_tuple);
    let clean_local_tags = filter_stale_local_tags(&local_tags, cur_tuple, lat_tuple_opt, &releases_list);
    let payload = if let Some(lat) = latest_ver {
        let lat_tuple = parse_semver_tuple(&lat);
        let has_update = match (cur_tuple, lat_tuple) {
            (Some(c), Some(l)) => l > c,
            _ => lat != BUILD_ID,
        };
        json!({
            "ok": true,
            "repo": repo,
            "repoUrl": repo_url,
            "releaseUrl": target_url,
            "currentVersion": BUILD_ID,
            "latestVersion": lat,
            "latestTag": if latest_tag.is_empty() { format!("v{}", lat) } else { latest_tag },
            "releaseName": release_name,
            "releaseNotes": release_notes,
            "releases": releases_list,
            "localTags": clean_local_tags,
            "hasUpdate": has_update,
            "source": source,
            "publishedAt": published_at,
            "checkedAtMs": now,
            "selfUpdate": cap,
            "selfUpdateJob": job_snap,
        })
    } else {
        json!({
            "ok": false,
            "repo": repo,
            "repoUrl": repo_url,
            "releaseUrl": releases_url,
            "currentVersion": BUILD_ID,
            "latestTag": "",
            "releaseName": "",
            "releaseNotes": "",
            "releases": [],
            "localTags": clean_local_tags,
            "hasUpdate": false,
            "error": if last_err.is_empty() { "No public release found".to_string() } else { last_err },
            "checkedAtMs": now,
            "selfUpdate": cap,
            "selfUpdateJob": job_snap,
        })
    };

    *ops.update_check_cache.lock() = Some((now, payload.clone()));
    ([(header::CACHE_CONTROL, "no-store")], Json(payload)).into_response()
}

async fn handle_ops_self_update_status(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let repo_raw = std::env::var("GITHUB_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
    let repo = sanitize_github_repo_slug(&repo_raw);
    let ops_secret = ops.cfg.active_ops_secret();
    let cap = updater::probe_self_update_capability(&repo, &ops_secret).await;
    let job = ops.self_updater.snapshot();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "currentVersion": BUILD_ID,
            "selfUpdate": cap,
            "job": job,
        })),
    )
        .into_response()
}

async fn handle_ops_self_update_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    if !updater::is_strong_ops_password(&ops.cfg.active_ops_secret()) {
        return (
            StatusCode::FORBIDDEN,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": "Self-update requires a strong non-default OPS_PASSWORD (at least 8 characters)"
            })),
        )
            .into_response();
    }
    let target_tag = body
        .get("tag")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("latest")
        .to_string();
    let repo_raw = std::env::var("GITHUB_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
    let repo = sanitize_github_repo_slug(&repo_raw);
    match updater::start_zero_drop_self_update(
        ops.self_updater.clone(),
        ops.cfg.clone(),
        ops.http.clone(),
        repo,
        target_tag.clone(),
    )
    .await
    {
        Ok(job) => {
            ops.push_event(
                "ops_control",
                &format!("[版本中心] 已触发 SO_REUSEPORT 一键无感更新至 {}", target_tag),
            );
            (
                StatusCode::ACCEPTED,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({ "ok": true, "job": job })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_login_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let pwd = body
        .get("password")
        .or_else(|| body.get("token"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !ops.verify_ops_password(pwd) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Json(json!({ "ok": false, "error": "访问密码不正确" })),
        )
            .into_response();
    }
    let cookie = ops.build_session_set_cookie_with_secure(is_https_request(&headers));
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-store"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
            (header::SET_COOKIE, cookie.as_str()),
        ],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn handle_ops_logout_post(headers: HeaderMap) -> Response {
    let clear_cookie = OpsState::build_logout_set_cookie_with_secure(is_https_request(&headers));
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-store"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
            (header::SET_COOKIE, clear_cookie.as_str()),
        ],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn handle_ops_login_get(State(ops): State<Arc<OpsState>>) -> Response {
    let login_html = render_login_html(&ops.cfg.brand_title);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
        Html(login_html),
    )
        .into_response()
}

async fn handle_public_status(State(ops): State<Arc<OpsState>>) -> Response {
    if !ops.is_guest_mode_enabled() {
        let html = render_status_disabled_html(&ops.cfg.brand_title);
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Html(html),
        )
            .into_response();
    }
    let html = render_dashboard_html(&ops.cfg.brand_title, "", true);
    (
        [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
        Html(html),
    )
        .into_response()
}

async fn handle_ops_dashboard(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if q.login == Some(1) && ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        let login_html = render_login_html(&ops.cfg.brand_title);
        return (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Html(login_html),
        )
            .into_response();
    }
    let Some(tok) = ops.check_ops_auth(&headers, q.token.as_deref()) else {
        let login_html = render_login_html(&ops.cfg.brand_title);
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Html(login_html),
        )
            .into_response();
    };
    let html = render_dashboard_html(&ops.cfg.brand_title, &tok, false);
    if q.token.as_deref().map_or(false, |t| !t.trim().is_empty()) && !ops.verify_session_cookie(&headers) {
        let cookie = ops.build_session_set_cookie_with_secure(is_https_request(&headers));
        return (
            StatusCode::OK,
            [
                (header::CACHE_CONTROL, "no-store"),
                (X_ROBOTS_TAG, ROBOTS_NOINDEX),
                (header::SET_COOKIE, cookie.as_str()),
            ],
            Html(html),
        )
            .into_response();
    }
    (
        [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
        Html(html),
    )
        .into_response()
}

async fn handle_ops_stats(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    let authed = ops.check_ops_auth(&headers, q.token.as_deref()).is_some();
    let force_guest = q.guest == Some(1);
    if force_guest && !ops.is_guest_mode_enabled() {
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Json(json!({ "ok": false, "error": "Public status page is disabled" })),
        )
            .into_response();
    }
    if !force_guest && !authed && !ops.is_guest_mode_enabled() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store"), (X_ROBOTS_TAG, ROBOTS_NOINDEX)],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let is_guest = force_guest || !authed;
    let hidden_sites = if is_guest { ops.guest_hidden_sites() } else { Vec::new() };
    let hidden_set: HashSet<String> = hidden_sites
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let requested_site = ops.resolve_site_id(q.site.as_deref().unwrap_or("all"));
    let now = now_unix_ms();

    let eff_site = if is_guest && !hidden_set.is_empty() {
        let enabled_sites: Vec<String> = ops
            .cfg
            .active_monitor_sites()
            .into_iter()
            .filter(|s| s.enabled)
            .map(|s| s.id)
            .collect();
        let visible_sites: Vec<String> = enabled_sites
            .iter()
            .filter(|id| !hidden_set.contains(&id.trim().to_ascii_lowercase()))
            .cloned()
            .collect();

        // When sites are configured and every enabled site is hidden from guests, return an empty guest view
        if !enabled_sites.is_empty() && visible_sites.is_empty() {
            let empty_bytes = Bytes::from(
                serde_json::to_vec(&guest::empty_guest_snapshot(SERVICE_NAME, &format_cst_time(now)))
                    .unwrap_or_else(|_| b"{}".to_vec()),
            );
            return (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                    (X_ROBOTS_TAG, ROBOTS_NOINDEX),
                ],
                empty_bytes,
            )
                .into_response();
        }
        if requested_site != "all" && hidden_set.contains(&requested_site.to_ascii_lowercase()) {
            if visible_sites.len() == 1 {
                visible_sites[0].clone()
            } else {
                "all".to_string()
            }
        } else {
            requested_site
        }
    } else {
        requested_site
    };

    let tail = q.tail.unwrap_or(0);
    let http_key = (eff_site.clone(), tail, is_guest);

    if let Some(cached) = ops.stats_http_cache.get(&http_key) {
        if now - cached.0 < 5_000 {
            return (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                    (X_ROBOTS_TAG, ROBOTS_NOINDEX),
                ],
                cached.1.clone(),
            )
                .into_response();
        }
    }

    let ops_bg = ops.clone();
    let site_bg = eff_site.clone();
    let hidden_bg = hidden_sites;
    let bytes = tokio::task::spawn_blocking(move || {
        let snap = if is_guest {
            ops_bg.build_snapshot_filtered(&site_bg, tail, &hidden_bg)
        } else {
            ops_bg.build_snapshot(&site_bg, tail)
        };
        let out = if is_guest {
            guest::sanitize_snapshot_for_guest(snap, &hidden_bg)
        } else {
            snap
        };
        Bytes::from(serde_json::to_vec(&out).unwrap_or_else(|_| b"{}".to_vec()))
    })
    .await
    .unwrap_or_else(|_| Bytes::from_static(b"{}"));

    ops.stats_http_cache.insert(http_key, (now_unix_ms(), bytes.clone()));
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (X_ROBOTS_TAG, ROBOTS_NOINDEX),
        ],
        bytes,
    )
        .into_response()
}

async fn handle_ops_pools_get(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let out = ops.get_pools_payload(q.site.as_deref().unwrap_or("all"));
    ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_ops_pools_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    match ops.update_pools_config(&body).await {
        Ok(out) => {
            let ops_bg = ops.clone();
            tokio::spawn(async move {
                ops_bg.refresh_upstream_models().await;
            });
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_keys_get(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let out = ops.build_gateway_keys_payload();
    ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_ops_keys_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    match ops.apply_gateway_keys_action(&body) {
        Ok(out) => (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_settings_get(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let out = ops.build_settings_payload();
    ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_ops_settings_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let refresh_routes = body.get("section").and_then(|v| v.as_str()) == Some("routes");
    let https = is_https_request(&headers);
    match ops.apply_settings_post(&body).await {
        Ok((out, Some(_))) => {
            if refresh_routes {
                let ops_bg = ops.clone();
                tokio::spawn(async move {
                    ops_bg.refresh_upstream_models().await;
                });
            }
            let cookie = ops.build_session_set_cookie_with_secure(https);
            (
                StatusCode::OK,
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::SET_COOKIE, cookie.as_str()),
                ],
                Json(out),
            )
                .into_response()
        }
        Ok((out, None)) => {
            if refresh_routes {
                let ops_bg = ops.clone();
                tokio::spawn(async move {
                    ops_bg.refresh_upstream_models().await;
                });
            }
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

pub(crate) fn parse_guard_line_list(val: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let t = s.trim();
                    if !t.is_empty() && !out.iter().any(|x| x == t) {
                        out.push(t.to_string());
                    }
                }
            }
        }
        Value::String(raw) => {
            for line in raw.lines() {
                let t = line.trim();
                if !t.is_empty() && !out.iter().any(|x| x == t) {
                    out.push(t.to_string());
                }
            }
        }
        _ => {}
    }
    out
}

async fn handle_ops_storage_test(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let cur_ov = ops.cfg.load_web_overrides();
    let mut draft = cur_ov.storage.unwrap_or_default();
    let cur_r2 = ops.cfg.active_r2();
    if draft.secret_access_key.trim().is_empty() {
        draft.secret_access_key = cur_r2.secret_access_key.clone();
    }
    if let Some(m) = body.get("mode").and_then(|v| v.as_str()) {
        let cm = m.trim().to_ascii_lowercase();
        if cm == "local" || cm == "r2" {
            draft.mode = cm;
        }
    }
    if let Some(ep) = body.get("endpoint").and_then(|v| v.as_str()) {
        let t = ep.trim();
        if t.is_empty() {
            draft.endpoint.clear();
        } else {
            match validate_pool_origin_url(t) {
                Ok(clean) => draft.endpoint = clean,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({ "ok": false, "error": format!("存储 Endpoint 无效: {}", e) })),
                    )
                        .into_response();
                }
            }
        }
    }
    if let Some(reg) = body.get("region").and_then(|v| v.as_str()) {
        draft.region = reg.trim().to_string();
    }
    if let Some(ak) = body.get("accessKeyId").and_then(|v| v.as_str()) {
        draft.access_key_id = ak.trim().to_string();
    }
    if body.get("clearSecretAccessKey").and_then(|v| v.as_bool()) == Some(true) {
        draft.secret_access_key.clear();
    } else if let Some(sk) = body.get("secretAccessKey").and_then(|v| v.as_str()) {
        if !sk.trim().is_empty() {
            draft.secret_access_key = sk.trim().to_string();
        }
    }
    if let Some(mb) = body.get("mediaBucket").and_then(|v| v.as_str()) {
        draft.media_bucket = mb.trim().to_string();
    }
    if let Some(ib) = body.get("imageBucket").and_then(|v| v.as_str()) {
        draft.image_bucket = ib.trim().to_string();
    }

    let (eff_r2, _, _, _, _) = crate::config::resolve_effective_storage(
        &ops.cfg.r2,
        &ops.cfg.public_image_origin,
        &ops.cfg.public_media_origin,
        ops.cfg.local_media_ttl_hours(),
        ops.cfg.max_video_ingest_bytes() / (1024 * 1024),
        Some(&draft),
    );
    if draft.mode == "r2" && !eff_r2.is_image_configured() && !eff_r2.is_media_configured() {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": "S3 / R2 模式需要填写 Endpoint、Access Key、Secret Key 与至少一个存储桶名称"
            })),
        )
            .into_response();
    }

    let started = std::time::Instant::now();
    let storage = crate::r2::MediaStorage::new(ops.cfg.clone(), ops.http.clone());
    match storage.probe_storage_write(Some(&eff_r2)).await {
        Ok((mode, target)) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "mode": mode,
                "target": target,
                "latencyMs": started.elapsed().as_millis() as u64,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": e.to_string(),
                "latencyMs": started.elapsed().as_millis() as u64,
            })),
        )
            .into_response(),
    }
}

async fn handle_ops_guard_test(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let sample_text = body.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
    if sample_text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "请输入待测试的提示词内容" })),
        )
            .into_response();
    }
    let scope =
        crate::moderation::GuardScope::from_str_lossy(body.get("scope").and_then(|v| v.as_str()).unwrap_or("image"));

    let mut cfg = ops.cfg.active_content_guard().config.clone();
    if let Some(draft) = body.get("guard").and_then(|v| v.as_object()) {
        if let Some(kws) = draft.get("blockedKeywords") {
            cfg.blocked_keywords = parse_guard_line_list(kws);
        }
        if let Some(regs) = draft.get("blockedRegexes") {
            let parsed = parse_guard_line_list(regs);
            for pat in &parsed {
                if let Err(e) = regex::Regex::new(pat) {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({ "ok": false, "error": format!("正则规则语法错误 `{}`: {}", pat, e) })),
                    )
                        .into_response();
                }
            }
            cfg.blocked_regexes = parsed;
        }
        if let Some(v) = draft.get("aiEnabled").and_then(|v| v.as_bool()) {
            cfg.ai_enabled = v;
        }
        if let Some(m) = draft.get("aiMode").and_then(|v| v.as_str()) {
            cfg.ai_mode = if m.trim().eq_ignore_ascii_case("moderation") {
                "moderation".to_string()
            } else {
                "chat".to_string()
            };
        }
        if let Some(u) = draft.get("aiBaseUrl").and_then(|v| v.as_str()) {
            let t = u.trim();
            if t.is_empty() {
                cfg.ai_base_url.clear();
            } else {
                match validate_pool_origin_url(t) {
                    Ok(clean) => cfg.ai_base_url = clean,
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            [(header::CACHE_CONTROL, "no-store")],
                            Json(json!({ "ok": false, "error": format!("AI 审查接口地址无效: {}", e) })),
                        )
                            .into_response();
                    }
                }
            }
        }
        if draft.get("clearAiApiKey").and_then(|v| v.as_bool()) == Some(true) {
            cfg.ai_api_key.clear();
        } else if let Some(k) = draft.get("aiApiKey").and_then(|v| v.as_str()) {
            if !k.trim().is_empty() {
                cfg.ai_api_key = k.trim().to_string();
            }
        }
        if let Some(m) = draft.get("aiModel").and_then(|v| v.as_str()) {
            cfg.ai_model = m.trim().to_string();
        }
        if let Some(p) = draft.get("aiPrompt").and_then(|v| v.as_str()) {
            cfg.ai_prompt = p.trim().to_string();
        }
        if let Some(ms) = draft.get("aiTimeoutMs").and_then(|v| v.as_u64()) {
            cfg.ai_timeout_ms = ms.clamp(500, 30_000);
        }
        if let Some(v) = draft.get("failOpen").and_then(|v| v.as_bool()) {
            cfg.fail_open = v;
        }
    }

    let compiled = crate::config::CompiledContentGuard::compile(cfg);
    let res = crate::moderation::evaluate_content_guard(&compiled, &ops.http, sample_text, scope, true, true).await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "allowed": res.allowed,
            "stage": res.stage,
            "reason": res.reason,
            "cached": res.cached,
            "latencyMs": res.latency_ms,
        })),
    )
        .into_response()
}

async fn handle_ops_config_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(patch): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let controls = ops.update_controls(&patch);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "ok": true, "controls": controls })),
    )
        .into_response()
}

async fn handle_ops_rules_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("save");
    let res: Result<(), String> = match action {
        "save" => {
            let Some(rule_val) = body.get("rule") else {
                return (
                    StatusCode::BAD_REQUEST,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": false, "error": "缺少 rule 参数" })),
                )
                    .into_response();
            };
            match serde_json::from_value::<crate::rules::RuleDef>(rule_val.clone()) {
                Ok(rule_def) => ops.cfg.upsert_custom_rule(rule_def).map(|_| ()).map_err(|e| e.to_string()),
                Err(e) => Err(format!("规则参数格式错误: {}", e)),
            }
        }
        "delete" => {
            let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
            ops.cfg.delete_custom_rule(id).map_err(|e| e.to_string())
        }
        _ => Err("未知的规则操作类型".into()),
    };
    match res {
        Ok(()) => {
            ops.invalidate_snapshot_caches();
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(ops.build_settings_payload()),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_circuit_breaker_reset(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    body: Option<Json<Value>>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let val = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let prefix = val.get("prefix").and_then(|v| v.as_str());
    let model = val.get("model").and_then(|v| v.as_str());
    let cleared = ops.reset_circuit_breakers(prefix, model);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "cleared": cleared,
            "openBreakers": ops.breakers.all_open_breakers(),
        })),
    )
        .into_response()
}

async fn handle_ops_reload_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    match ops.reload_runtime_env() {
        Ok(out) => {
            let ops_bg = ops.clone();
            tokio::spawn(async move {
                ops_bg.refresh_upstream_models().await;
            });
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_internal_reload(State(ops): State<Arc<OpsState>>, headers: HeaderMap) -> Response {
    if !ops.check_internal_key(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized" })),
        )
            .into_response();
    }
    match ops.reload_runtime_env() {
        Ok(out) => {
            let ops_bg = ops.clone();
            tokio::spawn(async move {
                ops_bg.refresh_upstream_models().await;
            });
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_notify(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    body_bytes: Bytes,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let body_val: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
    let site = body_val
        .get("site")
        .and_then(|v| v.as_str())
        .or(q.site.as_deref())
        .unwrap_or("all");
    let out = ops.send_manual_digest(site).await;
    let st = if out.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (st, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_feishu_webhook(State(ops): State<Arc<OpsState>>, Json(raw_body): Json<Value>) -> Response {
    let body = if let Some(enc) = raw_body.get("encrypt").and_then(|v| v.as_str()) {
        let ek = ops.feishu.encrypt_key();
        if !ek.is_empty() {
            match decrypt_feishu_payload(enc, &ek) {
                Ok(v) => v,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "Invalid encrypted payload" })),
                    )
                        .into_response()
                }
            }
        } else {
            raw_body
        }
    } else {
        raw_body
    };

    if body.get("type").and_then(|v| v.as_str()) == Some("url_verification")
        || body.get("challenge").and_then(|v| v.as_str()).is_some()
    {
        return Json(json!({ "challenge": body["challenge"] })).into_response();
    }
    // Replay protection: reject Feishu v2 callback events older than 5 minutes
    if let Some(ct_str) = body.pointer("/header/create_time").and_then(|v| v.as_str()) {
        if let Ok(ct_ms) = ct_str.parse::<i64>() {
            if (now_unix_ms() - ct_ms).abs() > 5 * 60_000 {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "Expired event timestamp" })),
                )
                    .into_response();
            }
        }
    }
    if body.pointer("/header/event_type").and_then(|v| v.as_str()) == Some("im.message.receive_v1") {
        let ops_bg = ops.clone();
        tokio::spawn(async move {
            let _ = ops_bg.send_manual_digest("all").await;
        });
    }
    Json(json!({ "code": 0 })).into_response()
}

async fn handle_internal_bridge_config(State(ops): State<Arc<OpsState>>, headers: HeaderMap) -> Response {
    if !ops.check_internal_key(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized" })),
        )
            .into_response();
    }
    let now = now_unix_ms();
    let fb_active = {
        let mut l = ops.leases.lock();
        l.retain(|_, v| v.expires_at_ms > now);
        l.len()
    };
    Json(json!({
        "ok": true,
        "controls": ops.get_controls_payload(),
        "fbActive": fb_active,
    }))
    .into_response()
}

async fn handle_internal_fb_acquire(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if !ops.check_internal_key(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized" })),
        )
            .into_response();
    }
    Json(ops.acquire_fallback_slot_http(&payload)).into_response()
}

async fn handle_internal_fb_release(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if !ops.check_internal_key(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized" })),
        )
            .into_response();
    }
    let lid = payload.get("leaseId").and_then(|v| v.as_str()).unwrap_or("");
    let active = ops.release_fallback_slot_id(lid);
    Json(json!({ "ok": true, "active": active })).into_response()
}

async fn handle_internal_shrink(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if !ops.check_internal_key(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized" })),
        )
            .into_response();
    }
    ops.record_size_shrink(
        payload.get("site").and_then(|v| v.as_str()).unwrap_or("api"),
        payload.get("route").and_then(|v| v.as_str()).unwrap_or("banana_b64"),
        payload.get("model").and_then(|v| v.as_str()).unwrap_or(""),
        payload.get("expectedTier").and_then(|v| v.as_str()).unwrap_or("2K"),
        payload.get("expectedMin").and_then(|v| v.as_u64()).unwrap_or(2_000_000),
        payload.get("actualDims").and_then(|v| v.as_str()).unwrap_or(""),
        payload.get("upstream").and_then(|v| v.as_str()).unwrap_or("主线路"),
        payload.get("intercepted").and_then(|v| v.as_bool()).unwrap_or(false),
    );
    Json(json!({ "ok": true })).into_response()
}
