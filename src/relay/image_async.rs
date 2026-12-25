use crate::config::RouteConfig;
use crate::media::{decode_base64_flexible, encode_base64, parse_multipart_zero_copy, resolve_mime_and_ext};
use crate::ops::feishu::now_unix_ms;
use crate::ops::RequestTracker;
use crate::r2::MediaStorage;
use crate::relay::banana::is_upstream_safety_block;
use crate::relay::oai::{
    extract_chat_prompt_and_images, extract_responses_prompt_and_images, fetch_oai_output_image,
    format_bridged_images_as_chat, format_bridged_images_as_responses, resolve_to_public_media_url,
};
use crate::relay::{
    collect_json_ref_candidates, ensure_openai_images_usage, extract_embedded_upstream_error, json_error,
    lookup_model_map_ci, safe_fetch_external_bytes, should_backfill_image_usage, GatewayState,
};
use crate::rules::RuleDef;
use axum::body::Body;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures_util::future::join_all;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Semaphore;

/// Matches incoming Google Gemini `:generateContent` or `:streamGenerateContent` paths on OpenAI image routes,
/// returning `(model_from_path, wants_stream)`.
pub fn match_gemini_image_action(method: &Method, sub_path: &str) -> Option<(String, bool)> {
    if *method != Method::POST {
        return None;
    }
    let clean = sub_path.trim();
    let after_models = clean
        .strip_prefix("/v1beta/models/")
        .or_else(|| clean.strip_prefix("/v1alpha/models/"))
        .or_else(|| clean.strip_prefix("/v1/models/"))
        .or_else(|| clean.strip_prefix("/models/"))?;
    if let Some(m) = after_models.strip_suffix(":generateContent") {
        let model = m.trim();
        if !model.is_empty() && !model.contains('/') {
            return Some((model.to_string(), false));
        }
    }
    if let Some(m) = after_models.strip_suffix(":streamGenerateContent") {
        let model = m.trim();
        if !model.is_empty() && !model.contains('/') {
            return Some((model.to_string(), true));
        }
    }
    None
}

/// Extracts prompt, reference images, dimensions, and output modality preference from a Gemini `:generateContent` body
/// and builds a normalized OpenAI Images JSON object.
pub fn extract_gemini_generate_content_to_oai_json(
    payload: &Value,
    path_model: &str,
) -> (Value, String, Vec<String>, bool) {
    let mut texts: Vec<String> = Vec::new();
    let mut refs: Vec<String> = Vec::new();

    if let Some(contents) = payload.get("contents").and_then(|v| v.as_array()) {
        for c in contents {
            let role = c.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            if role.eq_ignore_ascii_case("model") {
                continue;
            }
            if let Some(parts) = c.get("parts").and_then(|v| v.as_array()) {
                for p in parts {
                    if p.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                        continue;
                    }
                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                        let trimmed = t.trim();
                        if !trimmed.is_empty() {
                            texts.push(trimmed.to_string());
                        }
                    }
                    if let Some(inl) = p.get("inlineData").or_else(|| p.get("inline_data")) {
                        let mime = inl
                            .get("mimeType")
                            .or_else(|| inl.get("mime_type"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("image/png")
                            .trim();
                        let b64 = inl.get("data").and_then(|v| v.as_str()).unwrap_or("").trim();
                        if !b64.is_empty() {
                            refs.push(format!("data:{};base64,{}", mime, b64));
                        }
                    }
                    if let Some(fd) = p.get("fileData").or_else(|| p.get("file_data")) {
                        let uri = fd
                            .get("fileUri")
                            .or_else(|| fd.get("file_uri"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim();
                        if uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("data:image/") {
                            refs.push(uri.to_string());
                        }
                    }
                }
            }
        }
    }

    let gen_cfg = payload
        .get("generationConfig")
        .or_else(|| payload.get("generation_config"));
    let img_cfg = gen_cfg.and_then(|g| g.get("imageConfig").or_else(|| g.get("image_config")));

    let mut has_text_mod = false;
    let mut has_image_mod = false;
    if let Some(mods) = gen_cfg
        .and_then(|g| g.get("responseModalities").or_else(|| g.get("response_modalities")))
        .and_then(|v| v.as_array())
    {
        for m in mods {
            if let Some(s) = m.as_str() {
                if s.eq_ignore_ascii_case("TEXT") {
                    has_text_mod = true;
                } else if s.eq_ignore_ascii_case("IMAGE") {
                    has_image_mod = true;
                }
            }
        }
    }
    let caller_wants_inline_b64 = !(has_text_mod && !has_image_mod);

    let prompt = texts.join("\n").trim().to_string();
    let mut oai_obj = serde_json::Map::new();
    oai_obj.insert("model".into(), Value::String(path_model.to_string()));
    oai_obj.insert(
        "prompt".into(),
        Value::String(if prompt.is_empty() && !refs.is_empty() {
            "edit image".into()
        } else {
            prompt.clone()
        }),
    );
    oai_obj.insert("n".into(), json!(1));

    if let Some(ar) = img_cfg
        .and_then(|ic| ic.get("aspectRatio").or_else(|| ic.get("aspect_ratio")))
        .or_else(|| payload.get("aspect_ratio").or_else(|| payload.get("aspectRatio")))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        oai_obj.insert("aspect_ratio".into(), Value::String(ar.to_string()));
    }
    if let Some(isz) = img_cfg
        .and_then(|ic| ic.get("imageSize").or_else(|| ic.get("image_size")))
        .or_else(|| payload.get("image_size").or_else(|| payload.get("imageSize")))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        oai_obj.insert("image_size".into(), Value::String(isz.to_string()));
    }
    if let Some(top_map) = payload.as_object() {
        for (k, v) in top_map {
            if v.is_null() || oai_obj.contains_key(k) {
                continue;
            }
            if matches!(
                k.as_str(),
                "contents"
                    | "systemInstruction"
                    | "system_instruction"
                    | "generationConfig"
                    | "generation_config"
                    | "tools"
                    | "toolConfig"
                    | "tool_config"
                    | "safetySettings"
                    | "safety_settings"
                    | "cachedContent"
                    | "cached_content"
                    | "aspectRatio"
                    | "imageSize"
            ) {
                continue;
            }
            oai_obj.insert(k.clone(), v.clone());
        }
    }
    if !refs.is_empty() {
        oai_obj.insert(
            "images".into(),
            Value::Array(refs.iter().cloned().map(Value::String).collect()),
        );
    }

    (Value::Object(oai_obj), prompt, refs, caller_wants_inline_b64)
}

fn infer_mime_from_url(url: &str) -> &'static str {
    let clean = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if clean.ends_with(".jpg") || clean.ends_with(".jpeg") {
        "image/jpeg"
    } else if clean.ends_with(".webp") {
        "image/webp"
    } else if clean.ends_with(".gif") {
        "image/gif"
    } else if clean.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "image/png"
    }
}

/// Formats a normalized OpenAI Images JSON response (`{"data": [{"url": ...} | {"b64_json": ...}], "usage": ...}`)
/// into an official Google Gemini `:generateContent` JSON or `:streamGenerateContent` SSE response.
pub async fn format_bridged_images_as_gemini(
    parsed: &Value,
    model_name: &str,
    wants_stream: bool,
    caller_wants_inline_b64: bool,
    force_url: bool,
    state: &GatewayState,
    route_cfg: &RouteConfig,
) -> Response {
    let want_inline = caller_wants_inline_b64 && !force_url;
    let mut parts: Vec<Value> = Vec::new();

    if let Some(items) = parsed.get("data").and_then(|v| v.as_array()) {
        for it in items {
            if let Some(b64) = it.get("b64_json").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                parts.push(json!({
                    "inlineData": {
                        "mimeType": "image/png",
                        "data": b64,
                    }
                }));
            } else if let Some(u) = it.get("url").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                let mime_guess = infer_mime_from_url(u);
                if want_inline {
                    if let Some((bytes, ct)) = fetch_oai_output_image(state, route_cfg, u).await {
                        let use_mime = if ct.is_empty() {
                            mime_guess
                        } else {
                            ct.split(';').next().unwrap_or(mime_guess).trim()
                        };
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": use_mime,
                                "data": encode_base64(&bytes),
                            }
                        }));
                        continue;
                    }
                }
                parts.push(json!({
                    "fileData": {
                        "mimeType": mime_guess,
                        "fileUri": u,
                    }
                }));
            }
        }
    }

    let in_tok = parsed
        .pointer("/usage/input_tokens")
        .or_else(|| parsed.pointer("/usage/prompt_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(16);
    let out_tok = parsed
        .pointer("/usage/output_tokens")
        .or_else(|| parsed.pointer("/usage/completion_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(1056);

    let gem_resp = json!({
        "responseId": format!("aig-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]),
        "modelVersion": if model_name.is_empty() { "image-model" } else { model_name },
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": "STOP",
        }],
        "usageMetadata": {
            "promptTokenCount": in_tok,
            "candidatesTokenCount": out_tok,
            "totalTokenCount": in_tok + out_tok,
        }
    });

    if wants_stream {
        let sse = format!("data: {}\n\n", gem_resp);
        return crate::relay::finalize_response(
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache"),
            Body::from(sse),
        );
    }

    (StatusCode::OK, Json(gem_resp)).into_response()
}

/// Materializes inline Base64 / Data URI reference images into public `/f/{key}` URLs when
/// `upstream_input_media == "json_url"` and applies declarative `[compat]` mappings
/// (`size_map`, `size_mode = "aspect_ratio"`, `strip_fields`, `rename_fields`, `inject_fields`).
pub async fn prepare_declarative_async_image_json(
    mut payload: Value,
    rule: &RuleDef,
    state: &GatewayState,
    public_origin: &str,
) -> Result<(Value, bool), String> {
    let Some(obj_chk) = payload.as_object() else {
        return Err("Request body must be a JSON object".into());
    };

    if !rule.compat.fanout_multi_n {
        if let Some(nv) = obj_chk.get("n") {
            let parsed_n = nv
                .as_i64()
                .or_else(|| nv.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
            if let Some(n_int) = parsed_n {
                if n_int != 1 {
                    return Err(format!("Only n=1 is supported on this route (got n={})", n_int));
                }
            } else if !nv.is_null() {
                return Err("n must be a positive integer".into());
            }
        }
    }

    let mut raw_refs = collect_json_ref_candidates(&payload);
    if let Some(obj) = payload.as_object() {
        if let Some(arr) = obj.get("image_urls").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(u) = item.as_str().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    if !raw_refs.iter().any(|r| r == u) {
                        raw_refs.push(u.to_string());
                    }
                }
            }
        } else if let Some(u) = obj.get("image_urls").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if !raw_refs.iter().any(|r| r == u) {
                raw_refs.push(u.to_string());
            }
        }
    }

    let prompt_empty = payload
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().is_empty())
        .unwrap_or(true);
    if prompt_empty && raw_refs.is_empty() {
        return Err("prompt or reference image is required".into());
    }

    let is_json_url = rule.compat.upstream_input_media.trim().eq_ignore_ascii_case("json_url");
    let mut resolved_urls = Vec::with_capacity(raw_refs.len());
    if is_json_url {
        for r in &raw_refs {
            let u = resolve_to_public_media_url(r, state, public_origin)
                .await
                .ok_or_else(|| "Invalid reference image URL or Base64 payload".to_string())?;
            if !resolved_urls.contains(&u) {
                resolved_urls.push(u);
            }
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("image_urls");
            let aux_keys: Vec<String> = obj
                .iter()
                .filter_map(|(k, v)| {
                    v.as_str()
                        .filter(|s| s.trim().starts_with("data:image/"))
                        .map(|_| k.clone())
                })
                .collect();
            for ak in aux_keys {
                if let Some(raw_data_uri) = obj.get(&ak).and_then(|v| v.as_str()).map(|s| s.trim().to_string()) {
                    let u = resolve_to_public_media_url(&raw_data_uri, state, public_origin)
                        .await
                        .ok_or_else(|| format!("Invalid Base64 image in field {}", ak))?;
                    obj.insert(ak, Value::String(u));
                }
            }
        }
    } else {
        for r in &raw_refs {
            if let Some(u) = resolve_to_public_media_url(r, state, public_origin).await {
                if !resolved_urls.contains(&u) {
                    resolved_urls.push(u);
                }
            }
        }
    }

    let has_refs = !resolved_urls.is_empty();
    if has_refs {
        rule.compat.apply_json_reference_urls(&mut payload, resolved_urls);
    }
    let _ = rule.compat.apply_request_json_mappings(&mut payload);
    Ok((payload, has_refs))
}

fn extract_origin_brand_token(origin: &str) -> Option<String> {
    let after_scheme = origin.split("://").nth(1).unwrap_or(origin);
    let host_port = after_scheme.split("/").next().unwrap_or("");
    let host = host_port.split(":").next().unwrap_or("").trim().to_ascii_lowercase();
    if host.is_empty() || host == "localhost" || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let parts: Vec<&str> = host.split(".").filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let candidate = parts[parts.len() - 2];
        if candidate.len() >= 4 && !matches!(candidate, "googleapis" | "openai" | "cloudflare" | "amazonaws") {
            return Some(candidate.to_string());
        }
    }
    None
}

fn scrub_async_image_error(raw: &str, model_name: &str, state: &GatewayState, upstream_origin: &str) -> String {
    static VENDOR_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let tag_re = VENDOR_TAG_RE.get_or_init(|| Regex::new(r"(?i)([a-z0-9_-]+)@[a-z0-9._-]+").unwrap());
    let url_re = URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s"'<>]+"#).unwrap());

    let model_label = if model_name.trim().is_empty() { "image-model" } else { model_name.trim() };
    let mut s = tag_re.replace_all(raw, model_label).to_string();
    s = url_re.replace_all(&s, "[url]").to_string();
    s = state.cfg.scrub_text(&s, Some(upstream_origin));
    if let Some(brand_tok) = extract_origin_brand_token(upstream_origin) {
        if s.to_ascii_lowercase().contains(&brand_tok) {
            return "Image generation service temporarily busy; please retry shortly".into();
        }
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        "Image generation failed".into()
    } else {
        trimmed.chars().take(600).collect()
    }
}

async fn fetch_and_rehost_one_image(
    state: &GatewayState,
    route_cfg: &RouteConfig,
    src_url: &str,
    caller_wants_b64: bool,
    folder: &str,
    public_origin: &str,
) -> Result<Value, String> {
    let trimmed = src_url.trim();
    if trimmed.starts_with("data:image/") {
        if let Some(comma) = trimmed.find(',') {
            let meta_mime = trimmed[5..comma].split(';').next().unwrap_or("image/png");
            let decoded = decode_base64_flexible(&trimmed[comma + 1..])
                .map_err(|_| "Invalid Base64 image returned by upstream".to_string())?;
            if caller_wants_b64 {
                return Ok(json!({ "b64_json": encode_base64(&decoded) }));
            }
            let r2u = state
                .storage
                .store_generated_image(Bytes::from(decoded), meta_mime, folder, public_origin)
                .await
                .map_err(|e| format!("Failed to store generated image: {}", e))?;
            return Ok(json!({ "url": r2u }));
        }
    }

    let active_pub_media = state.cfg.active_public_media_origin();
    let active_pub_img = state.cfg.active_public_image_origin();
    let already_own = (!active_pub_media.is_empty() && trimmed.starts_with(&active_pub_media))
        || (!active_pub_img.is_empty() && trimmed.starts_with(&active_pub_img))
        || (!public_origin.is_empty() && trimmed.starts_with(public_origin));

    if !caller_wants_b64 && (already_own || route_cfg.keep_external_url) {
        return Ok(json!({ "url": trimmed }));
    }

    let mut fetched: Option<(Bytes, String)> = None;
    for attempt in 0..2 {
        if let Some(res) = fetch_oai_output_image(state, route_cfg, trimmed).await {
            fetched = Some(res);
            break;
        }
        if let Some(res) = safe_fetch_external_bytes(&state.http, trimmed).await {
            fetched = Some(res);
            break;
        }
        if attempt == 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let Some((bytes, ct)) = fetched else {
        return Err("Failed to fetch generated image asset from upstream".into());
    };
    if caller_wants_b64 {
        return Ok(json!({ "b64_json": encode_base64(&bytes) }));
    }
    let fallback_mime = infer_mime_from_url(trimmed);
    let use_mime = if ct.is_empty() {
        fallback_mime
    } else {
        ct.split(';').next().unwrap_or(fallback_mime).trim()
    };
    let r2u = state
        .storage
        .store_generated_image(bytes, use_mime, folder, public_origin)
        .await
        .map_err(|e| format!("Failed to store generated image: {}", e))?;
    Ok(json!({ "url": r2u }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AsyncCallerProtocol {
    OpenAiImages,
    OpenAiChat,
    OpenAiResponses,
    Gemini { inline_b64: bool },
}

/// Unified handler for `[image_async]` routes: accepts OpenAI `/v1/images/*` (JSON & Multipart),
/// `/v1/chat/completions`, `/v1/responses`, Gemini `:generateContent` / `:streamGenerateContent`,
/// and internal `/v1/images/tasks` subrequests, executing async submit + failover + poll + concurrent R2 rehosting.
#[allow(clippy::too_many_arguments)]
pub async fn handle_image_async_relay(
    state: &GatewayState,
    headers: &HeaderMap,
    method: &Method,
    raw_bytes: Bytes,
    route_cfg: &RouteConfig,
    rule: &RuleDef,
    sub_path: &str,
    upstream_origin: &str,
    primary_auth: &str,
    fallback_auth: &str,
    public_origin: &str,
    model_map: Option<&HashMap<String, String>>,
    site: &str,
    tracker: &mut RequestTracker,
) -> Response {
    if *method != Method::POST {
        return json_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed", "invalid_request_error");
    }

    let raw_ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let async_bg_task_id = headers
        .get("x-aigate-async-task-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let gem_match = match_gemini_image_action(method, sub_path);
    let is_chat = sub_path.contains("/chat/completions");
    let is_responses = sub_path.contains("/responses");
    let is_images = sub_path.contains("/images/");

    if gem_match.is_none() && !is_images && !((is_chat || is_responses) && rule.compat.bridge_chat_to_images) {
        return json_error(
            StatusCode::NOT_FOUND,
            "Endpoint not supported on async image route",
            "invalid_request_error",
        );
    }

    let mut wants_stream = false;
    let mut caller_wants_b64 = false;
    let mut caller_proto = AsyncCallerProtocol::OpenAiImages;
    let mut model_name = String::new();
    let normalized_req: Value;

    if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
        let parts = match parse_multipart_zero_copy(raw_bytes, &raw_ct) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
        };
        let mut obj = serde_json::Map::new();
        let mut uploaded_urls = Vec::new();
        for p in parts {
            if p.filename.is_some() || (!p.content_type.is_empty() && !p.content_type.starts_with("text/")) {
                let (mime, ext) = resolve_mime_and_ext(
                    &p.content_type,
                    p.filename.as_deref().unwrap_or(""),
                    &p.bytes[..p.bytes.len().min(64)],
                );
                let key = MediaStorage::make_object_key(&ext);
                if let Err(e) = state.storage.put_media_object(&key, p.bytes, &mime).await {
                    return json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "api_error");
                }
                uploaded_urls.push(format!("{}/f/{}", public_origin, key));
            } else if !p.name.is_empty() {
                let field = p.name.trim_end_matches("[]").to_string();
                let mut val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                if field == "model" {
                    if let Some(mapped) = lookup_model_map_ci(model_map, &val)
                        .or_else(|| state.cfg.oai_primary_model_map.get(&val.to_ascii_lowercase()).cloned())
                    {
                        val = mapped;
                    }
                    model_name = val.clone();
                    tracker.set_model(&val);
                } else if field == "response_format" && val.eq_ignore_ascii_case("b64_json") {
                    caller_wants_b64 = true;
                }
                if !val.is_empty() {
                    obj.insert(field, Value::String(val));
                }
            }
        }
        if !uploaded_urls.is_empty() {
            obj.insert(
                "image_urls".into(),
                Value::Array(uploaded_urls.into_iter().map(Value::String).collect()),
            );
        }
        normalized_req = Value::Object(obj);
    } else {
        let Ok(mut payload) = serde_json::from_slice::<Value>(&raw_bytes) else {
            return json_error(StatusCode::BAD_REQUEST, "Invalid JSON request body", "invalid_request_error");
        };
        if let Some((gem_model, gem_stream)) = gem_match {
            wants_stream = gem_stream;
            let mut eff_m = gem_model;
            if let Some(mapped) = lookup_model_map_ci(model_map, &eff_m)
                .or_else(|| state.cfg.oai_primary_model_map.get(&eff_m.to_ascii_lowercase()).cloned())
            {
                eff_m = mapped;
            }
            tracker.set_model(&eff_m);
            model_name = eff_m.clone();
            let (oai_v, _, _, inline_b64) = extract_gemini_generate_content_to_oai_json(&payload, &eff_m);
            let force_gem_url = !matches!(route_cfg.kind, crate::config::RouteKind::OpenAi) && route_cfg.force_url;
            caller_proto = AsyncCallerProtocol::Gemini { inline_b64 };
            caller_wants_b64 = inline_b64 && !force_gem_url;
            normalized_req = oai_v;
        } else {
            if let Some(m) = payload.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                let mut eff_m = m;
                if let Some(mapped) = lookup_model_map_ci(model_map, &eff_m)
                    .or_else(|| state.cfg.oai_primary_model_map.get(&eff_m.to_ascii_lowercase()).cloned())
                {
                    eff_m = mapped.clone();
                    payload["model"] = Value::String(mapped);
                }
                tracker.set_model(&eff_m);
                model_name = eff_m;
            }
            if is_chat || is_responses {
                wants_stream = payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
                caller_proto = if is_chat {
                    AsyncCallerProtocol::OpenAiChat
                } else {
                    AsyncCallerProtocol::OpenAiResponses
                };
                let (p_txt, p_imgs, tool_opts) = if is_chat {
                    let (p, imgs) = extract_chat_prompt_and_images(payload.get("messages").and_then(|v| v.as_array()));
                    (p, imgs, None)
                } else {
                    extract_responses_prompt_and_images(&payload)
                };
                if p_txt.trim().is_empty() && p_imgs.is_empty() {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "prompt or reference image is required",
                        "invalid_request_error",
                    );
                }
                let mut img_obj = serde_json::Map::new();
                img_obj.insert("model".into(), Value::String(model_name.clone()));
                img_obj.insert(
                    "prompt".into(),
                    Value::String(if p_txt.trim().is_empty() { "blend images".into() } else { p_txt }),
                );
                if !p_imgs.is_empty() {
                    img_obj.insert(
                        "image_urls".into(),
                        Value::Array(p_imgs.into_iter().map(Value::String).collect()),
                    );
                }
                if let Some(p_obj) = payload.as_object() {
                    for (k, v) in p_obj {
                        if matches!(
                            k.as_str(),
                            "model"
                                | "prompt"
                                | "messages"
                                | "input"
                                | "stream"
                                | "tools"
                                | "tool_choice"
                                | "max_tokens"
                                | "max_completion_tokens"
                                | "max_output_tokens"
                                | "temperature"
                                | "top_p"
                                | "presence_penalty"
                                | "frequency_penalty"
                                | "response_format"
                                | "modalities"
                                | "store"
                                | "previous_response_id"
                                | "instructions"
                        ) || v.is_null()
                        {
                            continue;
                        }
                        img_obj.insert(k.clone(), v.clone());
                    }
                }
                if let Some(t_obj) = tool_opts.as_ref().and_then(|t| t.as_object()) {
                    for (k, v) in t_obj {
                        if !v.is_null() && !img_obj.contains_key(k) {
                            img_obj.insert(k.clone(), v.clone());
                        }
                    }
                }
                normalized_req = Value::Object(img_obj);
            } else {
                if payload
                    .get("response_format")
                    .and_then(|v| v.as_str())
                    .map_or(false, |s| s.eq_ignore_ascii_case("b64_json"))
                {
                    caller_wants_b64 = true;
                }
                normalized_req = payload;
            }
        }
    }

    // Content guard evaluation
    {
        let guard = state.cfg.active_content_guard();
        if guard.config.enabled {
            let guard_txt = crate::moderation::extract_guard_text_from_json(&normalized_req);
            let verdict = crate::moderation::evaluate_content_guard(
                &guard,
                &state.http,
                &guard_txt,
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
                        if model_name.is_empty() { &route_cfg.id } else { &model_name },
                        verdict.stage,
                        verdict.reason
                    ),
                );
                let is_gem = matches!(caller_proto, AsyncCallerProtocol::Gemini { .. });
                return crate::moderation::build_guard_block_response(is_gem, &guard.config, &verdict.reason);
            }
        }
    }

    let prompt_for_usage = normalized_req
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (upstream_payload, has_refs) =
        match prepare_declarative_async_image_json(normalized_req, rule, state, public_origin).await {
            Ok(v) => v,
            Err(msg) => {
                let is_gem = matches!(caller_proto, AsyncCallerProtocol::Gemini { .. });
                return build_oai_or_gem_error(is_gem, StatusCode::BAD_REQUEST, &msg, "invalid_request_error");
            }
        };

    let input_media_cnt = if has_refs { 1 } else { 0 };
    let submit_sub_path = rule.image_async.resolve_submit_path(has_refs, &model_name);
    let submit_bytes = Bytes::from(serde_json::to_vec(&upstream_payload).unwrap_or_default());
    let timeout_ms = state.cfg.effective_route_upstream_timeout_ms(route_cfg);
    let extra_hdrs = rule.compat.extra_headers.clone();

    let send_submit = |orig: &str, bearer: &str, cur_model: &str, is_fb: bool| {
        let http = state.http.clone();
        let ops = state.ops.clone();
        let pfx = route_cfg.prefix.clone();
        let sub_p = rule.image_async.resolve_submit_path(has_refs, cur_model);
        let url = format!("{}{}", orig.trim_end_matches('/'), sub_p);
        let orig_s = orig.to_string();
        let auth_s = bearer.to_string();
        let body_cl = submit_bytes.clone();
        let xh = extra_hdrs.clone();
        async move {
            let up_guard = ops.begin_upstream_attempt(&orig_s, &pfx, is_fb);
            let mut rb = http
                .post(&url)
                .timeout(Duration::from_millis(timeout_ms.min(60_000)))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json")
                .body(body_cl);
            if !auth_s.is_empty() {
                rb = rb.header(header::AUTHORIZATION, auth_s);
            }
            for (hk, hv) in &xh {
                if !hk.trim().is_empty() && !hv.trim().is_empty() {
                    rb = rb.header(hk.trim(), hv.trim());
                }
            }
            match rb.send().await {
                Ok(r) => {
                    let code = r.status().as_u16();
                    let txt = r.text().await.unwrap_or_default();
                    if !(200..300).contains(&code) {
                        let is_safety = code == 451 || is_upstream_safety_block(&txt);
                        up_guard.finish(if is_safety { 451 } else { code }, code == 504, &txt);
                    } else {
                        up_guard.finish(code, false, "");
                    }
                    Ok((code, txt))
                }
                Err(e) => {
                    let is_to = e.is_timeout();
                    let st = if is_to { 504 } else { 502 };
                    up_guard.finish(st, is_to, &e.to_string());
                    Err(e)
                }
            }
        }
    };

    let mut winning_origin = upstream_origin.trim().trim_end_matches('/').to_string();
    let mut winning_auth = primary_auth.to_string();
    let mut winning_model = model_name.clone();
    let mut submit_resp_opt: Option<(u16, String)> = None;
    let mut primary_fail_reason = String::new();
    let mut primary_net_pub_err: Option<(StatusCode, &'static str)> = None;
    let mut primary_ops_fault = false;

    let (cap_ok, _) = state.ops.route_supports_model_fallback(route_cfg, &model_name);
    let can_failover = (route_cfg.enable_fallback || route_cfg.enable_reverse_fallback)
        && cap_ok
        && !headers.contains_key("x-upstream-origin");

    let mut handled_by_dispatcher = false;
    if !headers.contains_key("x-upstream-origin") {
        let mut plan = state
            .ops
            .begin_upstream_dispatch(route_cfg, &model_name, can_failover);
        if !plan.entries().is_empty() {
            handled_by_dispatcher = true;
            let explicit_grp = crate::relay::extract_request_group_tag(headers, &state.cfg);
            let raw_grp = explicit_grp
                .unwrap_or_else(|| if route_cfg.label.is_empty() { route_cfg.id.clone() } else { route_cfg.label.clone() });
            let pol_grp = crate::config::make_policy_group_key(site, &raw_grp);
            let max_attempts = route_cfg
                .effective_fallback_retries(rule.failover.max_retries)
                .max(plan.entries().len().min(6))
                .clamp(1, 8);
            let mut prev_key: Option<String> = None;
            let mut trigger_status: Option<u16> = None;
            let mut trigger_reason = String::new();
            let mut fb_lease: Option<crate::ops::FallbackLeaseGuard> = None;
            let mut fb_start_ms: Option<i64> = None;
            let mut rescued = false;
            let mut safety_451 = false;
            let mut last_fb_outcome = String::from("no_matching_pool");
            let mut first_origin = String::new();

            for _ in 0..max_attempts {
                let allow_lower = plan.attempt_count() == 0 || can_failover;
                let Some(target) = plan.next_target(trigger_status, &trigger_reason, prev_key.as_deref(), allow_lower) else {
                    break;
                };
                let is_primary_attempt = target.is_top_tier && !plan.had_skip() && plan.attempt_count() == 1;
                let is_error_cascade = !is_primary_attempt && (trigger_status.is_some() || !trigger_reason.is_empty());
                if is_error_cascade && fb_lease.is_none() {
                    let Ok(lease) = state.ops.try_acquire_fallback_lease(site, &pol_grp, &model_name) else {
                        break;
                    };
                    if !first_origin.is_empty() {
                        state.ops.record_upstream_failover_out(&first_origin);
                    }
                    fb_lease = Some(lease);
                    fb_start_ms = Some(now_unix_ms());
                }
                if first_origin.is_empty() {
                    first_origin = target.origin.clone();
                }

                let cand_auth = if !target.api_key.trim().is_empty() {
                    let k = target.api_key.trim().to_string();
                    if target.pool_id.is_none() {
                        prev_key = Some(k.clone());
                    }
                    format!("Bearer {}", k)
                } else if is_primary_attempt || target.is_top_tier {
                    primary_auth.to_string()
                } else {
                    fallback_auth.to_string()
                };
                let step_model = target
                    .model_map
                    .iter()
                    .find(|(k, _)| k.trim().eq_ignore_ascii_case(model_name.trim()))
                    .map(|(_, v)| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| model_name.clone());
                let hop_origin = target.origin.trim().trim_end_matches('/').to_string();

                match send_submit(&hop_origin, &cand_auth, &step_model, !is_primary_attempt).await {
                    Ok((code, txt)) => {
                        let parsed_opt = serde_json::from_str::<Value>(&txt).ok();
                        let emb = parsed_opt.as_ref().and_then(extract_embedded_upstream_error);
                        let bad_vendor_code = parsed_opt
                            .as_ref()
                            .and_then(|v| v.get("code").and_then(|c| c.as_i64()))
                            .map_or(false, |c| c != 200 && c != 1 && c != 0);
                        let task_id_check = parsed_opt.as_ref().and_then(|v| rule.image_async.extract_task_id(v));

                        if (200..300).contains(&code) && emb.is_none() && !bad_vendor_code && task_id_check.is_some() {
                            target.finish_circuit_guard(&state.ops, site, code, rule, "", "ok", &step_model);
                            winning_origin = hop_origin;
                            winning_auth = cand_auth;
                            winning_model = step_model;
                            submit_resp_opt = Some((code, txt));
                            if fb_start_ms.is_some() {
                                rescued = true;
                                last_fb_outcome = "ok".into();
                            }
                            break;
                        }
                        let eff_code = emb
                            .as_ref()
                            .map(|(c, _)| *c)
                            .unwrap_or(if (200..300).contains(&code) { 502 } else { code });
                        let ops_fault = if let Some(fault) = crate::config::detect_upstream_ops_fault(eff_code, &txt) {
                            if is_primary_attempt || submit_resp_opt.is_none() {
                                primary_ops_fault = true;
                            }
                            state.ops.spawn_upstream_ops_fault_alert(
                                site,
                                &route_cfg.label,
                                &step_model,
                                eff_code,
                                fault,
                                &txt,
                            );
                            true
                        } else {
                            false
                        };
                        let err_reason = crate::ops::format_upstream_error_reason(
                            eff_code,
                            &txt,
                            &state.cfg.scrubber,
                            Some(&hop_origin),
                        );
                        target.finish_circuit_guard(
                            &state.ops,
                            site,
                            eff_code,
                            rule,
                            &txt,
                            &err_reason,
                            &step_model,
                        );
                        if submit_resp_opt.is_none() || is_primary_attempt {
                            winning_origin = hop_origin;
                            winning_model = step_model.clone();
                            primary_fail_reason = err_reason.clone();
                            submit_resp_opt = Some((eff_code, txt.clone()));
                        } else {
                            last_fb_outcome = err_reason.clone();
                        }
                        let is_safety = eff_code == 451 || is_upstream_safety_block(&txt);
                        if is_safety {
                            submit_resp_opt = Some((451, txt));
                            safety_451 = true;
                            break;
                        }
                        let step_explicit = !rule.failover.matches_abort_keyword(&txt)
                            && plan.any_lower_tier_explicitly_matches(Some(eff_code), &err_reason);
                        let should_retry = can_failover
                            && (ops_fault
                                || step_explicit
                                || rule.failover.should_retry_on_error(eff_code, &txt, &step_model));
                        if !should_retry {
                            break;
                        }
                        trigger_status = Some(eff_code);
                        trigger_reason = err_reason;
                    }
                    Err(e) => {
                        let (pub_st, pub_msg) = crate::relay::classify_reqwest_transport_error(&e);
                        let err_reason =
                            crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&hop_origin));
                        target.finish_circuit_guard(
                            &state.ops,
                            site,
                            pub_st.as_u16(),
                            rule,
                            &err_reason,
                            &err_reason,
                            &step_model,
                        );
                        if primary_net_pub_err.is_none() || is_primary_attempt {
                            primary_net_pub_err = Some((pub_st, pub_msg));
                            primary_fail_reason = err_reason.clone();
                        } else {
                            last_fb_outcome = err_reason.clone();
                        }
                        if !can_failover {
                            break;
                        }
                        trigger_status = Some(pub_st.as_u16());
                        trigger_reason = err_reason;
                    }
                }
            }

            if let Some(fb_s) = fb_start_ms {
                let dur = (now_unix_ms() - fb_s).max(0) as u64;
                state.ops.record_fallback_end_with_detail(
                    site,
                    &pol_grp,
                    &model_name,
                    &primary_fail_reason,
                    &last_fb_outcome,
                    rescued,
                    safety_451,
                    dur,
                );
                state
                    .ops
                    .record_channel_fallback_outcome(&route_cfg.prefix, rescued, safety_451);
            }
        }
    }

    if !handled_by_dispatcher {
        match send_submit(&winning_origin, &winning_auth, &winning_model, false).await {
            Ok((code, txt)) => {
                let parsed_opt = serde_json::from_str::<Value>(&txt).ok();
                let emb = parsed_opt.as_ref().and_then(extract_embedded_upstream_error);
                let bad_vendor_code = parsed_opt
                    .as_ref()
                    .and_then(|v| v.get("code").and_then(|c| c.as_i64()))
                    .map_or(false, |c| c != 200 && c != 1 && c != 0);
                let task_id_check = parsed_opt.as_ref().and_then(|v| rule.image_async.extract_task_id(v));

                if (200..300).contains(&code) && emb.is_none() && !bad_vendor_code && task_id_check.is_some() {
                    submit_resp_opt = Some((code, txt));
                } else {
                    let eff_code = emb
                        .as_ref()
                        .map(|(c, _)| *c)
                        .unwrap_or(if (200..300).contains(&code) { 502 } else { code });
                    if let Some(fault) = crate::config::detect_upstream_ops_fault(eff_code, &txt) {
                        primary_ops_fault = true;
                        state.ops.spawn_upstream_ops_fault_alert(
                            site,
                            &route_cfg.label,
                            &model_name,
                            eff_code,
                            fault,
                            &txt,
                        );
                    }
                    submit_resp_opt = Some((eff_code, txt));
                }
            }
            Err(e) => {
                primary_net_pub_err = Some(crate::relay::classify_reqwest_transport_error(&e));
            }
        }
    }
    let _ = (primary_ops_fault, primary_fail_reason);

    let is_gem_caller = matches!(caller_proto, AsyncCallerProtocol::Gemini { .. });
    let Some((sub_code, sub_txt)) = submit_resp_opt else {
        let (st, msg) = primary_net_pub_err.unwrap_or((
            StatusCode::BAD_GATEWAY,
            "Upstream network transport error, please retry",
        ));
        return build_oai_or_gem_error(
            is_gem_caller,
            st,
            msg,
            if st == StatusCode::SERVICE_UNAVAILABLE { "server_error" } else { "api_error" },
        );
    };

    if sub_code == 451 || is_upstream_safety_block(&sub_txt) {
        let gcfg = &state.cfg.active_content_guard().config;
        return crate::moderation::build_upstream_safety_response(is_gem_caller, gcfg);
    }

    let sub_json = serde_json::from_str::<Value>(&sub_txt).unwrap_or(Value::Null);
    let Some(upstream_task_id) = (if (200..300).contains(&sub_code) {
        rule.image_async.extract_task_id(&sub_json)
    } else {
        None
    }) else {
        if crate::config::detect_upstream_ops_fault(sub_code, &sub_txt).is_some() {
            return build_oai_or_gem_error(
                is_gem_caller,
                StatusCode::SERVICE_UNAVAILABLE,
                "Image channel temporarily busy; please retry shortly",
                "server_error",
            );
        }
        let err_msg = rule
            .image_async
            .extract_error_message(&sub_json)
            .unwrap_or_else(|| sub_txt.clone());
        let scrubbed = scrub_async_image_error(&err_msg, &winning_model, state, &winning_origin);
        let out_st = StatusCode::from_u16(if (400..599).contains(&sub_code) { sub_code } else { 502 })
            .unwrap_or(StatusCode::BAD_GATEWAY);
        return build_oai_or_gem_error(is_gem_caller, out_st, &scrubbed, "api_error");
    };

    // Poll loop until terminal status (`completed` / `failed`) or `active_upstream_timeout_ms()`
    let poll_interval = Duration::from_millis(rule.image_async.poll_interval_ms.clamp(50, 15_000));
    let poll_method = reqwest::Method::from_bytes(rule.image_async.poll_method.trim().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let poll_sub_path = rule.image_async.resolve_poll_path(&upstream_task_id, &winning_model);
    let poll_url = format!("{}{}", winning_origin, poll_sub_path);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut consecutive_poll_errors = 0usize;
    let mut last_reported_pct = 0u64;
    let completed_poll_json: Value;

    loop {
        if tokio::time::Instant::now() >= deadline {
            return build_oai_or_gem_error(
                is_gem_caller,
                StatusCode::GATEWAY_TIMEOUT,
                "Upstream image generation timed out",
                "api_error",
            );
        }
        tokio::time::sleep(poll_interval).await;

        let mut prb = state
            .http
            .request(poll_method.clone(), &poll_url)
            .timeout(Duration::from_millis(25_000))
            .header(header::ACCEPT, "application/json");
        if !winning_auth.is_empty() {
            prb = prb.header(header::AUTHORIZATION, winning_auth.clone());
        }
        for (hk, hv) in &extra_hdrs {
            if !hk.trim().is_empty() && !hv.trim().is_empty() {
                prb = prb.header(hk.trim(), hv.trim());
            }
        }

        let resp = match prb.send().await {
            Ok(r) => r,
            Err(_) => {
                consecutive_poll_errors += 1;
                if consecutive_poll_errors >= 4 {
                    return build_oai_or_gem_error(
                        is_gem_caller,
                        StatusCode::BAD_GATEWAY,
                        "Upstream task status polling interrupted",
                        "api_error",
                    );
                }
                continue;
            }
        };

        let p_code = resp.status().as_u16();
        let p_txt = resp.text().await.unwrap_or_default();
        if p_code == 451 || is_upstream_safety_block(&p_txt) {
            let gcfg = &state.cfg.active_content_guard().config;
            return crate::moderation::build_upstream_safety_response(is_gem_caller, gcfg);
        }
        if !(200..300).contains(&p_code) {
            if matches!(p_code, 429 | 500 | 502 | 503 | 504) && consecutive_poll_errors < 4 {
                consecutive_poll_errors += 1;
                continue;
            }
            let scrubbed = scrub_async_image_error(&p_txt, &winning_model, state, &winning_origin);
            return build_oai_or_gem_error(
                is_gem_caller,
                StatusCode::from_u16(p_code).unwrap_or(StatusCode::BAD_GATEWAY),
                &scrubbed,
                "api_error",
            );
        }

        let Ok(p_json) = serde_json::from_str::<Value>(&p_txt) else {
            consecutive_poll_errors += 1;
            if consecutive_poll_errors >= 4 {
                return build_oai_or_gem_error(
                    is_gem_caller,
                    StatusCode::BAD_GATEWAY,
                    "Invalid JSON from upstream task poll",
                    "api_error",
                );
            }
            continue;
        };
        consecutive_poll_errors = 0;

        let raw_st = rule.image_async.extract_raw_status(&p_json).unwrap_or_default();
        let norm_st = rule.image_async.normalize_status(&raw_st);
        let pct = rule.image_async.extract_progress(&p_json, norm_st);

        match norm_st {
            "completed" => {
                completed_poll_json = p_json;
                break;
            }
            "failed" => {
                let raw_err = rule
                    .image_async
                    .extract_error_message(&p_json)
                    .unwrap_or_else(|| "Image generation failed".into());
                if is_upstream_safety_block(&raw_err) {
                    let gcfg = &state.cfg.active_content_guard().config;
                    return crate::moderation::build_upstream_safety_response(is_gem_caller, gcfg);
                }
                let scrubbed = scrub_async_image_error(&raw_err, &winning_model, state, &winning_origin);
                return build_oai_or_gem_error(is_gem_caller, StatusCode::BAD_REQUEST, &scrubbed, "invalid_request_error");
            }
            _ => {
                if let Some(ref bg_tid) = async_bg_task_id {
                    let clamped_pct = pct.min(99);
                    if clamped_pct > last_reported_pct || norm_st == "in_progress" && last_reported_pct == 0 {
                        last_reported_pct = clamped_pct.max(1);
                        if let Some(mut existing) = state.tasks.get(bg_tid).await {
                            existing["status"] = json!(norm_st);
                            existing["progress"] = json!(format!("{}%", clamped_pct));
                            let _ = state.tasks.put(bg_tid, existing).await;
                        }
                    }
                }
            }
        }
    }

    // Extract & concurrently rehost all output image URLs + optional grid_image_url into R2 / local storage
    let mut raw_urls = rule
        .image_async
        .extract_image_urls(&completed_poll_json, &rule.compat.response_image_paths);
    let raw_grid_url = rule.image_async.extract_grid_url(&completed_poll_json);
    if raw_urls.is_empty() {
        if let Some(ref g) = raw_grid_url {
            raw_urls.push(g.clone());
        }
    }
    if raw_urls.is_empty() {
        return build_oai_or_gem_error(
            is_gem_caller,
            StatusCode::BAD_GATEWAY,
            "Upstream task completed without returning any image URLs",
            "api_error",
        );
    }

    let folder = if route_cfg.folder.trim().is_empty() {
        "img"
    } else {
        route_cfg.folder.trim()
    };
    let sem = Arc::new(Semaphore::new(6));
    let item_futs = raw_urls.iter().map(|u| {
        let sem_cl = sem.clone();
        async move {
            let _permit = sem_cl.acquire().await.ok();
            fetch_and_rehost_one_image(state, route_cfg, u, caller_wants_b64, folder, public_origin).await
        }
    });
    let rehosted_results = join_all(item_futs).await;
    let mut data_items: Vec<Value> = Vec::with_capacity(rehosted_results.len());
    let mut first_rehost_err = String::new();
    for res in rehosted_results {
        match res {
            Ok(item) => data_items.push(item),
            Err(e) => {
                if first_rehost_err.is_empty() {
                    first_rehost_err = e;
                }
            }
        }
    }
    if data_items.is_empty() {
        return build_oai_or_gem_error(
            is_gem_caller,
            StatusCode::BAD_GATEWAY,
            if first_rehost_err.is_empty() {
                "Failed to rehost generated images"
            } else {
                &first_rehost_err
            },
            "api_error",
        );
    }

    let mut rehosted_grid: Option<String> = None;
    if !caller_wants_b64 {
        if let Some(ref g_url) = raw_grid_url {
            if let Ok(g_item) = fetch_and_rehost_one_image(state, route_cfg, g_url, false, folder, public_origin).await {
                rehosted_grid = g_item.get("url").and_then(|v| v.as_str()).map(|s| s.to_string());
            }
        }
    }

    let delivered = data_items.len();
    let mut out_json = json!({
        "created": (now_unix_ms() / 1000).max(0),
        "data": data_items,
        "delivered_n": delivered,
    });
    if let Some(grid_u) = rehosted_grid {
        out_json["grid_image_url"] = Value::String(grid_u);
    }

    let allow_usage_backfill = should_backfill_image_usage(headers, &state.cfg);
    ensure_openai_images_usage(&mut out_json, &prompt_for_usage, input_media_cnt, allow_usage_backfill);

    let _ = submit_sub_path;
    let resp_model = if model_name.is_empty() { &route_cfg.id } else { &model_name };
    match caller_proto {
        AsyncCallerProtocol::OpenAiImages => (StatusCode::OK, Json(out_json)).into_response(),
        AsyncCallerProtocol::OpenAiChat => format_bridged_images_as_chat(&out_json, resp_model, wants_stream),
        AsyncCallerProtocol::OpenAiResponses => format_bridged_images_as_responses(&out_json, resp_model, wants_stream),
        AsyncCallerProtocol::Gemini { inline_b64 } => {
            let force_gem_url = !matches!(route_cfg.kind, crate::config::RouteKind::OpenAi) && route_cfg.force_url;
            format_bridged_images_as_gemini(
                &out_json,
                resp_model,
                wants_stream,
                inline_b64,
                force_gem_url,
                state,
                route_cfg,
            )
            .await
        }
    }
}

fn build_oai_or_gem_error(is_gemini: bool, status: StatusCode, message: &str, err_type: &str) -> Response {
    if is_gemini {
        return (
            status,
            Json(json!({
                "error": {
                    "code": status.as_u16(),
                    "message": message,
                    "status": if status == StatusCode::BAD_REQUEST { "INVALID_ARGUMENT" } else { "INTERNAL" },
                }
            })),
        )
            .into_response();
    }
    json_error(status, message, err_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gemini_generate_content_extraction() {
        assert_eq!(
            match_gemini_image_action(&Method::POST, "/v1beta/models/async-art-v1:generateContent"),
            Some(("async-art-v1".to_string(), false))
        );
        let gem_body = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "text": "A watercolor castle" },
                    { "inlineData": { "mimeType": "image/png", "data": "aGVsbG8=" } }
                ]
            }],
            "generationConfig": {
                "responseModalities": ["TEXT"],
                "imageConfig": { "aspectRatio": "16:9" }
            }
        });
        let (oai_v, prompt, refs, inline_b64) =
            extract_gemini_generate_content_to_oai_json(&gem_body, "async-art-v1");
        assert_eq!(prompt, "A watercolor castle");
        assert_eq!(refs.len(), 1);
        assert!(!inline_b64);
        assert_eq!(oai_v["aspect_ratio"], "16:9");
    }
}
