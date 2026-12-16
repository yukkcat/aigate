use crate::config::{is_private_or_local_host, RouteConfig};
use crate::media::{parse_multipart_zero_copy, resolve_mime_and_ext};
use crate::ops::feishu::now_unix_ms;
use crate::ops::RequestTracker;
use crate::r2::MediaStorage;
use crate::relay::oai::resolve_to_public_media_url;
use crate::relay::{json_error, GatewayState};
use crate::rules::RuleDef;
use crate::tasks::TaskStore;
use axum::body::Body;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde_json::{json, Value};
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoAdapterAction {
    Submit,
    Poll(String),
    Content(String),
}

/// Detects standard OpenAI `/v1/videos` (and `/v1/video/generations`) sub-paths handled by
/// a declarative `[video_async]` rule.
pub fn match_video_adapter_action(method: &Method, sub_path: &str) -> Option<VideoAdapterAction> {
    let clean = sub_path.trim().trim_end_matches('/');
    if *method == Method::POST {
        if clean == "/v1/videos" || clean == "/v1/video/generations" {
            return Some(VideoAdapterAction::Submit);
        }
        return None;
    }
    if *method == Method::GET || *method == Method::HEAD {
        if let Some(rest) = clean.strip_prefix("/v1/videos/") {
            if let Some(tid) = rest.strip_suffix("/content") {
                let id = tid.trim().trim_matches('/');
                if !id.is_empty() && !id.contains('/') {
                    return Some(VideoAdapterAction::Content(id.to_string()));
                }
            } else if *method == Method::GET && !rest.is_empty() && !rest.contains('/') {
                return Some(VideoAdapterAction::Poll(rest.to_string()));
            }
        }
        if *method == Method::GET {
            if let Some(rest) = clean.strip_prefix("/v1/video/generations/") {
                if !rest.is_empty() && !rest.contains('/') {
                    return Some(VideoAdapterAction::Poll(rest.to_string()));
                }
            }
        }
    }
    None
}

fn collect_video_json_ref_candidates(payload: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(obj) = payload.as_object() else {
        return out;
    };
    let mut push_val = |v: &Value| {
        if let Some(s) = v.as_str() {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
        } else if let Some(m) = v.as_object() {
            for k in ["url", "image_url", "file_url"] {
                if let Some(s) = m.get(k).and_then(|x| x.as_str()) {
                    let t = s.trim();
                    if !t.is_empty() {
                        out.push(t.to_string());
                        break;
                    }
                } else if let Some(inner_u) = v.pointer("/image_url/url").and_then(|x| x.as_str()) {
                    let t = inner_u.trim();
                    if !t.is_empty() {
                        out.push(t.to_string());
                        break;
                    }
                }
            }
        }
    };

    for key in [
        "input_reference",
        "image",
        "image_url",
        "first_frame_image",
        "last_frame_image",
        "file",
        "file_url",
    ] {
        if let Some(v) = obj.get(key) {
            if let Some(arr) = v.as_array() {
                for item in arr {
                    push_val(item);
                }
            } else {
                push_val(v);
            }
        }
    }
    for key in ["images", "reference_images", "image_urls", "image_list"] {
        if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                push_val(item);
            }
        }
    }
    out
}

fn build_openai_video_response(rec: &Value) -> Value {
    let id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let created_at = rec.get("created_at").and_then(|v| v.as_i64()).unwrap_or_else(|| chrono::Utc::now().timestamp());
    let status = rec.get("status").and_then(|v| v.as_str()).unwrap_or("queued");
    let model = rec.get("model").and_then(|v| v.as_str()).unwrap_or("");
    let progress = rec.get("progress").and_then(|v| v.as_u64()).unwrap_or(0);
    let size = rec.get("size").and_then(|v| v.as_str()).unwrap_or("");
    let seconds = rec.get("seconds").and_then(|v| v.as_str()).unwrap_or("");
    let video_url = rec.get("video_url").and_then(|v| v.as_str()).unwrap_or("");
    let err_msg = rec.get("error_message").and_then(|v| v.as_str()).unwrap_or("");

    let mut out = json!({
        "id": id,
        "object": "video",
        "created_at": created_at,
        "status": status,
        "model": model,
        "progress": progress,
    });
    if !size.is_empty() {
        out["size"] = Value::String(size.to_string());
    }
    if !seconds.is_empty() {
        out["seconds"] = Value::String(seconds.to_string());
    }
    if status == "completed" && !video_url.is_empty() {
        out["video_url"] = Value::String(video_url.to_string());
        out["url"] = Value::String(video_url.to_string());
    }
    if status == "failed" {
        out["error"] = json!({
            "code": "video_generation_failed",
            "message": if err_msg.is_empty() { "Upstream video generation failed" } else { err_msg },
        });
    }
    out
}

fn resolve_pinned_poll_auth(state: &GatewayState, rec: &Value, caller_auth: &str) -> String {
    if let Some(pool_id) = rec.get("backup_pool_id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        if let Some(k) = state.ops.pool_auth_key_by_id(pool_id) {
            return format!("Bearer {}", k);
        }
    }
    if rec.get("use_fallback_key").and_then(|v| v.as_bool()) == Some(true) {
        if let Some(k) = state.cfg.pick_fallback_key(None) {
            return format!("Bearer {}", k);
        }
    }
    caller_auth.to_string()
}

async fn maybe_solidify_video_url(
    state: &GatewayState,
    rule: &RuleDef,
    route_cfg: &RouteConfig,
    raw_url: &str,
    upstream_origin: &str,
    upstream_auth: &str,
    public_origin: &str,
) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let resolved_url = if trimmed.starts_with('/') {
        format!("{}{}", upstream_origin.trim_end_matches('/'), trimmed)
    } else {
        trimmed.to_string()
    };
    let vmode = rule.compat.video_delivery_mode.trim().to_ascii_lowercase();
    let rehost_on = state.cfg.controls.read().video_rehost_enabled;
    let should_rehost = (vmode == "force_r2" || (rehost_on && vmode != "passthrough"))
        && !route_cfg.keep_external_url
        && (resolved_url.starts_with("http://") || resolved_url.starts_with("https://"));

    if !should_rehost {
        return resolved_url;
    }

    let skip_trusted = vmode != "force_r2";
    let mut hdrs = HashMap::new();
    if !upstream_auth.is_empty() {
        hdrs.insert("Authorization".to_string(), upstream_auth.to_string());
    }
    for (hk, hv) in &rule.compat.extra_headers {
        if !hk.trim().is_empty() && !hv.trim().is_empty() {
            hdrs.insert(hk.trim().to_string(), hv.trim().to_string());
        }
    }
    let folder_hint = if !route_cfg.folder.trim().is_empty() && route_cfg.folder != "img" {
        route_cfg.folder.trim()
    } else {
        "vid"
    };
    match state
        .storage
        .ingest_external_media_url(&resolved_url, folder_hint, Some(&hdrs), skip_trusted, public_origin)
        .await
    {
        Ok(meta) if !meta.url.trim().is_empty() => meta.url,
        _ => resolved_url,
    }
}

async fn poll_and_update_record(
    state: &GatewayState,
    rule: &RuleDef,
    route_cfg: &RouteConfig,
    mut rec: Value,
    task_id: &str,
    persist_record: bool,
    caller_auth: &str,
    public_origin: &str,
) -> Result<Value, Response> {
    let va = &rule.video_async;
    let upstream_id = rec
        .get("upstream_task_id")
        .and_then(|v| v.as_str())
        .unwrap_or(task_id)
        .to_string();
    let upstream_origin = rec
        .get("upstream_origin")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&route_cfg.primary_origin)
        .trim_end_matches('/')
        .to_string();
    let model = rec.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let poll_auth = resolve_pinned_poll_auth(state, &rec, caller_auth);
    let poll_path = va.resolve_poll_path(&upstream_id, &model);
    let url = format!("{}{}", upstream_origin, poll_path);

    let is_post = va.poll_method.trim().eq_ignore_ascii_case("POST");
    let mut rb = if is_post {
        state
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&json!({ "id": upstream_id, "task_id": upstream_id }))
    } else {
        state.http.get(&url)
    };
    if !poll_auth.is_empty() {
        rb = rb.header("Authorization", &poll_auth);
    }
    rb = rb
        .timeout(std::time::Duration::from_millis(state.cfg.active_upstream_timeout_ms()))
        .header("Accept", "application/json");
    for (hk, hv) in &rule.compat.extra_headers {
        if !hk.trim().is_empty() && !hv.trim().is_empty() {
            rb = rb.header(hk.trim(), hv.trim());
        }
    }

    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&upstream_origin));
            return Err(json_error(StatusCode::BAD_GATEWAY, &msg, "api_error"));
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let scrubbed = state.cfg.scrub_text(&txt, Some(&upstream_origin));
        return Err(Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .body(Body::from(scrubbed))
            .unwrap());
    }

    let Ok(parsed) = serde_json::from_str::<Value>(&txt) else {
        return Err(json_error(StatusCode::BAD_GATEWAY, "Invalid JSON returned from video status poll", "api_error"));
    };

    let raw_st = va.extract_raw_status(&parsed).unwrap_or_default();
    let mut norm_st = va.normalize_status(&raw_st);
    let raw_video_url = va.extract_video_url(&parsed, &rule.compat.response_video_paths);
    if norm_st != "failed" && raw_video_url.is_some() && raw_st.is_empty() {
        norm_st = "completed";
    }
    let progress = va.extract_progress(&parsed, norm_st);

    rec["status"] = Value::String(norm_st.to_string());
    rec["progress"] = json!(progress);
    if let Some(vu) = raw_video_url {
        let final_url = maybe_solidify_video_url(
            state,
            rule,
            route_cfg,
            &vu,
            &upstream_origin,
            &poll_auth,
            public_origin,
        )
        .await;
        rec["video_url"] = Value::String(final_url);
        if norm_st != "failed" {
            rec["status"] = Value::String("completed".to_string());
            rec["progress"] = json!(100);
        }
    }
    if norm_st == "failed" {
        let raw_err = va.extract_error_message(&parsed).unwrap_or_else(|| "Video generation failed".into());
        let clean_err = state.cfg.scrub_text(&raw_err, Some(&upstream_origin));
        rec["error_message"] = Value::String(clean_err);
    }

    if persist_record {
        let _ = state.tasks.put(task_id, rec.clone()).await;
    }
    Ok(rec)
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_video_async_adapter(
    state: &GatewayState,
    action: VideoAdapterAction,
    headers: &HeaderMap,
    method: &Method,
    raw_bytes: Bytes,
    route_cfg: &RouteConfig,
    rule: &RuleDef,
    upstream_origin: &str,
    primary_auth: &str,
    caller_auth: &str,
    public_origin: &str,
    model_map: Option<&HashMap<String, String>>,
    site: &str,
    tracker: &mut RequestTracker,
) -> Response {
    let auth_hash = TaskStore::hash_auth(caller_auth);

    match action {
        VideoAdapterAction::Submit => {
            let raw_ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            let mut payload: Value;
            let mut uploaded_ref_urls: Vec<String> = Vec::new();

            if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
                let parts = match parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
                    Ok(p) => p,
                    Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
                };
                // Pre-check content safety guard BEFORE uploading any binary media parts
                {
                    let guard = state.cfg.active_content_guard();
                    if guard.config.enabled {
                        let mp_prompt = parts
                            .iter()
                            .find(|p| p.filename.is_none() && p.name == "prompt")
                            .map(|p| String::from_utf8_lossy(&p.bytes).trim().to_string())
                            .unwrap_or_default();
                        let verdict = crate::moderation::evaluate_content_guard(
                            &guard,
                            &state.http,
                            &mp_prompt,
                            crate::moderation::GuardScope::Video,
                            false,
                            false,
                        )
                        .await;
                        if !verdict.allowed {
                            state.ops.push_event(
                                "content_blocked",
                                &format!(
                                    "前置内容拦截 [{}] `{}` ({}) | {}",
                                    site, &route_cfg.id, verdict.stage, verdict.reason
                                ),
                            );
                            return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                        }
                    }
                }

                let mut obj = serde_json::Map::new();
                for p in parts {
                    if p.filename.is_some()
                        || (!p.content_type.is_empty() && !p.content_type.starts_with("text/"))
                    {
                        let (mime, ext) = resolve_mime_and_ext(
                            &p.content_type,
                            p.filename.as_deref().unwrap_or(""),
                            &p.bytes[..p.bytes.len().min(64)],
                        );
                        let key = MediaStorage::make_object_key(&ext);
                        if let Err(e) = state.storage.put_media_object(&key, p.bytes, &mime).await {
                            return json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error");
                        }
                        uploaded_ref_urls.push(format!("{}/f/{}", public_origin, key));
                    } else if !p.name.is_empty() {
                        let field = p.name.trim_end_matches("[]").to_string();
                        let val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                        if !val.is_empty() {
                            obj.insert(field, Value::String(val));
                        }
                    }
                }
                payload = Value::Object(obj);
            } else {
                payload = match serde_json::from_slice::<Value>(&raw_bytes) {
                    Ok(v) if v.is_object() => v,
                    _ => return json_error(StatusCode::BAD_REQUEST, "Invalid JSON video request body", "invalid_request_error"),
                };
                // Pre-check content safety guard on JSON payload BEFORE materializing refs
                {
                    let guard = state.cfg.active_content_guard();
                    if guard.config.enabled {
                        let g_txt = crate::moderation::extract_guard_text_from_json(&payload);
                        let verdict = crate::moderation::evaluate_content_guard(
                            &guard,
                            &state.http,
                            &g_txt,
                            crate::moderation::GuardScope::Video,
                            false,
                            false,
                        )
                        .await;
                        if !verdict.allowed {
                            let m_lbl = payload.get("model").and_then(|v| v.as_str()).unwrap_or(&route_cfg.id);
                            state.ops.push_event(
                                "content_blocked",
                                &format!(
                                    "前置内容拦截 [{}] `{}` ({}) | {}",
                                    site, m_lbl, verdict.stage, verdict.reason
                                ),
                            );
                            return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                        }
                    }
                }
            }

            // Optional model mapping & telemetry tagging
            let mut model_name = payload
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !model_name.is_empty() {
                if let Some(mapped) = model_map.and_then(|mm| mm.get(&model_name)) {
                    payload["model"] = Value::String(mapped.clone());
                    model_name = mapped.clone();
                }
                tracker.set_model(&model_name);
            }
            let req_size = payload
                .get("size")
                .or_else(|| payload.get("aspect_ratio"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let req_seconds = payload
                .get("seconds")
                .or_else(|| payload.get("duration"))
                .map(|v| {
                    if let Some(s) = v.as_str() {
                        s.trim().to_string()
                    } else if let Some(n) = v.as_i64() {
                        n.to_string()
                    } else {
                        String::new()
                    }
                })
                .unwrap_or_default();

            // Materialize any JSON reference URLs / data URIs / /f/ keys to public HTTP(S) URLs
            let json_refs = collect_video_json_ref_candidates(&payload);
            for r in &json_refs {
                if let Some(u) = resolve_to_public_media_url(r, state, public_origin).await {
                    uploaded_ref_urls.push(u);
                }
            }
            let has_refs = !uploaded_ref_urls.is_empty();
            if has_refs {
                rule.video_async.inject_materialized_media(&mut payload, &uploaded_ref_urls);
            }

            // Apply standard declarative compat mappings (`size_map`, `strip_fields`, `rename_fields`, `inject_fields`)
            let _ = rule.compat.apply_request_json_mappings(&mut payload);

            let submit_path = rule.video_async.resolve_submit_path(has_refs, &model_name);
            let submit_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());

            // Resolve policy group & failover eligibility
            let explicit_group_tag = crate::relay::extract_request_group_tag(headers, &state.cfg);
            let raw_grp_name = if let Some(ig) = explicit_group_tag.as_deref() {
                crate::relay::canonicalize_group_tag(ig, &state.cfg)
            } else if !route_cfg.fallback_group.is_empty() {
                route_cfg.fallback_group.clone()
            } else {
                route_cfg.id.clone()
            };
            let pol_grp = crate::config::make_policy_group_key(site, &raw_grp_name);
            let fb_grp = pol_grp.as_str();
            let _route_id_alias = if explicit_group_tag.is_none()
                && route_cfg.fallback_group.trim().is_empty()
                && !route_cfg.id.trim().is_empty()
                && !route_cfg.id.trim().eq_ignore_ascii_case(&raw_grp_name)
            {
                Some(route_cfg.id.trim())
            } else {
                None
            };
            let has_route_fb_targets = !state.ops.route_fallback_targets(route_cfg).is_empty();
            if has_route_fb_targets || explicit_group_tag.is_some() {
                state.ops.note_seen_policy_entities(fb_grp, &model_name, explicit_group_tag.is_some());
            }
            let (cap_ok, _) = state.ops.route_supports_model_fallback(route_cfg, &model_name);

            let active_origin = upstream_origin.to_string();
            let active_auth = primary_auth.to_string();
            let active_pool_id = String::new();
            let active_used_fb_key = false;
            let _routed_direct_backup = false;

            let can_failover = cap_ok
                && route_cfg.enable_fallback
                && state.cfg.controls.read().fallback_enabled;

            let send_submit = |orig: &str, auth_val: &str, is_fb: bool| {
                let target_url = format!("{}{}", orig.trim_end_matches('/'), submit_path);
                let http_cl = state.http.clone();
                let ops_cl = state.ops.clone();
                let orig_s = orig.to_string();
                let pfx_s = route_cfg.prefix.clone();
                let auth_s = auth_val.to_string();
                let body_cl = submit_body.clone();
                let xh = rule.compat.extra_headers.clone();
                let req_to = std::time::Duration::from_millis(state.cfg.active_upstream_timeout_ms());
                async move {
                    let up_guard = ops_cl.begin_upstream_attempt(&orig_s, &pfx_s, is_fb);
                    let make_vid_rb = |force_fresh: bool| {
                        let client: &reqwest::Client = if force_fresh {
                            crate::relay::fresh_relay_http_client()
                        } else {
                            &http_cl
                        };
                        let mut rb = client
                            .post(&target_url)
                            .timeout(req_to)
                            .header("Content-Type", "application/json")
                            .header("Accept", "application/json")
                            .body(body_cl.clone());
                        if force_fresh {
                            rb = rb.header("Connection", "close");
                        }
                        if !auth_s.is_empty() {
                            rb = rb.header("Authorization", &auth_s);
                        }
                        for (hk, hv) in &xh {
                            if !hk.trim().is_empty() && !hv.trim().is_empty() {
                                rb = rb.header(hk.trim(), hv.trim());
                            }
                        }
                        rb
                    };
                    let t0 = std::time::Instant::now();
                    let res = match make_vid_rb(false).send().await {
                        Ok(r) => Ok(r),
                        Err(e) if t0.elapsed() < std::time::Duration::from_millis(2500) && !crate::relay::is_reqwest_timeout(&e) => {
                            make_vid_rb(true).send().await
                        }
                        Err(e) => Err(e),
                    };
                    match &res {
                        Ok(r) => {
                            let st = r.status().as_u16();
                            up_guard.finish(st, st == 504, "");
                        }
                        Err(e) => {
                            let is_to = crate::relay::is_reqwest_timeout(e);
                            up_guard.finish(if is_to { 504 } else { 502 }, is_to, &e.to_string());
                        }
                    }
                    res
                }
            };

            let mut win_resp: Option<(StatusCode, String, String, String, String, bool)> = None;
            let mut primary_fail_reason = String::new();
            let mut primary_err_resp: Option<(StatusCode, String)> = None;
            let mut primary_ops_fault = false;

            match send_submit(&active_origin, &active_auth, false).await {
                Ok(r) => {
                    let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                    let txt = r.text().await.unwrap_or_default();
                    if st.is_success() {
                        win_resp = Some((
                            st,
                            txt,
                            active_origin.clone(),
                            active_auth.clone(),
                            active_pool_id.clone(),
                            active_used_fb_key,
                        ));
                    } else {
                        if let Some(fault) = crate::config::detect_upstream_ops_fault(st.as_u16(), &txt) {
                            primary_ops_fault = true;
                            state.ops.spawn_upstream_ops_fault_alert(
                                site,
                                &route_cfg.label,
                                &model_name,
                                st.as_u16(),
                                fault,
                                &txt,
                            );
                        }
                        primary_fail_reason = crate::ops::format_upstream_error_reason(
                            st.as_u16(),
                            &txt,
                            &state.cfg.scrubber,
                            Some(&active_origin),
                        );
                        primary_err_resp = Some((st, txt));
                    }
                }
                Err(e) => {
                    primary_fail_reason = crate::ops::format_reqwest_error_reason(
                        &e,
                        &state.cfg.scrubber,
                        Some(&active_origin),
                    );
                }
            }

            let need_fb = win_resp.is_none()
                && can_failover
                && (primary_err_resp.is_none()
                    || primary_ops_fault
                    || primary_err_resp
                        .as_ref()
                        .map_or(false, |(st, txt)| rule.failover.should_retry_on_error(st.as_u16(), txt, &model_name)));

            if need_fb {
                if let Ok(_lease) = state.ops.try_acquire_fallback_lease(site, fb_grp, &model_name) {
                    state.ops.record_upstream_failover_out(&active_origin);
                    let fb_start = now_unix_ms();
                    let mut tried = vec![active_origin.clone()];
                    let mut prev_key: Option<String> = None;
                    let mut rescued = false;
                    let mut safety_451 = false;
                    let max_attempts = route_cfg.effective_fallback_retries(rule.failover.max_retries);
                    let mut last_fb_outcome = String::from("no_matching_pool");

                    for attempt_idx in 0..max_attempts {
                        let cand = if !route_cfg.fallback_pools.is_empty() {
                            let first = state
                                .ops
                                .select_best_pool_for_model(&route_cfg.fallback_pools, &tried, &model_name, false)
                                .map(|(pid, orig, k)| {
                                    tried.push(orig.clone());
                                    (pid, orig, k, false)
                                });
                            if first.is_some() {
                                first
                            } else if attempt_idx > 0 && (now_unix_ms() - fb_start) < 75_000 {
                                state
                                    .ops
                                    .select_best_pool_for_model(
                                        &route_cfg.fallback_pools,
                                        std::slice::from_ref(&active_origin),
                                        &model_name,
                                        false,
                                    )
                                    .map(|(pid, orig, k)| (pid, orig, k, false))
                            } else {
                                None
                            }
                        } else {
                            let fb_orig = if !route_cfg.fallback_origin.is_empty() {
                                route_cfg.fallback_origin.clone()
                            } else {
                                state.cfg.active_fallback_origin()
                            };
                            if fb_orig.is_empty() || !state.ops.origin_supports_model(&fb_orig, &model_name, false) {
                                None
                            } else {
                                let k = state.cfg.pick_fallback_key(prev_key.as_deref()).unwrap_or_default();
                                let used_k = !k.is_empty();
                                if used_k {
                                    prev_key = Some(k.clone());
                                }
                                Some((String::new(), fb_orig, k, used_k))
                            }
                        };
                        let Some((cand_pid, cand_orig, cand_key, cand_used_fb_k)) = cand else {
                            break;
                        };
                        let cand_auth = if cand_key.is_empty() {
                            primary_auth.to_string()
                        } else {
                            format!("Bearer {}", cand_key)
                        };

                        match send_submit(&cand_orig, &cand_auth, true).await {
                            Ok(r) => {
                                let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                                let txt = r.text().await.unwrap_or_default();
                                if st.is_success() {
                                    win_resp = Some((st, txt, cand_orig, cand_auth, cand_pid, cand_used_fb_k));
                                    rescued = true;
                                    last_fb_outcome = "ok".into();
                                    break;
                                }
                                let code = st.as_u16();
                                last_fb_outcome = crate::ops::format_upstream_error_reason(
                                    code,
                                    &txt,
                                    &state.cfg.scrubber,
                                    Some(&cand_orig),
                                );
                                if code == 451 {
                                    primary_err_resp = Some((st, txt));
                                    safety_451 = true;
                                    break;
                                }
                                if matches!(code, 400 | 401 | 403 | 413 | 422)
                                    || !rule.failover.should_retry_on_error(code, &txt, &model_name)
                                {
                                    break;
                                }
                            }
                            Err(e) => {
                                last_fb_outcome = crate::ops::format_reqwest_error_reason(
                                    &e,
                                    &state.cfg.scrubber,
                                    Some(&cand_orig),
                                );
                            }
                        }
                    }

                    let dur = (now_unix_ms() - fb_start).max(0) as u64;
                    state.ops.record_fallback_end_with_detail(
                        site,
                        fb_grp,
                        &model_name,
                        &primary_fail_reason,
                        &last_fb_outcome,
                        rescued,
                        safety_451,
                        dur,
                    );
                    state.ops.record_channel_fallback_outcome(&route_cfg.prefix, rescued, safety_451);
                }
            }

            let Some((_, raw_txt, win_origin, win_auth, win_pool_id, win_used_fb_key)) = win_resp else {
                if primary_ops_fault {
                    return json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Upstream service temporarily busy, please retry shortly",
                        "server_error",
                    );
                }
                if let Some((st, txt)) = primary_err_resp {
                    if st.as_u16() == 451 {
                        let gcfg = &state.cfg.active_content_guard().config;
                        return crate::moderation::build_upstream_safety_response(false, gcfg);
                    }
                    let scrubbed = state.cfg.scrub_text(&txt, Some(&active_origin));
                    return Response::builder()
                        .status(st)
                        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                        .body(Body::from(scrubbed))
                        .unwrap();
                }
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    if primary_fail_reason.is_empty() {
                        "Upstream video submission failed"
                    } else {
                        &primary_fail_reason
                    },
                    "api_error",
                );
            };

            let Ok(parsed) = serde_json::from_str::<Value>(&raw_txt) else {
                return json_error(StatusCode::BAD_GATEWAY, "Invalid JSON returned from video submit endpoint", "api_error");
            };

            let upstream_task_id = rule.video_async.extract_task_id(&parsed);
            let immediate_video_url = rule
                .video_async
                .extract_video_url(&parsed, &rule.compat.response_video_paths);
            if upstream_task_id.is_none() && immediate_video_url.is_none() {
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    "Upstream video submit response missing task ID (check video_async.task_id_paths)",
                    "api_error",
                );
            }

            let vid_id = format!("vid_{}", Uuid::new_v4().simple());
            let created_at = chrono::Utc::now().timestamp();
            let raw_st = rule.video_async.extract_raw_status(&parsed).unwrap_or_default();
            let mut status_str = if immediate_video_url.is_some() {
                "completed"
            } else if raw_st.is_empty() {
                "queued"
            } else {
                rule.video_async.normalize_status(&raw_st)
            };
            let mut final_video_url = String::new();
            if let Some(vu) = immediate_video_url {
                final_video_url = maybe_solidify_video_url(
                    state,
                    rule,
                    route_cfg,
                    &vu,
                    &win_origin,
                    &win_auth,
                    public_origin,
                )
                .await;
                if status_str != "failed" {
                    status_str = "completed";
                }
            }
            let progress = rule.video_async.extract_progress(&parsed, status_str);

            let record = json!({
                "id": vid_id,
                "upstream_task_id": upstream_task_id.unwrap_or_else(|| vid_id.clone()),
                "upstream_origin": win_origin,
                "backup_pool_id": win_pool_id,
                "use_fallback_key": win_used_fb_key,
                "auth_hash": auth_hash,
                "model": model_name,
                "size": req_size,
                "seconds": req_seconds,
                "created_at": created_at,
                "route_id": route_cfg.id,
                "rule_id": rule.id,
                "status": status_str,
                "progress": progress,
                "video_url": final_video_url,
                "error_message": "",
            });
            if let Err(e) = state.tasks.put(&vid_id, record.clone()).await {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("Task persistence error: {}", e), "server_error");
            }
            (StatusCode::OK, Json(build_openai_video_response(&record))).into_response()
        }

        VideoAdapterAction::Poll(task_id) => {
            let (rec, persist) = if TaskStore::is_video_task_id(&task_id) {
                let Some(found) = state.tasks.get(&task_id).await else {
                    return json_error(StatusCode::NOT_FOUND, "Video task not found or expired", "not_found");
                };
                if let Some(saved_hash) = found.get("auth_hash").and_then(|v| v.as_str()) {
                    if !saved_hash.is_empty() && saved_hash != auth_hash {
                        return json_error(StatusCode::FORBIDDEN, "Video task belongs to a different credential", "forbidden");
                    }
                }
                if found.get("status").and_then(|v| v.as_str()) == Some("completed")
                    && !found.get("video_url").and_then(|v| v.as_str()).unwrap_or("").is_empty()
                {
                    return (StatusCode::OK, Json(build_openai_video_response(&found))).into_response();
                }
                (found, true)
            } else {
                // Direct poll using raw upstream task ID on this channel's primary origin
                (
                    json!({
                        "id": task_id,
                        "upstream_task_id": task_id,
                        "upstream_origin": upstream_origin,
                        "backup_pool_id": "",
                        "use_fallback_key": false,
                        "model": "",
                        "size": "",
                        "seconds": "",
                        "created_at": chrono::Utc::now().timestamp(),
                        "status": "in_progress",
                        "progress": 0,
                        "video_url": "",
                        "error_message": "",
                    }),
                    false,
                )
            };

            match poll_and_update_record(
                state,
                rule,
                route_cfg,
                rec,
                &task_id,
                persist,
                caller_auth,
                public_origin,
            )
            .await
            {
                Ok(updated) => (StatusCode::OK, Json(build_openai_video_response(&updated))).into_response(),
                Err(resp) => resp,
            }
        }

        VideoAdapterAction::Content(task_id) => {
            let (mut rec, persist) = if TaskStore::is_video_task_id(&task_id) {
                let Some(found) = state.tasks.get(&task_id).await else {
                    return json_error(StatusCode::NOT_FOUND, "Video task not found or expired", "not_found");
                };
                if let Some(saved_hash) = found.get("auth_hash").and_then(|v| v.as_str()) {
                    if !saved_hash.is_empty() && saved_hash != auth_hash {
                        return json_error(StatusCode::FORBIDDEN, "Video task belongs to a different credential", "forbidden");
                    }
                }
                (found, true)
            } else {
                (
                    json!({
                        "id": task_id,
                        "upstream_task_id": task_id,
                        "upstream_origin": upstream_origin,
                        "backup_pool_id": "",
                        "use_fallback_key": false,
                        "model": "",
                        "status": "in_progress",
                        "video_url": "",
                    }),
                    false,
                )
            };

            let mut v_url = rec.get("video_url").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if v_url.is_empty() {
                match poll_and_update_record(
                    state,
                    rule,
                    route_cfg,
                    rec,
                    &task_id,
                    persist,
                    caller_auth,
                    public_origin,
                )
                .await
                {
                    Ok(updated) => {
                        rec = updated;
                        v_url = rec.get("video_url").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                    }
                    Err(resp) => return resp,
                }
            }

            if v_url.is_empty() {
                let cur_st = rec.get("status").and_then(|v| v.as_str()).unwrap_or("in_progress");
                return json_error(
                    StatusCode::CONFLICT,
                    &format!("Video content not ready yet (status: {})", cur_st),
                    "invalid_request_error",
                );
            }

            // Serve locally stored or R2-solidified URL directly with 206 byte-range streaming
            if let Some(local_resp) = state
                .storage
                .serve_ingested_url_http(&v_url, *method == Method::HEAD, headers)
                .await
            {
                return local_resp;
            }

            // Validate external video URL (allow pinned upstream origin or non-private HTTP(S) host)
            let Ok(parsed_url) = Url::parse(&v_url) else {
                return json_error(StatusCode::BAD_GATEWAY, "Malformed upstream video URL", "api_error");
            };
            let pinned_origin = rec.get("upstream_origin").and_then(|v| v.as_str()).unwrap_or("");
            let matches_pinned = !pinned_origin.is_empty() && v_url.starts_with(pinned_origin);
            if (parsed_url.scheme() != "http" && parsed_url.scheme() != "https")
                || (!matches_pinned && is_private_or_local_host(parsed_url.host_str().unwrap_or("")))
            {
                return json_error(StatusCode::BAD_GATEWAY, "Disallowed video content URL", "api_error");
            }

            let req_method = if *method == Method::HEAD {
                reqwest::Method::HEAD
            } else {
                reqwest::Method::GET
            };
            let mut rb = state
                .http
                .request(req_method, parsed_url)
                .timeout(std::time::Duration::from_millis(state.cfg.active_upstream_timeout_ms()));
            if matches_pinned {
                let poll_auth = resolve_pinned_poll_auth(state, &rec, caller_auth);
                if !poll_auth.is_empty() {
                    rb = rb.header("Authorization", &poll_auth);
                }
            }
            if let Some(rng) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                if !rng.trim().is_empty() {
                    rb = rb.header("Range", rng.trim());
                }
            }

            match rb.send().await {
                Ok(resp) => {
                    let st = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                    let ct = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("video/mp4")
                        .to_string();
                    let mut builder = Response::builder().status(st).header(header::CONTENT_TYPE, ct);
                    for passthrough_hdr in ["content-disposition", "content-range", "accept-ranges", "content-length"] {
                        if let Some(hv) = resp.headers().get(passthrough_hdr).and_then(|v| v.to_str().ok()) {
                            builder = builder.header(passthrough_hdr, hv);
                        }
                    }
                    if *method == Method::HEAD {
                        builder.body(Body::empty()).unwrap()
                    } else {
                        builder.body(Body::from_stream(resp.bytes_stream())).unwrap()
                    }
                }
                Err(e) => {
                    let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(pinned_origin));
                    json_error(StatusCode::BAD_GATEWAY, &msg, "api_error")
                }
            }
        }
    }
}
