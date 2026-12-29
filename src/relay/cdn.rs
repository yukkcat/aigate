use crate::config::{is_private_or_local_host, verify_secret_constant_time, RouteKind};
use crate::media::{parse_multipart_zero_copy, resolve_mime_and_ext};
use crate::ops::RequestTracker;
use crate::r2::MediaStorage;
use crate::relay::{
    collect_json_ref_candidates, dispatch_internal_subrequest, extract_public_origin, extract_readable_error,
    json_error, read_body_bytes, GatewayState,
};
use crate::tasks::TaskStore;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;
use uuid::Uuid;

pub async fn try_handle_route_asset_proxy(
    state: &GatewayState,
    method: &Method,
    path: &str,
    query: &str,
) -> Option<Response> {
    for rc in state.cfg.active_routes() {
        let pfx = rc.asset_proxy_prefix.trim().trim_end_matches('/');
        let oss = rc.oss_origin.trim().trim_end_matches('/');
        if pfx.is_empty() || oss.is_empty() {
            continue;
        }
        let pfx_slash = format!("{}/", pfx);
        if let Some(sub_path) = path.strip_prefix(&pfx_slash) {
            if *method != Method::GET && *method != Method::HEAD {
                return Some(
                    (
                        StatusCode::METHOD_NOT_ALLOWED,
                        [(header::ALLOW, "GET, HEAD")],
                        "Method Not Allowed",
                    )
                        .into_response(),
                );
            }
            if !(2..=256).contains(&sub_path.len())
                || sub_path.contains("..")
                || !sub_path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-'))
            {
                return Some((StatusCode::NOT_FOUND, "Not Found").into_response());
            }
            let upstream_url = if pfx == "/i" {
                format!("{}/i/{}{}", oss, sub_path, query)
            } else {
                format!("{}/{}{}", oss, sub_path, query)
            };
            return Some(proxy_oss_asset(state, *method == Method::HEAD, &upstream_url).await);
        }
    }
    None
}

async fn proxy_oss_asset(state: &GatewayState, is_head: bool, upstream_url: &str) -> Response {
    let req = if is_head {
        state.http.head(upstream_url)
    } else {
        state.http.get(upstream_url)
    };
    let Ok(resp) = req.send().await else {
        return (StatusCode::BAD_GATEWAY, "Not Found").into_response();
    };
    if !resp.status().is_success() {
        let code = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_GATEWAY
        };
        return (code, "Not Found").into_response();
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/png")
        .to_string();
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CACHE_CONTROL, "public, max-age=86400, immutable");
    if let Some(cl) = resp.headers().get(reqwest::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()) {
        builder = builder.header(header::CONTENT_LENGTH, cl);
    }
    if let Some(etag) = resp.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()) {
        builder = builder.header(header::ETAG, etag);
    }
    if is_head {
        crate::relay::finalize_response(builder, Body::empty())
    } else {
        crate::relay::finalize_response(builder, Body::from_stream(resp.bytes_stream()))
    }
}

pub async fn handle_authenticated_relay(state: &GatewayState, req: Request) -> Response {
    if req.method() != Method::POST {
        return json_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed", "invalid_request_error");
    }
    let (headers, _, raw_bytes) = match read_body_bytes(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let provided_secret = headers
        .get("x-bridge-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if !verify_secret_constant_time(provided_secret, &state.cfg.bridge_secret) {
        return json_error(StatusCode::UNAUTHORIZED, "Unauthorized bridge request", "authentication_error");
    }

    let raw_target = headers
        .get("x-target-url")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let Ok(target_url) = Url::parse(raw_target) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid X-Target-Url", "invalid_request_error");
    };
    if (target_url.scheme() != "http" && target_url.scheme() != "https")
        || is_private_or_local_host(target_url.host_str().unwrap_or(""))
    {
        return json_error(StatusCode::BAD_REQUEST, "Disallowed X-Target-Url host", "invalid_request_error");
    }

    let public_origin = extract_public_origin(&headers, &state.cfg);
    let raw_ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut part_map = HashMap::new();
    let mut uploaded_count = 0usize;

    let payload: Value = if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
        let parts = match parse_multipart_zero_copy(raw_bytes, raw_ct) {
            Ok(p) if !p.is_empty() => p,
            Ok(_) => return json_error(StatusCode::BAD_REQUEST, "Empty multipart relay request", "invalid_request_error"),
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
        };
        let mut found_payload: Option<Value> = None;
        let mut file_idx = 0usize;
        for part in parts {
            if found_payload.is_none()
                && (part.name == "__payload"
                    || (part.filename.is_none() && part.bytes.first() == Some(&b'{')))
            {
                match serde_json::from_slice::<Value>(&part.bytes) {
                    Ok(v) => {
                        found_payload = Some(v);
                        continue;
                    }
                    Err(_) if part.name == "__payload" => {
                        return json_error(StatusCode::BAD_REQUEST, "Malformed JSON __payload", "invalid_request_error");
                    }
                    Err(_) => {}
                }
            }
            let assigned = if !part.name.is_empty() && part.name != "__payload" {
                part.name.clone()
            } else {
                let s = format!("f{}", file_idx);
                file_idx += 1;
                s
            };
            let sample = &part.bytes[..part.bytes.len().min(256)];
            let (mime, ext) = resolve_mime_and_ext(&part.content_type, part.filename.as_deref().unwrap_or(""), sample);
            let key = MediaStorage::make_object_key(&ext);
            if let Err(e) = state.storage.put_media_object(&key, part.bytes, &mime).await {
                return json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error");
            }
            uploaded_count += 1;
            part_map.insert(assigned, format!("{}/f/{}", public_origin, key));
        }
        let Some(p) = found_payload else {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Missing JSON __payload in multipart relay request",
                "invalid_request_error",
            );
        };
        p
    } else {
        match serde_json::from_slice(&raw_bytes) {
            Ok(v) => v,
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "Invalid JSON relay body", "invalid_request_error"),
        }
    };

    let clean_payload = match state
        .storage
        .materialize_node(&payload, &part_map, &public_origin, &mut uploaded_count)
        .await
    {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
    };

    let mut req_builder = state
        .http
        .post(target_url.as_str())
        .header("Content-Type", "application/json")
        .header(
            "Accept",
            headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json"),
        );
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        req_builder = req_builder.header("Authorization", auth);
    }
    if let Some(idemp) = headers.get("idempotency-key").and_then(|v| v.to_str().ok()) {
        req_builder = req_builder.header("Idempotency-Key", idemp);
    }

    let upstream_resp = match req_builder
        .timeout(std::time::Duration::from_millis(state.cfg.active_upstream_timeout_ms()))
        .json(&clean_payload)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error"),
    };
    let status = StatusCode::from_u16(upstream_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ct = upstream_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();

    if !status.is_success() {
        let err_txt = upstream_resp.text().await.unwrap_or_default();
        if let Some(fault) = crate::config::detect_upstream_ops_fault(status.as_u16(), &err_txt) {
            let site_s = crate::relay::detect_request_site(&headers, &state.cfg);
            let model_s = clean_payload
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let host_lbl = target_url.host_str().unwrap_or("relay");
            state.ops.spawn_upstream_ops_fault_alert(
                &site_s,
                &format!("媒体中转 ({})", host_lbl),
                model_s,
                status.as_u16(),
                fault,
                &err_txt,
            );
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Upstream service temporarily busy, please retry shortly",
                "server_error",
            );
        }
        let scrubbed = state.cfg.scrub_text(&err_txt, Some(target_url.as_str()));
        return crate::relay::finalize_response(
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, ct),
            Body::from(scrubbed),
        );
    }

    crate::relay::finalize_response(
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, ct),
        Body::from_stream(upstream_resp.bytes_stream()),
    )
}

fn infer_async_route_prefix(
    model_name: &str,
    explicit_route: &str,
    upstream_origin: &str,
    _site: &str,
    headers: &HeaderMap,
    cfg: &crate::config::AppConfig,
) -> String {
    let active = cfg.active_routes();
    let exp = explicit_route
        .trim()
        .trim_end_matches('/')
        .to_string();
    let target_hdr = headers
        .get("x-target-route")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .trim_end_matches('/');
    let chosen_exp = if !exp.is_empty() { exp.as_str() } else { target_hdr };

    if !chosen_exp.is_empty() {
        if let Some(rc) = active.iter().find(|r| r.prefix == chosen_exp) {
            return rc.prefix.clone();
        }
    }

    let up = upstream_origin.trim();
    if !up.is_empty() {
        for r in &active {
            if !r.prefix.is_empty() && up.ends_with(&r.prefix) {
                return r.prefix.clone();
            }
        }
        for r in &active {
            let fo = r.first_origin();
            if !r.internal_alias && !fo.is_empty() && up.starts_with(fo) {
                return r.prefix.clone();
            }
        }
    }

    for r in &active {
        if r.matches_async_model(model_name) {
            return r.prefix.clone();
        }
    }

    let m = model_name.trim().to_ascii_lowercase();
    for r in &active {
        if !r.internal_alias
            && (r.model_map.keys().any(|k| k.trim().eq_ignore_ascii_case(&m))
                || cfg
                    .resolve_route_rule(r)
                    .compat
                    .model_map
                    .keys()
                    .any(|k| k.trim().eq_ignore_ascii_case(&m)))
        {
            return r.prefix.clone();
        }
    }
    let wants_gemini = m.starts_with("gemini-")
        || m.contains("banana")
        || m.contains("imagen")
        || cfg.gemini_primary_model_map.contains_key(&m)
        || cfg.self_pool_model_map.contains_key(&m);
    if wants_gemini {
        if let Some(r) = active.iter().find(|r| !r.internal_alias && r.kind == RouteKind::GeminiDual && !r.is_self_pool) {
            return r.prefix.clone();
        }
        if let Some(r) = active.iter().find(|r| r.kind == RouteKind::GeminiDual) {
            return r.prefix.clone();
        }
    }
    if let Some(r) = active.iter().find(|r| !r.internal_alias && r.kind == RouteKind::OpenAi) {
        return r.prefix.clone();
    }
    active.first().map(|r| r.prefix.clone()).unwrap_or_else(|| "/openai".into())
}

pub async fn handle_async_image_submit(
    state: &GatewayState,
    req: Request,
    site: &str,
    tracker: &mut RequestTracker,
    route_prefix_override: Option<&str>,
) -> Response {
    let (headers, _, raw_bytes) = match read_body_bytes(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let goog_key = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let caller_hash_hdr = headers
        .get("x-aigate-caller-hash")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if auth.is_empty() && goog_key.is_empty() && caller_hash_hdr.is_empty() {
        return json_error(StatusCode::UNAUTHORIZED, "Missing Authorization header", "authentication_error");
    }

    let auth_hash = if !caller_hash_hdr.is_empty() {
        caller_hash_hdr
    } else {
        TaskStore::hash_auth(if !auth.is_empty() { &auth } else { &goog_key })
    };
    let public_origin = extract_public_origin(&headers, &state.cfg);
    let raw_ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let explicit_route = route_prefix_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            headers
                .get("x-async-route")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .trim()
                .to_string()
        });
    let upstream_origin = headers
        .get("x-upstream-origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let model_map_hdr = headers
        .get("x-model-map")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let bridge_token = headers
        .get("x-bridge-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let fb_group_hdr = crate::relay::extract_request_group_tag(&headers, &state.cfg).unwrap_or_default();

    let mut model_name = String::new();
    let mut requested_n: usize = 1;
    let mut is_edit_action = false;
    let dispatch_ct: String;
    let dispatch_body: Bytes;

    if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
        let parts = match parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
        };
        let mut payload_part_obj: Option<Value> = None;
        let mut has_direct_file = false;
        let mut mp_prompt_str = String::new();
        for p in &parts {
            if payload_part_obj.is_none() && p.name == "__payload" {
                match serde_json::from_slice::<Value>(&p.bytes) {
                    Ok(v) => payload_part_obj = Some(v),
                    Err(_) => return json_error(StatusCode::BAD_REQUEST, "Invalid __payload JSON", "invalid_request_error"),
                }
                continue;
            }
            if p.filename.is_some() {
                has_direct_file = true;
            } else {
                let text_val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                let key_clean = p.name.trim_end_matches("[]").to_ascii_lowercase();
                if matches!(
                    key_clean.as_str(),
                    "image" | "image_url" | "file" | "file_url" | "video" | "video_url" | "youtube_url"
                ) && !text_val.is_empty()
                {
                    has_direct_file = true;
                } else if p.name == "model" {
                    model_name = text_val;
                } else if p.name == "prompt" {
                    mp_prompt_str = text_val;
                } else if p.name == "n" {
                    if let Ok(nv) = text_val.parse::<usize>() {
                        requested_n = nv;
                    }
                }
            }
        }
        {
            let guard = state.cfg.active_content_guard();
            if guard.config.enabled {
                let g_txt = if let Some(ref po) = payload_part_obj {
                    crate::moderation::extract_guard_text_from_json(po)
                } else {
                    mp_prompt_str.clone()
                };
                let verdict = crate::moderation::evaluate_content_guard(
                    &guard,
                    &state.http,
                    &g_txt,
                    crate::moderation::GuardScope::Image,
                    false,
                    false,
                )
                .await;
                if !verdict.allowed {
                    state.ops.push_event(
                        "content_blocked",
                        &format!(
                            "前置内容拦截 [async] `{}` ({}) | {}",
                            if model_name.is_empty() { "async_submit" } else { &model_name },
                            verdict.stage,
                            verdict.reason
                        ),
                    );
                    return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                }
            }
        }

        if let Some(p_obj) = payload_part_obj {
            let mut part_map = HashMap::new();
            let mut uploaded = 0usize;
            let mut file_idx = 0usize;
            for p in parts {
                if p.name == "__payload" {
                    continue;
                }
                let assigned = if !p.name.is_empty() {
                    p.name
                } else {
                    let s = format!("f{}", file_idx);
                    file_idx += 1;
                    s
                };
                let sample = &p.bytes[..p.bytes.len().min(64)];
                let (mime, ext) = resolve_mime_and_ext(&p.content_type, p.filename.as_deref().unwrap_or(""), sample);
                let key = MediaStorage::make_object_key(&ext);
                if let Err(e) = state.storage.put_media_object(&key, p.bytes, &mime).await {
                    return json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error");
                }
                uploaded += 1;
                part_map.insert(assigned, format!("{}/f/{}", public_origin, key));
            }
            let mut materialized = match state
                .storage
                .materialize_node(&p_obj, &part_map, &public_origin, &mut uploaded)
                .await
            {
                Ok(v) => v,
                Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
            };
            model_name = materialized
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if let Some(nv) = materialized
                .get("n")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
            {
                let max_n = state.cfg.active_max_image_batch_n() as i64;
                if !(1..=max_n).contains(&nv) {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        &format!("n must be between 1 and {}", max_n),
                        "invalid_request_error",
                    );
                }
                requested_n = nv as usize;
            }
            if !collect_json_ref_candidates(&materialized).is_empty() {
                is_edit_action = true;
            }
            if let Some(obj) = materialized.as_object_mut() {
                obj.remove("response_format");
            }
            dispatch_ct = "application/json".into();
            dispatch_body = Bytes::from(serde_json::to_vec(&materialized).unwrap_or_default());
        } else {
            if has_direct_file {
                is_edit_action = true;
            }
            let max_n = state.cfg.active_max_image_batch_n();
            if !(1..=max_n).contains(&requested_n) {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    &format!("n must be between 1 and {}", max_n),
                    "invalid_request_error",
                );
            }
            dispatch_ct = raw_ct;
            dispatch_body = raw_bytes;
        }
    } else {
        let payload: Value = match serde_json::from_slice::<Value>(&raw_bytes) {
            Ok(v) if v.is_object() => v,
            _ => return json_error(StatusCode::BAD_REQUEST, "Invalid JSON body", "invalid_request_error"),
        };
        {
            let guard = state.cfg.active_content_guard();
            if guard.config.enabled {
                let g_txt = crate::moderation::extract_guard_text_from_json(&payload);
                let verdict = crate::moderation::evaluate_content_guard(
                    &guard,
                    &state.http,
                    &g_txt,
                    crate::moderation::GuardScope::Image,
                    false,
                    false,
                )
                .await;
                if !verdict.allowed {
                    let m_lbl = payload.get("model").and_then(|v| v.as_str()).unwrap_or("async_submit");
                    state.ops.push_event(
                        "content_blocked",
                        &format!("前置内容拦截 [async] `{}` ({}) | {}", m_lbl, verdict.stage, verdict.reason),
                    );
                    return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                }
            }
        }
        let mut uploaded = 0usize;
        let mut materialized = match state
            .storage
            .materialize_node(&payload, &HashMap::new(), &public_origin, &mut uploaded)
            .await
        {
            Ok(v) => v,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
        };
        model_name = materialized
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let is_prompt_optional_task = materialized
            .get("task")
            .and_then(|v| v.as_str())
            .map(|t| {
                matches!(
                    t.trim().to_ascii_lowercase().as_str(),
                    "upscale" | "svg_layering"
                )
            })
            .unwrap_or(false);
        let prompt_str = materialized.get("prompt").and_then(|v| v.as_str()).unwrap_or("").trim();
        if !is_prompt_optional_task && prompt_str.is_empty() {
            return json_error(StatusCode::BAD_REQUEST, "prompt is required", "invalid_request_error");
        }
        if let Some(nv) = materialized
            .get("n")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
        {
            let max_n = state.cfg.active_max_image_batch_n() as i64;
            if !(1..=max_n).contains(&nv) {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    &format!("n must be between 1 and {}", max_n),
                    "invalid_request_error",
                );
            }
            requested_n = nv as usize;
        }
        if !collect_json_ref_candidates(&materialized).is_empty() {
            is_edit_action = true;
        }
        if let Some(obj) = materialized.as_object_mut() {
            obj.remove("response_format");
        }
        dispatch_ct = "application/json".into();
        dispatch_body = Bytes::from(serde_json::to_vec(&materialized).unwrap_or_default());
    }

    tracker.set_model(&model_name);
    let authed_gk = headers
        .get("x-aigate-gk-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|id| state.cfg.active_gateway_keys().into_iter().find(|k| k.id == id));
    if let Some(ref gk) = authed_gk {
        if !gk.allows_model(&model_name) {
            return json_error(
                StatusCode::FORBIDDEN,
                &format!("Gateway API key is not authorized for model `{}`", model_name),
                "permission_error",
            );
        }
    }
    let eff_explicit_route = if !explicit_route.is_empty() {
        explicit_route.clone()
    } else if let Some(ref gk) = authed_gk {
        gk.default_route.clone()
    } else {
        String::new()
    };
    let mut route_prefix = infer_async_route_prefix(
        &model_name,
        &eff_explicit_route,
        &upstream_origin,
        site,
        &headers,
        &state.cfg,
    );
    if let Some(ref gk) = authed_gk {
        if !gk.allows_route(&route_prefix) {
            if eff_explicit_route.is_empty() {
                if let Some(alt) = state
                    .cfg
                    .active_routes()
                    .into_iter()
                    .find(|r| !r.internal_alias && gk.allows_route(&r.prefix))
                {
                    route_prefix = alt.prefix;
                } else {
                    return json_error(
                        StatusCode::FORBIDDEN,
                        "Gateway API key is not authorized for this route",
                        "permission_error",
                    );
                }
            } else {
                return json_error(
                    StatusCode::FORBIDDEN,
                    "Gateway API key is not authorized for this route",
                    "permission_error",
                );
            }
        }
    }
    let sub_endpoint = if is_edit_action {
        "/v1/images/edits"
    } else {
        "/v1/images/generations"
    };
    let target_rc = state.cfg.active_routes().into_iter().find(|r| r.prefix == route_prefix);
    let target_rule_opt = target_rc.as_ref().map(|r| state.cfg.resolve_route_rule(r));
    if let Some(ref tr) = target_rule_opt {
        if tr.image_async.is_active() && dispatch_ct == "application/json" {
            if let Ok(v) = serde_json::from_slice::<Value>(&dispatch_body) {
                if let Err(msg) = crate::relay::image_async::prepare_declarative_async_image_json(
                    v,
                    tr,
                    state,
                    &public_origin,
                )
                .await
                {
                    return json_error(StatusCode::BAD_REQUEST, &msg, "invalid_request_error");
                }
            }
        }
    }

    let task_id = format!("img_{}", Uuid::new_v4().simple());
    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let display_model = if model_name.is_empty() {
        "gpt-image-2".to_string()
    } else {
        model_name.clone()
    };

    let initial_record = json!({
        "id": task_id,
        "object": "image.task",
        "model": display_model,
        "status": "in_progress",
        "progress": "10%",
        "created_at": now_sec,
        "requested_n": requested_n,
        "auth_hash": auth_hash,
    });
    if let Err(e) = state.tasks.put(&task_id, initial_record).await {
        tracing::error!("[async-image] failed to persist initial task {}: {}", task_id, e);
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Async task storage temporarily busy, please retry",
            "server_error",
        );
    }
    let fb_orig_active = state.cfg.active_fallback_origin();
    let incoming_is_self = (!fb_orig_active.is_empty() && upstream_origin.starts_with(&fb_orig_active))
        || state
            .cfg
            .active_routes()
            .iter()
            .any(|r| r.is_self_pool && (explicit_route == r.prefix || upstream_origin.ends_with(&r.prefix)));
    let auto_switched_to_self = target_rc.as_ref().map_or(false, |r| r.is_self_pool) && !incoming_is_self;

    let mut bg_headers = HeaderMap::new();
    if headers.contains_key("x-aigate-gk-authed") {
        bg_headers.insert("x-aigate-gk-authed", HeaderValue::from_static("1"));
    }
    if auto_switched_to_self {
        if let Some(as2_key) = state.cfg.pick_fallback_key(None) {
            if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {}", as2_key)) {
                bg_headers.insert(header::AUTHORIZATION, hv);
            }
            if let Ok(hv) = HeaderValue::from_str(&as2_key) {
                bg_headers.insert("x-goog-api-key", hv);
            }
        }
    }
    if !bg_headers.contains_key(header::AUTHORIZATION) {
        if !auth.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(&auth) {
                bg_headers.insert(header::AUTHORIZATION, hv);
            }
        }
        if !goog_key.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(&goog_key) {
                bg_headers.insert("x-goog-api-key", hv);
            }
        }
    }
    if let Ok(hv) = HeaderValue::from_str(&dispatch_ct) {
        bg_headers.insert(header::CONTENT_TYPE, hv);
    }
    bg_headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    if let Ok(hv) = HeaderValue::from_str(site) {
        if let Ok(hn) = axum::http::header::HeaderName::from_bytes(state.cfg.header_site().as_bytes()) {
            bg_headers.insert(hn, hv.clone());
        }
        bg_headers.insert("x-site", hv);
    }
    if !fb_group_hdr.is_empty() {
        let enc_grp = crate::relay::percent_encode_ascii_header(&fb_group_hdr);
        if let Ok(hv) = HeaderValue::from_str(&enc_grp) {
            if let Ok(hn) = axum::http::header::HeaderName::from_bytes(state.cfg.header_fb_group().as_bytes()) {
                bg_headers.insert(hn, hv.clone());
            }
            bg_headers.insert("x-fb-group", hv.clone());
            bg_headers.insert("x-aigate-inline-group", hv);
        }
    }
    let up_is_self_gateway = !upstream_origin.is_empty()
        && ((!public_origin.is_empty() && upstream_origin.starts_with(&public_origin))
            || state.cfg.active_routes().iter().any(|r| upstream_origin.ends_with(&r.prefix))
            || upstream_origin.contains(":1878")
            || upstream_origin.contains(":1879"));
    if !upstream_origin.is_empty() && !auto_switched_to_self && !up_is_self_gateway {
        if let Ok(hv) = HeaderValue::from_str(&upstream_origin) {
            bg_headers.insert("x-upstream-origin", hv);
        }
    }
    if !model_map_hdr.is_empty() && !auto_switched_to_self {
        if let Ok(hv) = HeaderValue::from_str(&model_map_hdr) {
            bg_headers.insert("x-model-map", hv);
        }
    }
    if !bridge_token.is_empty() {
        if let Ok(hv) = HeaderValue::from_str(&bridge_token) {
            bg_headers.insert("x-bridge-token", hv);
        }
    }

    let internal_path = format!("{}{}", route_prefix, sub_endpoint);
    let target_folder = target_rc
        .as_ref()
        .map(|r| r.folder.clone())
        .filter(|f| !f.trim().is_empty())
        .unwrap_or_else(|| "img".to_string());
    let needs_fanout = requested_n > 1
        && state.cfg.active_image_batch_fanout()
        && dispatch_ct == "application/json"
        && target_rc
            .as_ref()
            .map(|r| state.cfg.resolve_route_rule(r).compat.fanout_multi_n)
            .unwrap_or(true);

    let single_fanout_body = if needs_fanout {
        serde_json::from_slice::<Value>(&dispatch_body)
            .ok()
            .map(|mut v| {
                v["n"] = json!(1);
                Bytes::from(serde_json::to_vec(&v).unwrap_or_default())
            })
            .unwrap_or_else(|| dispatch_body.clone())
    } else {
        Bytes::new()
    };

    let is_gemini_route = target_rc
        .as_ref()
        .map(|r| matches!(r.kind, crate::config::RouteKind::GeminiDual))
        .unwrap_or_else(|| {
            let m_low = model_name.to_ascii_lowercase();
            m_low.contains("banana") || m_low.contains("gemini")
        });
    let rule_preserves_multi_outputs = target_rule_opt
        .as_ref()
        .map_or(false, |tr| tr.image_async.is_active() && tr.image_async.preserve_all_outputs);
    let allow_multi_layer = is_gemini_route
        || rule_preserves_multi_outputs
        || serde_json::from_slice::<Value>(&dispatch_body)
            .ok()
            .map(|v| {
                let task = v.get("task").and_then(|x| x.as_str()).unwrap_or("").trim();
                let fmt = v.get("output_format").and_then(|x| x.as_str()).unwrap_or("").trim();
                let bg = v.get("background").and_then(|x| x.as_str()).unwrap_or("").trim();
                task.eq_ignore_ascii_case("svg_layering")
                    || fmt.eq_ignore_ascii_case("svg")
                    || bg.eq_ignore_ascii_case("transparent")
            })
            .unwrap_or(false);

    let bg_state = state.clone();
    let bg_task_id = task_id.clone();
    let bg_model = display_model.clone();
    let bg_site = site.to_string();
    let bg_pub_origin = public_origin.clone();
    let bg_job_guard = state.tasks.track_background_job();

    tokio::spawn(async move {
        let _job_guard = bg_job_guard;
        let mut items: Vec<Value> = Vec::new();
        let mut usage_acc = crate::relay::oai::ImageUsageAccumulator::default();
        let mut grid_image_url_opt: Option<String> = None;
        let mut last_status = 200u16;
        let mut err_text = String::new();

        async fn collect_async_data_items(
            st: &GatewayState,
            arr: &[Value],
            folder: &str,
            pub_orig: &str,
            dst: &mut Vec<Value>,
        ) {
            for it in arr {
                if it.get("url").and_then(|u| u.as_str()).map_or(false, |u| !u.is_empty()) {
                    dst.push(it.clone());
                } else if let Some(b64) = it.get("b64_json").and_then(|b| b.as_str()).filter(|s| !s.is_empty()) {
                    if let Ok(decoded) = crate::media::decode_base64_flexible(b64) {
                        if let Ok(url) = st
                            .storage
                            .store_generated_image(Bytes::from(decoded), "image/png", folder, pub_orig)
                            .await
                        {
                            let mut obj = it.as_object().cloned().unwrap_or_default();
                            obj.remove("b64_json");
                            obj.insert("url".into(), Value::String(url));
                            dst.push(Value::Object(obj));
                            continue;
                        }
                    }
                    dst.push(it.clone());
                }
            }
        }

        if needs_fanout {
            let futs = (0..requested_n).map(|_| {
                let st_cl = bg_state.clone();
                let p_cl = internal_path.clone();
                let h_cl = bg_headers.clone();
                let b_cl = single_fanout_body.clone();
                let s_cl = bg_site.clone();
                async move {
                    let mut last_code = 502u16;
                    let mut last_txt = String::new();
                    for attempt in 0..2 {
                        let resp = dispatch_internal_subrequest(
                            &st_cl,
                            Method::POST,
                            &p_cl,
                            h_cl.clone(),
                            b_cl.clone(),
                            &s_cl,
                        )
                        .await;
                        let code = resp.status().as_u16();
                        let body = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
                            .await
                            .unwrap_or_default();
                        let txt = String::from_utf8_lossy(&body).to_string();
                        if (200..300).contains(&code) {
                            return (code, txt);
                        }
                        last_code = code;
                        last_txt = txt;
                        let transient = code == 429 || (500..600).contains(&code);
                        if !transient || attempt == 1 {
                            break;
                        }
                    }
                    (last_code, last_txt)
                }
            });
            let results = join_all(futs).await;
            for (code, txt) in results {
                if (200..300).contains(&code) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&txt) {
                        if let Some(u) = parsed.get("usage") {
                            usage_acc.ingest(u);
                        }
                        if let Some(arr) = parsed.get("data").and_then(|v| v.as_array()) {
                            let capped: &[Value] = if !allow_multi_layer && arr.len() > 1 {
                                &arr[arr.len() - 1..]
                            } else {
                                arr
                            };
                            collect_async_data_items(&bg_state, capped, &target_folder, &bg_pub_origin, &mut items).await;
                        }
                    }
                } else if err_text.is_empty() {
                    last_status = code;
                    err_text = txt;
                }
            }
        } else {
            let mut single_bg_headers = bg_headers;
            if let Ok(hv) = HeaderValue::from_str(&bg_task_id) {
                single_bg_headers.insert("x-aigate-async-task-id", hv);
            }
            let resp = dispatch_internal_subrequest(
                &bg_state,
                Method::POST,
                &internal_path,
                single_bg_headers,
                dispatch_body,
                &bg_site,
            )
            .await;
            last_status = resp.status().as_u16();
            let body = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let txt = String::from_utf8_lossy(&body).to_string();
            if (200..300).contains(&last_status) {
                if let Ok(parsed) = serde_json::from_str::<Value>(&txt) {
                    if let Some(u) = parsed.get("usage") {
                        usage_acc.ingest(u);
                    }
                    if let Some(g) = parsed
                        .get("grid_image_url")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        grid_image_url_opt = Some(g.to_string());
                    }
                    if let Some(arr) = parsed.get("data").and_then(|v| v.as_array()) {
                        let cap_n = requested_n.max(1);
                        let capped: &[Value] = if !allow_multi_layer && arr.len() > cap_n {
                            &arr[arr.len() - cap_n..]
                        } else {
                            arr
                        };
                        collect_async_data_items(&bg_state, capped, &target_folder, &bg_pub_origin, &mut items).await;
                    }
                }
            }
            if items.is_empty() {
                err_text = txt;
            }
        }

        let finished_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        if !allow_multi_layer {
            let cap_n = requested_n.max(1);
            if items.len() > cap_n {
                let drop_n = items.len() - cap_n;
                items.drain(0..drop_n);
            }
        }
        let final_record = if !items.is_empty() {
            let delivered = items.len();
            let billable_count = delivered.min(requested_n.max(1));
            let mut rec = json!({
                "id": bg_task_id,
                "object": "image.task",
                "model": bg_model,
                "status": "completed",
                "progress": "100%",
                "created_at": now_sec,
                "completed_at": finished_sec,
                "requested_n": requested_n,
                "delivered_n": delivered,
                "image_count": billable_count,
                "data": items,
                "auth_hash": auth_hash,
            });
            if delivered < requested_n {
                rec["partial"] = json!(true);
            }
            if let Some(u_json) = usage_acc.to_json() {
                rec["usage"] = u_json;
            }
            if let Some(grid_u) = grid_image_url_opt {
                rec["grid_image_url"] = Value::String(grid_u);
            }
            rec
        } else {
            json!({
                "id": bg_task_id,
                "object": "image.task",
                "model": bg_model,
                "status": "failed",
                "progress": "100%",
                "created_at": now_sec,
                "completed_at": finished_sec,
                "requested_n": requested_n,
                "delivered_n": 0,
                "image_count": 0,
                "error": {
                    "code": "image_generation_failed",
                    "message": extract_readable_error(&err_text, last_status),
                },
                "auth_hash": auth_hash,
            })
        };
        if let Err(e) = bg_state.tasks.put(&bg_task_id, final_record).await {
            tracing::warn!("[async-image] failed to persist final state for {}: {}", bg_task_id, e);
        }
    });

    (
        StatusCode::OK,
        Json(json!({
            "id": task_id,
            "object": "image.task",
            "model": display_model,
            "status": "queued",
            "progress": "0%",
            "created_at": now_sec,
        })),
    )
        .into_response()
}

pub async fn handle_async_image_query(state: &GatewayState, headers: &HeaderMap, task_id: &str) -> Response {
    if !TaskStore::is_valid_task_id(task_id) {
        return json_error(StatusCode::NOT_FOUND, "Task not found", "invalid_request_error");
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let goog_key = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let caller_hash_hdr = headers
        .get("x-aigate-caller-hash")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if auth.is_empty() && goog_key.is_empty() && caller_hash_hdr.is_empty() {
        return json_error(StatusCode::UNAUTHORIZED, "Missing Authorization header", "authentication_error");
    }

    let Some(mut record) = state.tasks.get(task_id).await else {
        return json_error(StatusCode::NOT_FOUND, "Task not found", "invalid_request_error");
    };

    let caller_hash = if !caller_hash_hdr.is_empty() {
        caller_hash_hdr.to_string()
    } else {
        TaskStore::hash_auth(if !auth.is_empty() { auth } else { goog_key })
    };
    if let Some(stored_hash) = record.get("auth_hash").and_then(|v| v.as_str()) {
        if !stored_hash.is_empty() && stored_hash != caller_hash {
            return json_error(StatusCode::NOT_FOUND, "Task not found", "invalid_request_error");
        }
    }

    if let Some(obj) = record.as_object_mut() {
        obj.remove("auth_hash");
    }
    (StatusCode::OK, Json(record)).into_response()
}

/// Authenticated streaming media solidification endpoint (`POST /media/ingest`):
/// Fetches one (`"url"`) or multiple (`"urls"`, up to 16) upstream video/audio/image URLs
/// and streams them directly into 24h R2 (via single PUT or 8MB S3 Multipart Upload) or local TTL `/f/*` storage,
/// returning clean anonymized direct URLs while optionally preserving configured `trusted_cdn_domains`.
pub async fn handle_authenticated_media_ingest(state: &GatewayState, req: Request) -> Response {
    if req.method() != Method::POST {
        return json_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed", "invalid_request_error");
    }
    let (headers, _, raw_bytes) = match read_body_bytes(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let bearer_tok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
        .unwrap_or("")
        .trim();
    let bridge_tok = headers
        .get("x-bridge-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let provided = if !bridge_tok.is_empty() { bridge_tok } else { bearer_tok };
    if !verify_secret_constant_time(provided, &state.cfg.bridge_secret) {
        return json_error(StatusCode::UNAUTHORIZED, "Unauthorized media ingest request", "authentication_error");
    }

    let Ok(payload) = serde_json::from_slice::<Value>(&raw_bytes) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid JSON body", "invalid_request_error");
    };
    let public_origin = extract_public_origin(&headers, &state.cfg);
    let folder = payload
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("vid")
        .trim()
        .to_string();
    let skip_trusted = payload
        .get("skip_trusted_cdns")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let mut extra_hdrs: HashMap<String, String> = HashMap::new();
    if let Some(hobj) = payload.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in hobj {
            if let Some(vs) = v.as_str() {
                if !k.trim().is_empty() && !vs.trim().is_empty() {
                    extra_hdrs.insert(k.trim().to_string(), vs.trim().to_string());
                }
            }
        }
    }
    let hdrs_opt = if extra_hdrs.is_empty() { None } else { Some(&extra_hdrs) };

    if let Some(arr) = payload.get("urls").and_then(|v| v.as_array()) {
        if arr.is_empty() || arr.len() > 16 {
            return json_error(
                StatusCode::BAD_REQUEST,
                "urls must contain between 1 and 16 items",
                "invalid_request_error",
            );
        }
        let mut results = Vec::with_capacity(arr.len());
        for chunk in arr.chunks(4) {
            let futs = chunk.iter().map(|u_val| {
                let raw_u = u_val.as_str().unwrap_or("").trim().to_string();
                let st = state.clone();
                let fld = folder.clone();
                let pub_o = public_origin.clone();
                async move {
                    if raw_u.is_empty() {
                        return json!({ "ok": false, "error": "Empty URL" });
                    }
                    match st.storage.ingest_external_media_url(&raw_u, &fld, hdrs_opt, skip_trusted, &pub_o).await {
                        Ok(meta) => json!({
                            "ok": true,
                            "url": meta.url,
                            "mime_type": meta.mime_type,
                            "bytes": meta.bytes,
                            "rehosted": meta.rehosted,
                            "trusted_cdn": meta.trusted_cdn,
                        }),
                        Err(e) => json!({
                            "ok": false,
                            "error": e.to_string(),
                        }),
                    }
                }
            });
            results.extend(join_all(futs).await);
        }
        return (StatusCode::OK, Json(json!({ "ok": true, "items": results }))).into_response();
    }

    let raw_url = payload.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
    if raw_url.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "url is required", "invalid_request_error");
    }
    match state
        .storage
        .ingest_external_media_url(raw_url, &folder, hdrs_opt, skip_trusted, &public_origin)
        .await
    {
        Ok(meta) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "url": meta.url,
                "mime_type": meta.mime_type,
                "bytes": meta.bytes,
                "rehosted": meta.rehosted,
                "trusted_cdn": meta.trusted_cdn,
            })),
        )
            .into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error"),
    }
}

fn is_upstream_internal_leak_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    if matches!(k.as_str(), "request_id" | "client_request_id" | "x_request_id") {
        return false;
    }
    matches!(
        k.as_str(),
        "billing_quota" | "billing_amount" | "upstream_cost" | "channel_cost" | "upstream_url"
    ) || k.starts_with("billing_")
        || k.starts_with("upstream_")
        || k.ends_with("_cost")
        || k.ends_with("_quota")
        || k.ends_with("_request")
}

fn is_video_or_cover_url_field(field_key: &str) -> Option<&'static str> {
    match field_key {
        "video_url" | "videoUrl" | "download_url" | "downloadUrl" | "mp4_url" | "content_url" | "file_url" | "url" | "uri" => {
            Some("vid")
        }
        "cover_url" | "coverUrl" | "thumbnail_url" | "thumbnailUrl" | "poster_url" | "posterUrl" => Some("img"),
        _ => None,
    }
}

fn rewrite_custom_dot_segments<'a>(
    node: &'a mut Value,
    segs: &'a [&'a str],
    state: &'a GatewayState,
    same_host: &'a str,
    upstream_hdrs: &'a HashMap<String, String>,
    skip_trusted: bool,
    public_origin: &'a str,
    depth: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(async move {
        if depth > 14 {
            return false;
        }
        if segs.is_empty() {
            if let Some(u) = node.as_str().map(|s| s.trim().to_string()) {
                if u.starts_with("http://") || u.starts_with("https://") {
                    let use_hdrs = Url::parse(&u)
                        .ok()
                        .and_then(|pu| pu.host_str().map(|h| h.eq_ignore_ascii_case(same_host)))
                        .unwrap_or(false)
                        && !upstream_hdrs.is_empty();
                    if let Ok(meta) = state
                        .storage
                        .ingest_external_media_url(
                            &u,
                            "vid",
                            if use_hdrs { Some(upstream_hdrs) } else { None },
                            skip_trusted,
                            public_origin,
                        )
                        .await
                    {
                        if meta.url != u {
                            *node = Value::String(meta.url);
                            return true;
                        }
                    }
                }
            }
            return false;
        }
        let head = segs[0];
        let rest = &segs[1..];
        let mut changed = false;
        if head == "*" {
            match node {
                Value::Array(arr) => {
                    for child in arr.iter_mut() {
                        if rewrite_custom_dot_segments(child, rest, state, same_host, upstream_hdrs, skip_trusted, public_origin, depth + 1).await {
                            changed = true;
                        }
                    }
                }
                Value::Object(map) => {
                    for child in map.values_mut() {
                        if rewrite_custom_dot_segments(child, rest, state, same_host, upstream_hdrs, skip_trusted, public_origin, depth + 1).await {
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
        } else if let Ok(idx) = head.parse::<usize>() {
            if let Some(arr) = node.as_array_mut() {
                if let Some(child) = arr.get_mut(idx) {
                    if rewrite_custom_dot_segments(child, rest, state, same_host, upstream_hdrs, skip_trusted, public_origin, depth + 1).await {
                        changed = true;
                    }
                }
            }
        } else if let Some(map) = node.as_object_mut() {
            if let Some(child) = map.get_mut(head) {
                if rewrite_custom_dot_segments(child, rest, state, same_host, upstream_hdrs, skip_trusted, public_origin, depth + 1).await {
                    changed = true;
                }
            }
        }
        changed
    })
}

fn walk_and_solidify_video_tree<'a>(
    node: &'a mut Value,
    state: &'a GatewayState,
    same_host: &'a str,
    upstream_hdrs: &'a HashMap<String, String>,
    skip_trusted: bool,
    rehost_enabled: bool,
    strip_leaks: bool,
    public_origin: &'a str,
    depth: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(async move {
        if depth > 12 {
            return false;
        }
        let mut changed = false;
        match node {
            Value::Object(map) => {
                if strip_leaks {
                    let leak_keys: Vec<String> = map
                        .keys()
                        .filter(|k| is_upstream_internal_leak_key(k))
                        .cloned()
                        .collect();
                    for lk in leak_keys {
                        if map.remove(&lk).is_some() {
                            changed = true;
                        }
                    }
                }
                let keys: Vec<String> = map.keys().cloned().collect();
                for k in keys {
                    if rehost_enabled {
                        if let Some(default_fld) = is_video_or_cover_url_field(&k) {
                            if let Some(u) = map.get(&k).and_then(|v| v.as_str()).map(|s| s.trim().to_string()) {
                                if u.starts_with("http://") || u.starts_with("https://") {
                                    let use_hdrs = Url::parse(&u)
                                        .ok()
                                        .and_then(|pu| pu.host_str().map(|h| h.eq_ignore_ascii_case(same_host)))
                                        .unwrap_or(false)
                                        && !upstream_hdrs.is_empty();
                                    if let Ok(meta) = state
                                        .storage
                                        .ingest_external_media_url(
                                            &u,
                                            default_fld,
                                            if use_hdrs { Some(upstream_hdrs) } else { None },
                                            skip_trusted,
                                            public_origin,
                                        )
                                        .await
                                    {
                                        if meta.url != u {
                                            map.insert(k.clone(), Value::String(meta.url));
                                            changed = true;
                                        }
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                    if let Some(child) = map.get_mut(&k) {
                        if walk_and_solidify_video_tree(
                            child,
                            state,
                            same_host,
                            upstream_hdrs,
                            skip_trusted,
                            rehost_enabled,
                            strip_leaks,
                            public_origin,
                            depth + 1,
                        )
                        .await
                        {
                            changed = true;
                        }
                    }
                }
            }
            Value::Array(arr) => {
                for child in arr.iter_mut() {
                    if walk_and_solidify_video_tree(
                        child,
                        state,
                        same_host,
                        upstream_hdrs,
                        skip_trusted,
                        rehost_enabled,
                        strip_leaks,
                        public_origin,
                        depth + 1,
                    )
                    .await
                    {
                        changed = true;
                    }
                }
            }
            _ => {}
        }
        changed
    })
}

/// Automatically re-hosts completed external video & cover URLs in `/v1/videos*`, `/v1/video/*`,
/// and Veo `/v1beta/operations/*` JSON responses into 24h R2 / local TTL storage and strips internal upstream billing keys.
pub async fn solidify_video_response_json(
    parsed: &mut Value,
    state: &GatewayState,
    route_cfg: &crate::config::RouteConfig,
    rule: &crate::rules::RuleDef,
    active_upstream_origin: &str,
    upstream_auth: &str,
    upstream_goog_key: &str,
    public_origin: &str,
) -> bool {
    let strip_leaks = !route_cfg.keep_external_url;
    let vmode = rule.compat.video_delivery_mode.trim().to_ascii_lowercase();
    let force_rehost = vmode == "force_r2" || vmode == "force_rehost";
    let global_video_rehost = state.cfg.controls.read().video_rehost_enabled;
    let rehost_enabled = !route_cfg.keep_external_url
        && vmode != "passthrough"
        && (force_rehost || global_video_rehost);
    let skip_trusted = !force_rehost;

    let same_host = Url::parse(active_upstream_origin)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default();
    let mut upstream_hdrs = HashMap::new();
    if !upstream_auth.trim().is_empty() {
        upstream_hdrs.insert("Authorization".to_string(), upstream_auth.trim().to_string());
    }
    if !upstream_goog_key.trim().is_empty() {
        upstream_hdrs.insert("x-goog-api-key".to_string(), upstream_goog_key.trim().to_string());
    }

    let mut changed = false;
    if rehost_enabled && !rule.compat.response_video_paths.is_empty() {
        for dp in &rule.compat.response_video_paths {
            let segs: Vec<&str> = dp.split('.').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            if !segs.is_empty()
                && rewrite_custom_dot_segments(
                    parsed,
                    &segs,
                    state,
                    &same_host,
                    &upstream_hdrs,
                    skip_trusted,
                    public_origin,
                    0,
                )
                .await
            {
                changed = true;
            }
        }
    }

    if walk_and_solidify_video_tree(
        parsed,
        state,
        &same_host,
        &upstream_hdrs,
        skip_trusted,
        rehost_enabled,
        strip_leaks,
        public_origin,
        0,
    )
    .await
    {
        changed = true;
    }
    changed
}
