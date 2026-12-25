use crate::config::{is_private_or_local_host, RouteConfig};
use crate::media::{build_multipart_body, decode_base64_flexible, parse_multipart_zero_copy, resolve_mime_and_ext};
use crate::ops::feishu::now_unix_ms;
use crate::ops::RequestTracker;
use crate::r2::MediaStorage;
use crate::relay::oai::resolve_to_public_media_url;
use crate::relay::{
    extract_embedded_upstream_error, json_error, lookup_model_map_ci, percent_decode_utf8, resolve_input_media_bytes,
    GatewayState, ResolvedMediaInput,
};
use crate::rules::RuleDef;
use crate::tasks::{TaskStore, VideoTaskBinding};
use axum::body::Body;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64_STD, Engine as _};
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
    Delete(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiVideoAction {
    Submit {
        api_ver: String,
        model: String,
    },
    Poll {
        api_ver: String,
        client_op_name: String,
        op_id: String,
    },
}

/// Detects standard OpenAI `/v1/videos` (and `/v1/video/generations`) sub-paths.
pub fn match_video_adapter_action(method: &Method, sub_path: &str) -> Option<VideoAdapterAction> {
    let clean = sub_path.trim().trim_end_matches('/');
    if *method == Method::POST {
        if clean == "/v1/videos" || clean == "/v1/video/generations" {
            return Some(VideoAdapterAction::Submit);
        }
        return None;
    }
    if *method == Method::DELETE {
        if let Some(rest) = clean.strip_prefix("/v1/videos/") {
            let id = percent_decode_utf8(rest.trim().trim_matches('/'));
            if !id.is_empty() && !id.contains('/') {
                return Some(VideoAdapterAction::Delete(id));
            }
        }
        return None;
    }
    if *method == Method::GET || *method == Method::HEAD {
        if let Some(rest) = clean.strip_prefix("/v1/videos/") {
            if let Some(tid) = rest.strip_suffix("/content") {
                let id = percent_decode_utf8(tid.trim().trim_matches('/'));
                if !id.is_empty() && !id.contains('/') {
                    return Some(VideoAdapterAction::Content(id));
                }
            } else if *method == Method::GET && !rest.is_empty() && !rest.contains('/') {
                return Some(VideoAdapterAction::Poll(percent_decode_utf8(rest)));
            }
        }
        if *method == Method::GET {
            if let Some(rest) = clean.strip_prefix("/v1/video/generations/") {
                if !rest.is_empty() && !rest.contains('/') {
                    return Some(VideoAdapterAction::Poll(percent_decode_utf8(rest)));
                }
            }
        }
    }
    None
}

/// Detects official Google Gemini / Veo `:predictLongRunning` and `/v1beta/operations/{id}`
/// (including `/v1beta/models/{model}/operations/{id}` and `/v1alpha/...`) sub-paths.
pub fn match_gemini_video_action(method: &Method, sub_path: &str) -> Option<GeminiVideoAction> {
    let clean = sub_path.trim().trim_end_matches('/');
    let (api_ver, after_ver) = if let Some(r) = clean.strip_prefix("/v1beta/") {
        ("v1beta", r)
    } else if let Some(r) = clean.strip_prefix("/v1alpha/") {
        ("v1alpha", r)
    } else if let Some(r) = clean.strip_prefix('/') {
        ("v1beta", r)
    } else {
        return None;
    };

    if *method == Method::POST {
        if let Some(models_tail) = after_ver.strip_prefix("models/") {
            let low_tail = models_tail.to_ascii_lowercase();
            if let Some(colon_idx) = low_tail.rfind(":predictlongrunning") {
                if colon_idx + ":predictlongrunning".len() == low_tail.len() {
                    let raw_model = models_tail[..colon_idx].trim().trim_matches('/');
                    if !raw_model.is_empty() && !raw_model.contains('/') {
                        return Some(GeminiVideoAction::Submit {
                            api_ver: api_ver.to_string(),
                            model: percent_decode_utf8(raw_model),
                        });
                    }
                }
            }
        }
        return None;
    }

    if *method == Method::GET {
        if let Some(op_tail) = after_ver.strip_prefix("operations/") {
            let decoded_id = percent_decode_utf8(op_tail.trim().trim_matches('/'));
            if !decoded_id.is_empty() && !decoded_id.contains('/') {
                return Some(GeminiVideoAction::Poll {
                    api_ver: api_ver.to_string(),
                    client_op_name: format!("operations/{}", decoded_id),
                    op_id: decoded_id,
                });
            }
        }
        if let Some(models_tail) = after_ver.strip_prefix("models/") {
            if let Some((m_part, op_tail)) = models_tail.split_once("/operations/") {
                let m_clean = percent_decode_utf8(m_part.trim().trim_matches('/'));
                let decoded_id = percent_decode_utf8(op_tail.trim().trim_matches('/'));
                if !m_clean.is_empty() && !decoded_id.is_empty() && !decoded_id.contains('/') {
                    return Some(GeminiVideoAction::Poll {
                        api_ver: api_ver.to_string(),
                        client_op_name: format!("models/{}/operations/{}", m_clean, decoded_id),
                        op_id: decoded_id,
                    });
                }
            }
        }
    }
    None
}

/// Extracts caller credentials across `Authorization: Bearer <key>`, `x-goog-api-key: <key>`,
/// and `?key=<key>`, returning `(bearer_header_value, raw_key)`.
pub fn extract_unified_caller_credentials(headers: &HeaderMap, query: &str) -> Option<(String, String)> {
    if let Some(auth_raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if let Some(rest) = auth_raw
            .strip_prefix("Bearer ")
            .or_else(|| auth_raw.strip_prefix("bearer "))
        {
            let k = rest.trim();
            if !k.is_empty() {
                return Some((format!("Bearer {}", k), k.to_string()));
            }
        }
        return Some((format!("Bearer {}", auth_raw), auth_raw.to_string()));
    }

    if let Some(gk) = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some((format!("Bearer {}", gk), gk.to_string()));
    }

    let q_key = query
        .trim_start_matches('?')
        .split('&')
        .find_map(|kv| kv.strip_prefix("key="))
        .map(|s| percent_decode_utf8(s.trim()))
        .unwrap_or_default();
    let q_trimmed = q_key.trim();
    if !q_trimmed.is_empty() {
        return Some((format!("Bearer {}", q_trimmed), q_trimmed.to_string()));
    }
    None
}

pub fn strip_bearer_prefix(auth: &str) -> String {
    let t = auth.trim();
    t.strip_prefix("Bearer ")
        .or_else(|| t.strip_prefix("bearer "))
        .unwrap_or(t)
        .trim()
        .to_string()
}

/// Resolves sticky `(bearer_auth, raw_key)` for a `VideoTaskBinding` without persisting plaintext API keys on disk.
pub fn resolve_bound_upstream_auth(
    state: &GatewayState,
    route_cfg: &RouteConfig,
    binding: &VideoTaskBinding,
    caller_bearer: &str,
) -> (String, String) {
    if !binding.pool_id.trim().is_empty() {
        if let Some(k) = state.ops.pool_auth_key_by_id(&binding.pool_id) {
            return (format!("Bearer {}", k), k);
        }
    }
    let b_orig = binding.upstream_origin.trim().trim_end_matches('/');
    if !b_orig.is_empty() {
        for step in &route_cfg.fallback_chain {
            if step.enabled
                && step.origin.trim().trim_end_matches('/').eq_ignore_ascii_case(b_orig)
                && !step.api_key.trim().is_empty()
            {
                let k = step.api_key.trim().to_string();
                return (format!("Bearer {}", k), k);
            }
        }
    }
    if binding.use_fallback_key {
        if let Some(k) = state.cfg.pick_fallback_key(None) {
            return (format!("Bearer {}", k), k);
        }
    }
    let raw = strip_bearer_prefix(caller_bearer);
    let bearer = if raw.is_empty() {
        String::new()
    } else {
        format!("Bearer {}", raw)
    };
    (bearer, raw)
}

fn resolve_record_poll_auth(
    state: &GatewayState,
    route_cfg: &RouteConfig,
    rec: &Value,
    caller_bearer: &str,
) -> (String, String) {
    let binding = VideoTaskBinding {
        route_prefix: route_cfg.prefix.clone(),
        raw_id: String::new(),
        upstream_op_name: String::new(),
        upstream_origin: rec
            .get("upstream_origin")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        pool_id: rec
            .get("backup_pool_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        use_fallback_key: rec.get("use_fallback_key").and_then(|v| v.as_bool()) == Some(true),
        self_pool_semantics: true,
        model: String::new(),
        auth_hash: String::new(),
        created_at: 0,
    };
    resolve_bound_upstream_auth(state, route_cfg, &binding, caller_bearer)
}

fn verify_record_auth(rec: &Value, raw_key: &str, caller_bearer: &str) -> bool {
    let Some(saved_hash) = rec.get("auth_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return true;
    };
    let h_raw = TaskStore::hash_auth(raw_key);
    if saved_hash == h_raw {
        return true;
    }
    let h_bearer = TaskStore::hash_auth(caller_bearer);
    saved_hash == h_bearer
}

pub fn gemini_json_error(status: StatusCode, message: &str, status_str: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "code": status.as_u16(),
                "message": message,
                "status": status_str,
            }
        })),
    )
        .into_response()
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

/// Converts Gemini `:predictLongRunning` `parameters` (`aspectRatio`, `resolution`, `durationSeconds`)
/// into OpenAI `/v1/videos` `(size, seconds)`.
pub fn gemini_params_to_openai_size_and_seconds(payload: &Value) -> (String, String) {
    let params = payload
        .get("parameters")
        .or_else(|| payload.get("generationConfig"))
        .or_else(|| payload.get("videoConfig"));
    let mut aspect = String::new();
    let mut resolution = String::new();
    let mut seconds = String::new();

    if let Some(p) = params {
        if let Some(a) = p
            .get("aspectRatio")
            .or_else(|| p.get("aspect_ratio"))
            .and_then(|v| v.as_str())
        {
            aspect = a.trim().to_string();
        }
        if let Some(r) = p.get("resolution").and_then(|v| v.as_str()) {
            resolution = r.trim().to_ascii_lowercase();
        }
        if let Some(d) = p
            .get("durationSeconds")
            .or_else(|| p.get("duration_seconds"))
            .or_else(|| p.get("seconds"))
        {
            if let Some(n) = d.as_i64() {
                if n > 0 {
                    seconds = n.to_string();
                }
            } else if let Some(s) = d.as_str() {
                let st = s.trim().trim_end_matches('s');
                if !st.is_empty() {
                    seconds = st.to_string();
                }
            }
        }
    }

    if resolution.contains('x') {
        return (resolution, seconds);
    }
    if aspect.is_empty() && resolution.is_empty() {
        return (String::new(), seconds);
    }
    let portrait = aspect == "9:16" || aspect.eq_ignore_ascii_case("portrait");
    let square = aspect == "1:1" || aspect.eq_ignore_ascii_case("square");
    let size = match resolution.as_str() {
        "360p" => {
            if portrait {
                "360x640"
            } else if square {
                "360x360"
            } else {
                "640x360"
            }
        }
        "1080p" => {
            if portrait {
                "1080x1920"
            } else if square {
                "1080x1080"
            } else {
                "1920x1080"
            }
        }
        "4k" | "2160p" => {
            if portrait {
                "2160x3840"
            } else if square {
                "2160x2160"
            } else {
                "3840x2160"
            }
        }
        _ => {
            if portrait {
                "720x1280"
            } else if square {
                "720x720"
            } else {
                "1280x720"
            }
        }
    };
    (size.to_string(), seconds)
}

/// Converts OpenAI `/v1/videos` `(size, seconds)` (plus optional explicit `aspect_ratio` / `resolution`)
/// into official Google Gemini `:predictLongRunning` `parameters`.
pub fn openai_size_and_seconds_to_gemini_params(
    size: &str,
    seconds: &str,
    explicit_aspect: &str,
    explicit_res: &str,
) -> Value {
    let mut params = serde_json::Map::new();
    let mut aspect = explicit_aspect.trim().to_string();
    let mut res = explicit_res.trim().to_string();

    let sz = size.trim().to_ascii_lowercase();
    if !sz.is_empty() {
        if let Some((w_str, h_str)) = sz.split_once('x') {
            if let (Ok(w), Ok(h)) = (w_str.trim().parse::<u32>(), h_str.trim().parse::<u32>()) {
                if w > 0 && h > 0 {
                    if aspect.is_empty() {
                        aspect = if h > w { "9:16".into() } else { "16:9".into() };
                    }
                    if res.is_empty() {
                        let max_e = w.max(h);
                        let min_e = w.min(h);
                        res = if max_e >= 3000 || min_e >= 2000 {
                            "4k".into()
                        } else if max_e >= 1900 || min_e >= 1000 {
                            "1080p".into()
                        } else if max_e <= 680 {
                            "360p".into()
                        } else {
                            "720p".into()
                        };
                    }
                }
            }
        } else if matches!(sz.as_str(), "16:9" | "9:16") && aspect.is_empty() {
            aspect = sz;
        } else if matches!(sz.as_str(), "360p" | "720p" | "1080p" | "4k") && res.is_empty() {
            res = sz;
        }
    }

    if !aspect.is_empty() {
        params.insert("aspectRatio".into(), Value::String(aspect));
    }
    if !res.is_empty() {
        params.insert("resolution".into(), Value::String(res));
    }
    let sec_trim = seconds.trim().trim_end_matches('s');
    if let Ok(sec_num) = sec_trim.parse::<i64>() {
        if (1..=120).contains(&sec_num) {
            params.insert("durationSeconds".into(), json!(sec_num));
        }
    }
    params.insert("sampleCount".into(), json!(1));
    Value::Object(params)
}

async fn parse_gemini_image_node(node: &Value, state: &GatewayState) -> Option<ResolvedMediaInput> {
    let target = node.get("image").unwrap_or(node);
    if let Some(s) = target.as_str() {
        return resolve_input_media_bytes(s, state).await;
    }
    let obj = target.as_object()?;

    // 1. Official Gemini `inlineData: { mimeType, data }` / `inline_data: { mime_type, data }`
    if let Some(inl) = obj.get("inlineData").or_else(|| obj.get("inline_data")) {
        let raw_b64 = inl.get("data").and_then(|v| v.as_str()).unwrap_or("").trim();
        if !raw_b64.is_empty() {
            let decoded = decode_base64_flexible(raw_b64).ok()?;
            let raw_mime = inl
                .get("mimeType")
                .or_else(|| inl.get("mime_type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let (mime, ext) = resolve_mime_and_ext(raw_mime, "", &decoded[..decoded.len().min(64)]);
            return Some(ResolvedMediaInput {
                bytes: Bytes::from(decoded),
                mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
                ext: if ext == "bin" { "png".into() } else { ext },
            });
        }
    }

    // 2. Vertex / `@google/genai` SDK `bytesBase64Encoded` + `mimeType`
    if let Some(raw_b64) = obj
        .get("bytesBase64Encoded")
        .or_else(|| obj.get("bytes_base64_encoded"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let decoded = decode_base64_flexible(raw_b64).ok()?;
        let raw_mime = obj
            .get("mimeType")
            .or_else(|| obj.get("mime_type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let (mime, ext) = resolve_mime_and_ext(raw_mime, "", &decoded[..decoded.len().min(64)]);
        return Some(ResolvedMediaInput {
            bytes: Bytes::from(decoded),
            mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
            ext: if ext == "bin" { "png".into() } else { ext },
        });
    }

    // 3. `fileData: { fileUri }` or `{ uri }` / `{ gcsUri }` (if HTTP/data:/local `/f/`)
    let uri_opt = obj
        .get("fileData")
        .or_else(|| obj.get("file_data"))
        .and_then(|fd| fd.get("fileUri").or_else(|| fd.get("file_uri")))
        .and_then(|v| v.as_str())
        .or_else(|| obj.get("uri").and_then(|v| v.as_str()))
        .or_else(|| obj.get("gcsUri").and_then(|v| v.as_str()))
        .or_else(|| obj.get("url").and_then(|v| v.as_str()));
    if let Some(u) = uri_opt {
        return resolve_input_media_bytes(u, state).await;
    }
    None
}

async fn extract_gemini_predict_inputs(payload: &Value, state: &GatewayState) -> (String, Vec<ResolvedMediaInput>) {
    let mut prompt = String::new();
    let mut media_list = Vec::new();

    if let Some(inst) = payload
        .get("instances")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
    {
        if let Some(p) = inst.get("prompt").and_then(|v| v.as_str()) {
            prompt = p.trim().to_string();
        }
        for key in ["image", "firstFrame", "first_frame"] {
            if let Some(node) = inst.get(key) {
                if let Some(res) = parse_gemini_image_node(node, state).await {
                    media_list.push(res);
                    break;
                }
            }
        }
        if let Some(refs) = inst
            .get("referenceImages")
            .or_else(|| inst.get("reference_images"))
            .and_then(|v| v.as_array())
        {
            for item in refs {
                if let Some(res) = parse_gemini_image_node(item, state).await {
                    media_list.push(res);
                }
            }
        }
        if let Some(lf) = inst.get("lastFrame").or_else(|| inst.get("last_frame")) {
            if let Some(res) = parse_gemini_image_node(lf, state).await {
                media_list.push(res);
            }
        }
    }
    if prompt.is_empty() {
        if let Some(p) = payload.get("prompt").and_then(|v| v.as_str()) {
            prompt = p.trim().to_string();
        }
    }
    if let Some(neg) = payload
        .pointer("/parameters/negativePrompt")
        .or_else(|| payload.pointer("/parameters/negative_prompt"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if prompt.is_empty() {
            prompt = format!("Negative prompt: {}", neg);
        } else {
            prompt = format!("{}\n\nNegative prompt: {}", prompt, neg);
        }
    }

    (prompt, media_list)
}

/// Normalizes any non-standard image nodes (`bytesBase64Encoded` or external HTTP `uri`) inside
/// a native Gemini `:predictLongRunning` JSON request into official `inlineData` so both Google
/// Gemini API and AS2API accept it seamlessly.
async fn normalize_native_gemini_predict_payload(payload: &mut Value, state: &GatewayState) {
    let Some(instances) = payload.get_mut("instances").and_then(|v| v.as_array_mut()) else {
        return;
    };
    for inst in instances.iter_mut() {
        let Some(inst_obj) = inst.as_object_mut() else {
            continue;
        };
        for key in ["image", "lastFrame"] {
            if let Some(node) = inst_obj.get(key).cloned() {
                let already_std = node.get("inlineData").is_some()
                    || node
                        .get("fileData")
                        .and_then(|fd| fd.get("fileUri"))
                        .and_then(|v| v.as_str())
                        .map(|u| !u.starts_with("data:"))
                        .unwrap_or(false);
                if !already_std {
                    if let Some(res) = parse_gemini_image_node(&node, state).await {
                        inst_obj.insert(
                            key.to_string(),
                            json!({
                                "inlineData": {
                                    "mimeType": res.mime,
                                    "data": B64_STD.encode(&res.bytes),
                                }
                            }),
                        );
                    }
                }
            }
        }
        if let Some(refs) = inst_obj.get_mut("referenceImages").and_then(|v| v.as_array_mut()) {
            for item in refs.iter_mut() {
                let has_std = item.pointer("/image/inlineData").is_some() || item.pointer("/image/fileData").is_some();
                if !has_std {
                    if let Some(res) = parse_gemini_image_node(item, state).await {
                        if let Some(m) = item.as_object_mut() {
                            m.insert(
                                "image".into(),
                                json!({
                                    "inlineData": {
                                        "mimeType": res.mime,
                                        "data": B64_STD.encode(&res.bytes),
                                    }
                                }),
                            );
                            if !m.contains_key("referenceType") {
                                m.insert("referenceType".into(), Value::String("asset".into()));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn build_openai_video_response(rec: &Value) -> Value {
    let id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let created_at = rec
        .get("created_at")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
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

fn build_gemini_operation_response(
    rec: &Value,
    client_op_name: &str,
    public_origin: &str,
    route_prefix: &str,
) -> Value {
    let id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let op_name = if !client_op_name.trim().is_empty() {
        client_op_name.trim().to_string()
    } else {
        format!("operations/{}", id)
    };
    let status = rec.get("status").and_then(|v| v.as_str()).unwrap_or("queued");
    if status == "failed" {
        let err_msg = rec.get("error_message").and_then(|v| v.as_str()).unwrap_or("");
        return json!({
            "name": op_name,
            "done": true,
            "error": {
                "code": 13,
                "message": if err_msg.is_empty() { "Upstream video generation failed" } else { err_msg },
                "status": "INTERNAL",
            }
        });
    }
    if status == "completed" {
        let mut urls: Vec<String> = rec
            .get("video_urls")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if urls.is_empty() {
            let single = rec
                .get("video_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !single.is_empty() {
                urls.push(single);
            } else if !id.is_empty() {
                urls.push(format!(
                    "{}{}/v1/videos/{}/content",
                    public_origin.trim_end_matches('/'),
                    route_prefix,
                    id
                ));
            }
        }
        let samples: Vec<Value> = urls
            .into_iter()
            .map(|u| {
                json!({
                    "video": {
                        "uri": u,
                        "mimeType": "video/mp4",
                    }
                })
            })
            .collect();
        return json!({
            "name": op_name,
            "done": true,
            "response": {
                "@type": "type.googleapis.com/google.ai.generativelanguage.v1beta.PredictLongRunningResponse",
                "generateVideoResponse": {
                    "generatedSamples": samples,
                }
            }
        });
    }

    json!({
        "name": op_name,
        "done": false,
    })
}

async fn maybe_solidify_video_url(
    state: &GatewayState,
    rule: &RuleDef,
    route_cfg: &RouteConfig,
    raw_url: &str,
    upstream_origin: &str,
    upstream_bearer: &str,
    upstream_raw_key: &str,
    force_auth_ingest: bool,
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
    let should_rehost = vmode != "passthrough"
        && (vmode == "force_r2" || vmode == "force_rehost" || rehost_on)
        && !route_cfg.keep_external_url
        && (resolved_url.starts_with("http://") || resolved_url.starts_with("https://"));

    if !should_rehost {
        return resolved_url;
    }

    let skip_trusted = !force_auth_ingest && vmode != "force_r2";
    let same_host = Url::parse(upstream_origin)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default();
    let target_host = Url::parse(&resolved_url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default();
    let attach_auth = force_auth_ingest || (!same_host.is_empty() && same_host == target_host);

    let mut hdrs = HashMap::new();
    if attach_auth {
        if !upstream_bearer.is_empty() {
            hdrs.insert("Authorization".to_string(), upstream_bearer.to_string());
        }
        if !upstream_raw_key.is_empty() {
            hdrs.insert("x-goog-api-key".to_string(), upstream_raw_key.to_string());
        }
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
        .ingest_external_media_url(
            &resolved_url,
            folder_hint,
            if hdrs.is_empty() { None } else { Some(&hdrs) },
            skip_trusted,
            public_origin,
        )
        .await
    {
        Ok(meta) if !meta.url.trim().is_empty() => meta.url,
        _ => resolved_url,
    }
}

async fn store_inline_base64_video(state: &GatewayState, b64_raw: &str, mime_hint: &str, public_origin: &str) -> Option<String> {
    let decoded = decode_base64_flexible(b64_raw.trim()).ok()?;
    if decoded.is_empty() {
        return None;
    }
    let (mime, ext) = resolve_mime_and_ext(
        if mime_hint.trim().is_empty() { "video/mp4" } else { mime_hint },
        "video.mp4",
        &decoded[..decoded.len().min(64)],
    );
    let eff_ext = if ext == "bin" { "mp4" } else { &ext };
    let eff_mime = if mime == "application/octet-stream" { "video/mp4" } else { &mime };
    let key = MediaStorage::make_object_key(eff_ext);
    state
        .storage
        .put_media_object(&key, Bytes::from(decoded), eff_mime)
        .await
        .ok()?;
    let base_pub = {
        let m = state.cfg.active_public_media_origin();
        if !m.is_empty() {
            m
        } else {
            public_origin.trim_end_matches('/').to_string()
        }
    };
    Some(format!("{}/f/{}", base_pub.trim_end_matches('/'), key))
}

/// Extracts completed video URLs (and materializes any Vertex-style inline `bytesBase64Encoded` MP4s)
/// from a Google Gemini / Veo `Operation` JSON response.
/// When R2 video rehosting is disabled (`video_delivery_mode = "passthrough"` or `video_rehost_enabled = false`),
/// any upstream-origin file URI (such as AS2API's `/v1beta/files/{id}:download?alt=media` backed by the account's
/// Google Drive) is rewritten to the gateway's own route prefix and pinned via `VideoTaskBinding` so downstream
/// clients stream directly from the account's cloud drive without uploading to R2 or leaking the internal upstream IP.
#[allow(clippy::too_many_arguments)]
pub async fn extract_and_solidify_gemini_operation_videos(
    parsed: &mut Value,
    state: &GatewayState,
    rule: &RuleDef,
    route_cfg: &RouteConfig,
    upstream_origin: &str,
    upstream_bearer: &str,
    upstream_raw_key: &str,
    pool_id: &str,
    use_fallback_key: bool,
    public_origin: &str,
) -> (Vec<String>, Vec<String>) {
    let mut out_urls = Vec::new();
    let mut raw_upstream_urls = Vec::new();
    let clean_up_origin = upstream_origin.trim().trim_end_matches('/');

    // Materialize any inline `bytesBase64Encoded` video objects into public `/f/{key}` URLs first
    for arr_ptr in [
        "/response/generateVideoResponse/generatedSamples",
        "/response/generatedVideos",
        "/response/videos",
    ] {
        if let Some(arr) = parsed.pointer_mut(arr_ptr).and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                let vid_node = if item.get("video").is_some() {
                    match item.get_mut("video") {
                        Some(v) => v,
                        None => item,
                    }
                } else {
                    item
                };
                if let Some(vobj) = vid_node.as_object_mut() {
                    let has_uri = vobj
                        .get("uri")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);
                    if !has_uri {
                        if let Some(b64) = vobj
                            .get("bytesBase64Encoded")
                            .or_else(|| vobj.get("bytes_base64_encoded"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                        {
                            let mime = vobj
                                .get("mimeType")
                                .and_then(|v| v.as_str())
                                .unwrap_or("video/mp4")
                                .to_string();
                            if let Some(stored_u) = store_inline_base64_video(state, &b64, &mime, public_origin).await {
                                vobj.remove("bytesBase64Encoded");
                                vobj.remove("bytes_base64_encoded");
                                vobj.insert("uri".into(), Value::String(stored_u));
                                if !vobj.contains_key("mimeType") {
                                    vobj.insert("mimeType".into(), Value::String("video/mp4".into()));
                                }
                            }
                        }
                    } else if let Some(rel_u) = vobj.get("uri").and_then(|v| v.as_str()).map(|s| s.trim().to_string()) {
                        if rel_u.starts_with('/') {
                            vobj.insert(
                                "uri".into(),
                                Value::String(format!("{}{}", clean_up_origin, rel_u)),
                            );
                        }
                    }
                }
            }
        }
    }

    // Run standard 24h R2 / local video solidification & internal leak-key scrubbing across the tree
    let _ = crate::relay::cdn::solidify_video_response_json(
        parsed,
        state,
        route_cfg,
        rule,
        clean_up_origin,
        upstream_bearer,
        upstream_raw_key,
        public_origin,
    )
    .await;

    let now_sec = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let up_slash = format!("{}/", clean_up_origin);
    let clean_pub = public_origin.trim().trim_end_matches('/');

    for arr_ptr in [
        "/response/generateVideoResponse/generatedSamples",
        "/response/generatedVideos",
        "/response/videos",
    ] {
        if let Some(arr) = parsed.pointer_mut(arr_ptr).and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                let mut target_key: Option<(&str, String)> = None;
                if let Some(u) = item
                    .pointer("/video/uri")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    target_key = Some(("video_uri", u));
                } else if let Some(u) = item
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    target_key = Some(("uri", u));
                } else if let Some(u) = item
                    .get("gcsUri")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    target_key = Some(("gcsUri", u));
                }

                if let Some((kind, raw_u)) = target_key {
                    if !raw_upstream_urls.contains(&raw_u) {
                        raw_upstream_urls.push(raw_u.clone());
                    }
                    let mut final_u = raw_u.clone();
                    if !route_cfg.keep_external_url && !clean_up_origin.is_empty() && raw_u.starts_with(&up_slash) {
                        let suffix = &raw_u[clean_up_origin.len()..]; // starts with '/'
                        let sub_only = suffix.split('?').next().unwrap_or(suffix);
                        if !sub_only.is_empty() {
                            let _ = state
                                .tasks
                                .put_video_binding(&VideoTaskBinding {
                                    route_prefix: route_cfg.prefix.clone(),
                                    raw_id: format!("file:{}", sub_only),
                                    upstream_op_name: sub_only.to_string(),
                                    upstream_origin: clean_up_origin.to_string(),
                                    pool_id: pool_id.to_string(),
                                    use_fallback_key,
                                    self_pool_semantics: true,
                                    model: String::new(),
                                    auth_hash: String::new(),
                                    created_at: now_sec,
                                })
                                .await;
                        }
                        final_u = format!("{}{}{}", clean_pub, route_cfg.prefix, suffix);
                        if kind == "video_uri" {
                            if let Some(vobj) = item.get_mut("video").and_then(|v| v.as_object_mut()) {
                                vobj.insert("uri".into(), Value::String(final_u.clone()));
                            }
                        } else if let Some(iobj) = item.as_object_mut() {
                            iobj.insert(kind.into(), Value::String(final_u.clone()));
                        }
                    }
                    if !out_urls.contains(&final_u) {
                        out_urls.push(final_u);
                    }
                }
            }
        }
    }
    (out_urls, raw_upstream_urls)
}

pub fn is_gemini_files_sub_path(sub_path: &str) -> bool {
    let low = sub_path.to_ascii_lowercase();
    low.starts_with("/v1beta/files")
        || low.starts_with("/upload/v1beta/files")
        || low.starts_with("/v1alpha/files")
        || low.starts_with("/upload/v1alpha/files")
}

/// Streams Gemini Files API uploads & downloads (`/v1beta/files/{id}:download?alt=media`, `/upload/v1beta/files`),
/// honoring sticky `VideoTaskBinding` (`file:/v1beta/files/...`) so account Google Drive video streams hit
/// the exact originating AS2API pool without R2 storage or internal origin exposure.
#[allow(clippy::too_many_arguments)]
pub async fn handle_gemini_files_passthrough(
    state: &GatewayState,
    method: &Method,
    headers: &HeaderMap,
    raw_bytes: Bytes,
    route_cfg: &RouteConfig,
    sub_path: &str,
    query: &str,
    default_upstream_origin: &str,
    default_bearer: &str,
    default_goog_key: &str,
    caller_bearer: &str,
    public_origin: &str,
    tracker: &mut RequestTracker,
) -> Response {
    tracker.set_model("gemini-files");
    let mut eff_origin = default_upstream_origin.trim().trim_end_matches('/').to_string();
    let mut eff_bearer = default_bearer.to_string();
    let mut eff_goog_key = default_goog_key.to_string();

    if let Some(bound) = state
        .tasks
        .get_video_binding(&route_cfg.prefix, &format!("file:{}", sub_path))
        .await
    {
        if !bound.upstream_origin.trim().is_empty() {
            eff_origin = bound.upstream_origin.trim().trim_end_matches('/').to_string();
        }
        let (br, rk) = resolve_bound_upstream_auth(state, route_cfg, &bound, caller_bearer);
        if !br.is_empty() {
            eff_bearer = br;
        }
        if !rk.is_empty() {
            eff_goog_key = rk;
        }
    }

    let clean_q = if query.contains("key=") {
        let kept: Vec<&str> = query
            .trim_start_matches('?')
            .split('&')
            .filter(|kv| !kv.is_empty() && !kv.starts_with("key="))
            .collect();
        if kept.is_empty() {
            String::new()
        } else {
            format!("?{}", kept.join("&"))
        }
    } else {
        query.to_string()
    };

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut rb = state
        .http
        .request(req_method, format!("{}{}{}", eff_origin, sub_path, clean_q))
        .timeout(std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg)));
    if !eff_bearer.is_empty() {
        rb = rb.header("Authorization", &eff_bearer);
    }
    if !eff_goog_key.is_empty() {
        rb = rb.header("x-goog-api-key", &eff_goog_key);
    }
    if let Some(ct) = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        rb = rb.header("Content-Type", ct);
    }
    if let Some(rng) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if !rng.trim().is_empty() {
            rb = rb.header("Range", rng.trim());
        }
    }
    for (hk, hv) in headers {
        if hk.as_str().starts_with("x-goog-upload-") {
            if let Ok(vs) = hv.to_str() {
                rb = rb.header(hk.as_str(), vs);
            }
        }
    }
    if *method != Method::GET && *method != Method::HEAD && *method != Method::DELETE {
        rb = rb.body(raw_bytes);
    }

    let file_resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&eff_origin));
            return json_error(StatusCode::BAD_GATEWAY, &msg, "api_error");
        }
    };
    let st = StatusCode::from_u16(file_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(st);
    if let Some(ct) = file_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    for passthrough_hdr in ["content-disposition", "content-range", "accept-ranges", "content-length"] {
        if let Some(hv) = file_resp.headers().get(passthrough_hdr).and_then(|v| v.to_str().ok()) {
            builder = builder.header(passthrough_hdr, hv);
        }
    }
    for (hk, hv) in file_resp.headers() {
        let lk = hk.as_str().to_ascii_lowercase();
        if lk.starts_with("x-goog-upload-") {
            if let Ok(vs) = hv.to_str() {
                if lk == "x-goog-upload-url" && vs.starts_with(&format!("{}/", eff_origin)) {
                    let rewritten = format!(
                        "{}{}{}",
                        public_origin.trim_end_matches('/'),
                        route_cfg.prefix,
                        &vs[eff_origin.len()..]
                    );
                    builder = builder.header(hk.as_str(), rewritten);
                } else {
                    builder = builder.header(hk.as_str(), vs);
                }
            }
        }
    }
    if !st.is_success() {
        let err_txt = file_resp.text().await.unwrap_or_default();
        let scrubbed = state.cfg.scrub_text(&err_txt, Some(&eff_origin));
        return crate::relay::finalize_response(builder, Body::from(scrubbed));
    }
    if *method == Method::HEAD {
        return crate::relay::finalize_response(builder, Body::empty());
    }
    crate::relay::finalize_response(builder, Body::from_stream(file_resp.bytes_stream()))
}

struct WinningVideoSubmit {
    raw_text: String,
    origin: String,
    bearer_auth: String,
    raw_key: String,
    pool_id: String,
    used_fallback_key: bool,
    effective_model: String,
}

#[allow(clippy::too_many_arguments)]
async fn execute_video_submit_with_failover<F>(
    state: &GatewayState,
    headers: &HeaderMap,
    route_cfg: &RouteConfig,
    rule: &RuleDef,
    primary_origin: &str,
    primary_bearer: &str,
    primary_pool_id: &str,
    caller_bearer: &str,
    base_model: &str,
    mapped_primary_model: &str,
    attach_goog_key: bool,
    gemini_err_style: bool,
    site: &str,
    build_attempt: F,
) -> Result<WinningVideoSubmit, Response>
where
    F: Fn(&str) -> (String, String, Bytes),
{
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

    let effective_chain = state.ops.configured_fallback_chain(route_cfg);
    let has_route_fb_targets = !effective_chain.is_empty() || !state.ops.route_fallback_targets(route_cfg).is_empty();
    if has_route_fb_targets || explicit_group_tag.is_some() {
        state
            .ops
            .note_seen_policy_entities(fb_grp, mapped_primary_model, explicit_group_tag.is_some());
    }
    let (cap_ok, _) = state.ops.route_supports_model_fallback(route_cfg, mapped_primary_model);
    let can_failover = cap_ok
        && route_cfg.enable_fallback
        && !effective_chain.is_empty()
        && state.cfg.controls.read().fallback_enabled;

    let send_one = |orig: &str, bearer_val: &str, raw_k: &str, sub_p: &str, ct_val: &str, body_val: Bytes, is_fb: bool| {
        let target_url = format!("{}{}", orig.trim_end_matches('/'), sub_p);
        let http_cl = state.http.clone();
        let ops_cl = state.ops.clone();
        let orig_s = orig.to_string();
        let pfx_s = route_cfg.prefix.clone();
        let bearer_s = bearer_val.to_string();
        let gk_s = raw_k.to_string();
        let ct_s = ct_val.to_string();
        let body_cl = body_val;
        let xh = rule.compat.extra_headers.clone();
        let req_to = std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg));
        async move {
            let up_guard = ops_cl.begin_upstream_attempt(&orig_s, &pfx_s, is_fb);
            let make_rb = |force_fresh: bool| {
                let client: &reqwest::Client = if force_fresh {
                    crate::relay::fresh_relay_http_client()
                } else {
                    &http_cl
                };
                let mut rb = client
                    .post(&target_url)
                    .timeout(req_to)
                    .header("Content-Type", &ct_s)
                    .header("Accept", "application/json")
                    .body(body_cl.clone());
                if force_fresh {
                    rb = rb.header("Connection", "close");
                }
                if !bearer_s.is_empty() {
                    rb = rb.header("Authorization", &bearer_s);
                }
                if attach_goog_key && !gk_s.is_empty() {
                    rb = rb.header("x-goog-api-key", &gk_s);
                }
                for (hk, hv) in &xh {
                    if !hk.trim().is_empty() && !hv.trim().is_empty() {
                        rb = rb.header(hk.trim(), hv.trim());
                    }
                }
                rb
            };
            let t0 = std::time::Instant::now();
            let res = match make_rb(false).send().await {
                Ok(r) => Ok(r),
                Err(e) if t0.elapsed() < std::time::Duration::from_millis(2500) && !crate::relay::is_reqwest_timeout(&e) => {
                    match make_rb(true).send().await {
                        Ok(r) => Ok(r),
                        Err(e2) if e2.is_connect() && t0.elapsed() < std::time::Duration::from_millis(2000) => {
                            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                            make_rb(true).send().await
                        }
                        Err(e2) => Err(e2),
                    }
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

    let mut primary_fail_reason = String::new();
    let mut primary_err_resp: Option<(StatusCode, String)> = None;
    let mut primary_ops_fault = false;

    if !headers.contains_key("x-upstream-origin") {
        let mut plan = state
            .ops
            .begin_upstream_dispatch(route_cfg, mapped_primary_model, can_failover);
        if !plan.entries().is_empty() {
            let max_attempts = route_cfg
                .effective_fallback_retries(rule.failover.max_retries)
                .max(plan.entries().len().min(6))
                .clamp(1, 8);
            let mut prev_key: Option<String> = None;
            let mut trigger_status: Option<u16> = None;
            let mut trigger_reason = String::new();
            let mut fb_lease: Option<crate::ops::FallbackLeaseGuard> = None;
            let mut fb_start_ms: Option<i64> = None;
            let mut last_fb_outcome = String::from("no_matching_pool");
            let mut safety_451 = false;
            let mut first_attempt_origin = String::new();

            for _ in 0..max_attempts {
                let allow_lower = plan.attempt_count() == 0 || can_failover;
                let Some(target) = plan.next_target(trigger_status, &trigger_reason, prev_key.as_deref(), allow_lower) else {
                    break;
                };
                let is_primary_attempt = target.is_top_tier && !plan.had_skip() && plan.attempt_count() == 1;
                let is_error_cascade = !is_primary_attempt && trigger_status.is_some() || !trigger_reason.is_empty();
                if is_error_cascade && fb_lease.is_none() {
                    let Ok(lease) = state.ops.try_acquire_fallback_lease(site, fb_grp, mapped_primary_model) else {
                        break;
                    };
                    if !first_attempt_origin.is_empty() {
                        state.ops.record_upstream_failover_out(&first_attempt_origin);
                    }
                    fb_lease = Some(lease);
                    fb_start_ms = Some(now_unix_ms());
                }
                if first_attempt_origin.is_empty() {
                    first_attempt_origin = target.origin.clone();
                }

                let cand_pool_id = target.pool_id.clone().unwrap_or_default();
                let mut used_global_fb_key = false;
                let (cand_bearer, cand_raw_k) = if !target.api_key.trim().is_empty() {
                    let k = target.api_key.trim().to_string();
                    if cand_pool_id.is_empty() {
                        prev_key = Some(k.clone());
                        if target.entry.api_key.trim() != k {
                            used_global_fb_key = true;
                        }
                    }
                    (format!("Bearer {}", k), k)
                } else {
                    (caller_bearer.to_string(), strip_bearer_prefix(caller_bearer))
                };

                let step_model = target
                    .model_map
                    .iter()
                    .find(|(k, _)| {
                        k.trim().eq_ignore_ascii_case(base_model)
                            || k.trim().eq_ignore_ascii_case(mapped_primary_model)
                    })
                    .map(|(_, v)| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| mapped_primary_model.to_string());

                let (hop_path, hop_ct, hop_body) = build_attempt(&step_model);
                let hop_origin = target.origin.clone();
                match send_one(&hop_origin, &cand_bearer, &cand_raw_k, &hop_path, &hop_ct, hop_body, !is_primary_attempt).await {
                    Ok(r) => {
                        let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                        let txt = r.text().await.unwrap_or_default();
                        let emb_err = if st.is_success() {
                            serde_json::from_str::<Value>(&txt)
                                .ok()
                                .and_then(|v| extract_embedded_upstream_error(&v))
                        } else {
                            None
                        };
                        if st.is_success() && emb_err.is_none() {
                            target.finish_circuit_guard(&state.ops, site, st.as_u16(), rule, "", "ok", &step_model);
                            if let Some(fb_s) = fb_start_ms {
                                let dur = (now_unix_ms() - fb_s).max(0) as u64;
                                state.ops.record_fallback_end_with_detail(
                                    site,
                                    fb_grp,
                                    mapped_primary_model,
                                    &primary_fail_reason,
                                    "ok",
                                    true,
                                    false,
                                    dur,
                                );
                                state.ops.record_channel_fallback_outcome(&route_cfg.prefix, true, false);
                            }
                            return Ok(WinningVideoSubmit {
                                raw_text: txt,
                                origin: hop_origin.trim().trim_end_matches('/').to_string(),
                                bearer_auth: cand_bearer,
                                raw_key: cand_raw_k,
                                pool_id: cand_pool_id,
                                used_fallback_key: used_global_fb_key,
                                effective_model: step_model,
                            });
                        }
                        let code = emb_err.map(|(c, _)| c).unwrap_or(st.as_u16());
                        let eff_st = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
                        let ops_fault = if let Some(fault) = crate::config::detect_upstream_ops_fault(code, &txt) {
                            if is_primary_attempt || primary_err_resp.is_none() {
                                primary_ops_fault = true;
                            }
                            state.ops.spawn_upstream_ops_fault_alert(
                                site,
                                &route_cfg.label,
                                &step_model,
                                code,
                                fault,
                                &txt,
                            );
                            true
                        } else {
                            false
                        };
                        let err_reason = crate::ops::format_upstream_error_reason(
                            code,
                            &txt,
                            &state.cfg.scrubber,
                            Some(&hop_origin),
                        );
                        target.finish_circuit_guard(
                            &state.ops,
                            site,
                            code,
                            rule,
                            &txt,
                            &err_reason,
                            &step_model,
                        );
                        if primary_err_resp.is_none() || is_primary_attempt {
                            primary_fail_reason = err_reason.clone();
                            primary_err_resp = Some((eff_st, txt.clone()));
                        } else {
                            last_fb_outcome = err_reason.clone();
                        }
                        if code == 451 {
                            primary_err_resp = Some((StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, txt));
                            safety_451 = true;
                            break;
                        }
                        let step_explicit = !rule.failover.matches_abort_keyword(&txt)
                            && plan.any_lower_tier_explicitly_matches(Some(code), &err_reason);
                        let should_retry = can_failover
                            && (ops_fault
                                || step_explicit
                                || rule.failover.should_retry_on_error(code, &txt, &step_model));
                        if !should_retry {
                            break;
                        }
                        trigger_status = Some(code);
                        trigger_reason = err_reason;
                    }
                    Err(e) => {
                        let (pub_st, _) = crate::relay::classify_reqwest_transport_error(&e);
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
                        if primary_fail_reason.is_empty() || is_primary_attempt {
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
                    fb_grp,
                    mapped_primary_model,
                    &primary_fail_reason,
                    &last_fb_outcome,
                    false,
                    safety_451,
                    dur,
                );
                state
                    .ops
                    .record_channel_fallback_outcome(&route_cfg.prefix, false, safety_451);
            }

            if primary_ops_fault {
                return Err(if gemini_err_style {
                    gemini_json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Upstream service temporarily busy, please retry shortly",
                        "UNAVAILABLE",
                    )
                } else {
                    json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Upstream service temporarily busy, please retry shortly",
                        "server_error",
                    )
                });
            }
            if let Some((st, txt)) = primary_err_resp {
                if st.as_u16() == 451 {
                    let gcfg = &state.cfg.active_content_guard().config;
                    return Err(crate::moderation::build_upstream_safety_response(gemini_err_style, gcfg));
                }
                let scrubbed = state.cfg.scrubber.scrub(&txt, None);
                return Err(if gemini_err_style {
                    gemini_json_error(st, &scrubbed, "INTERNAL")
                } else {
                    json_error(st, &scrubbed, "upstream_error")
                });
            }
            return Err(if gemini_err_style {
                gemini_json_error(StatusCode::BAD_GATEWAY, &primary_fail_reason, "UNAVAILABLE")
            } else {
                json_error(StatusCode::BAD_GATEWAY, &primary_fail_reason, "api_error")
            });
        }
    }

    let pri_raw_key = strip_bearer_prefix(primary_bearer);
    let (pri_path, pri_ct, pri_body) = build_attempt(mapped_primary_model);

    match send_one(
        primary_origin,
        primary_bearer,
        &pri_raw_key,
        &pri_path,
        &pri_ct,
        pri_body,
        false,
    )
    .await
    {
        Ok(r) => {
            let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let txt = r.text().await.unwrap_or_default();
            let emb_err = if st.is_success() {
                serde_json::from_str::<Value>(&txt)
                    .ok()
                    .and_then(|v| extract_embedded_upstream_error(&v))
            } else {
                None
            };
            if st.is_success() && emb_err.is_none() {
                return Ok(WinningVideoSubmit {
                    raw_text: txt,
                    origin: primary_origin.trim().trim_end_matches('/').to_string(),
                    bearer_auth: primary_bearer.to_string(),
                    raw_key: pri_raw_key,
                    pool_id: primary_pool_id.to_string(),
                    used_fallback_key: false,
                    effective_model: mapped_primary_model.to_string(),
                });
            }
            let code = emb_err.map(|(c, _)| c).unwrap_or(st.as_u16());
            let eff_st = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
            if let Some(fault) = crate::config::detect_upstream_ops_fault(code, &txt) {
                primary_ops_fault = true;
                state.ops.spawn_upstream_ops_fault_alert(
                    site,
                    &route_cfg.label,
                    mapped_primary_model,
                    code,
                    fault,
                    &txt,
                );
            }
            primary_fail_reason =
                crate::ops::format_upstream_error_reason(code, &txt, &state.cfg.scrubber, Some(primary_origin));
            primary_err_resp = Some((eff_st, txt));
        }
        Err(e) => {
            primary_fail_reason =
                crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(primary_origin));
        }
    }

    let trigger_status = primary_err_resp.as_ref().map(|(st, _)| st.as_u16());
    let step_explicit = primary_err_resp.as_ref().map_or(false, |(st, txt)| {
        st.as_u16() != 451
            && !rule.failover.matches_abort_keyword(txt)
            && effective_chain
                .iter()
                .any(|s| s.explicitly_matches_trigger(Some(st.as_u16()), &primary_fail_reason))
    });
    let any_step_accepts = effective_chain.iter().any(|s| {
        s.enabled && !s.is_empty_target() && s.allows_trigger(trigger_status, &primary_fail_reason)
    });
    let need_fb = can_failover
        && any_step_accepts
        && (primary_err_resp.is_none()
            || primary_ops_fault
            || step_explicit
            || primary_err_resp
                .as_ref()
                .map_or(false, |(st, txt)| rule.failover.should_retry_on_error(st.as_u16(), txt, mapped_primary_model)));

    if need_fb {
        if let Ok(_lease) = state.ops.try_acquire_fallback_lease(site, fb_grp, mapped_primary_model) {
            state.ops.record_upstream_failover_out(primary_origin);
            let fb_start = now_unix_ms();
            let mut tried = vec![primary_origin.trim().trim_end_matches('/').to_string()];
            let mut prev_key: Option<String> = None;
            let mut rescued_win: Option<WinningVideoSubmit> = None;
            let mut safety_451 = false;
            let max_attempts = route_cfg
                .effective_fallback_retries(rule.failover.max_retries)
                .max(effective_chain.len().min(5))
                .clamp(1, 6);
            let mut step_cursor = 0usize;
            let mut last_fb_outcome = String::from("no_matching_pool");

            for attempt_idx in 0..max_attempts {
                let mut candidate: Option<crate::ops::ResolvedFallbackCandidate> = None;
                while step_cursor < effective_chain.len() {
                    let step = &effective_chain[step_cursor];
                    if !step.allows_trigger(trigger_status, &primary_fail_reason) {
                        step_cursor += 1;
                        continue;
                    }
                    if let Some(cand) = state.ops.resolve_step_candidate(
                        step,
                        &tried,
                        mapped_primary_model,
                        false,
                        prev_key.as_deref(),
                    ) {
                        if cand.pool_id.is_none() && !cand.api_key.is_empty() {
                            prev_key = Some(cand.api_key.clone());
                        }
                        tried.push(cand.origin.clone());
                        if step.pools.len() <= 1 {
                            step_cursor += 1;
                        }
                        candidate = Some(cand);
                        break;
                    }
                    step_cursor += 1;
                }

                if candidate.is_none() && attempt_idx > 0 && (now_unix_ms() - fb_start) < 75_000 {
                    let only_pri = vec![primary_origin.trim().trim_end_matches('/').to_string()];
                    for step in &effective_chain {
                        if !step.allows_trigger(trigger_status, &primary_fail_reason) {
                            continue;
                        }
                        if let Some(cand) = state.ops.resolve_step_candidate(
                            step,
                            &only_pri,
                            mapped_primary_model,
                            false,
                            prev_key.as_deref(),
                        ) {
                            if cand.pool_id.is_none() && !cand.api_key.is_empty() {
                                prev_key = Some(cand.api_key.clone());
                            }
                            candidate = Some(cand);
                            break;
                        }
                    }
                }

                let Some(cand) = candidate else {
                    break;
                };

                let cand_pool_id = cand.pool_id.clone().unwrap_or_default();
                let mut used_global_fb_key = false;
                let (cand_bearer, cand_raw_k) = if !cand.api_key.trim().is_empty() {
                    let k = cand.api_key.trim().to_string();
                    if cand_pool_id.is_empty() {
                        let matches_step_explicit = effective_chain.iter().any(|s| {
                            s.enabled
                                && s.origin.trim().trim_end_matches('/').eq_ignore_ascii_case(&cand.origin)
                                && s.api_key.trim() == k
                        });
                        if !matches_step_explicit {
                            used_global_fb_key = true;
                        }
                    }
                    (format!("Bearer {}", k), k)
                } else {
                    (caller_bearer.to_string(), strip_bearer_prefix(caller_bearer))
                };

                let step_model = cand
                    .model_map
                    .iter()
                    .find(|(k, _)| {
                        k.trim().eq_ignore_ascii_case(base_model)
                            || k.trim().eq_ignore_ascii_case(mapped_primary_model)
                    })
                    .map(|(_, v)| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| mapped_primary_model.to_string());

                let (fb_path, fb_ct, fb_body) = build_attempt(&step_model);
                match send_one(&cand.origin, &cand_bearer, &cand_raw_k, &fb_path, &fb_ct, fb_body, true).await {
                    Ok(r) => {
                        let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                        let txt = r.text().await.unwrap_or_default();
                        let emb_err = if st.is_success() {
                            serde_json::from_str::<Value>(&txt)
                                .ok()
                                .and_then(|v| extract_embedded_upstream_error(&v))
                        } else {
                            None
                        };
                        if st.is_success() && emb_err.is_none() {
                            rescued_win = Some(WinningVideoSubmit {
                                raw_text: txt,
                                origin: cand.origin.trim().trim_end_matches('/').to_string(),
                                bearer_auth: cand_bearer,
                                raw_key: cand_raw_k,
                                pool_id: cand_pool_id,
                                used_fallback_key: used_global_fb_key,
                                effective_model: step_model,
                            });
                            last_fb_outcome = "ok".into();
                            break;
                        }
                        let code = emb_err.map(|(c, _)| c).unwrap_or(st.as_u16());
                        last_fb_outcome = crate::ops::format_upstream_error_reason(
                            code,
                            &txt,
                            &state.cfg.scrubber,
                            Some(&cand.origin),
                        );
                        if code == 451 {
                            primary_err_resp = Some((StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, txt));
                            safety_451 = true;
                            break;
                        }
                        if !rule.failover.should_retry_on_error(code, &txt, &step_model) {
                            break;
                        }
                    }
                    Err(e) => {
                        last_fb_outcome =
                            crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&cand.origin));
                    }
                }
            }

            let dur = (now_unix_ms() - fb_start).max(0) as u64;
            let rescued = rescued_win.is_some();
            state.ops.record_fallback_end_with_detail(
                site,
                fb_grp,
                mapped_primary_model,
                &primary_fail_reason,
                &last_fb_outcome,
                rescued,
                safety_451,
                dur,
            );
            state
                .ops
                .record_channel_fallback_outcome(&route_cfg.prefix, rescued, safety_451);

            if let Some(win) = rescued_win {
                return Ok(win);
            }
        }
    }

    if primary_ops_fault {
        return Err(if gemini_err_style {
            gemini_json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Upstream service temporarily busy, please retry shortly",
                "UNAVAILABLE",
            )
        } else {
            json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Upstream service temporarily busy, please retry shortly",
                "server_error",
            )
        });
    }
    if let Some((st, txt)) = primary_err_resp {
        if st.as_u16() == 451 {
            let gcfg = &state.cfg.active_content_guard().config;
            return Err(crate::moderation::build_upstream_safety_response(gemini_err_style, gcfg));
        }
        let scrubbed = state.cfg.scrub_text(&txt, Some(primary_origin));
        return Err(crate::relay::finalize_response(
            Response::builder()
                .status(st)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
            Body::from(scrubbed),
        ));
    }
    let msg = if primary_fail_reason.is_empty() {
        "Upstream video submission failed"
    } else {
        &primary_fail_reason
    };
    Err(if gemini_err_style {
        gemini_json_error(StatusCode::BAD_GATEWAY, msg, "UNAVAILABLE")
    } else {
        json_error(StatusCode::BAD_GATEWAY, msg, "api_error")
    })
}

async fn poll_and_update_record(
    state: &GatewayState,
    rule: &RuleDef,
    route_cfg: &RouteConfig,
    mut rec: Value,
    task_id: &str,
    persist_record: bool,
    caller_bearer: &str,
    gemini_err_style: bool,
    public_origin: &str,
) -> Result<Value, Response> {
    let adapter_mode = rec
        .get("adapter_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("custom_async")
        .to_string();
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
    let (poll_bearer, poll_raw_key) = resolve_record_poll_auth(state, route_cfg, &rec, caller_bearer);

    let mk_err = |st: StatusCode, msg: &str| -> Response {
        if gemini_err_style {
            gemini_json_error(st, msg, "INTERNAL")
        } else {
            json_error(st, msg, "api_error")
        }
    };

    if adapter_mode == "gemini_video" {
        let clean_op = upstream_id.trim().trim_start_matches('/');
        let op_sub_path = if clean_op.starts_with("v1beta/") || clean_op.starts_with("v1alpha/") {
            format!("/{}", clean_op)
        } else if clean_op.starts_with("operations/") || clean_op.starts_with("models/") {
            format!("/v1beta/{}", clean_op)
        } else {
            format!("/v1beta/operations/{}", clean_op)
        };
        let url = format!("{}{}", upstream_origin, op_sub_path);
        let mut rb = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg)))
            .header("Accept", "application/json");
        if !poll_bearer.is_empty() {
            rb = rb.header("Authorization", &poll_bearer);
        }
        if !poll_raw_key.is_empty() {
            rb = rb.header("x-goog-api-key", &poll_raw_key);
        }
        for (hk, hv) in &rule.compat.extra_headers {
            if !hk.trim().is_empty() && !hv.trim().is_empty() {
                rb = rb.header(hk.trim(), hv.trim());
            }
        }
        let resp = match rb.send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&upstream_origin));
                return Err(mk_err(StatusCode::BAD_GATEWAY, &msg));
            }
        };
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let txt = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let scrubbed = state.cfg.scrub_text(&txt, Some(&upstream_origin));
            return Err(crate::relay::finalize_response(
                Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
                Body::from(scrubbed),
            ));
        }
        let Ok(mut parsed) = serde_json::from_str::<Value>(&txt) else {
            return Err(mk_err(StatusCode::BAD_GATEWAY, "Invalid JSON returned from Gemini operation poll"));
        };

        let is_done = parsed.get("done").and_then(|v| v.as_bool()).unwrap_or(false);
        if let Some(err_obj) = parsed.get("error").filter(|v| !v.is_null()) {
            let raw_err = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .or_else(|| err_obj.as_str())
                .unwrap_or("Upstream Gemini video generation failed");
            let clean_err = state.cfg.scrub_text(raw_err, Some(&upstream_origin));
            rec["status"] = Value::String("failed".into());
            rec["progress"] = json!(100);
            rec["error_message"] = Value::String(clean_err);
        } else if is_done {
            let rec_pool_id = rec.get("backup_pool_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let rec_fb_key = rec.get("use_fallback_key").and_then(|v| v.as_bool()).unwrap_or(false);
            let (urls, raw_up_urls) = extract_and_solidify_gemini_operation_videos(
                &mut parsed,
                state,
                rule,
                route_cfg,
                &upstream_origin,
                &poll_bearer,
                &poll_raw_key,
                &rec_pool_id,
                rec_fb_key,
                public_origin,
            )
            .await;
            if let Some(first_u) = urls.first() {
                if let Some(raw_first) = raw_up_urls.first() {
                    let up_slash = format!("{}/", upstream_origin.trim_end_matches('/'));
                    if raw_first.starts_with(&up_slash) && first_u != raw_first && first_u.contains(&format!("{}/", route_cfg.prefix)) {
                        rec["upstream_content_url"] = Value::String(raw_first.clone());
                        rec["video_url"] = Value::String(format!(
                            "{}{}/v1/videos/{}/content",
                            public_origin.trim_end_matches('/'),
                            route_cfg.prefix,
                            task_id
                        ));
                    } else {
                        rec["video_url"] = Value::String(first_u.clone());
                    }
                } else {
                    rec["video_url"] = Value::String(first_u.clone());
                }
                rec["video_urls"] = json!(urls);
                rec["status"] = Value::String("completed".into());
                rec["progress"] = json!(100);
            } else {
                rec["status"] = Value::String("failed".into());
                rec["progress"] = json!(100);
                rec["error_message"] = Value::String("Gemini video operation finished without generated video samples".into());
            }
        } else {
            let prog = parsed
                .pointer("/metadata/progressPercent")
                .or_else(|| parsed.pointer("/metadata/progress"))
                .and_then(|v| v.as_u64())
                .unwrap_or(25)
                .clamp(1, 99);
            rec["status"] = Value::String("in_progress".into());
            rec["progress"] = json!(prog);
        }

        if persist_record {
            let _ = state.tasks.put(task_id, rec.clone()).await;
        }
        return Ok(rec);
    }

    if adapter_mode == "oai_video" {
        let url = format!("{}/v1/videos/{}", upstream_origin, upstream_id);
        let mut rb = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg)))
            .header("Accept", "application/json");
        if !poll_bearer.is_empty() {
            rb = rb.header("Authorization", &poll_bearer);
        }
        for (hk, hv) in &rule.compat.extra_headers {
            if !hk.trim().is_empty() && !hv.trim().is_empty() {
                rb = rb.header(hk.trim(), hv.trim());
            }
        }
        let resp = match rb.send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&upstream_origin));
                return Err(mk_err(StatusCode::BAD_GATEWAY, &msg));
            }
        };
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let txt = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let scrubbed = state.cfg.scrub_text(&txt, Some(&upstream_origin));
            return Err(crate::relay::finalize_response(
                Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
                Body::from(scrubbed),
            ));
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&txt) else {
            return Err(mk_err(StatusCode::BAD_GATEWAY, "Invalid JSON returned from OpenAI video status poll"));
        };

        let raw_st = parsed
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("in_progress")
            .trim()
            .to_ascii_lowercase();
        let norm_st = match raw_st.as_str() {
            "completed" | "succeeded" | "success" | "done" => "completed",
            "failed" | "error" | "cancelled" | "canceled" => "failed",
            "queued" | "pending" => "queued",
            _ => "in_progress",
        };
        let progress = parsed
            .get("progress")
            .and_then(|v| v.as_u64())
            .unwrap_or_else(|| if norm_st == "completed" { 100 } else if norm_st == "queued" { 0 } else { 30 });

        rec["status"] = Value::String(norm_st.into());
        rec["progress"] = json!(progress);

        if norm_st == "completed" {
            let direct_url = parsed
                .get("video_url")
                .or_else(|| parsed.get("url"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| rule.video_async.extract_video_url(&parsed, &rule.compat.response_video_paths));

            if let Some(vu) = direct_url {
                let final_u = maybe_solidify_video_url(
                    state,
                    rule,
                    route_cfg,
                    &vu,
                    &upstream_origin,
                    &poll_bearer,
                    &poll_raw_key,
                    false,
                    public_origin,
                )
                .await;
                rec["video_url"] = Value::String(final_u);
            } else {
                // Standard OpenAI `/v1/videos` & AS2API serve completed MP4 bytes at `GET /v1/videos/{id}/content`
                let content_src = format!("{}/v1/videos/{}/content", upstream_origin, upstream_id);
                let solidified = maybe_solidify_video_url(
                    state,
                    rule,
                    route_cfg,
                    &content_src,
                    &upstream_origin,
                    &poll_bearer,
                    &poll_raw_key,
                    true,
                    public_origin,
                )
                .await;
                if solidified != content_src {
                    rec["video_url"] = Value::String(solidified);
                } else {
                    // Passthrough mode: expose gateway-proxied `/v1/videos/{vid_id}/content` so upstream origin is never leaked
                    rec["upstream_content_url"] = Value::String(content_src);
                    rec["video_url"] = Value::String(format!(
                        "{}{}/v1/videos/{}/content",
                        public_origin.trim_end_matches('/'),
                        route_cfg.prefix,
                        task_id
                    ));
                }
            }
            rec["progress"] = json!(100);
        } else if norm_st == "failed" {
            let raw_err = parsed
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .or_else(|| parsed.get("error").and_then(|v| v.as_str()))
                .unwrap_or("Upstream video generation failed");
            rec["error_message"] = Value::String(state.cfg.scrub_text(raw_err, Some(&upstream_origin)));
        }

        if persist_record {
            let _ = state.tasks.put(task_id, rec.clone()).await;
        }
        return Ok(rec);
    }

    // Default: declarative `[video_async]` custom third-party JSON adapter
    let va = &rule.video_async;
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
    if !poll_bearer.is_empty() {
        rb = rb.header("Authorization", &poll_bearer);
    }
    rb = rb
        .timeout(std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg)))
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
            return Err(mk_err(StatusCode::BAD_GATEWAY, &msg));
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let scrubbed = state.cfg.scrub_text(&txt, Some(&upstream_origin));
        return Err(crate::relay::finalize_response(
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
            Body::from(scrubbed),
        ));
    }

    let Ok(parsed) = serde_json::from_str::<Value>(&txt) else {
        return Err(mk_err(StatusCode::BAD_GATEWAY, "Invalid JSON returned from video status poll"));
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
            &poll_bearer,
            &poll_raw_key,
            false,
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

async fn run_video_content_guard(
    state: &GatewayState,
    site: &str,
    model_or_route: &str,
    text: &str,
    gemini_err_style: bool,
) -> Option<Response> {
    let guard = state.cfg.active_content_guard();
    if !guard.config.enabled {
        return None;
    }
    let verdict = crate::moderation::evaluate_content_guard(
        &guard,
        &state.http,
        text,
        crate::moderation::GuardScope::Video,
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
                site, model_or_route, verdict.stage, verdict.reason
            ),
        );
        return Some(crate::moderation::build_guard_block_response(
            gemini_err_style,
            &guard.config,
            &verdict.reason,
        ));
    }
    None
}

/// Handles OpenAI `/v1/videos` client requests when the route's upstream is either:
/// - a declarative `[video_async]` third-party endpoint (`rule.video_async.is_active()`), OR
/// - an official Google Gemini `:predictLongRunning` upstream (`rule.protocol == "gemini_video"` or `force_gemini_upstream`), OR
/// - any `vid_<uuid>` task poll / content / delete regardless of rule.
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
    primary_pool_id: &str,
    caller_bearer: &str,
    caller_raw_key: &str,
    public_origin: &str,
    model_map: Option<&HashMap<String, String>>,
    force_gemini_upstream: bool,
    site: &str,
    tracker: &mut RequestTracker,
) -> Response {
    let auth_hash = TaskStore::hash_auth(if caller_raw_key.is_empty() {
        caller_bearer
    } else {
        caller_raw_key
    });
    let rule_proto = rule.protocol.trim().to_ascii_lowercase();
    let is_gemini_upstream = force_gemini_upstream
        || (!rule.video_async.is_active() && matches!(rule_proto.as_str(), "gemini_video" | "gemini-video"));

    match action {
        VideoAdapterAction::Submit => {
            let raw_ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            // Branch A: OpenAI `/v1/videos` Client -> Google Gemini `:predictLongRunning` Upstream
            if is_gemini_upstream {
                let mut prompt_str = String::new();
                let mut base_model = String::new();
                let mut req_size = String::new();
                let mut req_seconds = String::new();
                let mut req_aspect = String::new();
                let mut req_res = String::new();
                let mut first_img: Option<ResolvedMediaInput> = None;
                let mut last_img: Option<ResolvedMediaInput> = None;
                let mut multi_refs: Vec<ResolvedMediaInput> = Vec::new();

                if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
                    let parts = match parse_multipart_zero_copy(raw_bytes, &raw_ct) {
                        Ok(p) => p,
                        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
                    };
                    for p in &parts {
                        if p.filename.is_none() && (p.content_type.is_empty() || p.content_type.starts_with("text/")) {
                            let val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                            match p.name.trim_end_matches("[]") {
                                "prompt" => prompt_str = val,
                                "model" => base_model = val,
                                "size" => req_size = val,
                                "seconds" | "duration" => req_seconds = val,
                                "aspect_ratio" | "aspectRatio" => req_aspect = val,
                                "resolution" => req_res = val,
                                _ => {}
                            }
                        }
                    }
                    let guard_lbl = if base_model.is_empty() { &route_cfg.id } else { &base_model };
                    if let Some(block_resp) = run_video_content_guard(state, site, guard_lbl, &prompt_str, false).await {
                        return block_resp;
                    }
                    for p in parts {
                        let k = p.name.trim_end_matches("[]").to_ascii_lowercase();
                        if p.filename.is_some()
                            || (!p.content_type.is_empty() && !p.content_type.starts_with("text/"))
                        {
                            let (mime, ext) = resolve_mime_and_ext(
                                &p.content_type,
                                p.filename.as_deref().unwrap_or(""),
                                &p.bytes[..p.bytes.len().min(64)],
                            );
                            let media = ResolvedMediaInput {
                                bytes: p.bytes,
                                mime: if mime == "application/octet-stream" { "image/png".into() } else { mime },
                                ext: if ext == "bin" { "png".into() } else { ext },
                            };
                            if k == "last_frame_image" || k == "last_frame" {
                                last_img = Some(media);
                            } else if first_img.is_none() {
                                first_img = Some(media);
                            } else {
                                multi_refs.push(media);
                            }
                        } else if matches!(
                            k.as_str(),
                            "input_reference" | "image" | "image_url" | "first_frame_image" | "last_frame_image" | "reference_images" | "images"
                        ) {
                            let u = String::from_utf8_lossy(&p.bytes).trim().to_string();
                            if let Some(media) = resolve_input_media_bytes(&u, state).await {
                                if k == "last_frame_image" {
                                    last_img = Some(media);
                                } else if first_img.is_none() {
                                    first_img = Some(media);
                                } else {
                                    multi_refs.push(media);
                                }
                            }
                        }
                    }
                } else {
                    let payload = match serde_json::from_slice::<Value>(&raw_bytes) {
                        Ok(v) if v.is_object() => v,
                        _ => return json_error(StatusCode::BAD_REQUEST, "Invalid JSON video request body", "invalid_request_error"),
                    };
                    base_model = payload
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    prompt_str = payload
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let guard_txt = crate::moderation::extract_guard_text_from_json(&payload);
                    let guard_lbl = if base_model.is_empty() { &route_cfg.id } else { &base_model };
                    if let Some(block_resp) = run_video_content_guard(state, site, guard_lbl, &guard_txt, false).await {
                        return block_resp;
                    }
                    req_size = payload
                        .get("size")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    req_aspect = payload
                        .get("aspect_ratio")
                        .or_else(|| payload.get("aspectRatio"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    req_res = payload
                        .get("resolution")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    req_seconds = payload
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

                    for key in ["input_reference", "image", "image_url", "first_frame_image", "file", "file_url"] {
                        if let Some(v) = payload.get(key) {
                            let s_opt = v
                                .as_str()
                                .or_else(|| v.get("url").and_then(|x| x.as_str()))
                                .or_else(|| v.pointer("/image_url/url").and_then(|x| x.as_str()));
                            if let Some(s) = s_opt {
                                if let Some(media) = resolve_input_media_bytes(s, state).await {
                                    first_img = Some(media);
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(lf) = payload.get("last_frame_image").or_else(|| payload.get("last_frame")) {
                        if let Some(s) = lf.as_str().or_else(|| lf.get("url").and_then(|x| x.as_str())) {
                            last_img = resolve_input_media_bytes(s, state).await;
                        }
                    }
                    for arr_k in ["reference_images", "images", "image_urls", "image_list"] {
                        if let Some(arr) = payload.get(arr_k).and_then(|v| v.as_array()) {
                            for item in arr {
                                let s_opt = item
                                    .as_str()
                                    .or_else(|| item.get("url").and_then(|x| x.as_str()))
                                    .or_else(|| item.get("image_url").and_then(|x| x.as_str()))
                                    .or_else(|| item.pointer("/image_url/url").and_then(|x| x.as_str()));
                                if let Some(s) = s_opt {
                                    if let Some(media) = resolve_input_media_bytes(s, state).await {
                                        multi_refs.push(media);
                                    }
                                }
                            }
                        }
                    }
                }

                if base_model.is_empty() {
                    base_model = "veo-2.0-generate-001".to_string();
                }
                let mapped_model = lookup_model_map_ci(model_map, &base_model).unwrap_or_else(|| base_model.clone());
                tracker.set_model(&mapped_model);

                let mut inst_map = serde_json::Map::new();
                if !prompt_str.is_empty() {
                    inst_map.insert("prompt".into(), Value::String(prompt_str));
                }
                if !multi_refs.is_empty() {
                    let mut all_refs = Vec::new();
                    if let Some(fi) = first_img.take() {
                        all_refs.push(fi);
                    }
                    all_refs.extend(multi_refs);
                    let ref_json: Vec<Value> = all_refs
                        .into_iter()
                        .map(|m| {
                            json!({
                                "image": {
                                    "inlineData": {
                                        "mimeType": m.mime,
                                        "data": B64_STD.encode(&m.bytes),
                                    }
                                },
                                "referenceType": "asset",
                            })
                        })
                        .collect();
                    inst_map.insert("referenceImages".into(), Value::Array(ref_json));
                } else if let Some(fi) = first_img {
                    inst_map.insert(
                        "image".into(),
                        json!({
                            "inlineData": {
                                "mimeType": fi.mime,
                                "data": B64_STD.encode(&fi.bytes),
                            }
                        }),
                    );
                }
                if let Some(li) = last_img {
                    inst_map.insert(
                        "lastFrame".into(),
                        json!({
                            "inlineData": {
                                "mimeType": li.mime,
                                "data": B64_STD.encode(&li.bytes),
                            }
                        }),
                    );
                }

                let params_val =
                    openai_size_and_seconds_to_gemini_params(&req_size, &req_seconds, &req_aspect, &req_res);
                let mut gem_payload = json!({
                    "instances": [Value::Object(inst_map)],
                    "parameters": params_val,
                });
                let _ = rule.compat.apply_request_json_mappings(&mut gem_payload);
                let gem_body_bytes = Bytes::from(serde_json::to_vec(&gem_payload).unwrap_or_default());

                let win = match execute_video_submit_with_failover(
                    state,
                    headers,
                    route_cfg,
                    rule,
                    upstream_origin,
                    primary_auth,
                    primary_pool_id,
                    caller_bearer,
                    &base_model,
                    &mapped_model,
                    true,
                    false,
                    site,
                    |step_m| {
                        let clean_m = step_m.trim().trim_start_matches("models/");
                        (
                            format!("/v1beta/models/{}:predictLongRunning", clean_m),
                            "application/json".to_string(),
                            gem_body_bytes.clone(),
                        )
                    },
                )
                .await
                {
                    Ok(w) => w,
                    Err(resp) => return resp,
                };

                let Ok(mut parsed) = serde_json::from_str::<Value>(&win.raw_text) else {
                    return json_error(
                        StatusCode::BAD_GATEWAY,
                        "Invalid JSON returned from Gemini predictLongRunning endpoint",
                        "api_error",
                    );
                };

                let op_name = parsed
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let is_done = parsed.get("done").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut immediate_urls = Vec::new();
                let mut immediate_raw_up_urls = Vec::new();
                if is_done {
                    let (u_pub, u_raw) = extract_and_solidify_gemini_operation_videos(
                        &mut parsed,
                        state,
                        rule,
                        route_cfg,
                        &win.origin,
                        &win.bearer_auth,
                        &win.raw_key,
                        &win.pool_id,
                        win.used_fallback_key,
                        public_origin,
                    )
                    .await;
                    immediate_urls = u_pub;
                    immediate_raw_up_urls = u_raw;
                }
                if op_name.is_none() && immediate_urls.is_empty() {
                    return json_error(
                        StatusCode::BAD_GATEWAY,
                        "Upstream Gemini video response missing operation name",
                        "api_error",
                    );
                }

                let vid_id = format!("vid_{}", Uuid::new_v4().simple());
                let created_at = chrono::Utc::now().timestamp();
                let status_str = if !immediate_urls.is_empty() { "completed" } else { "queued" };
                let progress = if !immediate_urls.is_empty() { 100 } else { 0 };
                let up_slash = format!("{}/", win.origin.trim_end_matches('/'));
                let (first_url, upstream_content_url) = match (immediate_urls.first(), immediate_raw_up_urls.first()) {
                    (Some(p_u), Some(r_u)) if r_u.starts_with(&up_slash) && p_u != r_u && p_u.contains(&format!("{}/", route_cfg.prefix)) => (
                        format!("{}{}/v1/videos/{}/content", public_origin.trim_end_matches('/'), route_cfg.prefix, vid_id),
                        r_u.clone(),
                    ),
                    (Some(p_u), _) => (p_u.clone(), String::new()),
                    _ => (String::new(), String::new()),
                };

                let mut record = json!({
                    "id": vid_id,
                    "adapter_mode": "gemini_video",
                    "upstream_task_id": op_name.unwrap_or_else(|| vid_id.clone()),
                    "upstream_origin": win.origin,
                    "backup_pool_id": win.pool_id,
                    "use_fallback_key": win.used_fallback_key,
                    "auth_hash": auth_hash,
                    "model": base_model,
                    "size": req_size,
                    "seconds": req_seconds,
                    "created_at": created_at,
                    "route_id": route_cfg.id,
                    "rule_id": rule.id,
                    "status": status_str,
                    "progress": progress,
                    "video_url": first_url,
                    "video_urls": immediate_urls,
                    "error_message": "",
                });
                if !upstream_content_url.is_empty() {
                    record["upstream_content_url"] = Value::String(upstream_content_url);
                }
                if let Err(e) = state.tasks.put(&vid_id, record.clone()).await {
                    return json_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &format!("Task persistence error: {}", e),
                        "server_error",
                    );
                }
                return (StatusCode::OK, Json(build_openai_video_response(&record))).into_response();
            }

            // Branch B: Declarative `[video_async]` third-party non-standard JSON upstream
            let mut payload: Value;
            let mut uploaded_ref_urls: Vec<String> = Vec::new();

            if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
                let parts = match parse_multipart_zero_copy(raw_bytes, &raw_ct) {
                    Ok(p) => p,
                    Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string(), "invalid_request_error"),
                };
                let mp_prompt = parts
                    .iter()
                    .find(|p| p.filename.is_none() && p.name == "prompt")
                    .map(|p| String::from_utf8_lossy(&p.bytes).trim().to_string())
                    .unwrap_or_default();
                if let Some(block_resp) = run_video_content_guard(state, site, &route_cfg.id, &mp_prompt, false).await {
                    return block_resp;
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
                let g_txt = crate::moderation::extract_guard_text_from_json(&payload);
                let m_lbl = payload.get("model").and_then(|v| v.as_str()).unwrap_or(&route_cfg.id);
                if let Some(block_resp) = run_video_content_guard(state, site, m_lbl, &g_txt, false).await {
                    return block_resp;
                }
            }

            let base_model = payload
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut mapped_model = base_model.clone();
            if !base_model.is_empty() {
                if let Some(m) = lookup_model_map_ci(model_map, &base_model) {
                    payload["model"] = Value::String(m.clone());
                    mapped_model = m;
                }
                tracker.set_model(&mapped_model);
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
            let _ = rule.compat.apply_request_json_mappings(&mut payload);

            let win = match execute_video_submit_with_failover(
                state,
                headers,
                route_cfg,
                rule,
                upstream_origin,
                primary_auth,
                primary_pool_id,
                caller_bearer,
                &base_model,
                &mapped_model,
                false,
                false,
                site,
                |step_m| {
                    let mut p_cl = payload.clone();
                    if !step_m.is_empty() && p_cl.get("model").is_some() {
                        p_cl["model"] = Value::String(step_m.to_string());
                    }
                    let path = rule.video_async.resolve_submit_path(has_refs, step_m);
                    let body = Bytes::from(serde_json::to_vec(&p_cl).unwrap_or_default());
                    (path, "application/json".to_string(), body)
                },
            )
            .await
            {
                Ok(w) => w,
                Err(resp) => return resp,
            };

            let Ok(parsed) = serde_json::from_str::<Value>(&win.raw_text) else {
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    "Invalid JSON returned from video submit endpoint",
                    "api_error",
                );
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
                    &win.origin,
                    &win.bearer_auth,
                    &win.raw_key,
                    false,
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
                "adapter_mode": "custom_async",
                "upstream_task_id": upstream_task_id.unwrap_or_else(|| vid_id.clone()),
                "upstream_origin": win.origin,
                "backup_pool_id": win.pool_id,
                "use_fallback_key": win.used_fallback_key,
                "auth_hash": auth_hash,
                "model": win.effective_model,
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
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("Task persistence error: {}", e),
                    "server_error",
                );
            }
            (StatusCode::OK, Json(build_openai_video_response(&record))).into_response()
        }

        VideoAdapterAction::Poll(task_id) => {
            let (rec, persist) = if TaskStore::is_video_task_id(&task_id) {
                let Some(found) = state.tasks.get(&task_id).await else {
                    return json_error(StatusCode::NOT_FOUND, "Video task not found or expired", "not_found");
                };
                if !verify_record_auth(&found, caller_raw_key, caller_bearer) {
                    return json_error(StatusCode::FORBIDDEN, "Video task belongs to a different credential", "forbidden");
                }
                if found.get("status").and_then(|v| v.as_str()) == Some("completed")
                    && !found.get("video_url").and_then(|v| v.as_str()).unwrap_or("").is_empty()
                {
                    return (StatusCode::OK, Json(build_openai_video_response(&found))).into_response();
                }
                (found, true)
            } else {
                let bound = state.tasks.get_video_binding(&route_cfg.prefix, &task_id).await;
                let eff_orig = bound
                    .as_ref()
                    .map(|b| b.upstream_origin.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(upstream_origin);
                let eff_pool = bound.as_ref().map(|b| b.pool_id.as_str()).unwrap_or("");
                let eff_fb_k = bound.as_ref().map(|b| b.use_fallback_key).unwrap_or(false);
                let eff_up_id = bound
                    .as_ref()
                    .filter(|b| !b.upstream_op_name.is_empty())
                    .map(|b| b.upstream_op_name.as_str())
                    .unwrap_or(&task_id);
                let mode = if is_gemini_upstream { "gemini_video" } else { "custom_async" };
                (
                    json!({
                        "id": task_id,
                        "adapter_mode": mode,
                        "upstream_task_id": eff_up_id,
                        "upstream_origin": eff_orig,
                        "backup_pool_id": eff_pool,
                        "use_fallback_key": eff_fb_k,
                        "model": bound.as_ref().map(|b| b.model.as_str()).unwrap_or(""),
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
                caller_bearer,
                false,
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
                if !verify_record_auth(&found, caller_raw_key, caller_bearer) {
                    return json_error(StatusCode::FORBIDDEN, "Video task belongs to a different credential", "forbidden");
                }
                (found, true)
            } else {
                let bound = state.tasks.get_video_binding(&route_cfg.prefix, &task_id).await;
                let eff_orig = bound
                    .as_ref()
                    .map(|b| b.upstream_origin.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(upstream_origin);
                let eff_pool = bound.as_ref().map(|b| b.pool_id.as_str()).unwrap_or("");
                let eff_fb_k = bound.as_ref().map(|b| b.use_fallback_key).unwrap_or(false);
                let eff_up_id = bound
                    .as_ref()
                    .filter(|b| !b.upstream_op_name.is_empty())
                    .map(|b| b.upstream_op_name.as_str())
                    .unwrap_or(&task_id);
                let mode = if is_gemini_upstream { "gemini_video" } else { "custom_async" };
                (
                    json!({
                        "id": task_id,
                        "adapter_mode": mode,
                        "upstream_task_id": eff_up_id,
                        "upstream_origin": eff_orig,
                        "backup_pool_id": eff_pool,
                        "use_fallback_key": eff_fb_k,
                        "model": "",
                        "status": "in_progress",
                        "video_url": "",
                    }),
                    false,
                )
            };

            let mut v_url = rec
                .get("upstream_content_url")
                .or_else(|| rec.get("video_url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let self_content_loop = format!("/v1/videos/{}/content", task_id);
            if v_url.is_empty() || v_url.ends_with(&self_content_loop) {
                match poll_and_update_record(
                    state,
                    rule,
                    route_cfg,
                    rec,
                    &task_id,
                    persist,
                    caller_bearer,
                    false,
                    public_origin,
                )
                .await
                {
                    Ok(updated) => {
                        rec = updated;
                        v_url = rec
                            .get("upstream_content_url")
                            .or_else(|| rec.get("video_url"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                    }
                    Err(resp) => return resp,
                }
            }

            if v_url.is_empty() || v_url.ends_with(&self_content_loop) {
                let cur_st = rec.get("status").and_then(|v| v.as_str()).unwrap_or("in_progress");
                return json_error(
                    StatusCode::CONFLICT,
                    &format!("Video content not ready yet (status: {})", cur_st),
                    "invalid_request_error",
                );
            }

            if let Some(local_resp) = state
                .storage
                .serve_ingested_url_http(&v_url, *method == Method::HEAD, headers)
                .await
            {
                return local_resp;
            }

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
                .timeout(std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg)));
            if matches_pinned {
                let (poll_bearer, poll_raw_k) = resolve_record_poll_auth(state, route_cfg, &rec, caller_bearer);
                if !poll_bearer.is_empty() {
                    rb = rb.header("Authorization", &poll_bearer);
                }
                if !poll_raw_k.is_empty() {
                    rb = rb.header("x-goog-api-key", &poll_raw_k);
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
                        crate::relay::finalize_response(builder, Body::empty())
                    } else {
                        crate::relay::finalize_response(builder, Body::from_stream(resp.bytes_stream()))
                    }
                }
                Err(e) => {
                    let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(pinned_origin));
                    json_error(StatusCode::BAD_GATEWAY, &msg, "api_error")
                }
            }
        }

        VideoAdapterAction::Delete(task_id) => {
            if TaskStore::is_video_task_id(&task_id) {
                let Some(found) = state.tasks.get(&task_id).await else {
                    return json_error(StatusCode::NOT_FOUND, "Video task not found", "not_found");
                };
                if !verify_record_auth(&found, caller_raw_key, caller_bearer) {
                    return json_error(StatusCode::FORBIDDEN, "Video task belongs to a different credential", "forbidden");
                }
                return (
                    StatusCode::OK,
                    Json(json!({
                        "id": task_id,
                        "object": "video.deleted",
                        "deleted": true,
                    })),
                )
                    .into_response();
            }
            json_error(StatusCode::NOT_FOUND, "Video task not found", "not_found")
        }
    }
}

/// Handles official Google Gemini `:predictLongRunning` and `/v1beta/operations/{id}` requests on
/// any video route:
/// - When `rule.protocol == "gemini_video"` (and `!rule.video_async.is_active()`): native Gemini
///   passthrough with multi-tier pool failover, sticky `VideoTaskBinding`, and 24h R2/local solidification.
/// - Otherwise (`video-standard` OpenAI `/v1/videos` upstream or `[video_async]` custom upstream):
///   bridges Gemini `:predictLongRunning` + `operations` seamlessly onto the OpenAI / custom upstream.
#[allow(clippy::too_many_arguments)]
pub async fn handle_gemini_video_endpoint(
    state: &GatewayState,
    action: GeminiVideoAction,
    headers: &HeaderMap,
    raw_bytes: Bytes,
    route_cfg: &RouteConfig,
    rule: &RuleDef,
    upstream_origin: &str,
    primary_auth: &str,
    primary_pool_id: &str,
    caller_bearer: &str,
    caller_raw_key: &str,
    public_origin: &str,
    model_map: Option<&HashMap<String, String>>,
    site: &str,
    tracker: &mut RequestTracker,
) -> Response {
    let auth_hash = TaskStore::hash_auth(if caller_raw_key.is_empty() {
        caller_bearer
    } else {
        caller_raw_key
    });
    let rule_proto = rule.protocol.trim().to_ascii_lowercase();
    let is_native_gemini_upstream =
        !rule.video_async.is_active() && matches!(rule_proto.as_str(), "gemini_video" | "gemini-video");

    match action {
        GeminiVideoAction::Submit { api_ver, model } => {
            let mut payload = match serde_json::from_slice::<Value>(&raw_bytes) {
                Ok(v) if v.is_object() => v,
                _ => return gemini_json_error(StatusCode::BAD_REQUEST, "Invalid JSON request payload", "INVALID_ARGUMENT"),
            };

            let guard_txt = crate::moderation::extract_guard_text_from_json(&payload);
            let guard_lbl = if model.is_empty() { &route_cfg.id } else { &model };
            if let Some(block_resp) = run_video_content_guard(state, site, guard_lbl, &guard_txt, true).await {
                return block_resp;
            }

            let mapped_model = lookup_model_map_ci(model_map, &model).unwrap_or_else(|| model.clone());
            tracker.set_model(&mapped_model);

            // Case 1: Native Gemini `:predictLongRunning` -> Gemini `:predictLongRunning` Upstream
            if is_native_gemini_upstream {
                normalize_native_gemini_predict_payload(&mut payload, state).await;
                let _ = rule.compat.apply_request_json_mappings(&mut payload);
                let body_bytes = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());

                let win = match execute_video_submit_with_failover(
                    state,
                    headers,
                    route_cfg,
                    rule,
                    upstream_origin,
                    primary_auth,
                    primary_pool_id,
                    caller_bearer,
                    &model,
                    &mapped_model,
                    true,
                    true,
                    site,
                    |step_m| {
                        let clean_m = step_m.trim().trim_start_matches("models/");
                        (
                            format!("/{}/models/{}:predictLongRunning", api_ver, clean_m),
                            "application/json".to_string(),
                            body_bytes.clone(),
                        )
                    },
                )
                .await
                {
                    Ok(w) => w,
                    Err(resp) => return resp,
                };

                let Ok(mut parsed) = serde_json::from_str::<Value>(&win.raw_text) else {
                    return gemini_json_error(
                        StatusCode::BAD_GATEWAY,
                        "Invalid JSON returned from upstream Gemini video endpoint",
                        "BAD_GATEWAY",
                    );
                };

                if let Some(op_name) = parsed.get("name").and_then(|v| v.as_str()).map(|s| s.trim().to_string()) {
                    if !op_name.is_empty() {
                        let now_sec = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let _ = state
                            .tasks
                            .put_video_binding(&VideoTaskBinding {
                                route_prefix: route_cfg.prefix.clone(),
                                raw_id: op_name.clone(),
                                upstream_op_name: op_name,
                                upstream_origin: win.origin.clone(),
                                pool_id: win.pool_id.clone(),
                                use_fallback_key: win.used_fallback_key,
                                self_pool_semantics: true,
                                model: win.effective_model.clone(),
                                auth_hash,
                                created_at: now_sec,
                            })
                            .await;
                    }
                }

                if parsed.get("done").and_then(|v| v.as_bool()) == Some(true) {
                    let _ = extract_and_solidify_gemini_operation_videos(
                        &mut parsed,
                        state,
                        rule,
                        route_cfg,
                        &win.origin,
                        &win.bearer_auth,
                        &win.raw_key,
                        &win.pool_id,
                        win.used_fallback_key,
                        public_origin,
                    )
                    .await;
                } else {
                    let _ = crate::relay::cdn::solidify_video_response_json(
                        &mut parsed,
                        state,
                        route_cfg,
                        rule,
                        &win.origin,
                        &win.bearer_auth,
                        &win.raw_key,
                        public_origin,
                    )
                    .await;
                }
                return (StatusCode::OK, Json(parsed)).into_response();
            }

            // Case 2: Cross-Protocol Bridge — Gemini `:predictLongRunning` Client -> `[video_async]` OR OpenAI `/v1/videos` Upstream
            let (prompt_str, media_list) = extract_gemini_predict_inputs(&payload, state).await;
            let (oai_size, oai_seconds) = gemini_params_to_openai_size_and_seconds(&payload);

            if rule.video_async.is_active() {
                let mut uploaded_urls = Vec::new();
                for m in &media_list {
                    let key = MediaStorage::make_object_key(&m.ext);
                    if let Err(e) = state.storage.put_media_object(&key, m.bytes.clone(), &m.mime).await {
                        return gemini_json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "INTERNAL");
                    }
                    uploaded_urls.push(format!("{}/f/{}", public_origin, key));
                }
                let mut va_payload = json!({
                    "model": mapped_model,
                    "prompt": prompt_str,
                });
                if !oai_size.is_empty() {
                    va_payload["size"] = Value::String(oai_size.clone());
                }
                if !oai_seconds.is_empty() {
                    va_payload["seconds"] = Value::String(oai_seconds.clone());
                }
                let has_refs = !uploaded_urls.is_empty();
                if has_refs {
                    rule.video_async.inject_materialized_media(&mut va_payload, &uploaded_urls);
                }
                let _ = rule.compat.apply_request_json_mappings(&mut va_payload);

                let win = match execute_video_submit_with_failover(
                    state,
                    headers,
                    route_cfg,
                    rule,
                    upstream_origin,
                    primary_auth,
                    primary_pool_id,
                    caller_bearer,
                    &model,
                    &mapped_model,
                    false,
                    true,
                    site,
                    |step_m| {
                        let mut p_cl = va_payload.clone();
                        if !step_m.is_empty() && p_cl.get("model").is_some() {
                            p_cl["model"] = Value::String(step_m.to_string());
                        }
                        let path = rule.video_async.resolve_submit_path(has_refs, step_m);
                        let body = Bytes::from(serde_json::to_vec(&p_cl).unwrap_or_default());
                        (path, "application/json".to_string(), body)
                    },
                )
                .await
                {
                    Ok(w) => w,
                    Err(resp) => return resp,
                };

                let Ok(parsed) = serde_json::from_str::<Value>(&win.raw_text) else {
                    return gemini_json_error(
                        StatusCode::BAD_GATEWAY,
                        "Invalid JSON returned from video submit endpoint",
                        "BAD_GATEWAY",
                    );
                };
                let upstream_task_id = rule.video_async.extract_task_id(&parsed);
                let immediate_video_url = rule
                    .video_async
                    .extract_video_url(&parsed, &rule.compat.response_video_paths);
                if upstream_task_id.is_none() && immediate_video_url.is_none() {
                    return gemini_json_error(
                        StatusCode::BAD_GATEWAY,
                        "Upstream video submit response missing task ID",
                        "BAD_GATEWAY",
                    );
                }
                let vid_id = format!("vid_{}", Uuid::new_v4().simple());
                let created_at = chrono::Utc::now().timestamp();
                let mut status_str = if immediate_video_url.is_some() { "completed" } else { "queued" };
                let mut final_video_url = String::new();
                if let Some(vu) = immediate_video_url {
                    final_video_url = maybe_solidify_video_url(
                        state,
                        rule,
                        route_cfg,
                        &vu,
                        &win.origin,
                        &win.bearer_auth,
                        &win.raw_key,
                        false,
                        public_origin,
                    )
                    .await;
                    status_str = "completed";
                }
                let record = json!({
                    "id": vid_id,
                    "adapter_mode": "custom_async",
                    "upstream_task_id": upstream_task_id.unwrap_or_else(|| vid_id.clone()),
                    "upstream_origin": win.origin,
                    "backup_pool_id": win.pool_id,
                    "use_fallback_key": win.used_fallback_key,
                    "auth_hash": auth_hash,
                    "model": model,
                    "size": oai_size,
                    "seconds": oai_seconds,
                    "created_at": created_at,
                    "route_id": route_cfg.id,
                    "rule_id": rule.id,
                    "status": status_str,
                    "progress": if status_str == "completed" { 100 } else { 0 },
                    "video_url": final_video_url,
                    "error_message": "",
                });
                if let Err(e) = state.tasks.put(&vid_id, record.clone()).await {
                    return gemini_json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string(), "INTERNAL");
                }
                let op_name = format!("operations/{}", vid_id);
                return (
                    StatusCode::OK,
                    Json(build_gemini_operation_response(
                        &record,
                        &op_name,
                        public_origin,
                        &route_cfg.prefix,
                    )),
                )
                    .into_response();
            }

            // Standard OpenAI `/v1/videos` upstream
            let is_json_url = rule.compat.upstream_input_media.eq_ignore_ascii_case("json_url");
            let mut hosted_ref_urls = Vec::new();
            if is_json_url && !media_list.is_empty() {
                for m in &media_list {
                    let key = MediaStorage::make_object_key(&m.ext);
                    if let Err(e) = state.storage.put_media_object(&key, m.bytes.clone(), &m.mime).await {
                        return gemini_json_error(StatusCode::BAD_GATEWAY, &e.to_string(), "INTERNAL");
                    }
                    hosted_ref_urls.push(format!("{}/f/{}", public_origin, key));
                }
            }

            let mut base_json = json!({
                "model": mapped_model,
                "prompt": prompt_str,
            });
            if !oai_size.is_empty() {
                base_json["size"] = Value::String(oai_size.clone());
            }
            if !oai_seconds.is_empty() {
                base_json["seconds"] = Value::String(oai_seconds.clone());
            }
            if !hosted_ref_urls.is_empty() {
                if hosted_ref_urls.len() == 1 {
                    base_json["input_reference"] = Value::String(hosted_ref_urls[0].clone());
                } else {
                    rule.compat.apply_json_reference_urls(&mut base_json, hosted_ref_urls);
                }
            }
            let _ = rule.compat.apply_request_json_mappings(&mut base_json);

            let use_multipart = !is_json_url && !media_list.is_empty();
            let first_media = media_list.first().cloned();

            let win = match execute_video_submit_with_failover(
                state,
                headers,
                route_cfg,
                rule,
                upstream_origin,
                primary_auth,
                primary_pool_id,
                caller_bearer,
                &model,
                &mapped_model,
                false,
                true,
                site,
                |step_m| {
                    if use_multipart {
                        let mut fields = Vec::new();
                        let eff_m = if step_m.is_empty() { &mapped_model } else { step_m };
                        fields.push(("model".to_string(), eff_m.to_string()));
                        if !prompt_str.is_empty() {
                            fields.push(("prompt".to_string(), prompt_str.clone()));
                        }
                        if let Some(sz) = base_json.get("size").and_then(|v| v.as_str()) {
                            if !sz.is_empty() {
                                fields.push(("size".to_string(), sz.to_string()));
                            }
                        }
                        if let Some(sec) = base_json.get("seconds").and_then(|v| v.as_str()) {
                            if !sec.is_empty() {
                                fields.push(("seconds".to_string(), sec.to_string()));
                            }
                        }
                        let mut files = Vec::new();
                        if let Some(ref fm) = first_media {
                            files.push((
                                "input_reference".to_string(),
                                format!("reference.{}", fm.ext),
                                fm.mime.clone(),
                                fm.bytes.clone(),
                            ));
                        }
                        let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                        ("/v1/videos".to_string(), mp_ct, mp_body)
                    } else {
                        let mut p_cl = base_json.clone();
                        if !step_m.is_empty() {
                            p_cl["model"] = Value::String(step_m.to_string());
                        }
                        let body = Bytes::from(serde_json::to_vec(&p_cl).unwrap_or_default());
                        ("/v1/videos".to_string(), "application/json".to_string(), body)
                    }
                },
            )
            .await
            {
                Ok(w) => w,
                Err(resp) => return resp,
            };

            let Ok(parsed) = serde_json::from_str::<Value>(&win.raw_text) else {
                return gemini_json_error(
                    StatusCode::BAD_GATEWAY,
                    "Invalid JSON returned from OpenAI /v1/videos upstream",
                    "BAD_GATEWAY",
                );
            };
            let upstream_id = parsed
                .get("id")
                .or_else(|| parsed.get("task_id"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let direct_url = parsed
                .get("video_url")
                .or_else(|| parsed.get("url"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if upstream_id.is_none() && direct_url.is_none() {
                return gemini_json_error(
                    StatusCode::BAD_GATEWAY,
                    "Upstream OpenAI /v1/videos response missing video ID",
                    "BAD_GATEWAY",
                );
            }

            let vid_id = format!("vid_{}", Uuid::new_v4().simple());
            let created_at = chrono::Utc::now().timestamp();
            let raw_st = parsed
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("queued")
                .to_ascii_lowercase();
            let mut status_str = if matches!(raw_st.as_str(), "completed" | "succeeded") {
                "completed"
            } else {
                "queued"
            };
            let mut final_video_url = String::new();
            if let Some(vu) = direct_url {
                final_video_url = maybe_solidify_video_url(
                    state,
                    rule,
                    route_cfg,
                    &vu,
                    &win.origin,
                    &win.bearer_auth,
                    &win.raw_key,
                    false,
                    public_origin,
                )
                .await;
                status_str = "completed";
            } else if status_str == "completed" {
                if let Some(ref uid) = upstream_id {
                    let content_src = format!("{}/v1/videos/{}/content", win.origin, uid);
                    let solidified = maybe_solidify_video_url(
                        state,
                        rule,
                        route_cfg,
                        &content_src,
                        &win.origin,
                        &win.bearer_auth,
                        &win.raw_key,
                        true,
                        public_origin,
                    )
                    .await;
                    final_video_url = if solidified != content_src {
                        solidified
                    } else {
                        format!(
                            "{}{}/v1/videos/{}/content",
                            public_origin.trim_end_matches('/'),
                            route_cfg.prefix,
                            vid_id
                        )
                    };
                }
            }

            let record = json!({
                "id": vid_id,
                "adapter_mode": "oai_video",
                "upstream_task_id": upstream_id.unwrap_or_else(|| vid_id.clone()),
                "upstream_origin": win.origin,
                "backup_pool_id": win.pool_id,
                "use_fallback_key": win.used_fallback_key,
                "auth_hash": auth_hash,
                "model": model,
                "size": oai_size,
                "seconds": oai_seconds,
                "created_at": created_at,
                "route_id": route_cfg.id,
                "rule_id": rule.id,
                "status": status_str,
                "progress": if status_str == "completed" { 100 } else { 0 },
                "video_url": final_video_url,
                "error_message": "",
            });
            if let Err(e) = state.tasks.put(&vid_id, record.clone()).await {
                return gemini_json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string(), "INTERNAL");
            }
            let op_name = format!("operations/{}", vid_id);
            (
                StatusCode::OK,
                Json(build_gemini_operation_response(
                    &record,
                    &op_name,
                    public_origin,
                    &route_cfg.prefix,
                )),
            )
                .into_response()
        }

        GeminiVideoAction::Poll {
            api_ver,
            client_op_name,
            op_id,
        } => {
            // 1. Bridged `vid_<uuid>` task (works for both `Gemini -> OpenAI` and `Gemini -> [video_async]`,
            //    and even if a task submitted via `OpenAI /v1/videos` is polled via `/v1beta/operations/vid_...`!)
            if TaskStore::is_video_task_id(&op_id) {
                let Some(found) = state.tasks.get(&op_id).await else {
                    return gemini_json_error(StatusCode::NOT_FOUND, "Video operation not found or expired", "NOT_FOUND");
                };
                if !verify_record_auth(&found, caller_raw_key, caller_bearer) {
                    return gemini_json_error(
                        StatusCode::FORBIDDEN,
                        "Video operation belongs to a different credential",
                        "PERMISSION_DENIED",
                    );
                }
                if found.get("status").and_then(|v| v.as_str()) == Some("completed")
                    && !found.get("video_url").and_then(|v| v.as_str()).unwrap_or("").is_empty()
                {
                    return (
                        StatusCode::OK,
                        Json(build_gemini_operation_response(
                            &found,
                            &client_op_name,
                            public_origin,
                            &route_cfg.prefix,
                        )),
                    )
                        .into_response();
                }
                return match poll_and_update_record(
                    state,
                    rule,
                    route_cfg,
                    found,
                    &op_id,
                    true,
                    caller_bearer,
                    true,
                    public_origin,
                )
                .await
                {
                    Ok(updated) => (
                        StatusCode::OK,
                        Json(build_gemini_operation_response(
                            &updated,
                            &client_op_name,
                            public_origin,
                            &route_cfg.prefix,
                        )),
                    )
                        .into_response(),
                    Err(resp) => resp,
                };
            }

            // 2. Native Gemini Operation Poll (pinned to the exact pool/origin recorded on Submit)
            if !is_native_gemini_upstream {
                return gemini_json_error(StatusCode::NOT_FOUND, "Video operation not found", "NOT_FOUND");
            }
            let bound = state.tasks.get_video_binding(&route_cfg.prefix, &op_id).await;
            let (eff_orig, eff_bearer, eff_raw_key, eff_op_path) = if let Some(ref b) = bound {
                let (br, rk) = resolve_bound_upstream_auth(state, route_cfg, b, caller_bearer);
                let up_name = if !b.upstream_op_name.trim().is_empty() {
                    b.upstream_op_name.trim().trim_start_matches('/')
                } else {
                    client_op_name.as_str()
                };
                let p = if up_name.starts_with("v1beta/") || up_name.starts_with("v1alpha/") {
                    format!("/{}", up_name)
                } else {
                    format!("/{}/{}", api_ver, up_name)
                };
                (b.upstream_origin.trim().trim_end_matches('/').to_string(), br, rk, p)
            } else {
                (
                    upstream_origin.trim().trim_end_matches('/').to_string(),
                    primary_auth.to_string(),
                    strip_bearer_prefix(primary_auth),
                    format!("/{}/{}", api_ver, client_op_name),
                )
            };

            let url = format!("{}{}", eff_orig, eff_op_path);
            let mut rb = state
                .http
                .get(&url)
                .timeout(std::time::Duration::from_millis(state.cfg.effective_route_upstream_timeout_ms(route_cfg)))
                .header("Accept", "application/json");
            if !eff_bearer.is_empty() {
                rb = rb.header("Authorization", &eff_bearer);
            }
            if !eff_raw_key.is_empty() {
                rb = rb.header("x-goog-api-key", &eff_raw_key);
            }
            for (hk, hv) in &rule.compat.extra_headers {
                if !hk.trim().is_empty() && !hv.trim().is_empty() {
                    rb = rb.header(hk.trim(), hv.trim());
                }
            }

            let resp = match rb.send().await {
                Ok(r) => r,
                Err(e) => {
                    let msg = crate::ops::format_reqwest_error_reason(&e, &state.cfg.scrubber, Some(&eff_orig));
                    return gemini_json_error(StatusCode::BAD_GATEWAY, &msg, "BAD_GATEWAY");
                }
            };
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let txt = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                let scrubbed = state.cfg.scrub_text(&txt, Some(&eff_orig));
                return crate::relay::finalize_response(
                    Response::builder()
                        .status(status)
                        .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
                    Body::from(scrubbed),
                );
            }
            let Ok(mut parsed) = serde_json::from_str::<Value>(&txt) else {
                return gemini_json_error(
                    StatusCode::BAD_GATEWAY,
                    "Invalid JSON returned from Gemini operation poll",
                    "BAD_GATEWAY",
                );
            };
            let bound_pool_id = bound.as_ref().map(|b| b.pool_id.as_str()).unwrap_or("");
            let bound_fb_key = bound.as_ref().map(|b| b.use_fallback_key).unwrap_or(false);
            let _ = extract_and_solidify_gemini_operation_videos(
                &mut parsed,
                state,
                rule,
                route_cfg,
                &eff_orig,
                &eff_bearer,
                &eff_raw_key,
                bound_pool_id,
                bound_fb_key,
                public_origin,
            )
            .await;
            (StatusCode::OK, Json(parsed)).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_match_gemini_and_openai_video_actions() {
        assert_eq!(
            match_video_adapter_action(&Method::POST, "/v1/videos"),
            Some(VideoAdapterAction::Submit)
        );
        assert_eq!(
            match_video_adapter_action(&Method::GET, "/v1/videos/vid_123"),
            Some(VideoAdapterAction::Poll("vid_123".into()))
        );
        assert_eq!(
            match_video_adapter_action(&Method::GET, "/v1/videos/omni-1%7Eomni-2/content"),
            Some(VideoAdapterAction::Content("omni-1~omni-2".into()))
        );

        assert_eq!(
            match_gemini_video_action(&Method::POST, "/v1beta/models/gemini-omni-1.2-flash:predictLongRunning"),
            Some(GeminiVideoAction::Submit {
                api_ver: "v1beta".into(),
                model: "gemini-omni-1.2-flash".into(),
            })
        );
        assert_eq!(
            match_gemini_video_action(&Method::GET, "/v1beta/operations/omni-111~omni-222"),
            Some(GeminiVideoAction::Poll {
                api_ver: "v1beta".into(),
                client_op_name: "operations/omni-111~omni-222".into(),
                op_id: "omni-111~omni-222".into(),
            })
        );
        assert_eq!(
            match_gemini_video_action(&Method::GET, "/v1beta/models/veo-3.0-generate-001/operations/op_abc"),
            Some(GeminiVideoAction::Poll {
                api_ver: "v1beta".into(),
                client_op_name: "models/veo-3.0-generate-001/operations/op_abc".into(),
                op_id: "op_abc".into(),
            })
        );
    }

    #[test]
    fn test_video_dimension_translations() {
        let gem_req = json!({
            "instances": [{"prompt": "ocean waves"}],
            "parameters": {
                "aspectRatio": "9:16",
                "resolution": "1080p",
                "durationSeconds": 6
            }
        });
        let (sz, sec) = gemini_params_to_openai_size_and_seconds(&gem_req);
        assert_eq!(sz, "1080x1920");
        assert_eq!(sec, "6");

        let gem_params = openai_size_and_seconds_to_gemini_params("3840x2160", "8", "", "");
        assert_eq!(gem_params["aspectRatio"], "16:9");
        assert_eq!(gem_params["resolution"], "4k");
        assert_eq!(gem_params["durationSeconds"], 8);
    }
}
