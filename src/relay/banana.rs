use crate::config::RouteConfig;
use crate::media::{
    build_multipart_body, decode_base64_flexible, encode_base64, extract_image_dimensions, parse_multipart_zero_copy,
    resolve_mime_and_ext, sniff_mime_from_bytes, ImageDimensions,
};
use crate::ops::feishu::now_unix_ms;
use crate::ops::RequestTracker;
use crate::relay::{
    collect_json_ref_candidates_with_compat, ensure_openai_images_usage, extract_embedded_upstream_error,
    extract_gemini_usage_tokens, extract_public_origin, extract_readable_error, is_reqwest_timeout, is_youtube_url,
    json_error, read_body_bytes, resolve_dynamic_upstream_origin, resolve_input_media_bytes,
    safe_fetch_external_bytes, should_backfill_image_usage, GatewayState, GeminiUsageTokens, ResolvedMediaInput,
};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures_util::future::join_all;
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

pub use super::banana_models::*;

struct BridgeCallOutcome {
    ok: bool,
    #[allow(dead_code)]
    status: u16,
    shrank: bool,
    error_detail: String,
    out_json: Option<Value>,
    response: Option<Response>,
    error_response: Option<Response>,
}


fn is_upstream_schema_compat_error(status: u16, err_txt: &str) -> bool {
    if !matches!(status, 400 | 422) {
        return false;
    }
    let low = err_txt.to_ascii_lowercase();
    low.contains("unsupported imageconfig field")
        || low.contains("unsupported generationconfig field")
        || low.contains("unknown name ")
        || low.contains("cannot find field")
        || low.contains("requested parameter combination is not supported")
}

#[allow(dead_code)]
fn cap_tail_vec<T>(items: &mut Vec<T>, max_len: usize) {
    let cap = max_len.max(1);
    if items.len() > cap {
        let drop_n = items.len() - cap;
        items.drain(0..drop_n);
    }
}

fn model_eligible_for_shrink_check(
    model_hint: &str,
    target_gemini_model: &str,
    failover_rule: &crate::rules::FailoverRule,
) -> bool {
    if failover_rule.shrink_policy.eq_ignore_ascii_case("off") {
        return false;
    }
    !is_1k_only_banana_model(model_hint)
        && !is_1k_only_banana_model(target_gemini_model)
        && !failover_rule.matches_shrink_excluded_model(model_hint)
        && !failover_rule.matches_shrink_excluded_model(target_gemini_model)
}

fn evaluate_and_record_shrink(
    ops: &crate::ops::OpsState,
    dims: Option<ImageDimensions>,
    check_min_pixels: u64,
    is_internal_fallback: bool,
    site: &str,
    route_tag: &str,
    model_hint: &str,
    upstream_label: &str,
    intercept_enabled: bool,
) -> Option<(&'static str, String)> {
    if check_min_pixels == 0 {
        return None;
    }
    let d = dims?;
    if d.is_vector || d.pixel_area() >= check_min_pixels {
        return None;
    }
    let exp_tier = tier_from_min_pixels(check_min_pixels);
    let dims_str = format!("{}x{}", d.width, d.height);
    if !is_internal_fallback {
        ops.record_size_shrink(
            site,
            route_tag,
            model_hint,
            exp_tier,
            check_min_pixels,
            &dims_str,
            upstream_label,
            intercept_enabled,
        );
    }
    Some((exp_tier, dims_str))
}

#[allow(clippy::too_many_arguments)]
async fn run_gemini_images_bridge(
    state: &GatewayState,
    site: &str,
    upstream_origin: &str,
    api_key: &str,
    target_gemini_model: &str,
    model_hint: &str,
    prompt: &str,
    requested_n: usize,
    req_tier: &str,
    req_ratio: &str,
    resolved_refs: &[ResolvedMediaInput],
    youtube_refs: &[String],
    thinking_config: Option<Value>,
    tools: Option<Value>,
    output_format: &str,
    output_compression: Option<i64>,
    background: &str,
    task: &str,
    timeout_ms: u64,
    caller_wants_b64: bool,
    folder_prefix: &str,
    public_origin: &str,
    route_metric_tag: &str,
    route_prefix: &str,
    upstream_label: &str,
    is_self_pool: bool,
    is_internal_fallback: bool,
    size_detect_enabled: bool,
    size_intercept_enabled: bool,
    allow_batch_fanout: bool,
    failover_rule: &crate::rules::FailoverRule,
    relay_start_ms: i64,
) -> BridgeCallOutcome {
    let max_batch_n = state.cfg.active_max_image_batch_n();
    let effective_requested_n = requested_n.clamp(1, max_batch_n);
    let count = if allow_batch_fanout { effective_requested_n } else { 1 };
    let supports_multi_k = model_eligible_for_shrink_check(model_hint, target_gemini_model, failover_rule);
    let check_min_pixels: u64 = if supports_multi_k && (size_detect_enabled || size_intercept_enabled) {
        match req_tier {
            "8K" => MIN_PIXELS_8K,
            "4K" => MIN_PIXELS_4K,
            "2K" => MIN_PIXELS_2K,
            _ => 0,
        }
    } else {
        0
    };

    let task_trimmed = task.trim();
    let is_upscale = task_trimmed.eq_ignore_ascii_case("upscale");
    let out_fmt_low = output_format.trim().to_ascii_lowercase();
    let is_svg_task = task_trimmed.eq_ignore_ascii_case("svg_layering") || out_fmt_low == "svg";
    let bg_upper = background.trim().to_ascii_uppercase();
    let eff_prompt = prompt.trim().to_string();

    let mut parts: Vec<Value> = Vec::new();
    for yt in youtube_refs {
        if !yt.trim().is_empty() {
            parts.push(json!({
                "fileData": {
                    "mimeType": "video/*",
                    "fileUri": yt.trim(),
                }
            }));
        }
    }
    for r in resolved_refs {
        if !r.bytes.is_empty() {
            parts.push(json!({
                "inlineData": {
                    "mimeType": r.mime,
                    "data": encode_base64(&r.bytes),
                }
            }));
        }
    }
    if !is_upscale && (!eff_prompt.is_empty() || parts.is_empty()) {
        parts.push(json!({ "text": eff_prompt }));
    }

    let mut img_cfg = json!({});
    if supports_multi_k {
        let eff_tier = if !req_tier.is_empty() {
            req_tier
        } else if is_upscale {
            // Direct Upsampling only accepts 2K / 4K / 8K (never 1K)
            "2K"
        } else {
            "1K"
        };
        img_cfg["imageSize"] = json!(eff_tier);
    }
    if !is_upscale {
        if !req_ratio.is_empty() {
            img_cfg["aspectRatio"] = json!(req_ratio);
        } else if resolved_refs.is_empty() && youtube_refs.is_empty() {
            img_cfg["aspectRatio"] = json!("1:1");
        }
    }

    // Standard Google Gemini `:generateContent` upstreams ONLY accept `aspectRatio` and `imageSize`
    // inside `imageConfig` (rejecting `outputMimeType` / `background` / `task` / `responseFormat` with HTTP 400).
    // Only emit extended `imageConfig` fields when targeting a true self-pool backend (not a commercial relay pool).
    if is_self_pool && !state.ops.is_commercial_relay_origin(upstream_origin) {
        if is_upscale {
            img_cfg["task"] = json!("UPSCALE");
        } else if is_svg_task {
            img_cfg["task"] = json!("SVG_LAYERING");
        }
        if matches!(bg_upper.as_str(), "TRANSPARENT" | "OPAQUE" | "AUTO") && !is_svg_task && !is_upscale {
            if !(bg_upper == "TRANSPARENT" && matches!(out_fmt_low.as_str(), "jpeg" | "jpg")) {
                img_cfg["background"] = json!(bg_upper);
            }
        }
        if !is_svg_task {
            match out_fmt_low.as_str() {
                "png" => img_cfg["outputMimeType"] = json!("image/png"),
                "jpeg" | "jpg" if bg_upper != "TRANSPARENT" => {
                    img_cfg["outputMimeType"] = json!("image/jpeg")
                }
                "webp" => img_cfg["outputMimeType"] = json!("image/webp"),
                _ => {}
            }
            if let Some(comp) = output_compression {
                if (0..=100).contains(&comp) {
                    img_cfg["outputCompressionQuality"] = json!(comp);
                }
            }
        }
    }

    // OpenAI `/v1/images/*` is strictly an image-delivery contract; request Google's
    // official image-only modality (`["IMAGE"]`) so Gemini does not reply with
    // conversational text and zero generated images.
    let mut gen_cfg = json!({
        "responseModalities": ["IMAGE"],
        "imageConfig": img_cfg,
    });
    if let Some(tc) = thinking_config {
        gen_cfg["thinkingConfig"] = tc;
    }

    let mut gem_body = json!({
        "contents": [{ "role": "user", "parts": parts }],
        "generationConfig": gen_cfg,
    });
    if !is_upscale {
        if let Some(t) = tools {
            gem_body["tools"] = t;
        }
    }
    let body_bytes = Bytes::from(serde_json::to_vec(&gem_body).unwrap_or_default());
    let target_url = format!(
        "{}/v1beta/models/{}:generateContent",
        upstream_origin.trim_end_matches('/'),
        target_gemini_model
    );

    enum SingleRes {
        Safety451,
        Fail(u16, String),
        Ok(Vec<(String, Bytes, String, Option<ImageDimensions>)>, Option<GeminiUsageTokens>),
    }

    let want_svg_only = out_fmt_low == "svg";
    let futs = (0..count).map(|_| {
        let http = state.http.clone();
        let ops = state.ops.clone();
        let up_orig_s = upstream_origin.to_string();
        let pfx_s = route_prefix.to_string();
        let u = target_url.clone();
        let k = api_key.to_string();
        let b = body_bytes.clone();
        let fb_rule = failover_rule.clone();
        let m_hint_s = model_hint.to_string();
        let max_attempts = if count > 1 { 2usize } else { 1usize };
        async move {
            let mut last_fail: Option<(u16, String)> = None;
            for attempt in 0..max_attempts {
                let up_guard = ops.begin_upstream_attempt(&up_orig_s, &pfx_s, is_internal_fallback);
                let build_gem_rb = |use_fresh_client: bool| {
                    let client: &reqwest::Client = if use_fresh_client {
                        crate::relay::fresh_relay_http_client()
                    } else {
                        &http
                    };
                    let mut rb = client
                        .post(&u)
                        .timeout(Duration::from_millis(timeout_ms))
                        .header("Content-Type", "application/json")
                        .header("Accept", "application/json")
                        .body(b.clone());
                    if use_fresh_client {
                        rb = rb.header("Connection", "close");
                    }
                    if !k.is_empty() {
                        rb = rb
                            .header("Authorization", format!("Bearer {}", k))
                            .header("x-goog-api-key", k.clone());
                    }
                    rb
                };
                let t0 = std::time::Instant::now();
                let send_res = match build_gem_rb(false).send().await {
                    Ok(r) => Ok(r),
                    Err(e) if t0.elapsed() < Duration::from_millis(2500) && !is_reqwest_timeout(&e) => {
                        match build_gem_rb(true).send().await {
                            Ok(r) => Ok(r),
                            Err(e2) if e2.is_connect() && t0.elapsed() < Duration::from_millis(2000) => {
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                build_gem_rb(true).send().await
                            }
                            Err(e2) => Err(e2),
                        }
                    }
                    Err(e) => Err(e),
                };
                let resp = match send_res {
                    Ok(r) => r,
                    Err(e) => {
                        let (cls_st, pub_msg) = crate::relay::classify_reqwest_transport_error(&e);
                        let st = cls_st.as_u16();
                        let is_to = cls_st == StatusCode::GATEWAY_TIMEOUT;
                        let internal_msg = e.to_string();
                        up_guard.finish(st, is_to, &internal_msg);
                        last_fail = Some((st, pub_msg.to_string()));
                        if attempt + 1 < max_attempts {
                            continue;
                        }
                        break;
                    }
                };
                let code = resp.status().as_u16();
                if code == 451 {
                    up_guard.finish(451, false, "");
                    return SingleRes::Safety451;
                }
                let txt = resp.text().await.unwrap_or_default();
                if !(200..300).contains(&code) {
                    if matches!(code, 400 | 403 | 422 | 500 | 502 | 503) && is_upstream_safety_block(&txt) {
                        up_guard.finish(451, false, "");
                        return SingleRes::Safety451;
                    }
                    up_guard.finish(code, code == 504, &txt);
                    let can_retry = fb_rule.should_retry_on_error(code, &txt, &m_hint_s);
                    last_fail = Some((code, txt));
                    if attempt + 1 < max_attempts && can_retry {
                        continue;
                    }
                    break;
                }
                let Ok(data) = serde_json::from_str::<Value>(&txt) else {
                    up_guard.finish(502, false, "Invalid upstream JSON");
                    last_fail = Some((502, "Invalid upstream JSON".into()));
                    if attempt + 1 < max_attempts && fb_rule.should_retry_on_error(502, "Invalid upstream JSON", &m_hint_s) {
                        continue;
                    }
                    break;
                };
                if let Some((emb_st, emb_msg)) = extract_embedded_upstream_error(&data) {
                    if emb_st == 451 || is_upstream_safety_block(&emb_msg) {
                        up_guard.finish(451, false, "");
                        return SingleRes::Safety451;
                    }
                    up_guard.finish(emb_st, emb_st == 504, &emb_msg);
                    let can_retry = fb_rule.should_retry_on_error(emb_st, &emb_msg, &m_hint_s);
                    last_fail = Some((emb_st, emb_msg));
                    if attempt + 1 < max_attempts && can_retry {
                        continue;
                    }
                    break;
                }
                if extract_gemini_prompt_feedback_block_reason(&data).is_some() {
                    up_guard.finish(451, false, "");
                    return SingleRes::Safety451;
                }
                let finish = data
                    .pointer("/candidates/0/finishReason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let fin_up = finish.to_ascii_uppercase();
                if fin_up.contains("SAFETY")
                    || fin_up.contains("PROHIBITED")
                    || fin_up.contains("BLOCKLIST")
                    || fin_up.contains("RECITATION")
                    || fin_up == "IMAGE_OTHER"
                    || fin_up == "NO_IMAGE"
                {
                    up_guard.finish(451, false, "");
                    return SingleRes::Safety451;
                }
                up_guard.finish(code, false, "");

                let mut extracted = Vec::new();
                if let Some(c_parts) = data.pointer("/candidates/0/content/parts").and_then(|v| v.as_array()) {
                    // Always discard Gemini thinking scratchpad parts (`"thought": true`) and preserve
                    // all non-thought output images/layers in forward Z-axis order (`0..K`), so both
                    // normal single-image outputs and prompt-driven multi-layer decompositions stay intact.
                    for p in c_parts {
                        if is_gemini_thought_part(p) {
                            continue;
                        }
                        if let Some(inl) = p.get("inlineData").or_else(|| p.get("inline_data")) {
                            if let Some(b64_str) = inl.get("data").and_then(|v| v.as_str()) {
                                if b64_str.len() > 32 {
                                    if let Ok(raw_img) = decode_base64_flexible(b64_str) {
                                        let mime = inl
                                            .get("mimeType")
                                            .or_else(|| inl.get("mime_type"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/jpeg")
                                            .split(';')
                                            .next()
                                            .unwrap_or("image/jpeg")
                                            .trim()
                                            .to_string();
                                        let dims = extract_image_dimensions(&raw_img);
                                        let keep_b64 = if caller_wants_b64 { b64_str.to_string() } else { String::new() };
                                        extracted.push((mime, Bytes::from(raw_img), keep_b64, dims));
                                        continue;
                                    }
                                }
                            }
                        }
                        if let Some(fd) = p.get("fileData").or_else(|| p.get("file_data")) {
                            if let Some(uri) = fd.get("fileUri").or_else(|| fd.get("file_uri")).and_then(|v| v.as_str()) {
                                if uri.starts_with("http://") || uri.starts_with("https://") {
                                    if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&http, uri).await {
                                        let mime = fd
                                            .get("mimeType")
                                            .or_else(|| fd.get("mime_type"))
                                            .and_then(|v| v.as_str())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or(if ct.is_empty() { "image/png" } else { &ct })
                                            .split(';')
                                            .next()
                                            .unwrap_or("image/png")
                                            .trim()
                                            .to_string();
                                        let dims = extract_image_dimensions(&img_bytes);
                                        let keep_b64 = if caller_wants_b64 { encode_base64(&img_bytes) } else { String::new() };
                                        extracted.push((mime, img_bytes, keep_b64, dims));
                                    }
                                }
                            }
                        }
                    }
                    if want_svg_only && extracted.iter().any(|(m, ..)| m.eq_ignore_ascii_case("image/svg+xml")) {
                        extracted.retain(|(m, ..)| m.eq_ignore_ascii_case("image/svg+xml"));
                    }
                }

                if extracted.is_empty() {
                    if is_gemini_text_only_safety_refusal(&data) {
                        return SingleRes::Safety451;
                    }
                    let text_hint = data
                        .pointer("/candidates/0/content/parts")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| {
                            arr.iter()
                                .filter(|p| !is_gemini_thought_part(p))
                                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                .map(|s| s.trim())
                                .find(|s| !s.is_empty())
                        })
                        .unwrap_or("");
                    let mut detail_msg = String::from("Upstream returned 200 without generated image");
                    if !finish.trim().is_empty() && !finish.eq_ignore_ascii_case("STOP") {
                        detail_msg.push_str(&format!(" (finishReason={})", finish.trim()));
                    }
                    if !text_hint.is_empty() {
                        let snippet: String = text_hint.chars().take(180).collect();
                        detail_msg.push_str(": ");
                        detail_msg.push_str(&snippet);
                    }
                    last_fail = Some((502, detail_msg.clone()));
                    if attempt + 1 < max_attempts
                        && fb_rule.should_retry_on_error(502, &detail_msg, &m_hint_s)
                    {
                        continue;
                    }
                    break;
                } else {
                    let gem_usage = extract_gemini_usage_tokens(&data);
                    return SingleRes::Ok(extracted, gem_usage);
                }
            }
            let (code, err) = last_fail.unwrap_or((502, "Upstream request failed".into()));
            SingleRes::Fail(code, err)
        }
    });

    let results = join_all(futs).await;
    if results.iter().any(|r| matches!(r, SingleRes::Safety451)) {
        let gcfg = &state.cfg.active_content_guard().config;
        return BridgeCallOutcome {
            ok: true,
            status: gcfg.effective_safety_status_u16(),
            shrank: false,
            error_detail: String::new(),
            out_json: None,
            response: Some(crate::moderation::build_upstream_safety_response(false, gcfg)),
            error_response: None,
        };
    }

    let mut out_data = Vec::new();
    let mut sum_usage = GeminiUsageTokens::default();
    let mut first_fail: Option<(u16, String)> = None;
    for r in results {
        match r {
            SingleRes::Ok(images, maybe_usage) => {
                if let Some(u) = maybe_usage {
                    sum_usage.add_assign(u);
                }
                if check_min_pixels > 0 {
                    // Evaluate pixel-area (`width * height`) shrink threshold against the largest-area
                    // layer emitted in this call so smaller cropped foreground layers in multi-layer
                    // decomposition never trigger false shrink interception when the base layer meets the tier.
                    let mut best_raster_dims: Option<ImageDimensions> = None;
                    let mut has_vector = false;
                    for (_, _, _, dims) in &images {
                        if let Some(d) = dims {
                            if d.is_vector {
                                has_vector = true;
                            } else if best_raster_dims.map_or(true, |prev| d.pixel_area() > prev.pixel_area()) {
                                best_raster_dims = Some(*d);
                            }
                        }
                    }
                    if !has_vector {
                        if let Some((exp_tier, dims_str)) = evaluate_and_record_shrink(
                            &state.ops,
                            best_raster_dims,
                            check_min_pixels,
                            is_internal_fallback,
                            site,
                            route_metric_tag,
                            model_hint,
                            upstream_label,
                            size_intercept_enabled,
                        ) {
                            if !is_internal_fallback && size_intercept_enabled {
                                return BridgeCallOutcome {
                                    ok: false,
                                    status: 502,
                                    shrank: true,
                                    error_detail: format!("像素缩水拦截 ({} -> {})", exp_tier, dims_str),
                                    out_json: None,
                                    response: None,
                                    error_response: None,
                                };
                            }
                        }
                    }
                }
                for (mime, img_bytes, b64, _) in images {
                    if caller_wants_b64 {
                        let final_b64 = if b64.is_empty() { encode_base64(&img_bytes) } else { b64 };
                        out_data.push(json!({ "b64_json": final_b64 }));
                    } else {
                        match state
                            .storage
                            .store_generated_image(img_bytes, &mime, folder_prefix, public_origin)
                            .await
                        {
                            Ok(r2u) => out_data.push(json!({ "url": r2u })),
                            Err(e) => {
                                return BridgeCallOutcome {
                                    ok: false,
                                    status: 502,
                                    shrank: false,
                                    error_detail: format!("存储写入失败: {}", e),
                                    out_json: None,
                                    response: None,
                                    error_response: Some(json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error")),
                                };
                            }
                        }
                    }
                }
            }
            SingleRes::Fail(code, err_txt) => {
                if first_fail.is_none() {
                    first_fail = Some((code, err_txt));
                }
            }
            SingleRes::Safety451 => unreachable!(),
        }
    }

    if out_data.is_empty() {
        if let Some((code, err_txt)) = first_fail {
            if let Some(fault) = crate::config::detect_upstream_ops_fault(code, &err_txt) {
                state.ops.spawn_upstream_ops_fault_alert(
                    site,
                    route_metric_tag,
                    model_hint,
                    code,
                    fault,
                    &err_txt,
                );
                let detail = crate::ops::format_upstream_error_reason(
                    code,
                    &err_txt,
                    &state.cfg.scrubber,
                    Some(upstream_origin),
                );
                return BridgeCallOutcome {
                    ok: false,
                    status: 503,
                    shrank: false,
                    error_detail: detail,
                    out_json: None,
                    response: None,
                    error_response: Some(json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Upstream service temporarily busy, please retry shortly",
                        "server_error",
                    )),
                };
            }
            let readable = extract_readable_error(&err_txt, code);
            let scrubbed = state.cfg.scrub_text(&readable, Some(upstream_origin));
            let detail = crate::ops::format_upstream_error_reason(
                code,
                &err_txt,
                &state.cfg.scrubber,
                Some(upstream_origin),
            );
            let st = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
            let etype = if (400..500).contains(&code) {
                "invalid_request_error"
            } else {
                "api_error"
            };
            return BridgeCallOutcome {
                ok: false,
                status: code,
                shrank: false,
                error_detail: detail,
                out_json: None,
                response: None,
                error_response: Some(json_error(st, &scrubbed, etype)),
            };
        }
        return BridgeCallOutcome {
            ok: false,
            status: 502,
            shrank: false,
            error_detail: "HTTP 502: 上游未返回图片内容".into(),
            out_json: None,
            response: None,
            error_response: None,
        };
    }

    if !is_internal_fallback {
        let dur_ms = (now_unix_ms() - relay_start_ms).max(0) as u64;
        state.ops.record_primary_ok(site, dur_ms, 0);
    }

    let delivered = out_data.len();
    let mut out_json = json!({
        "created": chrono::Utc::now().timestamp(),
        "data": out_data,
    });
    if effective_requested_n > 1 {
        out_json["requested_n"] = json!(effective_requested_n);
        out_json["delivered_n"] = json!(delivered);
        if delivered < effective_requested_n {
            out_json["partial"] = json!(true);
        }
    }
    if sum_usage.is_non_zero() {
        out_json["usage"] = sum_usage.to_openai_usage_json();
    } else {
        ensure_openai_images_usage(
            &mut out_json,
            prompt,
            resolved_refs.len() + youtube_refs.len(),
            state.cfg.active_backfill_image_usage(),
        );
    }

    BridgeCallOutcome {
        ok: true,
        status: 200,
        shrank: false,
        error_detail: String::new(),
        out_json: Some(out_json.clone()),
        response: Some((StatusCode::OK, Json(out_json)).into_response()),
        error_response: None,
    }
}

fn is_own_public_media_url(u: &str, active_pub_media: &str, active_pub_img: &str, public_origin: &str) -> bool {
    (!active_pub_media.is_empty() && u.starts_with(active_pub_media))
        || (!active_pub_img.is_empty() && u.starts_with(active_pub_img))
        || (!public_origin.is_empty() && u.starts_with(public_origin))
}

fn looks_like_image_media_url(u: &str) -> bool {
    let clean = u
        .split('?')
        .next()
        .unwrap_or(u)
        .split('#')
        .next()
        .unwrap_or(u)
        .to_ascii_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".avif", ".bmp", ".svg",
    ]
    .iter()
    .any(|ext| clean.ends_with(ext))
    {
        return true;
    }
    clean.contains("/files/")
        || clean.contains("/image/")
        || clean.contains("/images/")
        || clean.contains("/media/")
        || clean.contains("/original")
}

fn extract_standalone_image_url(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if !trimmed.chars().any(|c| c.is_whitespace()) {
            return Some(trimmed.trim_end_matches(|c| matches!(c, ')' | ']' | '>' | '"' | '\'')).to_string());
        }
        return None;
    }
    static MD_SINGLE_IMG_RE: OnceLock<Regex> = OnceLock::new();
    let re = MD_SINGLE_IMG_RE
        .get_or_init(|| Regex::new(r#"^!?\[[^\]]*\]\(\s*(https?://[^\s\)]+)\s*\)$"#).unwrap());
    re.captures(trimmed)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

async fn rehost_markdown_image_urls_in_text(
    text: &str,
    folder_prefix: &str,
    public_origin: &str,
    state: &GatewayState,
) -> String {
    static MD_IMG_URL_RE: OnceLock<Regex> = OnceLock::new();
    let re = MD_IMG_URL_RE
        .get_or_init(|| Regex::new(r#"!\[[^\]]*\]\(\s*(https?://[^\s\)\"']+?)\s*\)"#).unwrap());
    let active_pub_media = state.cfg.active_public_media_origin();
    let active_pub_img = state.cfg.active_public_image_origin();
    let mut updated = text.to_string();
    let mut cache: HashMap<String, String> = HashMap::new();
    for cap in re.captures_iter(text) {
        let Some(u) = cap.get(1).map(|m| m.as_str().to_string()) else {
            continue;
        };
        if is_own_public_media_url(&u, &active_pub_media, &active_pub_img, public_origin) {
            continue;
        }
        if let Some(r2u) = cache.get(&u) {
            updated = updated.replace(&u, r2u);
            continue;
        }
        if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&state.http, &u).await {
            if ct.to_ascii_lowercase().starts_with("image/") || extract_image_dimensions(&img_bytes).is_some() {
                let use_mime = if ct.is_empty() { "image/png" } else { ct.split(';').next().unwrap_or("image/png").trim() };
                if let Ok(r2u) = state
                    .storage
                    .store_generated_image(img_bytes, use_mime, folder_prefix, public_origin)
                    .await
                {
                    updated = updated.replace(&u, &r2u);
                    cache.insert(u, r2u);
                }
            }
        }
    }
    updated
}

async fn rewrite_gemini_response_json(
    parsed: &mut Value,
    caller_wants_inline_b64: bool,
    official_uri_delivery: bool,
    keep_external_url: bool,
    folder_prefix: &str,
    public_origin: &str,
    state: &GatewayState,
) -> (Option<ImageDimensions>, u64, bool) {
    let mut measured_dims: Option<ImageDimensions> = None;
    let mut url_repaired = 0u64;
    let mut is_safety_finish = false;

    if let Some(rid) = parsed.get("responseId").and_then(|v| v.as_str()).map(|s| s.to_string()) {
        if let Some((pfx, rest)) = rid.split_once('-') {
            if pfx.len() <= 3 && pfx != "aig" && pfx != "gen" && !rest.is_empty() {
                parsed["responseId"] = Value::String(format!("aig-{}", rest));
            }
        }
    }

    let Some(candidates) = parsed.get_mut("candidates").and_then(|v| v.as_array_mut()) else {
        return (None, 0, false);
    };

    let active_pub_media = state.cfg.active_public_media_origin();
    let active_pub_img = state.cfg.active_public_image_origin();
    static TEXT_URL_RE: OnceLock<Regex> = OnceLock::new();
    let url_re = TEXT_URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s\)\]"'<>]+"#).unwrap());

    for cand in candidates {
        if let Some(fr) = cand
            .get("finishReason")
            .or_else(|| cand.get("finish_reason"))
            .and_then(|v| v.as_str())
        {
            let up = fr.to_ascii_uppercase();
            if up.contains("SAFETY")
                || up.contains("PROHIBITED")
                || up.contains("BLOCKLIST")
                || up.contains("RECITATION")
                || up == "IMAGE_OTHER"
                || up == "NO_IMAGE"
            {
                is_safety_finish = true;
            }
        }
        let Some(parts) = cand.pointer_mut("/content/parts").and_then(|v| v.as_array_mut()) else {
            continue;
        };

        let raw_parts: Vec<Value> = parts.drain(..).collect();
        let mut slots: Vec<Vec<Value>> = vec![Vec::new(); raw_parts.len()];
        let mut deferred_text_indices: Vec<usize> = Vec::new();
        let mut rehosted_url_map: HashMap<String, String> = HashMap::new();
        let mut inlined_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut emitted_final_r2_urls: Vec<String> = Vec::new();
        let mut emitted_final_inline_count: usize = 0;

        // Pass 1: Rewrite all inlineData & fileData media parts first so text parts
        // can deduplicate/reuse R2 URLs and drop redundant upstream mirror links.
        for (idx, mut part) in raw_parts.into_iter().enumerate() {
            let is_thought = is_gemini_thought_part(&part);
            if let Some(inl) = part.get("inlineData").or_else(|| part.get("inline_data")).cloned() {
                let mime = inl
                    .get("mimeType")
                    .or_else(|| inl.get("mime_type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("image/png")
                    .to_string();
                let b64_str = inl.get("data").and_then(|v| v.as_str()).unwrap_or("");
                if !b64_str.is_empty() {
                    if let Ok(img_bytes) = decode_base64_flexible(b64_str) {
                        if !is_thought {
                            if let Some(d) = extract_image_dimensions(&img_bytes) {
                                if measured_dims.map_or(true, |prev| d.pixel_area() > prev.pixel_area()) {
                                    measured_dims = Some(d);
                                }
                            }
                        }
                        if caller_wants_inline_b64 {
                            if let Some(pobj) = part.as_object_mut() {
                                pobj.remove("inline_data");
                                pobj.insert(
                                    "inlineData".into(),
                                    json!({ "mimeType": mime, "data": b64_str }),
                                );
                            }
                            if !is_thought {
                                emitted_final_inline_count += 1;
                            }
                            slots[idx].push(part);
                        } else if let Ok(r2u) = state
                            .storage
                            .store_generated_image(Bytes::from(img_bytes), &mime, folder_prefix, public_origin)
                            .await
                        {
                            if official_uri_delivery {
                                let mut rep = json!({
                                    "fileData": {
                                        "mimeType": mime,
                                        "fileUri": r2u,
                                    }
                                });
                                if is_thought {
                                    rep["thought"] = json!(true);
                                } else {
                                    emitted_final_r2_urls.push(r2u);
                                }
                                slots[idx].push(rep);
                            } else if is_thought {
                                slots[idx].push(json!({
                                    "thought": true,
                                    "file_data": {
                                        "mime_type": mime,
                                        "file_uri": r2u,
                                    }
                                }));
                            } else {
                                emitted_final_r2_urls.push(r2u.clone());
                                slots[idx].push(json!({ "text": r2u }));
                                slots[idx].push(json!({
                                    "file_data": {
                                        "mime_type": mime,
                                        "file_uri": r2u,
                                    }
                                }));
                            }
                        }
                        continue;
                    }
                }
            }

            if let Some(fd) = part.get("fileData").or_else(|| part.get("file_data")).cloned() {
                let uri = fd
                    .get("fileUri")
                    .or_else(|| fd.get("file_uri"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mime_hint = fd
                    .get("mimeType")
                    .or_else(|| fd.get("mime_type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("image/png")
                    .to_string();

                if uri.starts_with("http://") || uri.starts_with("https://") {
                    if caller_wants_inline_b64 {
                        if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&state.http, &uri).await {
                            if !is_thought {
                                if let Some(d) = extract_image_dimensions(&img_bytes) {
                                    measured_dims = Some(d);
                                }
                            }
                            let use_mime = if ct.is_empty() { mime_hint } else { ct };
                            url_repaired += 1;
                            inlined_urls.insert(uri);
                            let mut rep = json!({
                                "inlineData": {
                                    "mimeType": use_mime,
                                    "data": encode_base64(&img_bytes),
                                }
                            });
                            if is_thought {
                                rep["thought"] = json!(true);
                            } else {
                                emitted_final_inline_count += 1;
                            }
                            slots[idx].push(rep);
                            continue;
                        } else if !keep_external_url {
                            // Never leak raw upstream file_uri when fetch fails
                            continue;
                        }
                    } else if !keep_external_url
                        && !is_own_public_media_url(&uri, &active_pub_media, &active_pub_img, public_origin)
                    {
                        if let Some(cached_r2u) = rehosted_url_map.get(&uri).cloned() {
                            let mut rep = if official_uri_delivery {
                                json!({
                                    "fileData": {
                                        "mimeType": mime_hint,
                                        "fileUri": cached_r2u,
                                    }
                                })
                            } else {
                                json!({
                                    "file_data": {
                                        "mime_type": mime_hint,
                                        "file_uri": cached_r2u,
                                    }
                                })
                            };
                            if is_thought {
                                rep["thought"] = json!(true);
                            }
                            slots[idx].push(rep);
                            continue;
                        }
                        if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&state.http, &uri).await {
                            if !is_thought {
                                if let Some(d) = extract_image_dimensions(&img_bytes) {
                                    measured_dims = Some(d);
                                }
                            }
                            let use_mime = if ct.is_empty() { &mime_hint } else { &ct };
                            if let Ok(r2u) = state
                                .storage
                                .store_generated_image(img_bytes, use_mime, folder_prefix, public_origin)
                                .await
                            {
                                rehosted_url_map.insert(uri, r2u.clone());
                                let mut rep = if official_uri_delivery {
                                    json!({
                                        "fileData": {
                                            "mimeType": use_mime,
                                            "fileUri": r2u,
                                        }
                                    })
                                } else {
                                    json!({
                                        "file_data": {
                                            "mime_type": use_mime,
                                            "file_uri": r2u,
                                        }
                                    })
                                };
                                if is_thought {
                                    rep["thought"] = json!(true);
                                } else {
                                    emitted_final_r2_urls.push(r2u);
                                }
                                slots[idx].push(rep);
                                continue;
                            }
                        }
                        // Never fall through and leak external upstream file_uri
                        continue;
                    }
                }
            }

            if !keep_external_url && part.get("text").and_then(|v| v.as_str()).is_some() {
                slots[idx].push(part);
                deferred_text_indices.push(idx);
                continue;
            }

            slots[idx].push(part);
        }

        // Pass 2: Scrub / rehost / deduplicate external image URLs embedded in `text` parts
        // (e.g. upstream returning inlineData + trailing `{"text": "https://upstream-cdn/.../original.jpg"}`).
        if !keep_external_url {
            let has_emitted_final_image = !emitted_final_r2_urls.is_empty() || emitted_final_inline_count > 0;
            for idx in deferred_text_indices {
                let Some(mut part) = slots[idx].pop() else {
                    continue;
                };
                let is_thought = is_gemini_thought_part(&part);
                let txt = part.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();

                if let Some(standalone_u) = extract_standalone_image_url(&txt) {
                    if !is_own_public_media_url(&standalone_u, &active_pub_media, &active_pub_img, public_origin) {
                        // Case 2a: Exact URL already converted to inlineData -> drop redundant text link
                        if caller_wants_inline_b64 && inlined_urls.contains(&standalone_u) {
                            continue;
                        }
                        // Case 2b: Exact URL already rehosted to R2 -> replace with the same R2 URL
                        if let Some(r2u) = rehosted_url_map.get(&standalone_u) {
                            let new_txt = txt.replace(&standalone_u, r2u);
                            part["text"] = Value::String(new_txt);
                            slots[idx].push(part);
                            continue;
                        }
                        // Case 2c: Upstream emitted both inlineData/file_data AND a trailing mirror URL
                        // in `text` -> drop the redundant mirror URL so zero upstream domain leaks!
                        if has_emitted_final_image && looks_like_image_media_url(&standalone_u) {
                            continue;
                        }
                        // Case 2d: Standalone image URL with no prior media part -> fetch and rehost/inline
                        if looks_like_image_media_url(&standalone_u) {
                            if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&state.http, &standalone_u).await {
                                let is_img = ct.to_ascii_lowercase().starts_with("image/")
                                    || extract_image_dimensions(&img_bytes).is_some();
                                if is_img {
                                    if !is_thought {
                                        if let Some(d) = extract_image_dimensions(&img_bytes) {
                                            measured_dims = Some(d);
                                        }
                                    }
                                    let use_mime = if ct.is_empty() {
                                        "image/jpeg"
                                    } else {
                                        ct.split(';').next().unwrap_or("image/jpeg").trim()
                                    };
                                    if caller_wants_inline_b64 {
                                        url_repaired += 1;
                                        inlined_urls.insert(standalone_u);
                                        let mut rep = json!({
                                            "inlineData": {
                                                "mimeType": use_mime,
                                                "data": encode_base64(&img_bytes),
                                            }
                                        });
                                        if is_thought {
                                            rep["thought"] = json!(true);
                                        }
                                        slots[idx].push(rep);
                                        continue;
                                    } else if let Ok(r2u) = state
                                        .storage
                                        .store_generated_image(img_bytes, use_mime, folder_prefix, public_origin)
                                        .await
                                    {
                                        rehosted_url_map.insert(standalone_u.clone(), r2u.clone());
                                        if official_uri_delivery {
                                            let mut rep = json!({
                                                "fileData": {
                                                    "mimeType": use_mime,
                                                    "fileUri": r2u,
                                                }
                                            });
                                            if is_thought {
                                                rep["thought"] = json!(true);
                                            } else {
                                                emitted_final_r2_urls.push(r2u);
                                            }
                                            slots[idx].push(rep);
                                        } else if is_thought {
                                            slots[idx].push(json!({
                                                "thought": true,
                                                "file_data": {
                                                    "mime_type": use_mime,
                                                    "file_uri": r2u,
                                                }
                                            }));
                                        } else {
                                            emitted_final_r2_urls.push(r2u.clone());
                                            slots[idx].push(json!({ "text": r2u }));
                                            slots[idx].push(json!({
                                                "file_data": {
                                                    "mime_type": use_mime,
                                                    "file_uri": r2u,
                                                }
                                            }));
                                        }
                                        continue;
                                    }
                                }
                            }
                            // Fetch failed for a standalone upstream image URL -> drop rather than leaking!
                            continue;
                        }
                    }
                    slots[idx].push(part);
                    continue;
                }

                // Embedded external image URLs inside prose / markdown text
                let mut updated = txt.clone();
                let mut touched = false;
                let urls: Vec<String> = url_re
                    .find_iter(&txt)
                    .map(|m| m.as_str().trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ')' | ']')).to_string())
                    .collect();
                for u in urls {
                    if is_own_public_media_url(&u, &active_pub_media, &active_pub_img, public_origin) {
                        continue;
                    }
                    if let Some(r2u) = rehosted_url_map.get(&u) {
                        updated = updated.replace(&u, r2u);
                        touched = true;
                        continue;
                    }
                    if !looks_like_image_media_url(&u) {
                        continue;
                    }
                    if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&state.http, &u).await {
                        if ct.to_ascii_lowercase().starts_with("image/") || extract_image_dimensions(&img_bytes).is_some() {
                            if !is_thought && measured_dims.is_none() {
                                measured_dims = extract_image_dimensions(&img_bytes);
                            }
                            let use_mime = if ct.is_empty() {
                                "image/jpeg"
                            } else {
                                ct.split(';').next().unwrap_or("image/jpeg").trim()
                            };
                            if let Ok(r2u) = state
                                .storage
                                .store_generated_image(img_bytes, use_mime, folder_prefix, public_origin)
                                .await
                            {
                                updated = updated.replace(&u, &r2u);
                                rehosted_url_map.insert(u, r2u);
                                touched = true;
                                continue;
                            }
                        }
                    }
                    if let Some(first_r2) = emitted_final_r2_urls.first() {
                        updated = updated.replace(&u, first_r2);
                        touched = true;
                    } else {
                        updated = updated.replace(&u, "");
                        touched = true;
                    }
                }
                if touched {
                    if updated.trim().is_empty() {
                        continue;
                    }
                    part["text"] = Value::String(updated);
                }
                slots[idx].push(part);
            }
        }

        let mut next_parts = Vec::with_capacity(slots.len() + 2);
        for slot in slots {
            next_parts.extend(slot);
        }
        *parts = next_parts;
    }

    (measured_dims, url_repaired, is_safety_finish)
}

fn parse_banana_ratio_dims(ratio: &str) -> Option<(f64, f64)> {
    match ratio {
        "1:1" => Some((1.0, 1.0)),
        "16:9" => Some((16.0, 9.0)),
        "9:16" => Some((9.0, 16.0)),
        "4:3" => Some((4.0, 3.0)),
        "3:4" => Some((3.0, 4.0)),
        "3:2" => Some((3.0, 2.0)),
        "2:3" => Some((2.0, 3.0)),
        "4:5" => Some((4.0, 5.0)),
        "5:4" => Some((5.0, 4.0)),
        "21:9" => Some((21.0, 9.0)),
        "1:4" => Some((1.0, 4.0)),
        "4:1" => Some((4.0, 1.0)),
        "1:8" => Some((1.0, 8.0)),
        "8:1" => Some((8.0, 1.0)),
        _ => None,
    }
}

fn banana_tier_target_edge(tier: &str) -> f64 {
    match tier {
        "512" => 512.0,
        "2K" => 2048.0,
        "4K" => 4096.0,
        "8K" => 8192.0,
        _ => 1024.0,
    }
}

/// Computes a tier-matched WxH anchor for OpenAI `/v1/images/*` self-pool backends such that:
/// 1) `sqrt(w * h) <= tier_edge` (maps to the exact requested resolution tier: 512/1K/2K/4K/8K, never bumps up a tier);
/// 2) `!(w <= 4096 && h <= 4096 && w % 64 == 0 && h % 64 == 0)` (never triggers strict custom-size rejection like `4096x4096`);
/// 3) Preserves full target-tier resolution so backend `fitImage` never downscales 2K/4K/8K outputs back to 1K!
fn compute_safe_tier_anchor(rw: f64, rh: f64, tier: &str) -> String {
    let target_edge = banana_tier_target_edge(tier);
    if (rw - rh).abs() < 1e-6 {
        let t = target_edge as u32;
        return format!("{}x{}", t + 2, t.saturating_sub(2).max(128));
    }
    let geo = (rw * rh).sqrt().max(1.0);
    let mut nw = (target_edge * rw / geo).floor().max(128.0) as u32;
    let mut nh = (target_edge * rh / geo).floor().max(128.0) as u32;
    while ((nw as f64) * (nh as f64)).sqrt() > target_edge {
        if nw >= nh {
            nw = nw.saturating_sub(1).max(128);
        } else {
            nh = nh.saturating_sub(1).max(128);
        }
    }
    if nw <= 4096 && nh <= 4096 && nw % 64 == 0 && nh % 64 == 0 {
        nw = nw.saturating_sub(2).max(126);
        nh = nh.saturating_sub(2).max(126);
    }
    format!("{}x{}", nw, nh)
}

fn normalize_self_pool_image_params(payload: &mut Value, has_ref_inputs: bool, accept_oai_aliases: bool) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    let model = obj.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let raw_size = obj.get("size").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let raw_ratio_in = if accept_oai_aliases {
        obj.get("aspect_ratio")
            .or_else(|| obj.get("aspectRatio"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        String::new()
    };
    let raw_ratio = if raw_ratio_in.eq_ignore_ascii_case("auto") {
        String::new()
    } else {
        raw_ratio_in
    };

    let parsed_wxh = parse_pixel_wxh(&raw_size);
    let wxh_inferred_tier = parse_wxh_tier(&raw_size, &model);

    let cur_qual = obj.get("quality").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let qual_inferred_tier = parse_quality_tier(&cur_qual, &model, accept_oai_aliases);

    let explicit_tier = if accept_oai_aliases {
        obj.get("image_size")
            .and_then(|v| v.as_str())
            .and_then(|s| parse_banana_tier_token(s, &model))
            .or_else(|| {
                obj.get("resolution")
                    .and_then(|v| v.as_str())
                    .and_then(|s| parse_banana_tier_token(s, &model))
            })
            .or_else(|| {
                obj.get("imageSize")
                    .and_then(|v| v.as_str())
                    .and_then(|s| parse_banana_tier_token(s, &model))
            })
            .or_else(|| parse_banana_tier_token(&raw_size, &model))
    } else {
        None
    };

    let mut raw_tier = explicit_tier.or_else(|| higher_tier(wxh_inferred_tier, qual_inferred_tier));

    if is_1k_only_banana_model(&model) && matches!(raw_tier, Some("2K" | "4K" | "8K")) {
        raw_tier = Some("1K");
    }

    if let Some(tier) = raw_tier {
        if tier != "512" && (cur_qual.is_empty() || cur_qual.eq_ignore_ascii_case("auto")) {
            let q = match tier {
                "8K" => "xhigh",
                "4K" => "high",
                "2K" => "medium",
                _ => "low",
            };
            obj.insert("quality".into(), Value::String(q.into()));
        }
    }

    let explicit_ratio_dims = if accept_oai_aliases {
        parse_banana_ratio_dims(&raw_ratio).or_else(|| parse_banana_ratio_dims(&raw_size))
    } else {
        None
    };

    let tier_key = raw_tier.unwrap_or("1K");
    if let Some((w, h)) = parsed_wxh {
        let triggers_custom_64 = w >= 256 && h >= 256 && w <= 4096 && h <= 4096 && w % 64 == 0 && h % 64 == 0;
        let in_geo = ((w as f64) * (h as f64)).sqrt();
        let target_edge = banana_tier_target_edge(tier_key);
        let needs_tier_adjust = raw_tier.is_some() && (in_geo < target_edge * 0.92 || in_geo > target_edge * 1.02);
        if triggers_custom_64 || needs_tier_adjust {
            obj.insert("size".into(), Value::String(compute_safe_tier_anchor(w as f64, h as f64, tier_key)));
        } else {
            obj.insert("size".into(), Value::String(raw_size.to_ascii_lowercase()));
        }
    } else if let Some((rw, rh)) = explicit_ratio_dims {
        obj.insert("size".into(), Value::String(compute_safe_tier_anchor(rw, rh, tier_key)));
    } else if tier_key == "512" {
        obj.insert("size".into(), Value::String(compute_safe_tier_anchor(1.0, 1.0, "512")));
    } else if has_ref_inputs || raw_tier.is_some() || (!raw_size.is_empty() && !raw_size.eq_ignore_ascii_case("auto")) {
        obj.insert("size".into(), Value::String("auto".into()));
    }

    obj.remove("aspect_ratio");
    obj.remove("aspectRatio");
    obj.remove("image_size");
    obj.remove("imageSize");
    obj.remove("resolution");
}

#[allow(clippy::too_many_arguments)]
pub fn handle_banana_relay<'a>(
    state: &'a GatewayState,
    req: Request,
    route_cfg: RouteConfig,
    sub_path: &'a str,
    query: &'a str,
    site: &'a str,
    tracker: &'a mut RequestTracker,
    is_internal_fallback: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send + 'a>> {
    Box::pin(handle_banana_relay_inner(
        state,
        req,
        route_cfg,
        sub_path,
        query,
        site,
        tracker,
        is_internal_fallback,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn handle_banana_relay_inner(
    state: &GatewayState,
    req: Request,
    mut route_cfg: RouteConfig,
    sub_path: &str,
    query: &str,
    site: &str,
    tracker: &mut RequestTracker,
    is_internal_fallback: bool,
) -> Response {
    let (headers, method, raw_bytes) = match read_body_bytes(req).await {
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
    let query_key = query
        .trim_start_matches('?')
        .split('&')
        .find_map(|kv| kv.strip_prefix("key="))
        .unwrap_or("")
        .trim()
        .to_string();

    if auth.is_empty() && goog_key.is_empty() && query_key.is_empty() {
        return json_error(StatusCode::UNAUTHORIZED, "Missing API key header", "authentication_error");
    }

    let mut active_pool_id = headers
        .get("x-aigate-fb-pool-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mut primary_pool_key_override: Option<String> = None;
    let mut primary_pool_model_map: Option<HashMap<String, String>> = None;
    if !route_cfg.primary_pools.is_empty() && !headers.contains_key("x-upstream-origin") {
        if let Some(resolved) = state.ops.select_best_primary_pool(&route_cfg.primary_pools) {
            active_pool_id = resolved.pool_id;
            route_cfg.primary_origin = resolved.origin;
            if !resolved.api_key.is_empty() {
                primary_pool_key_override = Some(resolved.api_key);
            }
            if !resolved.model_map.is_empty() {
                primary_pool_model_map = Some(resolved.model_map);
            }
            if resolved.is_commercial_relay {
                route_cfg.is_self_pool = false;
            }
        }
    }

    let public_origin = extract_public_origin(&headers, &state.cfg);
    let mut upstream_origin = if headers.contains_key("x-upstream-origin") || !route_cfg.primary_origin.trim().is_empty() {
        match resolve_dynamic_upstream_origin(&headers, &state.cfg, &route_cfg.primary_origin, true) {
            Ok(o) => o,
            Err(msg) => return json_error(StatusCode::BAD_REQUEST, &msg, "invalid_request_error"),
        }
    } else {
        String::new()
    };

    let sub_low = sub_path.to_ascii_lowercase();
    let is_any_gemini_model_path = sub_low.contains("/models/");
    let is_gemini_endpoint = is_any_gemini_model_path
        && (sub_low.ends_with(":generatecontent") || sub_low.ends_with(":streamgeneratecontent"));
    let is_gemini_files = sub_low.starts_with("/upload/v1beta/files")
        || sub_low.starts_with("/v1beta/files")
        || sub_low.starts_with("/upload/v1alpha/files")
        || sub_low.starts_with("/v1alpha/files");
    let is_images_endpoint = sub_low.contains("/images/");
    let is_chat_endpoint = sub_low.contains("/chat/completions");
    let is_responses_endpoint = sub_low.contains("/responses");
    let is_interactions_endpoint = sub_low == "/v1beta/interactions"
        || sub_low.starts_with("/v1beta/interactions/")
        || sub_low == "/v1/interactions"
        || sub_low.starts_with("/v1/interactions/");
    let is_gemini_wire_endpoint = is_gemini_endpoint || is_interactions_endpoint;
    let is_video_or_op_endpoint = sub_low.contains("/videos")
        || sub_low.contains("/video/")
        || sub_low.contains("/operations/")
        || sub_low.ends_with(":predictlongrunning");

    // Gemini File API Passthrough (/upload/v1beta/files & /v1beta/files/*)
    if is_gemini_files {
        return crate::relay::video_adapter::handle_gemini_files_passthrough(
            state,
            &method,
            &headers,
            raw_bytes,
            &route_cfg,
            sub_path,
            query,
            &upstream_origin,
            &auth,
            &goog_key,
            &auth,
            &public_origin,
            tracker,
        )
        .await;
    }

    let route_rule = state.cfg.resolve_route_rule(&route_cfg);
    if route_rule.compat.gemini_extended_config {
        route_cfg.is_self_pool = true;
    }
    let rule_delivery_mode = route_rule.compat.delivery_mode.trim().to_ascii_lowercase();
    if rule_delivery_mode == "r2_url" {
        route_cfg.force_url = true;
        route_cfg.force_base64 = false;
        route_cfg.keep_external_url = false;
        route_cfg.allow_text_modality_url = true;
    } else if rule_delivery_mode == "base64" {
        route_cfg.force_base64 = true;
        route_cfg.force_url = false;
        route_cfg.keep_external_url = false;
    } else if rule_delivery_mode == "passthrough" {
        route_cfg.keep_external_url = true;
        route_cfg.force_base64 = false;
        route_cfg.force_url = false;
    } else if route_cfg.dual_protocol {
        if is_gemini_endpoint {
            route_cfg.force_base64 = true;
            route_cfg.allow_text_modality_url = true;
            route_cfg.force_url = false;
        } else {
            route_cfg.force_base64 = false;
            route_cfg.force_url = !route_cfg.is_self_pool;
        }
    }
    let is_gemini_standard = route_rule.protocol.eq_ignore_ascii_case("gemini_standard")
        || route_rule.protocol.eq_ignore_ascii_case("gemini-standard");
    let mut model_map = crate::relay::build_effective_model_map_with_pool(
        &route_rule.compat.model_map,
        primary_pool_model_map.as_ref(),
        &route_cfg.model_map,
        &headers,
    );
    let mut model_hint = extract_banana_model_hint(sub_path, None, None);
    let relay_start_ms = now_unix_ms();

    let ctrl_snap = state.cfg.controls.read().clone();

    let mut eff_auth = auth.clone();
    let mut eff_goog_key = goog_key.clone();
    let mut eff_query = query.to_string();
    if let Some(pk) = primary_pool_key_override {
        eff_auth = format!("Bearer {}", pk);
        eff_goog_key = pk;
        if eff_query.contains("key=") {
            eff_query = strip_query_key(&eff_query);
        }
    }

    let initial_is_self_pool = route_cfg.is_self_pool;
    let caller_orig_key = extract_bearer_or_key(&auth, &goog_key, &query_key);
    let caller_bearer_norm = if caller_orig_key.is_empty() {
        auth.clone()
    } else {
        format!("Bearer {}", caller_orig_key)
    };
    let primary_bearer_norm = if !eff_auth.is_empty() {
        eff_auth.clone()
    } else if !eff_goog_key.is_empty() {
        format!("Bearer {}", eff_goog_key)
    } else {
        caller_bearer_norm.clone()
    };

    // Dual-protocol OpenAI `/v1/videos` -> Gemini `:predictLongRunning` bridge on `gemini-dual` routes
    if !is_gemini_standard && !is_internal_fallback {
        if let Some(vid_action) = crate::relay::video_adapter::match_video_adapter_action(&method, sub_path) {
            return crate::relay::video_adapter::handle_video_async_adapter(
                state,
                vid_action,
                &headers,
                &method,
                raw_bytes,
                &route_cfg,
                &route_rule,
                &upstream_origin,
                &primary_bearer_norm,
                &active_pool_id,
                &caller_bearer_norm,
                &caller_orig_key,
                &public_origin,
                model_map.as_ref(),
                true,
                site,
                tracker,
            )
            .await;
        }
    }

    // Sticky pool binding & bridged `vid_<uuid>` lookup for Gemini `/v1beta/operations/{id}` polls
    let mut pinned_op_sub_path: Option<String> = None;
    if let Some(gem_op) = crate::relay::video_adapter::match_gemini_video_action(&method, sub_path) {
        if let crate::relay::video_adapter::GeminiVideoAction::Poll {
            ref api_ver,
            ref op_id,
            ..
        } = gem_op
        {
            if crate::tasks::TaskStore::is_video_task_id(op_id) {
                return crate::relay::video_adapter::handle_gemini_video_endpoint(
                    state,
                    gem_op,
                    &headers,
                    raw_bytes,
                    &route_cfg,
                    &route_rule,
                    &upstream_origin,
                    &primary_bearer_norm,
                    &active_pool_id,
                    &caller_bearer_norm,
                    &caller_orig_key,
                    &public_origin,
                    model_map.as_ref(),
                    site,
                    tracker,
                )
                .await;
            }
            if !headers.contains_key("x-upstream-origin") {
                if let Some(binding) = state.tasks.get_video_binding(&route_cfg.prefix, op_id).await {
                    if !binding.upstream_origin.trim().is_empty() {
                        upstream_origin = binding.upstream_origin.trim().trim_end_matches('/').to_string();
                        route_cfg.primary_origin = upstream_origin.clone();
                        route_cfg.is_self_pool = binding.self_pool_semantics;
                        route_cfg.enable_fallback = false;
                        route_cfg.enable_reverse_fallback = false;
                        active_pool_id = binding.pool_id.clone();
                        let (bound_br, bound_rk) = crate::relay::video_adapter::resolve_bound_upstream_auth(
                            state,
                            &route_cfg,
                            &binding,
                            &caller_bearer_norm,
                        );
                        if !bound_rk.is_empty() {
                            eff_auth = bound_br;
                            eff_goog_key = bound_rk;
                            if eff_query.contains("key=") {
                                eff_query = strip_query_key(&eff_query);
                            }
                        }
                        if !binding.upstream_op_name.trim().is_empty() {
                            let up_op = binding.upstream_op_name.trim().trim_start_matches('/');
                            let p = if up_op.starts_with("v1beta/") || up_op.starts_with("v1alpha/") {
                                format!("/{}", up_op)
                            } else {
                                format!("/{}/{}", api_ver, up_op)
                            };
                            pinned_op_sub_path = Some(p);
                        }
                    }
                }
            }
        }
    }

    // Sticky pool binding for Google Interactions API (`/v1beta/interactions/{id}`, `/cancel`, `previous_interaction_id`)
    if is_interactions_endpoint && !headers.contains_key("x-upstream-origin") {
        let path_int_id = sub_path
            .strip_prefix("/v1beta/interactions/")
            .or_else(|| sub_path.strip_prefix("/v1/interactions/"))
            .map(|rest| rest.split('/').next().unwrap_or("").trim().to_string())
            .filter(|s| !s.is_empty());
        let body_prev_id = if path_int_id.is_none()
            && method == Method::POST
            && headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("application/json")
        {
            serde_json::from_slice::<Value>(&raw_bytes)
                .ok()
                .and_then(|v| {
                    v.get("previous_interaction_id")
                        .and_then(|s| s.as_str())
                        .map(|s| s.trim().to_string())
                })
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        if let Some(lookup_id) = path_int_id.or(body_prev_id) {
            if let Some(binding) = state.tasks.get_video_binding(&route_cfg.prefix, &lookup_id).await {
                if !binding.upstream_origin.trim().is_empty() {
                    upstream_origin = binding.upstream_origin.trim().trim_end_matches('/').to_string();
                    route_cfg.primary_origin = upstream_origin.clone();
                    route_cfg.is_self_pool = binding.self_pool_semantics;
                    route_cfg.enable_fallback = false;
                    route_cfg.enable_reverse_fallback = false;
                    active_pool_id = binding.pool_id.clone();
                    let (bound_br, bound_rk) = crate::relay::video_adapter::resolve_bound_upstream_auth(
                        state,
                        &route_cfg,
                        &binding,
                        &caller_bearer_norm,
                    );
                    if !bound_rk.is_empty() {
                        eff_auth = bound_br;
                        eff_goog_key = bound_rk;
                        if eff_query.contains("key=") {
                            eff_query = strip_query_key(&eff_query);
                        }
                    }
                }
            }
        }
    }

    let active_pool_cell = parking_lot::Mutex::new(active_pool_id);
    let mut switch_to_self_pool = |m_hint: &str,
                                   rc: &mut RouteConfig,
                                   up: &mut String,
                                   mm_slot: &mut Option<HashMap<String, String>>,
                                   allow_reverse_fb: bool|
     -> bool {
        let chain = state.ops.effective_fallback_chain(rc);
        let chosen = chain.iter().find_map(|step| {
            state
                .ops
                .resolve_step_candidate(step, &[], m_hint, true, None)
        });
        let Some(cand) = chosen else {
            return false;
        };
        if cand.origin.trim().is_empty() {
            return false;
        }
        if let Some(ref pid) = cand.pool_id {
            *active_pool_cell.lock() = pid.clone();
        }
        let orig_up = up.trim().to_string();
        *up = cand.origin.clone();
        rc.primary_origin = cand.origin;
        rc.is_self_pool = cand.self_pool_semantics;
        if !rc.has_explicit_chain() {
            rc.enable_fallback = false;
        }
        if allow_reverse_fb
            && !orig_up.is_empty()
            && !orig_up.eq_ignore_ascii_case(&rc.primary_origin)
            && !caller_orig_key.is_empty()
        {
            rc.fallback_origin = orig_up;
            rc.enable_reverse_fallback = true;
        } else {
            rc.enable_reverse_fallback = false;
        }
        if rc.dual_protocol && !is_gemini_endpoint && rule_delivery_mode != "r2_url" {
            rc.force_url = false;
        }
        if !cand.api_key.is_empty() {
            eff_auth = format!("Bearer {}", cand.api_key);
            eff_goog_key = cand.api_key;
            if eff_query.contains("key=") {
                eff_query = strip_query_key(&eff_query);
            }
        }
        if !cand.model_map.is_empty() {
            let mm = mm_slot.get_or_insert_with(HashMap::new);
            for (k, v) in cand.model_map {
                mm.insert(k, v);
            }
        }
        let _ = m_hint;
        true
    };

    let rule_max_retries = route_rule.failover.max_retries;

    if pinned_op_sub_path.is_none()
        && is_any_gemini_model_path
        && should_auto_switch_to_self_pool(
            &model_hint,
            &route_cfg,
            sub_path,
            site,
            &headers,
            state,
            None,
            None,
            &ctrl_snap,
            is_internal_fallback,
        )
    {
        switch_to_self_pool(&model_hint, &mut route_cfg, &mut upstream_origin, &mut model_map, false);
    }

    let mut target_sub_path = if let Some(ref pinned_p) = pinned_op_sub_path {
        pinned_p.clone()
    } else if is_any_gemini_model_path {
        rewrite_gemini_subpath_model(sub_path, route_cfg.is_self_pool, model_map.as_ref(), state)
    } else {
        sub_path.to_string()
    };

    let raw_ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut caller_wants_b64 = route_cfg.force_base64;
    let mut caller_wants_inline_b64 = route_cfg.force_base64;
    let mut caller_wants_official_uri_delivery = false;
    let accept_oai_aliases = route_rule.compat.accept_oai_image_aliases;
    let mut min_required_long_edge = 0u64;
    let mut requested_min_edge_for_detect = 0u64;
    let mut requested_n_cap: usize = 1;

    let mut forward_ct = raw_ct.clone();
    let mut forward_body = raw_bytes.clone();

    let reverse_fb_key = headers
        .get("x-primary-fallback-key")
        .or_else(|| headers.get("x-fallback-primary-key"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let check_fallback_allowed = |m_hint: &str, rc: &RouteConfig, is_shrink: bool| -> (bool, String) {
        let (grp, _) = resolve_banana_policy_group(&headers, site, rc, sub_path, m_hint, &state.cfg, &ctrl_snap);
        if is_internal_fallback || !ctrl_snap.fallback_enabled {
            return (false, grp);
        }
        if route_rule.failover.matches_excluded_model(m_hint) {
            return (false, grp);
        }
        let chain = if is_shrink {
            if !rc.size_intercept_enabled {
                return (false, grp);
            }
            state.ops.configured_fallback_chain(rc)
        } else {
            if !rc.enable_fallback && !rc.enable_reverse_fallback {
                return (false, grp);
            }
            state.ops.effective_fallback_chain(rc)
        };
        if chain.is_empty() {
            return (false, grp);
        }
        if rc.enable_reverse_fallback {
            let has_rev_key = reverse_fb_key.is_some()
                || (!initial_is_self_pool && !caller_orig_key.is_empty());
            if has_rev_key {
                return (true, grp);
            }
            if !rc.has_explicit_chain() && rc.fallback_pools.is_empty() {
                return (false, grp);
            }
        }
        let (cap_ok, _) = state.ops.route_supports_model_in_chain(rc, &chain, m_hint);
        (cap_ok, grp)
    };

    // Total wall-clock budget across primary + all fallback hops combined (prevents multi-hop 10m+10m hangs)
    let total_budget_ms = state.cfg.effective_route_upstream_timeout_ms(&route_cfg);
    let configured_hop_ms = state.cfg.effective_route_hop_timeout_ms(&route_cfg);
    let req_deadline_ms: i64 = if is_internal_fallback {
        headers
            .get("x-aigate-deadline-ms")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or_else(|| relay_start_ms + total_budget_ms as i64)
    } else {
        relay_start_ms + total_budget_ms as i64
    };
    let is_last_hop_hdr = headers
        .get("x-aigate-last-hop")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim() == "1")
        .unwrap_or(false);
    let compute_hop_timeout_ms = |has_failover: bool| -> u64 {
        let rem = (req_deadline_ms - now_unix_ms()).max(5_000) as u64;
        if (is_internal_fallback && !is_last_hop_hdr) || has_failover {
            if let Some(hop_cap) = configured_hop_ms {
                return rem.min(hop_cap);
            }
        }
        rem
    };

    // Helper closure to walk the route's unified ordered fallback chain (#1 -> #2 -> #3 ...)
    let rev_fb_key_cl = reverse_fb_key.clone();
    let caller_orig_key_cl = caller_orig_key.clone();
    let dispatch_fallback_chain = |reason: &str,
                                   m_hint: &str,
                                   fb_grp: &str,
                                   min_edge: u64,
                                   orig_headers: HeaderMap,
                                   orig_method: Method,
                                   orig_body: Bytes,
                                   base_rc: RouteConfig,
                                   is_shrink: bool,
                                   proactive_skip: bool| {
        let st_cl = state.clone();
        let reason_s = reason.to_string();
        let m_s = m_hint.to_string();
        let grp_s = fb_grp.to_string();
        let sub_s = sub_path.to_string();
        let site_s = site.to_string();
        let q_clean = strip_query_key(query);
        let rev_key_opt = rev_fb_key_cl.clone().or_else(|| {
            if !initial_is_self_pool && !caller_orig_key_cl.is_empty() {
                Some(caller_orig_key_cl.clone())
            } else {
                None
            }
        });
        async move {
            let chain = if is_shrink {
                st_cl.ops.configured_fallback_chain(&base_rc)
            } else {
                st_cl.ops.effective_fallback_chain(&base_rc)
            };
            let raw_trigger_status = if proactive_skip {
                None
            } else {
                extract_http_status_from_reason(&reason_s)
            };
            let trigger_status = match raw_trigger_status {
                Some(st) if is_upstream_schema_compat_error(st, &reason_s) => None,
                other => other,
            };
            let any_step_accepts = chain.iter().any(|s| {
                s.enabled
                    && !s.is_empty_target()
                    && (proactive_skip || is_shrink || s.allows_trigger(trigger_status, &reason_s))
            });
            if chain.is_empty() || !any_step_accepts {
                return None;
            }
            let _lease_opt = if proactive_skip {
                None
            } else {
                let Ok(lease) = st_cl.ops.try_acquire_fallback_lease(&site_s, &grp_s, &m_s) else {
                    return None;
                };
                st_cl.ops.record_upstream_failover_out(&base_rc.primary_origin);
                Some(lease)
            };
            let fb_start = now_unix_ms();
            let base_rule = st_cl.cfg.resolve_route_rule(&base_rc);
            let is_pure_reverse = base_rc.enable_reverse_fallback && !base_rc.has_explicit_chain() && base_rc.fallback_pools.is_empty();
            let base_retries = if is_pure_reverse {
                1
            } else {
                base_rc.effective_fallback_retries(rule_max_retries)
            };
            let max_attempts = base_retries.max(chain.len().min(5)).clamp(1, 6);
            let mut prev_key: Option<String> = None;
            let base_primary_trimmed = base_rc.primary_origin.trim().trim_end_matches('/').to_string();
            let mut tried_origins: Vec<String> = Vec::new();
            if !base_primary_trimmed.is_empty() {
                tried_origins.push(base_primary_trimmed.clone());
            }
            let mut step_cursor = 0usize;
            let mut allow_fast_retry = true;
            let mut last_fb_outcome = String::from("no_matching_pool");
            let mut last_proactive_err_resp: Option<Response> = None;

            for attempt_idx in 0..max_attempts {
                if now_unix_ms() >= req_deadline_ms - 5_000 {
                    if last_fb_outcome == "no_matching_pool" {
                        last_fb_outcome = "deadline_exceeded".into();
                    }
                    break;
                }
                let mut picked: Option<crate::ops::ResolvedFallbackCandidate> = None;

                while step_cursor < chain.len() {
                    let step = &chain[step_cursor];
                    if !proactive_skip && !is_shrink && !step.allows_trigger(trigger_status, &reason_s) {
                        step_cursor += 1;
                        continue;
                    }
                    if let Some(mut cand) = st_cl
                        .ops
                        .resolve_step_candidate(step, &tried_origins, &m_s, true, prev_key.as_deref())
                    {
                        if !cand.self_pool_semantics && cand.api_key.is_empty() {
                            if let Some(rk) = rev_key_opt.clone() {
                                cand.api_key = rk;
                            } else {
                                step_cursor += 1;
                                continue;
                            }
                        }
                        if cand.pool_id.is_none() && !cand.api_key.is_empty() {
                            prev_key = Some(cand.api_key.clone());
                        }
                        tried_origins.push(cand.origin.clone());
                        if step.pools.len() <= 1 {
                            step_cursor += 1;
                        }
                        picked = Some(cand);
                        break;
                    }
                    step_cursor += 1;
                }

                // Optional fast retry across matching chain steps only within first 45s total wall-clock
                if picked.is_none()
                    && allow_fast_retry
                    && attempt_idx > 0
                    && (now_unix_ms() - fb_start) < 30_000
                    && (now_unix_ms() - relay_start_ms) < 45_000
                {
                    let only_pri = if base_primary_trimmed.is_empty() {
                        Vec::new()
                    } else {
                        vec![base_primary_trimmed.clone()]
                    };
                    for step in &chain {
                        if (!proactive_skip && !is_shrink && !step.allows_trigger(trigger_status, &reason_s))
                            || !step.self_pool_semantics
                        {
                            continue;
                        }
                        if let Some(cand) = st_cl
                            .ops
                            .resolve_step_candidate(step, &only_pri, &m_s, true, prev_key.as_deref())
                        {
                            if cand.pool_id.is_none() && !cand.api_key.is_empty() {
                                prev_key = Some(cand.api_key.clone());
                            }
                            picked = Some(cand);
                            break;
                        }
                    }
                }

                let Some(cand) = picked else {
                    break;
                };

                let mut fb_headers = HeaderMap::new();
                for (k, v) in &orig_headers {
                    let lk = k.as_str().to_ascii_lowercase();
                    if matches!(
                        lk.as_str(),
                        "authorization"
                            | "x-goog-api-key"
                            | "x-upstream-origin"
                            | "x-model-map"
                            | "x-bridge-token"
                            | "x-primary-fallback-key"
                            | "x-fallback-primary-key"
                            | "x-aigate-fb-pool-id"
                            | "x-aigate-last-hop"
                            | "content-length"
                            | "host"
                    ) {
                        continue;
                    }
                    fb_headers.insert(k.clone(), v.clone());
                }
                if let Some(ref pid) = cand.pool_id {
                    if let Ok(hv) = HeaderValue::from_str(pid) {
                        fb_headers.insert("x-aigate-fb-pool-id", hv);
                    }
                }
                if let Ok(hv) = HeaderValue::from_str(&req_deadline_ms.to_string()) {
                    fb_headers.insert("x-aigate-deadline-ms", hv);
                }
                if step_cursor >= chain.len() {
                    fb_headers.insert("x-aigate-last-hop", HeaderValue::from_static("1"));
                }
                if !cand.api_key.is_empty() {
                    if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {}", cand.api_key)) {
                        fb_headers.insert(header::AUTHORIZATION, hv);
                    }
                    if let Ok(hv) = HeaderValue::from_str(&cand.api_key) {
                        fb_headers.insert("x-goog-api-key", hv);
                    }
                } else if let Some(orig_auth) = orig_headers.get(header::AUTHORIZATION) {
                    fb_headers.insert(header::AUTHORIZATION, orig_auth.clone());
                }
                if !cand.model_map.is_empty() {
                    if let Ok(mm_str) = serde_json::to_string(&cand.model_map) {
                        if let Ok(hv) = HeaderValue::from_str(&mm_str) {
                            fb_headers.insert("x-model-map", hv);
                        }
                    }
                }

                let mut req_builder = Request::builder()
                    .method(orig_method.clone())
                    .uri(format!("http://127.0.0.1{}{}{}", base_rc.prefix, sub_s, q_clean));
                if let Some(hm) = req_builder.headers_mut() {
                    *hm = fb_headers;
                }
                let fb_req = req_builder
                    .body(Body::from(orig_body.clone()))
                    .unwrap_or_else(|_| Request::new(Body::empty()));

                let mut fb_rc = base_rc.clone();
                fb_rc.primary_origin = cand.origin;
                fb_rc.is_self_pool = cand.self_pool_semantics;
                fb_rc.enable_fallback = false;
                fb_rc.enable_reverse_fallback = false;
                fb_rc.primary_pools.clear();
                fb_rc.fallback_pools.clear();
                fb_rc.fallback_chain.clear();

                let metric_tag = if !cand.self_pool_semantics { "banana_url" } else { "banana_as" };
                let mut dummy_tracker = st_cl.ops.begin_request(&site_s, metric_tag);
                let fb_resp = handle_banana_relay(&st_cl, fb_req, fb_rc, &sub_s, &q_clean, &site_s, &mut dummy_tracker, true).await;
                let code = fb_resp.status().as_u16();
                let is_safety_block = code == 451 || fb_resp.headers().contains_key("x-aigate-safety");
                dummy_tracker.complete(if is_safety_block { 451 } else { code });

                if is_safety_block {
                    if !proactive_skip {
                        let dur = (now_unix_ms() - fb_start).max(0) as u64;
                        let detail = format!("http_{}", code);
                        st_cl.ops.record_fallback_end_with_detail(&site_s, &grp_s, &m_s, &reason_s, &detail, false, true, dur);
                        st_cl.ops.record_channel_fallback_outcome(&base_rc.prefix, false, true);
                    }
                    return Some(fb_resp);
                }
                if (200..300).contains(&code) {
                    let _ = min_edge;
                    if !proactive_skip {
                        let dur = (now_unix_ms() - fb_start).max(0) as u64;
                        st_cl.ops.record_fallback_end_with_detail(&site_s, &grp_s, &m_s, &reason_s, "ok", true, false, dur);
                        st_cl.ops.record_channel_fallback_outcome(&base_rc.prefix, true, false);
                    }
                    return Some(fb_resp);
                }
                let fb_ct_hdr = fb_resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let fb_status_obj = fb_resp.status();
                let fb_body_bytes = axum::body::to_bytes(fb_resp.into_body(), 64 * 1024).await.unwrap_or_default();
                let fb_body_snippet = String::from_utf8_lossy(&fb_body_bytes).to_string();
                if proactive_skip {
                    last_proactive_err_resp = Some(crate::relay::finalize_response(
                        Response::builder()
                            .status(fb_status_obj)
                            .header(header::CONTENT_TYPE, fb_ct_hdr),
                        Body::from(fb_body_bytes),
                    ));
                }
                last_fb_outcome = crate::ops::format_upstream_error_reason(
                    code,
                    &fb_body_snippet,
                    &st_cl.cfg.scrubber,
                    None,
                );
                let has_more_hops = step_cursor < chain.len();
                let is_hard_abort_kw = base_rule.failover.matches_abort_keyword(&fb_body_snippet);
                let should_continue_same_hop =
                    base_rule.failover.should_retry_on_error(code, &fb_body_snippet, &m_s)
                        || is_upstream_schema_compat_error(code, &fb_body_snippet);
                allow_fast_retry = should_continue_same_hop;
                if is_hard_abort_kw || (!should_continue_same_hop && !has_more_hops) {
                    break;
                }
            }

            if proactive_skip {
                return last_proactive_err_resp;
            }
            let dur = (now_unix_ms() - fb_start).max(0) as u64;
            st_cl.ops.record_fallback_end_with_detail(&site_s, &grp_s, &m_s, &reason_s, &last_fb_outcome, false, false, dur);
            st_cl.ops.record_channel_fallback_outcome(&base_rc.prefix, false, false);
            None
        }
    };
    let attempt_self_pool_fallback = |reason: &str,
                                      m_hint: &str,
                                      fb_grp: &str,
                                      min_edge: u64,
                                      orig_headers: HeaderMap,
                                      orig_method: Method,
                                      orig_body: Bytes,
                                      base_rc: RouteConfig,
                                      is_shrink: bool| {
        dispatch_fallback_chain(
            reason,
            m_hint,
            fb_grp,
            min_edge,
            orig_headers,
            orig_method,
            orig_body,
            base_rc,
            is_shrink,
            false,
        )
    };

    // Parse & transform request body
    if method != Method::GET && method != Method::HEAD {
        if raw_ct.to_ascii_lowercase().contains("application/json") {
            if let Ok(mut payload) = serde_json::from_slice::<Value>(&raw_bytes) {
                if let Some(m) = payload.get("model").and_then(|v| v.as_str()).map(normalize_banana_model_typo) {
                    payload["model"] = Value::String(m);
                }
                model_hint = extract_banana_model_hint(sub_path, Some(&payload), None);
                if !is_internal_fallback {
                    let guard = state.cfg.active_content_guard();
                    if guard.config.enabled {
                        let m_low = model_hint.to_ascii_lowercase();
                        let guard_scope = if sub_path.contains("predictLongRunning")
                            || m_low.contains("veo")
                            || m_low.contains("video")
                        {
                            crate::moderation::GuardScope::Video
                        } else if is_images_endpoint
                            || is_banana_image_generation_model(&model_hint)
                            || route_cfg.in_draw_group
                            || ((is_chat_endpoint || is_responses_endpoint) && route_rule.compat.bridge_chat_to_images)
                        {
                            crate::moderation::GuardScope::Image
                        } else {
                            crate::moderation::GuardScope::Text
                        };
                        let guard_text = crate::moderation::extract_guard_text_from_json(&payload);
                        let verdict = crate::moderation::evaluate_content_guard(
                            &guard,
                            &state.http,
                            &guard_text,
                            guard_scope,
                            false,
                            false,
                        )
                        .await;
                        if !verdict.allowed {
                            state.ops.push_event_for_site(
                                site,
                                "content_blocked",
                                &format!(
                                    "前置内容拦截 [{}] `{}` ({}) | {}",
                                    site,
                                    if model_hint.is_empty() { &route_cfg.id } else { &model_hint },
                                    verdict.stage,
                                    verdict.reason
                                ),
                            );
                            return crate::moderation::build_guard_block_response(is_gemini_wire_endpoint, &guard.config, &verdict.reason);
                        }
                    }
                }
                let mut switched_json = false;
                let orig_has_fb_targets = !state.ops.route_fallback_targets(&route_cfg).is_empty();
                let has_explicit_grp = crate::relay::extract_request_group_tag(&headers, &state.cfg).is_some();
                if should_auto_switch_to_self_pool(
                    &model_hint,
                    &route_cfg,
                    sub_path,
                    site,
                    &headers,
                    state,
                    Some(&payload),
                    None,
                    &ctrl_snap,
                    is_internal_fallback,
                ) {
                    switched_json = switch_to_self_pool(&model_hint, &mut route_cfg, &mut upstream_origin, &mut model_map, false);
                    if is_any_gemini_model_path {
                        target_sub_path = rewrite_gemini_subpath_model(sub_path, route_cfg.is_self_pool, model_map.as_ref(), state);
                    }
                }
                tracker.set_model(&model_hint);
                let (pol_grp, _) =
                    resolve_banana_policy_group(&headers, site, &route_cfg, sub_path, &model_hint, &state.cfg, &ctrl_snap);
                if orig_has_fb_targets || has_explicit_grp {
                    state.ops.note_seen_policy_entities(&pol_grp, &model_hint, has_explicit_grp);
                }
                let has_cfg_chain = !state.ops.configured_fallback_chain(&route_cfg).is_empty();
                let eff_size_intercept = route_cfg.size_intercept_enabled && has_cfg_chain && ctrl_snap.fallback_enabled;
                let eff_size_detect = ctrl_snap.size_detect_enabled || eff_size_intercept;

                let resolved_gem_tier = resolve_target_gemini_model(&model_hint, route_cfg.is_self_pool, model_map.as_ref(), state);
                let supports_multi_k = model_eligible_for_shrink_check(&model_hint, &resolved_gem_tier, &route_rule.failover);
                if supports_multi_k && (eff_size_detect || eff_size_intercept) {
                    requested_min_edge_for_detect =
                        detect_requested_min_pixels_with_compat(Some(&payload), None, &model_hint, accept_oai_aliases);
                    if eff_size_intercept {
                        min_required_long_edge = requested_min_edge_for_detect;
                    }
                }

                if !switched_json {
                    if let Some(m) = payload.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                        if let Some(mapped) = model_map.as_ref().and_then(|mm| mm.get(&m)) {
                            payload["model"] = Value::String(mapped.clone());
                        } else if !route_cfg.is_self_pool {
                            if let Some(mapped) = state.cfg.oai_primary_model_map.get(&m.to_ascii_lowercase()) {
                                payload["model"] = Value::String(mapped.clone());
                            }
                        }
                    }
                }

                if is_images_endpoint && !is_gemini_standard {
                    if let Some(rf) = payload.get("response_format").and_then(|v| v.as_str()) {
                        if rf.eq_ignore_ascii_case("b64_json") {
                            caller_wants_b64 = true;
                        } else if rf.eq_ignore_ascii_case("url") && !route_cfg.force_base64 {
                            caller_wants_b64 = false;
                        }
                    }

                    let req_tier = detect_requested_tier_with_compat(Some(&payload), None, &model_hint, accept_oai_aliases);
                    let req_ratio = extract_aspect_ratio_hint_with_compat(Some(&payload), None, accept_oai_aliases);
                    let ref_candidates = collect_json_ref_candidates_with_compat(&payload, accept_oai_aliases);
                    let mut youtube_refs = Vec::new();
                    let mut binary_ref_strs = Vec::new();
                    for r in &ref_candidates {
                        if is_youtube_url(r) {
                            youtube_refs.push(r.clone());
                        } else {
                            binary_ref_strs.push(r.clone());
                        }
                    }
                    let oai_thinking = build_thinking_config_from_json(&payload);
                    let oai_tools = build_gemini_tools_from_json(&payload);
                    let mut prompt_str = payload.get("prompt").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if prompt_str.trim().is_empty() {
                        let (chat_p, chat_imgs) = crate::relay::oai::extract_chat_prompt_and_images(
                            payload.get("messages").and_then(|v| v.as_array()),
                        );
                        if !chat_p.is_empty() {
                            prompt_str = chat_p;
                        }
                        for ci in chat_imgs {
                            if is_youtube_url(&ci) {
                                if !youtube_refs.contains(&ci) {
                                    youtube_refs.push(ci);
                                }
                            } else if !binary_ref_strs.contains(&ci) {
                                binary_ref_strs.push(ci);
                            }
                        }
                    }
                    let req_n = payload
                        .get("n")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
                        .unwrap_or(1) as usize;
                    requested_n_cap = req_n.clamp(1, state.cfg.active_max_image_batch_n());
                    let out_fmt = payload.get("output_format").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let bg_str = payload
                        .get("background")
                        .or_else(|| payload.pointer("/generationConfig/imageConfig/background"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let task_str = payload
                        .get("task")
                        .or_else(|| payload.pointer("/generationConfig/imageConfig/task"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();

                    let mut resolved_cache: Option<Vec<ResolvedMediaInput>> = None;
                    let resolve_refs_once = |cache: &mut Option<Vec<ResolvedMediaInput>>, refs: &[String], st: &GatewayState| {
                        let refs_vec = refs.to_vec();
                        let st_c = st.clone();
                        let already = cache.clone();
                        async move {
                            if let Some(existing) = already {
                                return existing;
                            }
                            let futs = refs_vec.iter().map(|r| resolve_input_media_bytes(r, &st_c));
                            join_all(futs).await.into_iter().flatten().collect::<Vec<_>>()
                        }
                    };

                    // Official Gemini image models do not support GIF output_format.
                    if out_fmt.trim().eq_ignore_ascii_case("gif") {
                        return json_error(
                            StatusCode::BAD_REQUEST,
                            "output_format 'gif' is not supported by Gemini image models; use png, jpeg, webp, or svg",
                            "invalid_request_error",
                        );
                    }
                    // Unified Native Gemini `/v1beta/models/{model}:generateContent` Bridge for BOTH Primary and Self-Pool!
                    // Converts OpenAI `/v1/images/*` directly to standard Google `imageConfig`.
                    // Only OpenAI-only features (`mask`, `stream=true`) stay on `/v1/images/*`.
                    let has_mask_json = payload
                        .get("mask")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);
                    let wants_stream_json = payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
                    let out_comp_json = payload.get("output_compression").and_then(|v| v.as_i64());
                    let use_native_gemini_bridge = !has_mask_json && !wants_stream_json;

                    if use_native_gemini_bridge {
                        let resolved = resolve_refs_once(&mut resolved_cache, &binary_ref_strs, state).await;
                        let up_key = extract_bearer_or_key(&eff_auth, &eff_goog_key, &query_key);
                        let target_gem = resolve_target_gemini_model(&model_hint, route_cfg.is_self_pool, model_map.as_ref(), state);
                        let up_lbl = if route_cfg.is_self_pool { "自建号池" } else { "主线路" };
                        let allow_fanout = state.cfg.active_image_batch_fanout()
                            && state.cfg.resolve_route_rule(&route_cfg).compat.fanout_multi_n;
                        let (can_fb_img, fb_grp_img) = check_fallback_allowed(&model_hint, &route_cfg, false);
                        let mut pri_guard_img: Option<crate::ops::circuit::PrimaryLeaseGuard> = None;
                        if !is_internal_fallback && pinned_op_sub_path.is_none() {
                            match state.ops.breakers.enter_primary(&route_cfg, &model_hint, can_fb_img) {
                                crate::ops::circuit::PrimaryDispatchDecision::AllowPrimary(g) => {
                                    pri_guard_img = Some(g);
                                }
                                crate::ops::circuit::PrimaryDispatchDecision::SkipToFallback(skip_reason) => {
                                    if let Some(fb_resp) = dispatch_fallback_chain(
                                        skip_reason.as_tag(),
                                        &model_hint,
                                        &fb_grp_img,
                                        min_required_long_edge,
                                        headers.clone(),
                                        method.clone(),
                                        raw_bytes.clone(),
                                        route_cfg.clone(),
                                        false,
                                        true,
                                    )
                                    .await
                                    {
                                        return fb_resp;
                                    }
                                }
                            }
                        }
                        let bridge_out = run_gemini_images_bridge(
                            state,
                            site,
                            &upstream_origin,
                            &up_key,
                            &target_gem,
                            &model_hint,
                            &prompt_str,
                            req_n,
                            req_tier,
                            &req_ratio,
                            &resolved,
                            &youtube_refs,
                            oai_thinking,
                            oai_tools,
                            &out_fmt,
                            out_comp_json,
                            &bg_str,
                            &task_str,
                            compute_hop_timeout_ms(can_fb_img),
                            caller_wants_b64,
                            &route_cfg.folder,
                            &public_origin,
                            &pol_grp,
                            &route_cfg.prefix,
                            up_lbl,
                            route_cfg.is_self_pool,
                            is_internal_fallback,
                            eff_size_detect,
                            eff_size_intercept,
                            allow_fanout,
                            &route_rule.failover,
                            relay_start_ms,
                        )
                        .await;
                        if let Some(pg) = pri_guard_img.take() {
                            let ev_opt = if bridge_out.ok {
                                pg.record_success()
                            } else if !bridge_out.shrank
                                && route_cfg.should_trip_circuit(
                                    &route_rule.failover,
                                    bridge_out.status,
                                    &bridge_out.error_detail,
                                    &model_hint,
                                )
                            {
                                pg.record_failure(
                                    route_cfg.effective_cb_threshold(),
                                    route_cfg.effective_cb_cooldown_sec(),
                                    bridge_out.status,
                                    &bridge_out.error_detail,
                                )
                            } else {
                                pg.record_neutral()
                            };
                            if let Some(ev) = ev_opt {
                                state.ops.push_event(ev.kind, &ev.summary);
                            }
                        }
                        if bridge_out.ok {
                            if let Some(resp) = bridge_out.response {
                                return resp;
                            }
                        }
                        let step_explicit = !bridge_out.shrank
                            && bridge_out.status != 451
                            && !route_rule.failover.matches_abort_keyword(&bridge_out.error_detail)
                            && state
                                .ops
                                .effective_fallback_chain(&route_cfg)
                                .iter()
                                .any(|s| s.explicitly_matches_trigger(Some(bridge_out.status), &bridge_out.error_detail));
                        let can_retry_err = bridge_out.shrank
                            || is_upstream_schema_compat_error(bridge_out.status, &bridge_out.error_detail)
                            || route_rule
                                .failover
                                .should_retry_on_error(bridge_out.status, &bridge_out.error_detail, &model_hint)
                            || step_explicit;
                        if can_retry_err && !is_internal_fallback {
                            let allow_try_fb = route_cfg.has_failover_target();
                            if allow_try_fb {
                                let (can_fb, fb_grp) = check_fallback_allowed(&model_hint, &route_cfg, bridge_out.shrank);
                                let fb_reason = if !bridge_out.error_detail.is_empty() {
                                    bridge_out.error_detail.clone()
                                } else if bridge_out.shrank {
                                    "像素缩水拦截".into()
                                } else {
                                    format!("HTTP {}", bridge_out.status)
                                };
                                if can_fb {
                                    if let Some(fb_resp) = attempt_self_pool_fallback(
                                        &fb_reason,
                                        &model_hint,
                                        &fb_grp,
                                        min_required_long_edge,
                                        headers.clone(),
                                        method.clone(),
                                        raw_bytes.clone(),
                                        route_cfg.clone(),
                                        bridge_out.shrank,
                                    )
                                    .await
                                    {
                                        return fb_resp;
                                    }
                                }
                            }
                        }
                        if let Some(err_resp) = bridge_out.error_response {
                            return err_resp;
                        }
                        return json_error(
                            StatusCode::from_u16(bridge_out.status).unwrap_or(StatusCode::BAD_GATEWAY),
                            "Upstream image generation failed",
                            "api_error",
                        );
                    }

                    // 4. Direct OAI /v1/images/* formatting (Self-pool :3000 or Primary OAI)
                    if route_cfg.is_self_pool {
                        if let Some(m) = payload.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                            payload["model"] = Value::String(map_self_pool_model_name(&m, state));
                        }
                        if let Some(obj) = payload.as_object_mut() {
                            obj.remove("response_format");
                        }
                        let has_refs = !ref_candidates.is_empty() || target_sub_path.contains("/images/edits");
                        normalize_self_pool_image_params(&mut payload, has_refs, accept_oai_aliases);
                        if has_refs {
                            if ref_candidates.is_empty() {
                                return json_error(
                                    StatusCode::BAD_REQUEST,
                                    "Reference image, file, video, or youtube_url is required for /v1/images/edits",
                                    "invalid_request_error",
                                );
                            }
                            let resolved = resolve_refs_once(&mut resolved_cache, &binary_ref_strs, state).await;
                            let mut fields = Vec::new();
                            for k in [
                                "model",
                                "prompt",
                                "size",
                                "aspect_ratio",
                                "image_size",
                                "quality",
                                "output_format",
                                "output_compression",
                                "background",
                                "task",
                                "thinking_level",
                                "reasoning_effort",
                            ] {
                                if let Some(v) = payload.get(k) {
                                    if let Some(s) = v.as_str() {
                                        if !s.is_empty() {
                                            fields.push((k.to_string(), s.to_string()));
                                        }
                                    } else if let Some(n) = v.as_i64() {
                                        fields.push((k.to_string(), n.to_string()));
                                    }
                                }
                            }
                            if let Some(nv) = payload.get("n").and_then(|v| v.as_u64()) {
                                fields.push(("n".into(), nv.to_string()));
                            }
                            for yt in &youtube_refs {
                                fields.push(("youtube_url".into(), yt.clone()));
                            }
                            let mut files = Vec::new();
                            for (idx, r) in resolved.into_iter().enumerate() {
                                let part_name = if r.mime == "application/pdf" {
                                    "file[]"
                                } else if r.mime.starts_with("video/") {
                                    "video[]"
                                } else {
                                    "image[]"
                                };
                                files.push((part_name.to_string(), format!("ref-{}.{}", idx, r.ext), r.mime, r.bytes));
                            }
                            if let Some(mask_s) = payload.get("mask").and_then(|v| v.as_str()) {
                                if let Some(rm) = resolve_input_media_bytes(mask_s, state).await {
                                    files.push(("mask".into(), format!("mask.{}", rm.ext), rm.mime, rm.bytes));
                                }
                            }
                            let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                            target_sub_path = "/v1/images/edits".into();
                            forward_ct = mp_ct;
                            forward_body = mp_body;
                        } else {
                            forward_ct = "application/json".into();
                            forward_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
                        }
                    } else if !ref_candidates.is_empty() {
                        let resolved = resolve_refs_once(&mut resolved_cache, &binary_ref_strs, state).await;
                        if !resolved.is_empty() {
                            let mut fields = Vec::new();
                            for k in [
                                "model",
                                "prompt",
                                "size",
                                "output_format",
                                "output_compression",
                                "background",
                                "task",
                            ] {
                                if let Some(v) = payload.get(k) {
                                    if let Some(s) = v.as_str() {
                                        if !s.is_empty() {
                                            fields.push((k.to_string(), s.to_string()));
                                        }
                                    } else if let Some(n) = v.as_i64() {
                                        fields.push((k.to_string(), n.to_string()));
                                    }
                                }
                            }
                            if payload.get("size").is_none() && !req_ratio.is_empty() {
                                fields.push(("size".into(), req_ratio.clone()));
                            }
                            if !req_ratio.is_empty() {
                                fields.push(("aspect_ratio".into(), req_ratio));
                            }
                            fields.push(("resolution".into(), req_tier.to_ascii_lowercase()));
                            fields.push(("image_size".into(), req_tier.to_string()));
                            fields.push(("response_format".into(), if caller_wants_b64 { "b64_json".into() } else { "url".into() }));
                            if let Some(nv) = payload.get("n").and_then(|v| v.as_u64()) {
                                fields.push(("n".into(), nv.to_string()));
                            }
                            let mut files: Vec<_> = resolved
                                .into_iter()
                                .enumerate()
                                .map(|(idx, r)| ("image".to_string(), format!("ref-{}.{}", idx, r.ext), r.mime, r.bytes))
                                .collect();
                            if let Some(mask_s) = payload.get("mask").and_then(|v| v.as_str()) {
                                if let Some(rm) = resolve_input_media_bytes(mask_s, state).await {
                                    files.push(("mask".into(), format!("mask.{}", rm.ext), rm.mime, rm.bytes));
                                }
                            }
                            let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                            target_sub_path = "/v1/images/edits".into();
                            forward_ct = mp_ct;
                            forward_body = mp_body;
                        } else {
                            if !caller_wants_b64 {
                                payload["response_format"] = json!("url");
                            }
                            forward_ct = "application/json".into();
                            forward_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
                        }
                    } else {
                        if !caller_wants_b64 {
                            payload["response_format"] = json!("url");
                        }
                        if payload.get("resolution").is_none() {
                            payload["resolution"] = Value::String(req_tier.to_ascii_lowercase());
                        }
                        if payload.get("image_size").is_none() {
                            payload["image_size"] = Value::String(req_tier.to_string());
                        }
                        forward_ct = "application/json".into();
                        forward_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
                    }
                } else if is_gemini_endpoint {
                    let caller_sent_image_mod = payload
                        .get("generationConfig")
                        .or_else(|| payload.get("generation_config"))
                        .and_then(|g| g.get("responseModalities").or_else(|| g.get("response_modalities")))
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .any(|m| m.as_str().map(|s| s.trim().eq_ignore_ascii_case("IMAGE")).unwrap_or(false))
                        })
                        .unwrap_or(false);

                    if gemini_requests_uri_delivery(&payload) {
                        caller_wants_official_uri_delivery = true;
                        caller_wants_inline_b64 = false;
                    } else if route_cfg.allow_text_modality_url && has_explicit_text_only_modality(&payload) {
                        caller_wants_inline_b64 = false;
                    } else if caller_sent_image_mod && !route_cfg.force_url {
                        caller_wants_inline_b64 = true;
                    }

                    if !route_cfg.keep_external_url {
                        normalize_standard_gemini_payload(
                            &mut payload,
                            state,
                            &model_hint,
                            caller_sent_image_mod,
                            supports_multi_k,
                            route_cfg.is_self_pool,
                            !is_gemini_standard,
                            accept_oai_aliases,
                        )
                        .await;
                    } else if is_banana_image_generation_model(&model_hint) {
                        if payload.get("generationConfig").is_none() {
                            payload["generationConfig"] = json!({});
                        }
                        if let Some(gobj) = payload["generationConfig"].as_object_mut() {
                            gobj.remove("response_modalities");
                        }
                        payload["generationConfig"]["responseModalities"] = json!(["TEXT"]);
                    }

                    forward_ct = "application/json".into();
                    forward_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
                } else if (is_chat_endpoint || is_responses_endpoint) && !is_gemini_standard && route_rule.compat.bridge_chat_to_images {
                    let wants_stream = payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
                    let (raw_prompt, raw_imgs, tool_opts) = if is_chat_endpoint {
                        let (p, imgs) = crate::relay::oai::extract_chat_prompt_and_images(
                            payload.get("messages").and_then(|v| v.as_array()),
                        );
                        (p, imgs, None)
                    } else {
                        crate::relay::oai::extract_responses_prompt_and_images(&payload)
                    };
                    if raw_prompt.is_empty() && raw_imgs.is_empty() {
                        return json_error(
                            StatusCode::BAD_REQUEST,
                            "prompt or reference image is required",
                            "invalid_request_error",
                        );
                    }
                    let mut opts_probe = payload.clone();
                    if let Some(obj) = opts_probe.as_object_mut() {
                        obj.insert("prompt".into(), Value::String(raw_prompt.clone()));
                        if let Some(tmap) = tool_opts.as_ref().and_then(|t| t.as_object()) {
                            for (k, v) in tmap {
                                if !obj.contains_key(k) && !v.is_null() {
                                    obj.insert(k.clone(), v.clone());
                                }
                            }
                        }
                    }
                    let req_tier = detect_requested_tier_with_compat(Some(&opts_probe), None, &model_hint, accept_oai_aliases);
                    let req_ratio = extract_aspect_ratio_hint_with_compat(Some(&opts_probe), None, accept_oai_aliases);
                    let mut all_refs = raw_imgs;
                    for extra_ref in collect_json_ref_candidates_with_compat(&opts_probe, accept_oai_aliases) {
                        if !all_refs.contains(&extra_ref) {
                            all_refs.push(extra_ref);
                        }
                    }
                    let mut youtube_refs = Vec::new();
                    let mut binary_ref_strs = Vec::new();
                    for r in &all_refs {
                        if is_youtube_url(r) {
                            youtube_refs.push(r.clone());
                        } else {
                            binary_ref_strs.push(r.clone());
                        }
                    }
                    let resolved: Vec<ResolvedMediaInput> = join_all(
                        binary_ref_strs
                            .iter()
                            .map(|r| resolve_input_media_bytes(r, state)),
                    )
                    .await
                    .into_iter()
                    .flatten()
                    .collect();

                    let req_n = opts_probe
                        .get("n")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
                        .unwrap_or(1) as usize;
                    let oai_thinking = build_thinking_config_from_json(&opts_probe);
                    let oai_tools = build_gemini_tools_from_json(&opts_probe);
                    let out_fmt = opts_probe
                        .get("output_format")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let out_comp = opts_probe.get("output_compression").and_then(|v| v.as_i64());
                    let bg_str = opts_probe
                        .get("background")
                        .or_else(|| opts_probe.pointer("/generationConfig/imageConfig/background"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let task_str = opts_probe
                        .get("task")
                        .or_else(|| opts_probe.pointer("/generationConfig/imageConfig/task"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let prompt_eff = if raw_prompt.is_empty() {
                        "edit image".to_string()
                    } else {
                        raw_prompt
                    };

                    let up_key = extract_bearer_or_key(&eff_auth, &eff_goog_key, &query_key);
                    let target_gem = resolve_target_gemini_model(&model_hint, route_cfg.is_self_pool, model_map.as_ref(), state);
                    let up_lbl = if route_cfg.is_self_pool { "自建号池" } else { "主线路" };
                    let allow_fanout = state.cfg.active_image_batch_fanout()
                        && state.cfg.resolve_route_rule(&route_cfg).compat.fanout_multi_n;
                    let (can_fb_chat, fb_grp_chat) = check_fallback_allowed(&model_hint, &route_cfg, false);
                    let mut pri_guard_chat: Option<crate::ops::circuit::PrimaryLeaseGuard> = None;
                    if !is_internal_fallback && pinned_op_sub_path.is_none() {
                        match state.ops.breakers.enter_primary(&route_cfg, &model_hint, can_fb_chat) {
                            crate::ops::circuit::PrimaryDispatchDecision::AllowPrimary(g) => {
                                pri_guard_chat = Some(g);
                            }
                            crate::ops::circuit::PrimaryDispatchDecision::SkipToFallback(skip_reason) => {
                                if let Some(fb_resp) = dispatch_fallback_chain(
                                    skip_reason.as_tag(),
                                    &model_hint,
                                    &fb_grp_chat,
                                    min_required_long_edge,
                                    headers.clone(),
                                    method.clone(),
                                    raw_bytes.clone(),
                                    route_cfg.clone(),
                                    false,
                                    true,
                                )
                                .await
                                {
                                    return fb_resp;
                                }
                            }
                        }
                    }
                    let bridge_out = run_gemini_images_bridge(
                        state,
                        site,
                        &upstream_origin,
                        &up_key,
                        &target_gem,
                        &model_hint,
                        &prompt_eff,
                        req_n,
                        req_tier,
                        &req_ratio,
                        &resolved,
                        &youtube_refs,
                        oai_thinking,
                        oai_tools,
                        &out_fmt,
                        out_comp,
                        &bg_str,
                        &task_str,
                        compute_hop_timeout_ms(can_fb_chat),
                        false,
                        &route_cfg.folder,
                        &public_origin,
                        &pol_grp,
                        &route_cfg.prefix,
                        up_lbl,
                        route_cfg.is_self_pool,
                        is_internal_fallback,
                        eff_size_detect,
                        eff_size_intercept,
                        allow_fanout,
                        &route_rule.failover,
                        relay_start_ms,
                    )
                    .await;
                    if let Some(pg) = pri_guard_chat.take() {
                        let ev_opt = if bridge_out.ok {
                            pg.record_success()
                        } else if !bridge_out.shrank
                            && route_cfg.should_trip_circuit(
                                &route_rule.failover,
                                bridge_out.status,
                                &bridge_out.error_detail,
                                &model_hint,
                            )
                        {
                            pg.record_failure(
                                route_cfg.effective_cb_threshold(),
                                route_cfg.effective_cb_cooldown_sec(),
                                bridge_out.status,
                                &bridge_out.error_detail,
                            )
                        } else {
                            pg.record_neutral()
                        };
                        if let Some(ev) = ev_opt {
                            state.ops.push_event(ev.kind, &ev.summary);
                        }
                    }
                    if bridge_out.ok {
                        if let Some(out_json) = bridge_out.out_json {
                            let resp_model = if model_hint.is_empty() {
                                target_gem.as_str()
                            } else {
                                model_hint.as_str()
                            };
                            if is_chat_endpoint {
                                return crate::relay::oai::format_bridged_images_as_chat(&out_json, resp_model, wants_stream);
                            }
                            return crate::relay::oai::format_bridged_images_as_responses(&out_json, resp_model, wants_stream);
                        }
                        if let Some(resp) = bridge_out.response {
                            return resp;
                        }
                    }
                    let step_explicit = !bridge_out.shrank
                        && bridge_out.status != 451
                        && !route_rule.failover.matches_abort_keyword(&bridge_out.error_detail)
                        && state
                            .ops
                            .effective_fallback_chain(&route_cfg)
                            .iter()
                            .any(|s| s.explicitly_matches_trigger(Some(bridge_out.status), &bridge_out.error_detail));
                    let can_retry_err = bridge_out.shrank
                        || is_upstream_schema_compat_error(bridge_out.status, &bridge_out.error_detail)
                        || route_rule
                            .failover
                            .should_retry_on_error(bridge_out.status, &bridge_out.error_detail, &model_hint)
                        || step_explicit;
                    if can_retry_err && !is_internal_fallback {
                        let allow_try_fb = route_cfg.has_failover_target();
                        if allow_try_fb {
                            let (can_fb, fb_grp) = check_fallback_allowed(&model_hint, &route_cfg, bridge_out.shrank);
                            let fb_reason = if !bridge_out.error_detail.is_empty() {
                                bridge_out.error_detail.clone()
                            } else if bridge_out.shrank {
                                "像素缩水拦截".into()
                            } else {
                                format!("HTTP {}", bridge_out.status)
                            };
                            if can_fb {
                                if let Some(fb_resp) = attempt_self_pool_fallback(
                                    &fb_reason,
                                    &model_hint,
                                    &fb_grp,
                                    min_required_long_edge,
                                    headers.clone(),
                                    method.clone(),
                                    raw_bytes.clone(),
                                    route_cfg.clone(),
                                    bridge_out.shrank,
                                )
                                .await
                                {
                                    return fb_resp;
                                }
                            }
                        }
                    }
                    if let Some(err_resp) = bridge_out.error_response {
                        return err_resp;
                    }
                    return json_error(
                        StatusCode::from_u16(bridge_out.status).unwrap_or(StatusCode::BAD_GATEWAY),
                        "Upstream image generation failed",
                        "api_error",
                    );
                } else {
                    if route_cfg.is_self_pool {
                        if let Some(m) = payload.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                            payload["model"] = Value::String(map_self_pool_model_name(&m, state));
                        }
                    }
                    forward_ct = "application/json".into();
                    forward_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
                }
            }
        } else if raw_ct.to_ascii_lowercase().contains("multipart/form-data") && is_images_endpoint && !is_gemini_standard {
            if let Ok(parts) = parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
                let mut tmp_fields = HashMap::new();
                for p in &parts {
                    if p.filename.is_none() && !p.name.is_empty() {
                        let val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                        if p.name == "response_format" {
                            if val.eq_ignore_ascii_case("b64_json") {
                                caller_wants_b64 = true;
                            } else if val.eq_ignore_ascii_case("url") && !route_cfg.force_base64 {
                                caller_wants_b64 = false;
                            }
                        }
                        tmp_fields.insert(p.name.clone(), val);
                    }
                }
                model_hint = extract_banana_model_hint(sub_path, None, Some(&tmp_fields));
                if !is_internal_fallback {
                    let guard = state.cfg.active_content_guard();
                    if guard.config.enabled {
                        let mp_prompt = tmp_fields.get("prompt").map(|s| s.as_str()).unwrap_or("");
                        let verdict = crate::moderation::evaluate_content_guard(
                            &guard,
                            &state.http,
                            mp_prompt,
                            crate::moderation::GuardScope::Image,
                            false,
                            false,
                        )
                        .await;
                        if !verdict.allowed {
                            state.ops.push_event_for_site(
                                site,
                                "content_blocked",
                                &format!(
                                    "前置内容拦截 [{}] `{}` ({}) | {}",
                                    site,
                                    if model_hint.is_empty() { &route_cfg.id } else { &model_hint },
                                    verdict.stage,
                                    verdict.reason
                                ),
                            );
                            return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                        }
                    }
                }
                let mut needs_rebuild = route_cfg.is_self_pool || !caller_wants_b64;
                let orig_has_fb_targets = !state.ops.route_fallback_targets(&route_cfg).is_empty();
                let has_explicit_grp = crate::relay::extract_request_group_tag(&headers, &state.cfg).is_some();
                if should_auto_switch_to_self_pool(
                    &model_hint,
                    &route_cfg,
                    sub_path,
                    site,
                    &headers,
                    state,
                    None,
                    Some(&tmp_fields),
                    &ctrl_snap,
                    is_internal_fallback,
                ) && switch_to_self_pool(&model_hint, &mut route_cfg, &mut upstream_origin, &mut model_map, false) {
                    needs_rebuild = true;
                }
                tracker.set_model(&model_hint);
                let (pol_grp, _) =
                    resolve_banana_policy_group(&headers, site, &route_cfg, sub_path, &model_hint, &state.cfg, &ctrl_snap);
                if orig_has_fb_targets || has_explicit_grp {
                    state.ops.note_seen_policy_entities(&pol_grp, &model_hint, has_explicit_grp);
                }
                let has_cfg_chain = !state.ops.configured_fallback_chain(&route_cfg).is_empty();
                let eff_size_intercept = route_cfg.size_intercept_enabled && has_cfg_chain && ctrl_snap.fallback_enabled;
                let eff_size_detect = ctrl_snap.size_detect_enabled || eff_size_intercept;

                let resolved_gem_tier = resolve_target_gemini_model(&model_hint, route_cfg.is_self_pool, model_map.as_ref(), state);
                let supports_multi_k = model_eligible_for_shrink_check(&model_hint, &resolved_gem_tier, &route_rule.failover);
                if supports_multi_k && (eff_size_detect || eff_size_intercept) {
                    requested_min_edge_for_detect =
                        detect_requested_min_pixels_with_compat(None, Some(&tmp_fields), &model_hint, accept_oai_aliases);
                    if eff_size_intercept {
                        min_required_long_edge = requested_min_edge_for_detect;
                    }
                }

                let mp_tier = detect_requested_tier_with_compat(None, Some(&tmp_fields), &model_hint, accept_oai_aliases);
                let mp_ratio = extract_aspect_ratio_hint_with_compat(None, Some(&tmp_fields), accept_oai_aliases);
                let mp_thinking = build_thinking_config_from_form(&tmp_fields);
                let mp_tools = build_gemini_tools_from_form(&tmp_fields);
                let of_mp = tmp_fields.get("output_format").cloned().unwrap_or_default();
                let comp_mp = tmp_fields.get("output_compression").and_then(|s| s.parse::<i64>().ok());
                if of_mp.trim().eq_ignore_ascii_case("gif") {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "output_format 'gif' is not supported by Gemini image models; use png, jpeg, webp, or svg",
                        "invalid_request_error",
                    );
                }
                let wants_mp_stream = tmp_fields
                    .get("stream")
                    .map(|s| s.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                let has_mp_mask = parts.iter().any(|p| p.name == "mask" && !p.bytes.is_empty());
                let n_mp_parsed = tmp_fields.get("n").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
                requested_n_cap = n_mp_parsed.clamp(1, state.cfg.active_max_image_batch_n());

                // Unified Native Gemini `/v1beta/models/{model}:generateContent` Bridge for Multipart `/v1/images/edits`
                // on BOTH Primary and Self-Pool (only mask / stream stay on `/v1/images/edits`).
                let need_mp_bridge = !has_mp_mask && !wants_mp_stream;

                if need_mp_bridge {
                    let mut mp_refs = Vec::new();
                    let mut mp_yt = Vec::new();
                    for p in &parts {
                        if let Some(fname) = &p.filename {
                            if p.name != "mask" {
                                let (mime, ext) = resolve_mime_and_ext(&p.content_type, fname, &p.bytes[..p.bytes.len().min(64)]);
                                mp_refs.push(ResolvedMediaInput {
                                    bytes: p.bytes.clone(),
                                    mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
                                    ext: if ext == "bin" { "png".into() } else { ext },
                                });
                            }
                        } else {
                            let k = p.name.trim_end_matches("[]").to_ascii_lowercase();
                            if matches!(
                                k.as_str(),
                                "image" | "image_url" | "file" | "file_url" | "video" | "video_url" | "youtube_url"
                            ) {
                                let uval = String::from_utf8_lossy(&p.bytes).trim().to_string();
                                if uval.is_empty() {
                                    continue;
                                }
                                if is_youtube_url(&uval) {
                                    mp_yt.push(uval);
                                } else if let Some(res) = resolve_input_media_bytes(&uval, state).await {
                                    mp_refs.push(res);
                                }
                            }
                        }
                    }

                    let prompt_mp = tmp_fields.get("prompt").cloned().unwrap_or_default();
                    let n_mp = tmp_fields.get("n").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
                    let bg_mp = tmp_fields.get("background").cloned().unwrap_or_default();
                    let task_mp = tmp_fields.get("task").cloned().unwrap_or_default();

                    let use_key = extract_bearer_or_key(&eff_auth, &eff_goog_key, &query_key);
                    let target_gem = resolve_target_gemini_model(&model_hint, route_cfg.is_self_pool, model_map.as_ref(), state);
                    let up_lbl = if route_cfg.is_self_pool { "自建号池" } else { "主线路" };
                    let allow_fanout = state.cfg.active_image_batch_fanout()
                        && state.cfg.resolve_route_rule(&route_cfg).compat.fanout_multi_n;
                    let (can_fb_mp, fb_grp_mp) = check_fallback_allowed(&model_hint, &route_cfg, false);
                    let mut pri_guard_mp: Option<crate::ops::circuit::PrimaryLeaseGuard> = None;
                    if !is_internal_fallback && pinned_op_sub_path.is_none() {
                        match state.ops.breakers.enter_primary(&route_cfg, &model_hint, can_fb_mp) {
                            crate::ops::circuit::PrimaryDispatchDecision::AllowPrimary(g) => {
                                pri_guard_mp = Some(g);
                            }
                            crate::ops::circuit::PrimaryDispatchDecision::SkipToFallback(skip_reason) => {
                                if let Some(fb_resp) = dispatch_fallback_chain(
                                    skip_reason.as_tag(),
                                    &model_hint,
                                    &fb_grp_mp,
                                    min_required_long_edge,
                                    headers.clone(),
                                    method.clone(),
                                    raw_bytes.clone(),
                                    route_cfg.clone(),
                                    false,
                                    true,
                                )
                                .await
                                {
                                    return fb_resp;
                                }
                            }
                        }
                    }
                    let mp_out = run_gemini_images_bridge(
                        state,
                        site,
                        &upstream_origin,
                        &use_key,
                        &target_gem,
                        &model_hint,
                        &prompt_mp,
                        n_mp,
                        mp_tier,
                        &mp_ratio,
                        &mp_refs,
                        &mp_yt,
                        mp_thinking,
                        mp_tools,
                        &of_mp,
                        comp_mp,
                        &bg_mp,
                        &task_mp,
                        compute_hop_timeout_ms(can_fb_mp),
                        caller_wants_b64,
                        &route_cfg.folder,
                        &public_origin,
                        &pol_grp,
                        &route_cfg.prefix,
                        up_lbl,
                        route_cfg.is_self_pool,
                        is_internal_fallback,
                        eff_size_detect,
                        eff_size_intercept,
                        allow_fanout,
                        &route_rule.failover,
                        relay_start_ms,
                    )
                    .await;
                    if let Some(pg) = pri_guard_mp.take() {
                        let ev_opt = if mp_out.ok {
                            pg.record_success()
                        } else if !mp_out.shrank
                            && route_cfg.should_trip_circuit(
                                &route_rule.failover,
                                mp_out.status,
                                &mp_out.error_detail,
                                &model_hint,
                            )
                        {
                            pg.record_failure(
                                route_cfg.effective_cb_threshold(),
                                route_cfg.effective_cb_cooldown_sec(),
                                mp_out.status,
                                &mp_out.error_detail,
                            )
                        } else {
                            pg.record_neutral()
                        };
                        if let Some(ev) = ev_opt {
                            state.ops.push_event(ev.kind, &ev.summary);
                        }
                    }
                    if mp_out.ok {
                        if let Some(resp) = mp_out.response {
                            return resp;
                        }
                    }
                    let step_explicit = !mp_out.shrank
                        && mp_out.status != 451
                        && !route_rule.failover.matches_abort_keyword(&mp_out.error_detail)
                        && state
                            .ops
                            .effective_fallback_chain(&route_cfg)
                            .iter()
                            .any(|s| s.explicitly_matches_trigger(Some(mp_out.status), &mp_out.error_detail));
                    let can_retry_err = mp_out.shrank
                        || is_upstream_schema_compat_error(mp_out.status, &mp_out.error_detail)
                        || route_rule
                            .failover
                            .should_retry_on_error(mp_out.status, &mp_out.error_detail, &model_hint)
                        || step_explicit;
                    if can_retry_err && !is_internal_fallback {
                        let allow_try_fb = route_cfg.has_failover_target();
                        if allow_try_fb {
                            let (can_fb, fb_grp) = check_fallback_allowed(&model_hint, &route_cfg, mp_out.shrank);
                            let fb_reason = if !mp_out.error_detail.is_empty() {
                                mp_out.error_detail.clone()
                            } else if mp_out.shrank {
                                "像素缩水拦截".into()
                            } else {
                                format!("HTTP {}", mp_out.status)
                            };
                            if can_fb {
                                if let Some(fb_resp) = attempt_self_pool_fallback(
                                    &fb_reason,
                                    &model_hint,
                                    &fb_grp,
                                    min_required_long_edge,
                                    headers.clone(),
                                    method.clone(),
                                    raw_bytes.clone(),
                                    route_cfg.clone(),
                                    mp_out.shrank,
                                )
                                .await
                                {
                                    return fb_resp;
                                }
                            }
                        }
                    }
                    if let Some(err_resp) = mp_out.error_response {
                        return err_resp;
                    }
                    return json_error(
                        StatusCode::from_u16(mp_out.status).unwrap_or(StatusCode::BAD_GATEWAY),
                        "Upstream multipart image edit failed",
                        "api_error",
                    );
                }

                if needs_rebuild {
                    let mut fields = Vec::new();
                    let mut files = Vec::new();
                    let mut form_obj = serde_json::Map::new();
                    for p in parts {
                        if let Some(fname) = p.filename {
                            let (mime, _) = resolve_mime_and_ext(&p.content_type, &fname, &p.bytes[..p.bytes.len().min(64)]);
                            let field_name = if route_cfg.is_self_pool
                                && (p.name.is_empty() || p.name == "image" || p.name == "image[]")
                            {
                                "image[]".to_string()
                            } else if p.name.is_empty() {
                                "image".to_string()
                            } else {
                                p.name
                            };
                            files.push((field_name, fname, mime, p.bytes));
                        } else {
                            let mut val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                            if p.name == "response_format" && route_cfg.is_self_pool {
                                continue;
                            }
                            if p.name == "model" {
                                val = normalize_banana_model_typo(&val);
                                if let Some(mapped) = model_map.as_ref().and_then(|mm| {
                                    mm.get(&val).or_else(|| {
                                        mm.iter()
                                            .find(|(k, _)| k.trim().eq_ignore_ascii_case(&val))
                                            .map(|(_, v)| v)
                                    })
                                }) {
                                    let m = mapped.trim();
                                    if !m.is_empty() {
                                        val = m.to_string();
                                    }
                                } else if route_cfg.is_self_pool {
                                    val = map_self_pool_model_name(&val, state);
                                } else if let Some(mapped) = state.cfg.oai_primary_model_map.get(&val.to_ascii_lowercase()) {
                                    val = mapped.clone();
                                }
                            }
                            if !val.is_empty() {
                                if route_cfg.is_self_pool {
                                    form_obj.insert(p.name, Value::String(val));
                                } else {
                                    fields.push((p.name, val));
                                }
                            }
                        }
                    }
                    if route_cfg.is_self_pool {
                        let mut form_val = Value::Object(form_obj);
                        normalize_self_pool_image_params(
                            &mut form_val,
                            !files.is_empty() || target_sub_path.contains("/images/edits"),
                            accept_oai_aliases,
                        );
                        if let Some(m) = form_val.as_object() {
                            for (k, v) in m {
                                if let Some(s) = v.as_str() {
                                    if !s.is_empty() {
                                        fields.push((k.clone(), s.to_string()));
                                    }
                                }
                            }
                        }
                    } else if !caller_wants_b64 && !fields.iter().any(|(k, _)| k == "response_format") {
                        fields.push(("response_format".into(), "url".into()));
                    }
                    let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                    forward_ct = mp_ct;
                    forward_body = mp_body;
                }
            }
        } else if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
            // Non-/images/ multipart endpoints (e.g. POST /v1/videos image-to-video): extract `model` zero-copy
            if let Ok(parts) = parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
                for p in &parts {
                    if p.filename.is_none() && p.name == "model" {
                        let m = String::from_utf8_lossy(&p.bytes).trim().to_string();
                        if !m.is_empty() {
                            model_hint = normalize_banana_model_typo(&m);
                            tracker.set_model(&model_hint);
                        }
                        break;
                    }
                }
            }
        }
    }

    if upstream_origin.trim().is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Upstream origin is not configured for this route",
            "invalid_request_error",
        );
    }

    let (can_attempt_fallback, fb_group_key) = check_fallback_allowed(&model_hint, &route_cfg, false);
    let (can_shrink_fallback, _) = check_fallback_allowed(&model_hint, &route_cfg, true);
    let mut pri_guard_direct: Option<crate::ops::circuit::PrimaryLeaseGuard> = None;
    if !is_internal_fallback && pinned_op_sub_path.is_none() {
        match state.ops.breakers.enter_primary(&route_cfg, &model_hint, can_attempt_fallback) {
            crate::ops::circuit::PrimaryDispatchDecision::AllowPrimary(g) => {
                pri_guard_direct = Some(g);
            }
            crate::ops::circuit::PrimaryDispatchDecision::SkipToFallback(skip_reason) => {
                if let Some(fb_resp) = dispatch_fallback_chain(
                    skip_reason.as_tag(),
                    &model_hint,
                    &fb_group_key,
                    min_required_long_edge,
                    headers.clone(),
                    method.clone(),
                    raw_bytes.clone(),
                    route_cfg.clone(),
                    false,
                    true,
                )
                .await
                {
                    return fb_resp;
                }
            }
        }
    }
    let timeout_ms = compute_hop_timeout_ms(can_attempt_fallback);

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::POST);
    let upstream_url = format!("{}{}{}", upstream_origin, target_sub_path, eff_query);
    let accept_hdr = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let build_upstream_req = |force_fresh: bool| {
        let client: &reqwest::Client = if force_fresh {
            crate::relay::fresh_relay_http_client()
        } else {
            &state.http
        };
        let mut rb = client
            .request(req_method.clone(), &upstream_url)
            .timeout(Duration::from_millis(timeout_ms))
            .header("Accept", &accept_hdr);
        if force_fresh {
            rb = rb.header("Connection", "close");
        }
        if !eff_auth.is_empty() {
            rb = rb.header("Authorization", &eff_auth);
        } else if route_cfg.is_self_pool && (!eff_goog_key.is_empty() || !query_key.is_empty()) {
            let k = if !eff_goog_key.is_empty() { &eff_goog_key } else { &query_key };
            rb = rb.header("Authorization", format!("Bearer {}", k));
        }
        if !eff_goog_key.is_empty() {
            rb = rb.header("x-goog-api-key", &eff_goog_key);
        }
        if !forward_ct.is_empty() {
            rb = rb.header("Content-Type", &forward_ct);
        }
        if method != Method::GET && method != Method::HEAD {
            rb = rb.body(forward_body.clone());
        }
        rb
    };

    let up_guard = state
        .ops
        .begin_upstream_attempt(&upstream_origin, &route_cfg.prefix, is_internal_fallback);
    let send_started = std::time::Instant::now();
    let initial_send = build_upstream_req(false).send().await;
    let upstream_send_res = match initial_send {
        Ok(r) => Ok(r),
        Err(first_err)
            if send_started.elapsed() < Duration::from_millis(2500) && !is_reqwest_timeout(&first_err) =>
        {
            match build_upstream_req(true).send().await {
                Ok(r) => Ok(r),
                Err(e2) if e2.is_connect() && send_started.elapsed() < Duration::from_millis(2000) => {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    build_upstream_req(true).send().await
                }
                Err(e2) => Err(e2),
            }
        }
        Err(e) => Err(e),
    };

    let upstream_resp = match upstream_send_res {
        Ok(r) => r,
        Err(net_err) => {
            let (out_st, pub_msg) = crate::relay::classify_reqwest_transport_error(&net_err);
            let is_to = out_st == StatusCode::GATEWAY_TIMEOUT;
            let net_reason = crate::ops::format_reqwest_error_reason(
                &net_err,
                &state.cfg.scrubber,
                Some(&upstream_origin),
            );
            up_guard.finish(out_st.as_u16(), is_to, &net_reason);
            if let Some(pg) = pri_guard_direct.take() {
                let ev_opt = if route_cfg.should_trip_circuit(&route_rule.failover, out_st.as_u16(), &net_reason, &model_hint) {
                    pg.record_failure(
                        route_cfg.effective_cb_threshold(),
                        route_cfg.effective_cb_cooldown_sec(),
                        out_st.as_u16(),
                        &net_reason,
                    )
                } else {
                    pg.record_neutral()
                };
                if let Some(ev) = ev_opt {
                    state.ops.push_event(ev.kind, &ev.summary);
                }
            }
            if can_attempt_fallback {
                if let Some(fb_resp) = attempt_self_pool_fallback(
                    &net_reason,
                    &model_hint,
                    &fb_group_key,
                    min_required_long_edge,
                    headers.clone(),
                    method.clone(),
                    raw_bytes.clone(),
                    route_cfg.clone(),
                    false,
                )
                .await
                {
                    return fb_resp;
                }
            }
            if is_gemini_wire_endpoint {
                return (
                    out_st,
                    Json(json!({
                        "error": {
                            "code": out_st.as_u16(),
                            "message": pub_msg,
                            "status": if is_to { "DEADLINE_EXCEEDED" } else { "UNAVAILABLE" },
                        }
                    })),
                )
                    .into_response();
            }
            return json_error(out_st, pub_msg, "api_error");
        }
    };

    let up_status_u16 = upstream_resp.status().as_u16();
    let up_status = StatusCode::from_u16(up_status_u16).unwrap_or(StatusCode::BAD_GATEWAY);

    if up_status_u16 == 451 {
        up_guard.finish(451, false, "");
        if let Some(pg) = pri_guard_direct.take() {
            if let Some(ev) = pg.record_neutral() {
                state.ops.push_event(ev.kind, &ev.summary);
            }
        }
        let gcfg = &state.cfg.active_content_guard().config;
        return crate::moderation::build_upstream_safety_response(is_gemini_wire_endpoint, gcfg);
    }

    let up_ct = upstream_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();

    if !up_status.is_success() {
        let err_body_txt = upstream_resp.text().await.unwrap_or_default();
        if matches!(up_status_u16, 400 | 403 | 422 | 500 | 502 | 503) && is_upstream_safety_block(&err_body_txt) {
            up_guard.finish(451, false, "");
            if let Some(pg) = pri_guard_direct.take() {
                if let Some(ev) = pg.record_neutral() {
                    state.ops.push_event(ev.kind, &ev.summary);
                }
            }
            let gcfg = &state.cfg.active_content_guard().config;
            return crate::moderation::build_upstream_safety_response(is_gemini_wire_endpoint, gcfg);
        }
        let up_err_summary = crate::ops::format_upstream_error_reason(
            up_status_u16,
            &err_body_txt,
            &state.cfg.scrubber,
            Some(&upstream_origin),
        );
        up_guard.finish(up_status_u16, up_status_u16 == 504, &up_err_summary);
        let ops_fault = crate::config::detect_upstream_ops_fault(up_status_u16, &err_body_txt);
        if let Some(pg) = pri_guard_direct.take() {
            let ev_opt = if ops_fault.is_some()
                || route_cfg.should_trip_circuit(&route_rule.failover, up_status_u16, &err_body_txt, &model_hint)
            {
                pg.record_failure(
                    route_cfg.effective_cb_threshold(),
                    route_cfg.effective_cb_cooldown_sec(),
                    up_status_u16,
                    &up_err_summary,
                )
            } else {
                pg.record_neutral()
            };
            if let Some(ev) = ev_opt {
                state.ops.push_event(ev.kind, &ev.summary);
            }
        }
        if let Some(fault) = ops_fault {
            state.ops.spawn_upstream_ops_fault_alert(
                site,
                &route_cfg.label,
                &model_hint,
                up_status_u16,
                fault,
                &err_body_txt,
            );
        }
        let step_explicit = up_status_u16 != 451
            && !route_rule.failover.matches_abort_keyword(&err_body_txt)
            && state
                .ops
                .effective_fallback_chain(&route_cfg)
                .iter()
                .any(|s| s.explicitly_matches_trigger(Some(up_status_u16), &up_err_summary));
        if can_attempt_fallback
            && (ops_fault.is_some()
                || is_upstream_schema_compat_error(up_status_u16, &err_body_txt)
                || route_rule
                    .failover
                    .should_retry_on_error(up_status_u16, &err_body_txt, &model_hint)
                || step_explicit)
        {
            if let Some(fb_resp) = attempt_self_pool_fallback(
                &up_err_summary,
                &model_hint,
                &fb_group_key,
                min_required_long_edge,
                headers.clone(),
                method.clone(),
                raw_bytes.clone(),
                route_cfg.clone(),
                false,
            )
            .await
            {
                return fb_resp;
            }
        }
        if ops_fault.is_some() {
            if is_gemini_wire_endpoint {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": {
                            "code": 503,
                            "message": "Upstream service temporarily busy, please retry shortly",
                            "status": "UNAVAILABLE",
                        }
                    })),
                )
                    .into_response();
            }
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Upstream service temporarily busy, please retry shortly",
                "server_error",
            );
        }
        let scrubbed = state.cfg.scrub_text(&err_body_txt, Some(&upstream_origin));
        return crate::relay::finalize_response(
            Response::builder()
                .status(up_status)
                .header(header::CONTENT_TYPE, up_ct),
            Body::from(scrubbed),
        );
    }
    up_guard.finish(up_status_u16, false, "");

    // SSE Streaming (:streamGenerateContent or Chat SSE)
    if up_ct.to_ascii_lowercase().contains("event-stream") {
        if let Some(pg) = pri_guard_direct.take() {
            if let Some(ev) = pg.record_success() {
                state.ops.push_event(ev.kind, &ev.summary);
            }
        }
        if is_gemini_endpoint && up_status.is_success() {
            let st_cl = state.clone();
            let fld_cl = route_cfg.folder.clone();
            let pub_cl = public_origin.clone();
            let up_orig_cl = upstream_origin.clone();
            let keep_ext = route_cfg.keep_external_url;
            let inline_b64 = caller_wants_inline_b64;
            let official_uri = caller_wants_official_uri_delivery;

            let byte_stream = upstream_resp.bytes_stream();
            let transformed = futures_util::stream::unfold(
                (byte_stream, String::new(), st_cl, fld_cl, pub_cl, up_orig_cl),
                move |(mut s, mut buf, st_s, fld_s, pub_s, orig_s)| async move {
                    loop {
                        if let Some(split_idx) = buf.find("\n\n") {
                            let block = buf[..split_idx].to_string();
                            buf = buf[split_idx + 2..].to_string();
                            let rewritten =
                                rewrite_sse_block(&block, inline_b64, official_uri, keep_ext, &fld_s, &pub_s, &orig_s, &st_s).await;
                            return Some((Ok::<Bytes, std::io::Error>(Bytes::from(rewritten)), (s, buf, st_s, fld_s, pub_s, orig_s)));
                        }
                        match s.next().await {
                            Some(Ok(chunk)) => {
                                buf.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
                            }
                            Some(Err(_)) | None => {
                                if !buf.trim().is_empty() {
                                    let rest = std::mem::take(&mut buf);
                                    let rewritten =
                                        rewrite_sse_block(&rest, inline_b64, official_uri, keep_ext, &fld_s, &pub_s, &orig_s, &st_s).await;
                                    return Some((Ok(Bytes::from(rewritten)), (s, buf, st_s, fld_s, pub_s, orig_s)));
                                }
                                return None;
                            }
                        }
                    }
                },
            );

            return crate::relay::finalize_response(
                Response::builder()
                    .status(up_status)
                    .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-cache"),
                Body::from_stream(transformed),
            );
        }

        return crate::relay::finalize_response(
            Response::builder()
                .status(up_status)
                .header(header::CONTENT_TYPE, up_ct)
                .header(header::CACHE_CONTROL, "no-cache"),
            Body::from_stream(upstream_resp.bytes_stream()),
        );
    }

    if up_ct.to_ascii_lowercase().contains("json") {
        let mut raw_text = match upstream_resp.text().await {
            Ok(t) => t,
            Err(read_err) => {
                let read_reason = crate::ops::format_reqwest_error_reason(
                    &read_err,
                    &state.cfg.scrubber,
                    Some(&upstream_origin),
                );
                if let Some(pg) = pri_guard_direct.take() {
                    let ev_opt = if route_cfg.should_trip_circuit(&route_rule.failover, 502, &read_reason, &model_hint) {
                        pg.record_failure(
                            route_cfg.effective_cb_threshold(),
                            route_cfg.effective_cb_cooldown_sec(),
                            502,
                            &read_reason,
                        )
                    } else {
                        pg.record_neutral()
                    };
                    if let Some(ev) = ev_opt {
                        state.ops.push_event(ev.kind, &ev.summary);
                    }
                }
                if can_attempt_fallback {
                    if let Some(fb_resp) = attempt_self_pool_fallback(
                        &read_reason,
                        &model_hint,
                        &fb_group_key,
                        min_required_long_edge,
                        headers.clone(),
                        method.clone(),
                        raw_bytes.clone(),
                        route_cfg.clone(),
                        false,
                    )
                    .await
                    {
                        return fb_resp;
                    }
                }
                return json_error(StatusCode::BAD_GATEWAY, "Upstream body stream interrupted", "api_error");
            }
        };

        if up_status.is_success() {
            let (restored_raw, parsed_opt) = crate::relay::parse_json_str_nonblocking(raw_text).await;
            raw_text = restored_raw;
            if let Some(mut parsed) = parsed_opt {
                if let Some((emb_st, emb_msg)) = extract_embedded_upstream_error(&parsed) {
                    if emb_st == 451 || is_upstream_safety_block(&emb_msg) {
                        if let Some(pg) = pri_guard_direct.take() {
                            if let Some(ev) = pg.record_neutral() {
                                state.ops.push_event(ev.kind, &ev.summary);
                            }
                        }
                        let gcfg = &state.cfg.active_content_guard().config;
                        return crate::moderation::build_upstream_safety_response(is_gemini_wire_endpoint, gcfg);
                    }
                    let ops_fault = crate::config::detect_upstream_ops_fault(emb_st, &emb_msg);
                    if let Some(pg) = pri_guard_direct.take() {
                        let ev_opt = if ops_fault.is_some()
                            || route_cfg.should_trip_circuit(&route_rule.failover, emb_st, &emb_msg, &model_hint)
                        {
                            pg.record_failure(
                                route_cfg.effective_cb_threshold(),
                                route_cfg.effective_cb_cooldown_sec(),
                                emb_st,
                                &emb_msg,
                            )
                        } else {
                            pg.record_neutral()
                        };
                        if let Some(ev) = ev_opt {
                            state.ops.push_event(ev.kind, &ev.summary);
                        }
                    }
                    if let Some(fault) = ops_fault {
                        state.ops.spawn_upstream_ops_fault_alert(
                            site,
                            &route_cfg.label,
                            &model_hint,
                            emb_st,
                            fault,
                            &emb_msg,
                        );
                    }
                    if can_attempt_fallback
                        && (ops_fault.is_some()
                            || route_rule
                                .failover
                                .should_retry_on_error(emb_st, &emb_msg, &model_hint))
                    {
                        let emb_reason = crate::ops::format_upstream_error_reason(
                            emb_st,
                            &emb_msg,
                            &state.cfg.scrubber,
                            Some(&upstream_origin),
                        );
                        if let Some(fb_resp) = attempt_self_pool_fallback(
                            &emb_reason,
                            &model_hint,
                            &fb_group_key,
                            min_required_long_edge,
                            headers.clone(),
                            method.clone(),
                            raw_bytes.clone(),
                            route_cfg.clone(),
                            false,
                        )
                        .await
                        {
                            return fb_resp;
                        }
                    }
                    if ops_fault.is_some() {
                        return json_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Upstream service temporarily busy, please retry shortly",
                            "server_error",
                        );
                    }
                    let scrubbed = state.cfg.scrub_text(&emb_msg, Some(&upstream_origin));
                    return json_error(
                        StatusCode::from_u16(emb_st).unwrap_or(StatusCode::BAD_GATEWAY),
                        &scrubbed,
                        "api_error",
                    );
                }

                if let Some(pg) = pri_guard_direct.take() {
                    if let Some(ev) = pg.record_success() {
                        state.ops.push_event(ev.kind, &ev.summary);
                    }
                }

                let check_min_edge = min_required_long_edge.max(requested_min_edge_for_detect);

                // A. OpenAI /v1/images/* JSON response
                if is_images_endpoint && parsed.get("data").and_then(|v| v.as_array()).is_some() {
                    let hint_fmt = parsed
                        .get("output_format")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let hint_mime = match hint_fmt.as_str() {
                        "jpeg" | "jpg" => "image/jpeg",
                        "webp" => "image/webp",
                        "svg" => "image/svg+xml",
                        _ => "",
                    };
                    let mut measured_dims: Option<ImageDimensions> = None;

                    if let Some(arr) = parsed.get_mut("data").and_then(|v| v.as_array_mut()) {
                        cap_tail_vec(arr, requested_n_cap);
                        for item in arr.iter_mut() {
                            let Some(obj) = item.as_object_mut() else {
                                continue;
                            };
                            if !caller_wants_b64 {
                                if let Some(b64_str) = obj.remove("b64_json").and_then(|v| v.as_str().map(|s| s.to_string())) {
                                    if let Ok(img_bytes) = decode_base64_flexible(&b64_str) {
                                        if measured_dims.is_none() && check_min_edge > 0 {
                                            measured_dims = extract_image_dimensions(&img_bytes);
                                        }
                                        let item_mime = obj
                                            .get("mime_type")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or(hint_mime)
                                            .to_string();
                                        if let Ok(r2u) = state
                                            .storage
                                            .store_generated_image(Bytes::from(img_bytes), &item_mime, &route_cfg.folder, &public_origin)
                                            .await
                                        {
                                            obj.insert("url".into(), Value::String(r2u));
                                        }
                                    }
                                } else if let Some(u) = obj.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                                    if u.starts_with("data:image/") {
                                        if let Some(comma) = u.find(',') {
                                            let meta_mime = u[5..comma].split(';').next().unwrap_or(hint_mime);
                                            if let Ok(img_bytes) = decode_base64_flexible(&u[comma + 1..]) {
                                                if measured_dims.is_none() && check_min_edge > 0 {
                                                    measured_dims = extract_image_dimensions(&img_bytes);
                                                }
                                                if let Ok(r2u) = state
                                                    .storage
                                                    .store_generated_image(
                                                        Bytes::from(img_bytes),
                                                        meta_mime,
                                                        &route_cfg.folder,
                                                        &public_origin,
                                                    )
                                                    .await
                                                {
                                                    obj.insert("url".into(), Value::String(r2u));
                                                }
                                            }
                                        }
                                    } else {
                                        let active_pub_media = state.cfg.active_public_media_origin();
                                        let active_pub_img = state.cfg.active_public_image_origin();
                                        if (u.starts_with("http://") || u.starts_with("https://"))
                                            && (active_pub_media.is_empty() || !u.starts_with(&active_pub_media))
                                            && (active_pub_img.is_empty() || !u.starts_with(&active_pub_img))
                                        {
                                            if let Some((img_bytes, ct)) = safe_fetch_external_bytes(&state.http, &u).await {
                                                if measured_dims.is_none() && check_min_edge > 0 {
                                                    measured_dims = extract_image_dimensions(&img_bytes);
                                                }
                                                let use_mime = if ct.is_empty() { hint_mime } else { &ct };
                                                if let Ok(r2u) = state
                                                    .storage
                                                    .store_generated_image(img_bytes, use_mime, &route_cfg.folder, &public_origin)
                                                    .await
                                                {
                                                    obj.insert("url".into(), Value::String(r2u));
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if !obj.contains_key("b64_json") {
                                if let Some(u) = obj.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                                    if u.starts_with("data:image/") {
                                        if let Some(comma) = u.find(',') {
                                            let b64_slice = &u[comma + 1..];
                                            if measured_dims.is_none() && check_min_edge > 0 {
                                                let sample_len = (b64_slice.len().min(65536)) & !3;
                                                if sample_len >= 64 {
                                                    if let Ok(head_bytes) = decode_base64_flexible(&b64_slice[..sample_len]) {
                                                        measured_dims = extract_image_dimensions(&head_bytes);
                                                    }
                                                }
                                            }
                                            obj.insert("b64_json".into(), Value::String(b64_slice.to_string()));
                                            obj.remove("url");
                                        }
                                    } else if u.starts_with("http://") || u.starts_with("https://") {
                                        if let Some((img_bytes, _)) = safe_fetch_external_bytes(&state.http, &u).await {
                                            if measured_dims.is_none() {
                                                measured_dims = extract_image_dimensions(&img_bytes);
                                            }
                                            obj.insert("b64_json".into(), Value::String(encode_base64(&img_bytes)));
                                            obj.remove("url");
                                        }
                                    }
                                }
                            } else if measured_dims.is_none() && check_min_edge > 0 {
                                if let Some(b64_str) = obj.get("b64_json").and_then(|v| v.as_str()) {
                                    let sample_len = (b64_str.len().min(65536)) & !3;
                                    if sample_len >= 64 {
                                        if let Ok(head_bytes) = decode_base64_flexible(&b64_str[..sample_len]) {
                                            measured_dims = extract_image_dimensions(&head_bytes);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let up_lbl = if route_cfg.is_self_pool { "自建号池" } else { "主线路" };
                    if evaluate_and_record_shrink(
                        &state.ops,
                        measured_dims,
                        check_min_edge,
                        is_internal_fallback,
                        site,
                        &fb_group_key,
                        &model_hint,
                        up_lbl,
                        min_required_long_edge > 0,
                    )
                    .is_some()
                    {
                        if min_required_long_edge > 0 && can_shrink_fallback {
                            if let Some(fb_resp) = attempt_self_pool_fallback(
                                "像素缩水拦截",
                                &model_hint,
                                &fb_group_key,
                                min_required_long_edge,
                                headers.clone(),
                                method.clone(),
                                raw_bytes.clone(),
                                route_cfg.clone(),
                                true,
                            )
                            .await
                            {
                                return fb_resp;
                            }
                        }
                    }

                    if !is_internal_fallback {
                        let dur = (now_unix_ms() - relay_start_ms).max(0) as u64;
                        state.ops.record_primary_ok(site, dur, 0);
                    }
                    let allow_usage_backfill = should_backfill_image_usage(&headers, &state.cfg);
                    ensure_openai_images_usage(&mut parsed, "", 0, allow_usage_backfill);
                    return (up_status, Json(parsed)).into_response();
                }

                if is_gemini_endpoint && extract_gemini_prompt_feedback_block_reason(&parsed).is_some() {
                    let gcfg = &state.cfg.active_content_guard().config;
                    return crate::moderation::build_upstream_safety_response(true, gcfg);
                }

                // B. Gemini :generateContent JSON response
                if is_gemini_endpoint && parsed.get("candidates").is_some() {
                    let (measured_dims, url_rep, is_safety) = rewrite_gemini_response_json(
                        &mut parsed,
                        caller_wants_inline_b64,
                        caller_wants_official_uri_delivery,
                        route_cfg.keep_external_url,
                        &route_cfg.folder,
                        &public_origin,
                        state,
                    )
                    .await;

                    if measured_dims.is_none()
                        && (is_safety || (route_rule.compat.bridge_chat_to_images && is_gemini_text_only_safety_refusal(&parsed)))
                    {
                        let gcfg = &state.cfg.active_content_guard().config;
                        return crate::moderation::build_upstream_safety_response(true, gcfg);
                    }

                    let up_lbl = if route_cfg.is_self_pool { "自建号池" } else { "主线路" };
                    if evaluate_and_record_shrink(
                        &state.ops,
                        measured_dims,
                        check_min_edge,
                        is_internal_fallback,
                        site,
                        &fb_group_key,
                        &model_hint,
                        up_lbl,
                        min_required_long_edge > 0,
                    )
                    .is_some()
                    {
                        if min_required_long_edge > 0 && can_shrink_fallback {
                            if let Some(fb_resp) = attempt_self_pool_fallback(
                                "像素缩水拦截",
                                &model_hint,
                                &fb_group_key,
                                min_required_long_edge,
                                headers.clone(),
                                method.clone(),
                                raw_bytes.clone(),
                                route_cfg.clone(),
                                true,
                            )
                            .await
                            {
                                return fb_resp;
                            }
                        }
                    }

                    if !model_hint.is_empty() {
                        if let Some(mv) = parsed.get("modelVersion").and_then(|v| v.as_str()) {
                            let target_model =
                                resolve_target_gemini_model(&model_hint, route_cfg.is_self_pool, model_map.as_ref(), state);
                            if !target_model.eq_ignore_ascii_case(&model_hint)
                                && mv.trim().eq_ignore_ascii_case(&target_model)
                            {
                                parsed["modelVersion"] = Value::String(model_hint.clone());
                            }
                        }
                    }

                    if !is_internal_fallback && !is_safety {
                        let dur = (now_unix_ms() - relay_start_ms).max(0) as u64;
                        state.ops.record_primary_ok(site, dur, url_rep);
                    }
                    return (up_status, Json(parsed)).into_response();
                }

                // C. Chat Completions JSON response
                if is_chat_endpoint && parsed.get("choices").and_then(|v| v.as_array()).is_some() {
                    if let Some(choices) = parsed.get_mut("choices").and_then(|v| v.as_array_mut()) {
                        static CHAT_DATA_RE: OnceLock<Regex> = OnceLock::new();
                        let re = CHAT_DATA_RE
                            .get_or_init(|| Regex::new(r"(?i)data:(image/[a-z0-9.+-]+);base64,([A-Za-z0-9+/=\s]{256,})").unwrap());
                        for choice in choices {
                            if let Some(content) = choice
                                .pointer("/message/content")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                            {
                                let mut updated = content.clone();
                                for cap in re.captures_iter(&content) {
                                    let full = cap.get(0).map(|m| m.as_str()).unwrap_or("");
                                    let mime = cap.get(1).map(|m| m.as_str()).unwrap_or("image/png");
                                    let b64 = cap.get(2).map(|m| m.as_str()).unwrap_or("");
                                    if let Ok(decoded) = decode_base64_flexible(b64) {
                                        if let Ok(r2u) = state
                                            .storage
                                            .store_generated_image(Bytes::from(decoded), mime, &route_cfg.folder, &public_origin)
                                            .await
                                        {
                                            updated = updated.replacen(full, &r2u, 1);
                                        }
                                    }
                                }
                                if !route_cfg.keep_external_url {
                                    updated = rehost_markdown_image_urls_in_text(
                                        &updated,
                                        &route_cfg.folder,
                                        &public_origin,
                                        state,
                                    )
                                    .await;
                                }
                                choice["message"]["content"] = Value::String(updated);
                            }
                        }
                    }
                    return (up_status, Json(parsed)).into_response();
                }

                // D. Video / Veo Long-Running Operations JSON response (sticky pool binding + 24h R2 / local solidification & leak scrubbing)
                if is_video_or_op_endpoint {
                    if method == Method::POST {
                        let raw_op_or_vid = parsed
                            .get("name")
                            .or_else(|| parsed.get("id"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                        if let Some(raw_id) = raw_op_or_vid {
                            let is_op = parsed.get("name").is_some() || sub_low.ends_with(":predictlongrunning");
                            let now_sec = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let win_pool = active_pool_cell.lock().clone();
                            let auth_hash = crate::tasks::TaskStore::hash_auth(if caller_orig_key.is_empty() {
                                &auth
                            } else {
                                &caller_orig_key
                            });
                            let _ = state
                                .tasks
                                .put_video_binding(&crate::tasks::VideoTaskBinding {
                                    route_prefix: route_cfg.prefix.clone(),
                                    raw_id: raw_id.clone(),
                                    upstream_op_name: if is_op { raw_id } else { String::new() },
                                    upstream_origin: upstream_origin.trim().trim_end_matches('/').to_string(),
                                    pool_id: win_pool,
                                    use_fallback_key: false,
                                    self_pool_semantics: route_cfg.is_self_pool,
                                    model: model_hint.clone(),
                                    auth_hash,
                                    created_at: now_sec,
                                })
                                .await;
                        }
                    }
                    let bound_pool_for_files = active_pool_cell.lock().clone();
                    let _ = crate::relay::video_adapter::extract_and_solidify_gemini_operation_videos(
                        &mut parsed,
                        state,
                        &route_rule,
                        &route_cfg,
                        &upstream_origin,
                        &eff_auth,
                        &eff_goog_key,
                        &bound_pool_for_files,
                        false,
                        &public_origin,
                    )
                    .await;
                    return (up_status, Json(parsed)).into_response();
                }
                // E. Google Interactions API (`/v1beta/interactions*`, `/v1/interactions*`) sticky pool binding
                if is_interactions_endpoint && method == Method::POST {
                    if let Some(int_id) = parsed
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                    {
                        let now_sec = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let win_pool = active_pool_cell.lock().clone();
                        let auth_hash = crate::tasks::TaskStore::hash_auth(if caller_orig_key.is_empty() {
                            &auth
                        } else {
                            &caller_orig_key
                        });
                        let _ = state
                            .tasks
                            .put_video_binding(&crate::tasks::VideoTaskBinding {
                                route_prefix: route_cfg.prefix.clone(),
                                raw_id: int_id,
                                upstream_op_name: String::new(),
                                upstream_origin: upstream_origin.trim().trim_end_matches('/').to_string(),
                                pool_id: win_pool,
                                use_fallback_key: false,
                                self_pool_semantics: route_cfg.is_self_pool,
                                model: model_hint.clone(),
                                auth_hash,
                                created_at: now_sec,
                            })
                            .await;
                    }
                }
            }
        }

        if let Some(pg) = pri_guard_direct.take() {
            let ev_opt = if up_status.is_success() { pg.record_success() } else { pg.record_neutral() };
            if let Some(ev) = ev_opt {
                state.ops.push_event(ev.kind, &ev.summary);
            }
        }

        let scrubbed = state.cfg.scrub_text(&raw_text, Some(&upstream_origin));
        return crate::relay::finalize_response(
            Response::builder()
                .status(up_status)
                .header(header::CONTENT_TYPE, up_ct),
            Body::from(scrubbed),
        );
    }

    if let Some(pg) = pri_guard_direct.take() {
        let ev_opt = if up_status.is_success() { pg.record_success() } else { pg.record_neutral() };
        if let Some(ev) = ev_opt {
            state.ops.push_event(ev.kind, &ev.summary);
        }
    }

    crate::relay::finalize_response(
        Response::builder()
            .status(up_status)
            .header(header::CONTENT_TYPE, up_ct),
        Body::from_stream(upstream_resp.bytes_stream()),
    )
}

async fn rewrite_sse_block(
    block: &str,
    caller_wants_inline_b64: bool,
    official_uri_delivery: bool,
    keep_external_url: bool,
    folder_prefix: &str,
    public_origin: &str,
    upstream_origin: &str,
    state: &GatewayState,
) -> String {
    if block.trim().is_empty() {
        return "\n\n".into();
    }
    let mut out_lines = Vec::new();
    for line in block.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            let json_str = rest.trim();
            if json_str.is_empty() || json_str == "[DONE]" {
                out_lines.push(state.cfg.scrub_text(line, Some(upstream_origin)));
                continue;
            }
            if let Ok(mut parsed) = serde_json::from_str::<Value>(json_str) {
                if parsed.pointer("/error/code").and_then(|v| v.as_i64()) == Some(451) {
                    let gcfg = &state.cfg.active_content_guard().config;
                    parsed["error"]["code"] = json!(gcfg.effective_safety_status_u16());
                    parsed["error"]["message"] = json!(gcfg.effective_safety_message());
                    out_lines.push(format!("data: {}", parsed));
                    continue;
                }
                rewrite_gemini_response_json(
                    &mut parsed,
                    caller_wants_inline_b64,
                    official_uri_delivery,
                    keep_external_url,
                    folder_prefix,
                    public_origin,
                    state,
                )
                .await;
                out_lines.push(format!("data: {}", parsed));
            } else {
                out_lines.push(state.cfg.scrub_text(line, Some(upstream_origin)));
            }
        } else {
            out_lines.push(state.cfg.scrub_text(line, Some(upstream_origin)));
        }
    }
    format!("{}\n\n", out_lines.join("\n"))
}

fn normalize_response_modalities_in_gen_cfg(gen_cfg: &mut Value) {
    let Some(gobj) = gen_cfg.as_object_mut() else {
        return;
    };
    let raw_val = gobj
        .remove("responseModalities")
        .or_else(|| gobj.remove("response_modalities"));
    gobj.remove("response_modalities");
    let Some(Value::Array(arr)) = raw_val else {
        if let Some(other) = raw_val {
            gobj.insert("responseModalities".into(), other);
        }
        return;
    };
    let mut normalized: Vec<Value> = Vec::with_capacity(arr.len());
    let mut seen: Vec<String> = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(s) = item.as_str() {
            let up = s.trim().to_ascii_uppercase();
            if !up.is_empty() && !seen.contains(&up) {
                seen.push(up.clone());
                normalized.push(Value::String(up));
            }
        }
    }
    if !normalized.is_empty() {
        gobj.insert("responseModalities".into(), Value::Array(normalized));
    }
}

#[allow(clippy::too_many_arguments)]
async fn normalize_standard_gemini_payload(
    payload: &mut Value,
    state: &GatewayState,
    model_hint: &str,
    caller_sent_image_mod: bool,
    supports_multi_k: bool,
    is_self_pool: bool,
    auto_inject_image_modality: bool,
    accept_oai_aliases: bool,
) {
    // 0. Strip null / empty `tools` arrays or empty tool objects (`[{}]`) that trigger strict 400s
    if let Some(obj) = payload.as_object_mut() {
        let drop_tools = match obj.get("tools") {
            Some(Value::Null) => true,
            Some(Value::Array(arr)) => {
                arr.is_empty()
                    || arr
                        .iter()
                        .all(|item| item.as_object().map_or(false, |m| m.is_empty()) || item.is_null())
            }
            _ => false,
        };
        if drop_tools {
            obj.remove("tools");
        }
    }
    // 1. Convert OpenAI messages[] to Gemini contents[] if needed
    if payload.get("contents").is_none() && payload.get("messages").and_then(|v| v.as_array()).is_some() {
        let msgs = payload["messages"].as_array().cloned().unwrap_or_default();
        let mut sys_texts = Vec::new();
        let mut contents = Vec::new();
        for msg in msgs {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user").to_ascii_lowercase();
            if role == "system" || role == "developer" {
                if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
                    if !s.trim().is_empty() {
                        sys_texts.push(s.trim().to_string());
                    }
                }
                continue;
            }
            let mut g_parts = Vec::new();
            if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
                if !s.is_empty() {
                    g_parts.push(json!({ "text": s }));
                }
            } else if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
                for blk in arr {
                    let btype = blk.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if (btype == "text" || btype == "input_text") && blk.get("text").and_then(|v| v.as_str()).is_some() {
                        g_parts.push(json!({ "text": blk["text"] }));
                    } else if btype == "image_url" || btype == "input_image" {
                        let raw_u = blk
                            .get("image_url")
                            .and_then(|x| x.as_str().or_else(|| x.get("url").and_then(|u| u.as_str())))
                            .unwrap_or("")
                            .trim();
                        if !raw_u.is_empty() {
                            if let Some(res) = resolve_input_media_bytes(raw_u, state).await {
                                g_parts.push(json!({
                                    "inlineData": {
                                        "mimeType": res.mime,
                                        "data": encode_base64(&res.bytes),
                                    }
                                }));
                            }
                        }
                    }
                }
            }
            if !g_parts.is_empty() {
                let g_role = if role == "assistant" || role == "model" { "model" } else { "user" };
                contents.push(json!({ "role": g_role, "parts": g_parts }));
            }
        }
        if !contents.is_empty() {
            payload["contents"] = Value::Array(contents);
            if !sys_texts.is_empty() && payload.get("systemInstruction").is_none() && payload.get("system_instruction").is_none() {
                payload["systemInstruction"] = json!({ "parts": [{ "text": sys_texts.join("\n") }] });
            }
            if let Some(obj) = payload.as_object_mut() {
                obj.remove("messages");
                obj.remove("model");
                obj.remove("stream");
            }
        }
    }

    // 2. Normalize inline_data & auto-inline external HTTP fileData.fileUri -> inlineData
    if let Some(contents) = payload.get_mut("contents").and_then(|v| v.as_array_mut()) {
        for c_item in contents {
            let Some(parts) = c_item.get_mut("parts").and_then(|v| v.as_array_mut()) else {
                continue;
            };
            for p in parts {
                if let Some(inl) = p.get("inlineData").or_else(|| p.get("inline_data")).cloned() {
                    if let Some(b64_data) = inl.get("data").and_then(|v| v.as_str()) {
                        if !b64_data.is_empty() {
                            let mut m_type = inl
                                .get("mimeType")
                                .or_else(|| inl.get("mime_type"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            if m_type.is_empty() {
                                let prefix = &b64_data[..b64_data.len().min(64)];
                                m_type = decode_base64_flexible(prefix)
                                    .ok()
                                    .and_then(|b| sniff_mime_from_bytes(&b))
                                    .unwrap_or("image/png")
                                    .to_string();
                            }
                            if let Some(pobj) = p.as_object_mut() {
                                pobj.remove("inline_data");
                                pobj.insert("inlineData".into(), json!({ "mimeType": m_type, "data": b64_data }));
                            }
                            continue;
                        }
                    }
                }
                if let Some(f_obj) = p.get("fileData").or_else(|| p.get("file_data")).cloned() {
                    let raw_uri = f_obj
                        .get("fileUri")
                        .or_else(|| f_obj.get("file_uri"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    let raw_mime = f_obj
                        .get("mimeType")
                        .or_else(|| f_obj.get("mime_type"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if raw_uri.starts_with("http://") || raw_uri.starts_with("https://") {
                        if let Ok(u) = Url::parse(raw_uri) {
                            let host = u.host_str().unwrap_or("").to_ascii_lowercase();
                            if host != "generativelanguage.googleapis.com"
                                && host != "youtu.be"
                                && host != "youtube.com"
                                && !host.ends_with(".youtube.com")
                            {
                                if let Some(resolved) = resolve_input_media_bytes(raw_uri, state).await {
                                    let use_mime = if !resolved.mime.is_empty() {
                                        resolved.mime
                                    } else if !raw_mime.is_empty() {
                                        raw_mime.to_string()
                                    } else {
                                        "image/png".to_string()
                                    };
                                    if let Some(pobj) = p.as_object_mut() {
                                        pobj.remove("fileData");
                                        pobj.remove("file_data");
                                        pobj.insert(
                                            "inlineData".into(),
                                            json!({
                                                "mimeType": use_mime,
                                                "data": encode_base64(&resolved.bytes),
                                            }),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Normalize generationConfig & imageConfig
    let existing_gen = payload
        .get("generationConfig")
        .or_else(|| payload.get("generation_config"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("generation_config");
        obj.insert("generationConfig".into(), existing_gen);
    }

    normalize_response_modalities_in_gen_cfg(&mut payload["generationConfig"]);

    if auto_inject_image_modality && !caller_sent_image_mod && is_banana_image_generation_model(model_hint) {
        payload["generationConfig"]["responseModalities"] = json!(["IMAGE"]);
        if let Some(gobj) = payload["generationConfig"].as_object_mut() {
            gobj.remove("response_modalities");
        }
    }

    let raw_img_cfg = payload["generationConfig"]
        .get("imageConfig")
        .or_else(|| payload["generationConfig"].get("image_config"))
        .cloned();
    if let Some(Value::Object(mut ic)) = raw_img_cfg {
        if let Some(ar) = ic.remove("aspect_ratio") {
            ic.entry("aspectRatio").or_insert(ar);
        }
        let sz_tok = ic
            .get("imageSize")
            .or_else(|| ic.get("image_size"))
            .and_then(|v| v.as_str())
            .and_then(|s| parse_banana_tier_token(s, model_hint));
        ic.remove("image_size");
        if let Some(t) = sz_tok {
            ic.insert("imageSize".into(), Value::String(t.into()));
        }
        if let Some(mt) = ic.remove("mime_type") {
            ic.entry("mimeType").or_insert(mt);
        }
        if let Some(ioo) = ic.remove("image_output_options") {
            ic.entry("imageOutputOptions").or_insert(ioo);
        }
        if let Some(ioo_obj) = ic.get_mut("imageOutputOptions").and_then(|v| v.as_object_mut()) {
            if let Some(mt) = ioo_obj.remove("mime_type") {
                ioo_obj.entry("mimeType").or_insert(mt);
            }
            if let Some(cq) = ioo_obj.remove("compression_quality") {
                ioo_obj.entry("compressionQuality").or_insert(cq);
            }
        }
        if let Some(bg) = ic.get("background").and_then(|v| v.as_str()).map(|s| s.trim().to_ascii_uppercase()) {
            if !bg.is_empty() {
                ic.insert("background".into(), Value::String(bg));
            }
        }
        if let Some(tk) = ic.get("task").and_then(|v| v.as_str()).map(|s| s.trim().to_ascii_uppercase()) {
            if !tk.is_empty() {
                ic.insert("task".into(), Value::String(tk));
            }
        }
        if let Some(gobj) = payload["generationConfig"].as_object_mut() {
            gobj.remove("image_config");
            gobj.insert("imageConfig".into(), Value::Object(ic));
        }
    }

    // Official Gemini `generationConfig.responseFormat.image`:
    // Normalize camelCase, strip `delivery: "URI"` before calling upstream (AIGate stores image in R2
    // and emits official `fileData.fileUri` on response), and mirror aspectRatio / imageSize into `imageConfig`
    // so standard commercial relays still honor them even if `responseFormat` is stripped.
    let mut rf_ratio: Option<String> = None;
    let mut rf_tier: Option<&'static str> = None;
    if let Some(gobj) = payload["generationConfig"].as_object_mut() {
        if let Some(rf) = gobj.remove("response_format") {
            gobj.entry("responseFormat").or_insert(rf);
        }
        if let Some(rf_img) = gobj
            .get_mut("responseFormat")
            .and_then(|v| v.get_mut("image"))
            .and_then(|v| v.as_object_mut())
        {
            if let Some(ar) = rf_img.remove("aspect_ratio") {
                rf_img.entry("aspectRatio").or_insert(ar);
            }
            if let Some(isz) = rf_img.remove("image_size") {
                rf_img.entry("imageSize").or_insert(isz);
            }
            if let Some(mt) = rf_img.remove("mime_type") {
                rf_img.entry("mimeType").or_insert(mt);
            }
            rf_img.remove("delivery");
            rf_ratio = rf_img
                .get("aspectRatio")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| is_valid_banana_ratio(s));
            rf_tier = rf_img
                .get("imageSize")
                .and_then(|v| v.as_str())
                .and_then(|s| parse_banana_tier_token(s, model_hint));
            if let Some(t) = rf_tier {
                rf_img.insert("imageSize".into(), Value::String(t.into()));
            }
        }
        let drop_empty_rf = gobj
            .get("responseFormat")
            .and_then(|v| v.get("image"))
            .and_then(|v| v.as_object())
            .map_or(false, |m| m.is_empty());
        if drop_empty_rf {
            if let Some(rf_obj) = gobj.get_mut("responseFormat").and_then(|v| v.as_object_mut()) {
                rf_obj.remove("image");
                if rf_obj.is_empty() {
                    gobj.remove("responseFormat");
                }
            }
        }
    }

    let top_ratio = if accept_oai_aliases {
        payload
            .get("aspect_ratio")
            .or_else(|| payload.get("aspectRatio"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| is_valid_banana_ratio(s))
    } else {
        None
    }
    .or(rf_ratio);
    let top_tier = if accept_oai_aliases {
        payload
            .get("image_size")
            .or_else(|| payload.get("imageSize"))
            .or_else(|| payload.get("size"))
            .and_then(|v| v.as_str())
            .and_then(|s| parse_banana_tier_token(s, model_hint))
    } else {
        None
    }
    .or(rf_tier);
    let top_bg = if accept_oai_aliases {
        payload
            .get("background")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let top_task = if accept_oai_aliases {
        payload
            .get("task")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| matches!(s.as_str(), "UPSCALE" | "SVG_LAYERING"))
    } else {
        None
    };

    if top_ratio.is_some() || top_tier.is_some() || top_bg.is_some() || top_task.is_some() {
        if !payload["generationConfig"]["imageConfig"].is_object() {
            payload["generationConfig"]["imageConfig"] = json!({});
        }
        if let Some(ic) = payload["generationConfig"]["imageConfig"].as_object_mut() {
            if let Some(r) = top_ratio {
                ic.entry("aspectRatio").or_insert(Value::String(r));
            }
            if let Some(t) = top_tier {
                ic.entry("imageSize").or_insert(Value::String(t.into()));
            }
            if let Some(b) = top_bg {
                ic.entry("background").or_insert(Value::String(b));
            }
            if let Some(tk) = top_task {
                ic.entry("task").or_insert(Value::String(tk));
            }
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("background");
            obj.remove("task");
        }
    }

    let mut drop_empty_img_cfg = false;
    let mut strip_svg_response_fmt = false;
    if let Some(ic) = payload
        .pointer_mut("/generationConfig/imageConfig")
        .and_then(|v| v.as_object_mut())
    {
        if let Some(ar) = ic.get("aspectRatio").and_then(|v| v.as_str()) {
            if !is_valid_banana_ratio(ar.trim()) {
                ic.remove("aspectRatio");
            }
        }
        if ic.get("task").and_then(|v| v.as_str()) == Some("UPSCALE") {
            ic.remove("aspectRatio");
            if ic.get("imageSize").and_then(|v| v.as_str()) == Some("1K") {
                ic.insert("imageSize".into(), json!("2K"));
            }
        }
        if ic.get("task").and_then(|v| v.as_str()) == Some("SVG_LAYERING") {
            ic.remove("outputMimeType");
            ic.remove("output_mime_type");
            ic.remove("outputCompressionQuality");
            ic.remove("output_compression_quality");
            ic.remove("imageOutputOptions");
            ic.remove("image_output_options");
            strip_svg_response_fmt = true;
        }
        if !supports_multi_k {
            ic.remove("imageSize");
        }
        if !is_self_pool {
            for non_std_key in [
                "outputMimeType",
                "output_mime_type",
                "mimeType",
                "mime_type",
                "outputCompressionQuality",
                "output_compression_quality",
                "imageOutputOptions",
                "image_output_options",
                "outputFormat",
                "output_format",
                "background",
                "task",
                "frameCount",
                "frame_count",
            ] {
                ic.remove(non_std_key);
            }
        }
        drop_empty_img_cfg = ic.is_empty();
    }
    let text_only_mod = has_explicit_text_only_modality(payload);
    if let Some(gobj) = payload
        .get_mut("generationConfig")
        .and_then(|v| v.as_object_mut())
    {
        if drop_empty_img_cfg {
            gobj.remove("imageConfig");
        }
        if !is_self_pool || strip_svg_response_fmt {
            gobj.remove("responseFormat");
            gobj.remove("response_format");
        }
        if !is_self_pool && is_banana_image_generation_model(model_hint) && !text_only_mod {
            gobj.remove("maxOutputTokens");
            gobj.remove("max_output_tokens");
        }
    }
    let drop_empty_gen_cfg = payload
        .get("generationConfig")
        .and_then(|v| v.as_object())
        .map_or(false, |m| m.is_empty());
    if let Some(obj) = payload.as_object_mut() {
        if drop_empty_gen_cfg {
            obj.remove("generationConfig");
        }
        obj.remove("aspect_ratio");
        obj.remove("aspectRatio");
        obj.remove("image_size");
        obj.remove("imageSize");
        obj.remove("size");
        obj.remove("output_format");
        obj.remove("outputFormat");
        obj.remove("output_compression");
    }
}

fn extract_http_status_from_reason(reason: &str) -> Option<u16> {
    let trimmed = reason.trim();
    let rest = trimmed
        .strip_prefix("HTTP ")
        .or_else(|| trimmed.strip_prefix("http "))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok()
}

fn rewrite_gemini_subpath_model(
    sub_path: &str,
    is_self_pool: bool,
    model_map: Option<&HashMap<String, String>>,
    state: &GatewayState,
) -> String {
    if let Some(idx) = sub_path.find("/models/") {
        let prefix = &sub_path[..idx + 8];
        let rest = &sub_path[idx + 8..];
        if let Some(colon_idx) = rest.rfind(':') {
            let m_name = &rest[..colon_idx];
            let action = &rest[colon_idx..];
            let mapped = resolve_target_gemini_model(m_name, is_self_pool, model_map, state);
            return format!("{}{}{}", prefix, mapped, action);
        }
    }
    sub_path.to_string()
}

fn strip_query_key(query: &str) -> String {
    let raw = query.trim_start_matches('?');
    if raw.is_empty() {
        return String::new();
    }
    let kept: Vec<&str> = raw
        .split('&')
        .filter(|kv| !kv.is_empty() && !kv.starts_with("key="))
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

fn extract_bearer_or_key(auth: &str, goog_key: &str, query_key: &str) -> String {
    if let Some(b) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) {
        let t = b.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if !goog_key.is_empty() {
        return goog_key.to_string();
    }
    query_key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_self_pool_size_normalization_avoids_custom_64_multiple_rejection() {
        // 1:1 4K preserves full 4K bounds (>4096 on X, sqrt<=4096, never triggers customSize nor 1K downscale)
        let mut p1 = json!({
            "model": "gemini-image-alias-3",
            "aspect_ratio": "1:1",
            "image_size": "4K"
        });
        normalize_self_pool_image_params(&mut p1, true, true);
        assert_eq!(p1["size"], "4098x4094");
        assert_eq!(p1["quality"], "high");

        // 4096x4096 custom-64 input maps to safe 4K anchor 4098x4094 (NOT 1000x1000!)
        let mut p2 = json!({
            "model": "gemini-image-alias-3",
            "size": "4096x4096"
        });
        normalize_self_pool_image_params(&mut p2, true, true);
        assert_eq!(p2["size"], "4098x4094");
        assert_eq!(p2["quality"], "high");

        // 8K 4:3 on banana-3 preserves full 8K anchor (9459x7094, sqrt<=8192)
        let mut p8k = json!({
            "model": "gemini-image-alias-3",
            "aspect_ratio": "4:3",
            "image_size": "8K"
        });
        normalize_self_pool_image_params(&mut p8k, false, true);
        assert_eq!(p8k["size"], "9459x7094");
        assert_eq!(p8k["quality"], "xhigh");

        // 8K without explicit aspect_ratio uses size="auto" + quality="xhigh" -> zero fitImage downscale
        let mut p8k_auto = json!({
            "model": "gemini-image-alias-3",
            "image_size": "8K"
        });
        normalize_self_pool_image_params(&mut p8k_auto, false, true);
        assert_eq!(p8k_auto["size"], "auto");
        assert_eq!(p8k_auto["quality"], "xhigh");

        // 1024x1024 + quality="high" upscales size anchor to 4K so fitImage never crushes 4K to 1K
        let mut p_qual = json!({
            "model": "gemini-3-pro-image",
            "size": "1024x1024",
            "quality": "high"
        });
        normalize_self_pool_image_params(&mut p_qual, false, false);
        assert_eq!(p_qual["size"], "4098x4094");
        assert_eq!(p_qual["quality"], "high");

        // 2K 1536x2752 preserves full 2K geometric mean (~2048) without hitting 64-multiple customSize
        let mut p3 = json!({
            "model": "gemini-image-alias-3",
            "size": "1536x2752"
        });
        normalize_self_pool_image_params(&mut p3, true, true);
        let (w3, h3) = parse_pixel_wxh(p3["size"].as_str().unwrap()).unwrap();
        assert!(!(w3 <= 4096 && h3 <= 4096 && w3 % 64 == 0 && h3 % 64 == 0));
        let geo3 = ((w3 as f64) * (h3 as f64)).sqrt();
        assert!(geo3 >= 2000.0 && geo3 <= 2048.0, "expected 2K anchor, got {}x{} (geo={})", w3, h3, geo3);
        assert_eq!(p3["quality"], "medium");

        // 512 1:1 maps to 514x510 (sqrt<=512, skips fitImage resize on 512x512)
        let mut p4 = json!({
            "model": "gemini-image-alias-3",
            "aspect_ratio": "1:1",
            "image_size": "512"
        });
        normalize_self_pool_image_params(&mut p4, false, true);
        assert_eq!(p4["size"], "514x510");
        assert!(p4.get("quality").is_none());

        // Strict official OpenAI mode (accept_oai_aliases = false) ignores non-official aliases
        let mut p_strict = json!({
            "model": "gemini-image-alias-3",
            "aspect_ratio": "16:9",
            "image_size": "8K",
            "size": "1024x1024",
            "quality": "high"
        });
        normalize_self_pool_image_params(&mut p_strict, false, false);
        assert_eq!(p_strict["size"], "4098x4094");
        assert_eq!(p_strict["quality"], "high");
        assert!(p_strict.get("aspect_ratio").is_none());
        assert!(p_strict.get("image_size").is_none());

        assert!(is_upstream_safety_block(
            "AI Studio CreateInteractionStream 返回 HTTP 400、协议错误码 3: Image generation blocked for unspecified reasons."
        ));
        assert!(is_upstream_safety_block(
            "Request blocked for an unspecified policy reason. Please modify your input and retry."
        ));
        assert!(is_upstream_safety_block(
            "Input blocked: The prompt could not be submitted. violate Google's Generative AI Prohibited Use policy"
        ));
        assert!(is_upstream_safety_block("IMAGE_OTHER: Unable to show the generated image."));
        assert!(is_upstream_safety_block("IMAGE_SAFETY: Unable to show the generated content"));
        assert!(!is_upstream_safety_block("Unsupported image_size '4096x4096'"));
    }

    #[test]
    fn test_normalize_response_modalities_and_shrink_thresholds() {
        let mut g1 = json!({ "responseModalities": ["Image"] });
        normalize_response_modalities_in_gen_cfg(&mut g1);
        assert_eq!(g1["responseModalities"], json!(["IMAGE"]));

        let mut g2 = json!({ "response_modalities": ["text", "Image", "IMAGE"] });
        normalize_response_modalities_in_gen_cfg(&mut g2);
        assert!(g2.get("response_modalities").is_none());
        assert_eq!(g2["responseModalities"], json!(["TEXT", "IMAGE"]));

        // Aspect-ratio-invariant pixel-area (`width * height`) thresholds catch downgrades on ALL ratios (including 21:9, 4:1, 8:1)
        assert_eq!(detect_requested_min_pixels(Some(&json!({"image_size": "2K"})), None, "gemini-image-alias-3"), MIN_PIXELS_2K);
        assert_eq!(detect_requested_min_pixels(Some(&json!({"image_size": "4K"})), None, "gemini-image-alias-3"), MIN_PIXELS_4K);
        assert_eq!(detect_requested_min_pixels(Some(&json!({"image_size": "8K"})), None, "gemini-image-alias-3"), MIN_PIXELS_8K);
        // Custom 4K pixel sizes (e.g. 2480x3312 = 8.21M px, 3840x2160 = 8.29M px) map to 4K instead of 2K
        assert_eq!(detect_requested_min_pixels(Some(&json!({"size": "2480x3312"})), None, "image-alias-pro"), MIN_PIXELS_4K);
        assert_eq!(detect_requested_tier(Some(&json!({"size": "2480x3312"})), None, "image-alias-pro"), "4K");
        assert_eq!(detect_requested_tier(Some(&json!({"size": "3840x2160"})), None, "image-alias-pro"), "4K");
        assert_eq!(detect_requested_tier(Some(&json!({"size": "1792x2400"})), None, "image-alias-pro"), "2K");
        assert_eq!(detect_requested_tier(Some(&json!({"size": "1536x1024"})), None, "image-alias-pro"), "1K");
        assert!(1752u64 * 1752 >= MIN_PIXELS_2K); // 1752x1752 (3.07M) 2K square is valid
        assert!(2664u64 * 3200 >= MIN_PIXELS_4K); // 2664x3200 (8.52M) 4K 4:5 is valid
        assert!(7680u64 * 4320 >= MIN_PIXELS_8K); // 7680x4320 (33.18M) 8K 16:9 is valid
        assert!(1752u64 * 2336 < MIN_PIXELS_4K);  // 1752x2336 (4.09M) 2K downgrade on 4K request is caught
        assert!(3168u64 * 1344 < MIN_PIXELS_4K);  // 3168x1344 (4.26M) 21:9 2K downgrade on 4K request is caught!
        assert!(2048u64 * 512 < MIN_PIXELS_2K);   // 2048x512  (1.05M) 4:1  1K downgrade on 2K request is caught!
        assert!(1376u64 * 768 < MIN_PIXELS_2K);   // 1376x768  (1.06M) 16:9 1K downgrade on 2K request is caught
        assert!(800u64 * 800 < MIN_PIXELS_2K);    // 800x800   (0.64M) 1:1  1K downgrade on 2K request is caught
        assert!(896u64 * 1200 < MIN_PIXELS_4K);   // 896x1200  (1.08M) 3:4  1K downgrade on 4K request is caught
        assert!(3000u64 * 600 >= MIN_PIXELS_2K);  // 3000x600  (1.80M) 5:1  2K ultrawide banner is valid
        assert!(6000u64 * 1200 >= MIN_PIXELS_4K); // 6000x1200 (7.20M) 5:1  4K ultrawide banner is valid
        assert!(1120u64 * 840 < MIN_PIXELS_8K);   // 1120x840  (0.94M) 1K downgrade on 8K request is caught
        assert!(is_1k_only_banana_model("gemini-2.5-flash-image"));
        assert!(is_1k_only_banana_model("gemini-3.1-flash-lite-image"));
        assert!(!is_1k_only_banana_model("gemini-3-pro-image-preview"));
        let mut fr = crate::rules::FailoverRule::default();
        fr.shrink_exclude_models = vec!["fast-1k*".into(), "legacy-alias".into()];
        assert!(!model_eligible_for_shrink_check("legacy-alias", "legacy-alias", &fr));
        assert!(!model_eligible_for_shrink_check("fast-1k-model", "gemini-3-pro-image-preview", &fr));
        assert!(model_eligible_for_shrink_check("gemini-3-pro-image-preview", "gemini-3-pro-image-preview", &fr));
        fr.shrink_policy = "off".into();
        assert!(!model_eligible_for_shrink_check("gemini-3-pro-image-preview", "gemini-3-pro-image-preview", &fr));
    }

    #[test]
    fn test_gemini_thought_detection_and_tail_cap() {
        assert!(is_gemini_thought_part(&json!({ "thought": true, "inlineData": { "data": "abc" } })));
        assert!(!is_gemini_thought_part(&json!({ "thought": false, "inlineData": { "data": "abc" } })));
        assert!(!is_gemini_thought_part(&json!({ "inlineData": { "data": "abc" } })));

        let mut v = vec!["draft1", "draft2", "draft3", "final"];
        cap_tail_vec(&mut v, 1);
        assert_eq!(v, vec!["final"]);

        let mut v2 = vec!["a", "b", "c", "d"];
        cap_tail_vec(&mut v2, 2);
        assert_eq!(v2, vec!["c", "d"]);

        let mut v3 = vec!["only"];
        cap_tail_vec(&mut v3, 4);
        assert_eq!(v3, vec!["only"]);

        assert_eq!(
            extract_standalone_image_url("https://cdn.upstream.test/files/u/image/up-abc/original.jpg"),
            Some("https://cdn.upstream.test/files/u/image/up-abc/original.jpg".to_string())
        );
        assert_eq!(
            extract_standalone_image_url("![img](https://cdn.upstream.test/files/u/image/up-abc/original.jpg)"),
            Some("https://cdn.upstream.test/files/u/image/up-abc/original.jpg".to_string())
        );
        assert_eq!(extract_standalone_image_url("Here is a normal caption."), None);
        assert!(looks_like_image_media_url("https://cdn.upstream.test/files/u/image/up-abc/original.jpg"));
        assert!(!looks_like_image_media_url("https://example.com/docs/getting-started"));
    }
}
