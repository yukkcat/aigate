use crate::config::RouteConfig;
use std::collections::HashMap;
use crate::media::{
    build_multipart_body, decode_base64_flexible, encode_base64, parse_multipart_zero_copy, resolve_mime_and_ext,
};
use crate::ops::feishu::now_unix_ms;
use crate::ops::RequestTracker;
use crate::relay::{
    build_effective_model_map_with_pool, build_oai_net_error_response, collect_json_ref_candidates_with_compat,
    ensure_openai_images_usage, extract_embedded_upstream_error, extract_public_origin, json_error, lookup_model_map_ci,
    read_body_bytes, resolve_dynamic_upstream_origin, resolve_input_media_bytes, safe_fetch_external_bytes,
    should_backfill_image_usage, GatewayState,
};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures_util::future::join_all;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageBridgeMode {
    None,
    Chat,
    Responses,
    Gemini { inline_b64: bool },
}

#[derive(Debug, Clone, Default)]
struct OaiDimSpec {
    pixel_str: String,
    width: u32,
    height: u32,
    aspect: String,
    canonical_oai_size: String,
    tier: String,
    has_explicit_dim: bool,
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

fn normalize_gpt_tier(val: &str) -> &'static str {
    let norm: String = val
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .collect();
    match norm.as_str() {
        "1" | "1024" | "1024px" | "1024x1024" | "1k" => "1k",
        "2" | "2048" | "2048px" | "2048x2048" | "2k" => "2k",
        "4" | "3840" | "3840px" | "3840x2160" | "2160x3840" | "4096" | "4096px" | "4096x4096" | "4k" => "4k",
        _ => "",
    }
}

fn parse_oai_dim_spec(payload: &Value, prompt_fallback: &str, accept_oai_aliases: bool) -> OaiDimSpec {
    let raw_size = payload.get("size").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut raw_aspect = if accept_oai_aliases {
        payload
            .get("aspect_ratio")
            .or_else(|| payload.get("aspectRatio"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        String::new()
    };
    let mut raw_tier = if accept_oai_aliases {
        payload
            .get("image_size")
            .or_else(|| payload.get("imageSize"))
            .or_else(|| payload.get("resolution"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        String::new()
    };

    if let Some((ws, hs)) = raw_size.split_once('x').or_else(|| raw_size.split_once('X')) {
        if let (Ok(w), Ok(h)) = (ws.trim().parse::<u32>(), hs.trim().parse::<u32>()) {
            if w > 0 && h > 0 {
                let g = gcd_u32(w, h);
                let canonical = if w == h {
                    "1024x1024"
                } else if w > h {
                    "1536x1024"
                } else {
                    "1024x1536"
                };
                return OaiDimSpec {
                    pixel_str: format!("{}x{}", w, h),
                    width: w,
                    height: h,
                    aspect: format!("{}:{}", w / g, h / g),
                    canonical_oai_size: canonical.into(),
                    tier: normalize_gpt_tier(&raw_tier).into(),
                    has_explicit_dim: true,
                };
            }
        }
    }

    if accept_oai_aliases
        && !raw_size.is_empty()
        && !raw_size.eq_ignore_ascii_case("auto")
        && !raw_size.eq_ignore_ascii_case("default")
    {
        if raw_size.contains(':') && raw_aspect.is_empty() {
            raw_aspect = raw_size.to_string();
        } else if !normalize_gpt_tier(raw_size).is_empty() && raw_tier.is_empty() {
            raw_tier = raw_size.to_string();
        }
    }

    if !raw_aspect.is_empty() && !raw_aspect.eq_ignore_ascii_case("auto") {
        let normalized_ar = raw_aspect.replace('：', ":");
        if let Some((ws, hs)) = normalized_ar.split_once(':') {
            if let (Ok(w), Ok(h)) = (ws.trim().parse::<u32>(), hs.trim().parse::<u32>()) {
                if w > 0 && h > 0 {
                    let aspect_str = if w <= 64 && h <= 64 {
                        format!("{}:{}", w, h)
                    } else {
                        let g = gcd_u32(w, h);
                        format!("{}:{}", w / g, h / g)
                    };
                    let canonical = if w == h {
                        "1024x1024"
                    } else if w > h {
                        "1536x1024"
                    } else {
                        "1024x1536"
                    };
                    return OaiDimSpec {
                        pixel_str: String::new(),
                        width: w,
                        height: h,
                        aspect: aspect_str,
                        canonical_oai_size: canonical.into(),
                        tier: normalize_gpt_tier(&raw_tier).into(),
                        has_explicit_dim: true,
                    };
                }
            }
        }
    }

    for (cand, w, h) in [
        ("16:9", 16u32, 9u32),
        ("9:16", 9, 16),
        ("4:3", 4, 3),
        ("3:4", 3, 4),
        ("3:2", 3, 2),
        ("2:3", 2, 3),
        ("21:9", 21, 9),
        ("1:1", 1, 1),
    ] {
        if prompt_fallback.contains(cand) {
            let canonical = if w == h {
                "1024x1024"
            } else if w > h {
                "1536x1024"
            } else {
                "1024x1536"
            };
            return OaiDimSpec {
                pixel_str: String::new(),
                width: w,
                height: h,
                aspect: cand.into(),
                canonical_oai_size: canonical.into(),
                tier: normalize_gpt_tier(&raw_tier).into(),
                has_explicit_dim: true,
            };
        }
    }

    OaiDimSpec {
        tier: normalize_gpt_tier(&raw_tier).into(),
        ..Default::default()
    }
}

fn build_ratio_enhanced_prompt(prompt: &str, spec: &OaiDimSpec, custom_template: &str) -> String {
    let base = if prompt.trim().is_empty() { "生成图片" } else { prompt.trim() };
    let tpl = custom_template.trim();
    if !tpl.is_empty() {
        let aspect_val = if !spec.aspect.is_empty() { spec.aspect.as_str() } else { "1:1" };
        let size_val = if !spec.pixel_str.is_empty() {
            spec.pixel_str.as_str()
        } else if !spec.canonical_oai_size.is_empty() {
            spec.canonical_oai_size.as_str()
        } else {
            "1024x1024"
        };
        let tier_val = if !spec.tier.is_empty() {
            spec.tier.to_ascii_uppercase()
        } else {
            "1K".to_string()
        };
        let rendered = tpl
            .replace("{aspect}", aspect_val)
            .replace("{size}", size_val)
            .replace("{tier}", &tier_val);
        let suffix_probe = rendered.replace("{prompt}", "").trim().to_string();
        if !suffix_probe.is_empty() && base.contains(&suffix_probe) {
            return base.to_string();
        }
        return if tpl.contains("{prompt}") {
            rendered.replace("{prompt}", base)
        } else {
            format!("{}\n\n{}", base, rendered.trim())
        };
    }

    if base.contains("目标输出图片像素尺寸为 ") || base.contains("请按照该比例生成图片") || base.contains("比例生成图片") {
        return base.to_string();
    }
    let mut out = base.to_string();
    if !spec.pixel_str.is_empty() {
        let orient = if spec.width == spec.height {
            "正方形构图"
        } else if spec.width > spec.height {
            "横屏构图"
        } else {
            "竖屏构图"
        };
        out.push_str(&format!(
            "\n\n目标输出图片像素尺寸为 {}，画布宽高比为 {}（{}），请按照该比例生成图片。",
            spec.pixel_str, spec.aspect, orient
        ));
    } else if !spec.aspect.is_empty() {
        let orient = if spec.width == spec.height {
            "正方形构图"
        } else if spec.width > spec.height {
            "横屏构图"
        } else {
            "竖屏构图"
        };
        out.push_str(&format!(
            "\n\n输出图片，宽高比为 {}（{}），请严格按照 {} 比例生成图片。",
            spec.aspect, orient, spec.aspect
        ));
    }
    match spec.tier.as_str() {
        "1k" => out.push_str("\n\n目标输出分辨率为 1K 级别，优先保证构图稳定和主体清晰。"),
        "2k" => out.push_str("\n\n目标输出分辨率为 2K 级别，尽可能输出长边约 2048px 的高清图片，保留细节纹理。"),
        "4k" => out.push_str("\n\n目标输出分辨率为 4K 级别，尽可能输出接近 3840px 长边的超清图片，保留丰富细节和干净边缘。"),
        _ => {}
    }
    out
}

fn apply_codex_ratio_to_chat(payload: &mut Value, custom_template: &str) -> bool {
    let cur_text = payload
        .get("messages")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.iter().rev().find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user")))
        .and_then(|m| m.get("content").and_then(|c| c.as_str()))
        .unwrap_or("")
        .to_string();
    let spec = parse_oai_dim_spec(payload, &cur_text, true);
    let mut changed = false;

    if spec.has_explicit_dim || !spec.tier.is_empty() {
        if let Some(msgs) = payload.get_mut("messages").and_then(|v| v.as_array_mut()) {
            if let Some(user_msg) = msgs
                .iter_mut()
                .rev()
                .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
            {
                if let Some(s) = user_msg.get("content").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                    let next = build_ratio_enhanced_prompt(&s, &spec, custom_template);
                    if next != s {
                        user_msg["content"] = Value::String(next);
                        changed = true;
                    }
                } else if let Some(parts) = user_msg.get_mut("content").and_then(|v| v.as_array_mut()) {
                    if let Some(tp) = parts.iter_mut().rev().find(|p| {
                        matches!(p.get("type").and_then(|t| t.as_str()), Some("text" | "input_text"))
                    }) {
                        let s = tp.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let next = build_ratio_enhanced_prompt(s, &spec, custom_template);
                        tp["text"] = Value::String(next);
                        changed = true;
                    }
                }
            }
        }
    }
    if let Some(obj) = payload.as_object_mut() {
        for k in ["size", "aspect_ratio", "aspectRatio", "image_size", "imageSize", "resolution"] {
            if obj.remove(k).is_some() {
                changed = true;
            }
        }
    }
    changed
}

fn apply_codex_ratio_to_responses(payload: &mut Value, custom_template: &str) -> bool {
    let cur_text = payload.get("input").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let spec = parse_oai_dim_spec(payload, &cur_text, true);
    let mut changed = false;
    if !spec.canonical_oai_size.is_empty() {
        if let Some(tools) = payload.get_mut("tools").and_then(|v| v.as_array_mut()) {
            for t in tools {
                if t.get("type").and_then(|v| v.as_str()) == Some("image_generation") {
                    t["size"] = Value::String(spec.canonical_oai_size.clone());
                    if let Some(tobj) = t.as_object_mut() {
                        tobj.remove("aspect_ratio");
                    }
                    changed = true;
                }
            }
        }
    }
    if spec.has_explicit_dim || !spec.tier.is_empty() {
        if let Some(inp) = payload.get("input").and_then(|v| v.as_str()).map(|s| s.to_string()) {
            let next = build_ratio_enhanced_prompt(&inp, &spec, custom_template);
            if next != inp {
                payload["input"] = Value::String(next);
                changed = true;
            }
        }
    }
    if let Some(obj) = payload.as_object_mut() {
        for k in ["size", "aspect_ratio", "aspectRatio", "image_size", "imageSize", "resolution"] {
            if obj.remove(k).is_some() {
                changed = true;
            }
        }
    }
    changed
}

pub(crate) async fn fetch_oai_output_image(state: &GatewayState, route_cfg: &RouteConfig, u: &str) -> Option<(Bytes, String)> {
    let custom_oss = route_cfg.oss_origin.trim().trim_end_matches('/');
    let own_media = state.cfg.active_public_media_origin();
    let own_img = state.cfg.active_public_image_origin();
    let trusted = (!custom_oss.is_empty() && u.starts_with(custom_oss))
        || (!own_media.is_empty() && u.starts_with(&own_media))
        || (!own_img.is_empty() && u.starts_with(&own_img))
        || state.cfg.has_trusted_origin_prefix(u);
    if trusted {
        let resp = state.http.get(u).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/png")
            .to_string();
        let data = resp.bytes().await.ok()?;
        if data.is_empty() {
            return None;
        }
        return Some((data, ct));
    }
    safe_fetch_external_bytes(&state.http, u).await
}

pub(crate) async fn resolve_to_public_media_url(src: &str, state: &GatewayState, public_origin: &str) -> Option<String> {
    let t = src.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with("http://") || t.starts_with("https://") {
        return Some(t.to_string());
    }
    let mut uploaded = 0usize;
    if let Ok(Value::String(u)) = state
        .storage
        .materialize_node(&Value::String(t.to_string()), &std::collections::HashMap::new(), public_origin, &mut uploaded)
        .await
    {
        if u.starts_with("http://") || u.starts_with("https://") {
            return Some(u);
        }
    }
    if t.len() >= 128 {
        if let Ok(decoded) = decode_base64_flexible(t) {
            let (mime, ext) = resolve_mime_and_ext("", "", &decoded[..decoded.len().min(64)]);
            let key = crate::r2::MediaStorage::make_object_key(&ext);
            if state.storage.put_media_object(&key, Bytes::from(decoded), &mime).await.is_ok() {
                return Some(format!("{}/f/{}", public_origin, key));
            }
        }
    }
    None
}

pub(crate) fn extract_chat_prompt_and_images(messages: Option<&Vec<Value>>) -> (String, Vec<String>) {
    let Some(msgs) = messages else {
        return (String::new(), Vec::new());
    };
    if msgs.is_empty() {
        return (String::new(), Vec::new());
    }
    static MD_IMG_RE: OnceLock<Regex> = OnceLock::new();
    let md_re = MD_IMG_RE.get_or_init(|| Regex::new(r"(?i)!\[[^\]]*\]\(((?:https?://|data:image/)[^)\s]+)\)").unwrap());

    let parse_msg = |msg: &Value| -> (String, Vec<String>) {
        let mut texts = Vec::new();
        let mut imgs = Vec::new();
        if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
            for cap in md_re.captures_iter(s) {
                if let Some(m) = cap.get(1) {
                    imgs.push(m.as_str().to_string());
                }
            }
            let cleaned = md_re.replace_all(s, "").trim().to_string();
            if !cleaned.is_empty() {
                texts.push(cleaned);
            }
        } else if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
            for part in arr {
                let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if (ptype == "text" || ptype == "input_text") && part.get("text").and_then(|v| v.as_str()).is_some() {
                    let s = part["text"].as_str().unwrap_or("");
                    for cap in md_re.captures_iter(s) {
                        if let Some(m) = cap.get(1) {
                            imgs.push(m.as_str().to_string());
                        }
                    }
                    let cleaned = md_re.replace_all(s, "").trim().to_string();
                    if !cleaned.is_empty() {
                        texts.push(cleaned);
                    }
                } else if ptype == "image_url" || ptype == "input_image" {
                    let u = part
                        .get("image_url")
                        .and_then(|x| x.as_str().or_else(|| x.get("url").and_then(|u| u.as_str())))
                        .or_else(|| part.get("url").and_then(|u| u.as_str()))
                        .unwrap_or("")
                        .trim();
                    if !u.is_empty() {
                        imgs.push(u.to_string());
                    }
                }
            }
        }
        (texts.join("\n").trim().to_string(), imgs)
    };

    let last_user_idx = msgs
        .iter()
        .rposition(|m| m.get("role").and_then(|v| v.as_str()) == Some("user"))
        .unwrap_or(msgs.len() - 1);
    let (prompt, mut chosen_imgs) = parse_msg(&msgs[last_user_idx]);
    chosen_imgs.truncate(14);
    if chosen_imgs.is_empty() && last_user_idx > 0 {
        for prev_msg in msgs[..last_user_idx].iter().rev() {
            let (_, prev_imgs) = parse_msg(prev_msg);
            if let Some(last_img) = prev_imgs.last() {
                chosen_imgs.push(last_img.clone());
                break;
            }
        }
    }
    (prompt, chosen_imgs)
}

pub(crate) fn extract_responses_prompt_and_images(payload: &Value) -> (String, Vec<String>, Option<Value>) {
    static MD_IMG_RE: OnceLock<Regex> = OnceLock::new();
    let md_re = MD_IMG_RE.get_or_init(|| Regex::new(r"(?i)!\[[^\]]*\]\(((?:https?://|data:image/)[^)\s]+)\)").unwrap());

    let extract_str = |s: &str, texts: &mut Vec<String>, imgs: &mut Vec<String>| {
        for cap in md_re.captures_iter(s) {
            if let Some(m) = cap.get(1) {
                imgs.push(m.as_str().to_string());
            }
        }
        let cleaned = md_re.replace_all(s, "").trim().to_string();
        if !cleaned.is_empty() {
            texts.push(cleaned);
        }
    };

    let parse_content_part = |part: &Value, texts: &mut Vec<String>, imgs: &mut Vec<String>| {
        if let Some(s) = part.as_str() {
            extract_str(s, texts, imgs);
            return;
        }
        let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if matches!(ptype, "text" | "input_text" | "output_text" | "") {
            if let Some(s) = part.get("text").and_then(|v| v.as_str()) {
                extract_str(s, texts, imgs);
            }
        }
        if matches!(ptype, "image_url" | "input_image" | "image") {
            let u = part
                .get("image_url")
                .and_then(|x| x.as_str().or_else(|| x.get("url").and_then(|u| u.as_str())))
                .or_else(|| part.get("url").and_then(|u| u.as_str()))
                .or_else(|| part.get("file_url").and_then(|u| u.as_str()))
                .unwrap_or("")
                .trim();
            if !u.is_empty() {
                imgs.push(u.to_string());
            }
        }
    };

    let mut texts = Vec::new();
    let mut imgs = Vec::new();
    if let Some(s) = payload.get("input").and_then(|v| v.as_str()) {
        extract_str(s, &mut texts, &mut imgs);
    } else if let Some(arr) = payload.get("input").and_then(|v| v.as_array()) {
        // Walk from latest user message or flat content parts
        let user_msgs: Vec<&Value> = arr
            .iter()
            .filter(|item| item.get("role").and_then(|r| r.as_str()) == Some("user"))
            .collect();
        if let Some(last_user) = user_msgs.last() {
            if let Some(s) = last_user.get("content").and_then(|v| v.as_str()) {
                extract_str(s, &mut texts, &mut imgs);
            } else if let Some(parts) = last_user.get("content").and_then(|v| v.as_array()) {
                for p in parts {
                    parse_content_part(p, &mut texts, &mut imgs);
                }
            }
            if imgs.is_empty() && arr.len() > 1 {
                for item in arr.iter().rev() {
                    if std::ptr::eq(item, *last_user) {
                        continue;
                    }
                    let mut tmp_t = Vec::new();
                    let mut tmp_i = Vec::new();
                    if let Some(s) = item.get("content").and_then(|v| v.as_str()) {
                        extract_str(s, &mut tmp_t, &mut tmp_i);
                    } else if let Some(parts) = item.get("content").and_then(|v| v.as_array()) {
                        for p in parts {
                            parse_content_part(p, &mut tmp_t, &mut tmp_i);
                        }
                    } else if item.get("type").and_then(|v| v.as_str()) == Some("image_generation_call") {
                        if let Some(res) = item.get("result").and_then(|v| v.as_str()) {
                            if res.starts_with("http://") || res.starts_with("https://") || res.starts_with("data:image/") {
                                tmp_i.push(res.to_string());
                            }
                        }
                    }
                    if let Some(last_img) = tmp_i.last() {
                        imgs.push(last_img.clone());
                        break;
                    }
                }
            }
        } else {
            for p in arr {
                if let Some(s) = p.get("content").and_then(|v| v.as_str()) {
                    extract_str(s, &mut texts, &mut imgs);
                } else if let Some(parts) = p.get("content").and_then(|v| v.as_array()) {
                    for sp in parts {
                        parse_content_part(sp, &mut texts, &mut imgs);
                    }
                } else {
                    parse_content_part(p, &mut texts, &mut imgs);
                }
            }
        }
    }

    if texts.is_empty() {
        if let Some(inst) = payload.get("instructions").and_then(|v| v.as_str()).map(|s| s.trim()) {
            if !inst.is_empty() {
                texts.push(inst.to_string());
            }
        }
    }
    imgs.truncate(14);

    let tool_opts = payload
        .get("tools")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|t| t.get("type").and_then(|x| x.as_str()) == Some("image_generation"))
                .cloned()
        });

    (texts.join("\n").trim().to_string(), imgs, tool_opts)
}

async fn build_bridged_image_request(
    orig_payload: &Value,
    mode: ImageBridgeMode,
    model_name: &str,
    route_cfg: &RouteConfig,
    rule: &crate::rules::RuleDef,
    is_json_url_mode: bool,
    max_batch_n: usize,
    allow_batch_fanout: bool,
    state: &GatewayState,
    public_origin: &str,
) -> Option<(String, String, Bytes, String, usize, usize)> {
    let (raw_prompt, raw_imgs, tool_opts) = match mode {
        ImageBridgeMode::Chat => {
            let (p, imgs) = extract_chat_prompt_and_images(orig_payload.get("messages").and_then(|v| v.as_array()));
            (p, imgs, None)
        }
        ImageBridgeMode::Responses => extract_responses_prompt_and_images(orig_payload),
        ImageBridgeMode::Gemini { .. } | ImageBridgeMode::None => return None,
    };
    if raw_prompt.is_empty() && raw_imgs.is_empty() {
        return None;
    }

    let req_n = orig_payload
        .get("n")
        .or_else(|| tool_opts.as_ref().and_then(|t| t.get("n")))
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
        .map(|v| (v as usize).clamp(1, max_batch_n))
        .unwrap_or(1);
    let upstream_n = if req_n > 1 && allow_batch_fanout { 1 } else { req_n };

    let mut img_body = json!({
        "model": if model_name.is_empty() { "gpt-image-1" } else { model_name },
        "prompt": if raw_prompt.is_empty() { "edit image" } else { raw_prompt.as_str() },
        "n": upstream_n
    });

    let copy_opt = |obj: &mut serde_json::Map<String, Value>, key: &str| {
        if let Some(v) = orig_payload
            .get(key)
            .or_else(|| tool_opts.as_ref().and_then(|t| t.get(key)))
        {
            if !v.is_null() {
                obj.insert(key.to_string(), v.clone());
            }
        }
    };

    if let Some(obj) = img_body.as_object_mut() {
        for k in [
            "size",
            "aspect_ratio",
            "aspectRatio",
            "image_size",
            "imageSize",
            "resolution",
            "quality",
            "background",
            "output_format",
            "output_compression",
            "moderation",
            "input_fidelity",
            "style",
        ] {
            copy_opt(obj, k);
        }
        if is_json_url_mode {
            obj.insert("response_format".into(), Value::String("url".into()));
        }
    }

    let prompt_str = img_body
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let accept_oai_aliases = rule.compat.accept_oai_image_aliases || route_cfg.inject_ratio_prompt || route_cfg.keep_ext_fields;
    let spec = parse_oai_dim_spec(&img_body, &prompt_str, accept_oai_aliases);
    if route_cfg.inject_ratio_prompt && (spec.has_explicit_dim || !spec.tier.is_empty()) {
        let enhanced = build_ratio_enhanced_prompt(&prompt_str, &spec, &rule.compat.prompt_template);
        if enhanced != prompt_str {
            img_body["prompt"] = Value::String(enhanced);
        }
        if !spec.canonical_oai_size.is_empty() {
            img_body["size"] = Value::String(spec.canonical_oai_size.clone());
        }
    } else if !route_cfg.keep_ext_fields && !is_json_url_mode && !spec.canonical_oai_size.is_empty() {
        let has_wxh = img_body
            .get("size")
            .and_then(|v| v.as_str())
            .map_or(false, |s| s.contains('x') || s.contains('X'));
        if !has_wxh {
            img_body["size"] = Value::String(spec.canonical_oai_size.clone());
        }
    }
    if let Some(obj) = img_body.as_object_mut() {
        if !route_cfg.keep_ext_fields && !is_json_url_mode {
            for k in [
                "aspect_ratio",
                "aspectRatio",
                "image_size",
                "imageSize",
                "resolution",
                "response_format",
            ] {
                obj.remove(k);
            }
        }
    }

    let mut target_path = "/v1/images/generations".to_string();
    if is_json_url_mode {
        let mut urls = Vec::new();
        for ri in &raw_imgs {
            if let Some(u) = resolve_to_public_media_url(ri, state, public_origin).await {
                urls.push(u);
            }
        }
        let img_cnt = urls.len();
        if !urls.is_empty() {
            rule.compat.apply_json_reference_urls(&mut img_body, urls);
        }
        let _ = rule.compat.apply_request_json_mappings(&mut img_body);
        if !rule.compat.custom_endpoint.trim().is_empty() {
            let ep = rule.compat.custom_endpoint.trim();
            target_path = if ep.starts_with('/') { ep.to_string() } else { format!("/{}", ep) };
        }
        let body = Bytes::from(serde_json::to_vec(&img_body).unwrap_or_default());
        return Some((target_path, "application/json".into(), body, raw_prompt, img_cnt, req_n));
    }

    if !raw_imgs.is_empty() {
        let resolved_futs = raw_imgs.iter().map(|r| resolve_input_media_bytes(r, state));
        let resolved_list: Vec<_> = join_all(resolved_futs).await.into_iter().flatten().collect();
        if !resolved_list.is_empty() {
            let _ = rule.compat.apply_request_json_mappings(&mut img_body);
            let mut fields = Vec::new();
            if let Some(obj) = img_body.as_object() {
                for (k, v) in obj {
                    if matches!(k.as_str(), "n" | "response_format") {
                        continue;
                    }
                    match v {
                        Value::String(s) if !s.is_empty() => fields.push((k.clone(), s.clone())),
                        Value::Number(num) => fields.push((k.clone(), num.to_string())),
                        Value::Bool(b) => fields.push((k.clone(), b.to_string())),
                        _ => {}
                    }
                }
            }
            fields.push(("n".into(), upstream_n.to_string()));
            let img_cnt = resolved_list.len();
            let files: Vec<_> = resolved_list
                .into_iter()
                .enumerate()
                .map(|(idx, r)| ("image".to_string(), format!("ref-{}.{}", idx, r.ext), r.mime, r.bytes))
                .collect();
            let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
            return Some(("/v1/images/edits".into(), mp_ct, mp_body, raw_prompt, img_cnt, req_n));
        }
    }

    let _ = rule.compat.apply_request_json_mappings(&mut img_body);
    if !rule.compat.custom_endpoint.trim().is_empty() {
        let ep = rule.compat.custom_endpoint.trim();
        target_path = if ep.starts_with('/') { ep.to_string() } else { format!("/{}", ep) };
    }
    let body = Bytes::from(serde_json::to_vec(&img_body).unwrap_or_default());
    Some((target_path, "application/json".into(), body, raw_prompt, 0, req_n))
}

pub(crate) fn format_bridged_images_as_chat(parsed: &Value, model_name: &str, wants_stream: bool) -> Response {
    let md_lines: Vec<String> = parsed
        .get("data")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|it| {
                    it.get("url")
                        .and_then(|u| u.as_str())
                        .map(|u| format!("![image]({})", u))
                        .or_else(|| {
                            it.get("b64_json")
                                .and_then(|b| b.as_str())
                                .map(|b| format!("![image](data:image/png;base64,{})", b))
                        })
                })
                .collect()
        })
        .unwrap_or_default();
    let content_md = md_lines.join("\n\n");
    let created_sec = (now_unix_ms() / 1000).max(0);
    let cid = format!("chatcmpl-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let usage_obj = parsed.get("usage").and_then(|u| u.as_object()).map(|u| {
        let p_tok = u.get("input_tokens").or_else(|| u.get("prompt_tokens")).and_then(|v| v.as_u64()).unwrap_or(0);
        let c_tok = u.get("output_tokens").or_else(|| u.get("completion_tokens")).and_then(|v| v.as_u64()).unwrap_or(0);
        let t_tok = u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(p_tok + c_tok);
        json!({
            "prompt_tokens": p_tok,
            "completion_tokens": c_tok,
            "total_tokens": t_tok
        })
    });
    if wants_stream {
        let c1 = json!({
            "id": cid,
            "object": "chat.completion.chunk",
            "created": created_sec,
            "model": model_name,
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": content_md }, "finish_reason": Value::Null }]
        });
        let mut c2 = json!({
            "id": cid,
            "object": "chat.completion.chunk",
            "created": created_sec,
            "model": model_name,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
        });
        if let Some(u) = usage_obj {
            c2["usage"] = u;
        }
        let sse = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", c1, c2);
        return crate::relay::finalize_response(
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache"),
            Body::from(sse),
        );
    }
    let mut out = json!({
        "id": cid,
        "object": "chat.completion",
        "created": created_sec,
        "model": model_name,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content_md },
            "finish_reason": "stop"
        }]
    });
    if let Some(u) = usage_obj {
        out["usage"] = u;
    }
    for meta_k in ["requested_n", "delivered_n", "partial"] {
        if let Some(v) = parsed.get(meta_k) {
            out[meta_k] = v.clone();
        }
    }
    (StatusCode::OK, Json(out)).into_response()
}

#[derive(Debug, Default, Clone)]
pub(crate) struct ImageUsageAccumulator {
    pub calls: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub has_input_details: bool,
    pub text_input_tokens: u64,
    pub image_input_tokens: u64,
    pub cached_tokens: u64,
    pub cached_image_tokens: u64,
    pub has_output_details: bool,
    pub output_image_tokens: u64,
    pub output_text_tokens: u64,
    first_raw: Option<Value>,
}

impl ImageUsageAccumulator {
    pub fn ingest(&mut self, usage_val: &Value) {
        let Some(u) = usage_val.as_object() else {
            return;
        };
        let inp = u
            .get("input_tokens")
            .or_else(|| u.get("prompt_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let out = u
            .get("output_tokens")
            .or_else(|| u.get("completion_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let tot = u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(inp + out);
        if tot == 0 && inp == 0 && out == 0 {
            return;
        }
        if self.calls == 0 {
            self.first_raw = Some(usage_val.clone());
        }
        self.calls += 1;
        self.input_tokens += inp;
        self.output_tokens += out;
        self.total_tokens += tot;

        if let Some(det) = u
            .get("input_tokens_details")
            .or_else(|| u.get("prompt_tokens_details"))
            .and_then(|v| v.as_object())
        {
            self.has_input_details = true;
            let img = det.get("image_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            let txt = det
                .get("text_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(|| inp.saturating_sub(img));
            let cached = det.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            let cached_img = det
                .get("cached_tokens_details")
                .and_then(|v| v.as_object())
                .and_then(|cd| cd.get("image_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            self.image_input_tokens += img;
            self.text_input_tokens += txt;
            self.cached_tokens += cached;
            self.cached_image_tokens += cached_img;
        } else {
            self.text_input_tokens += inp;
        }

        if let Some(odet) = u
            .get("output_tokens_details")
            .or_else(|| u.get("completion_tokens_details"))
            .and_then(|v| v.as_object())
        {
            self.has_output_details = true;
            let o_img = odet
                .get("image_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(out);
            let o_txt = odet.get("text_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            self.output_image_tokens += o_img;
            self.output_text_tokens += o_txt;
        } else {
            self.output_image_tokens += out;
        }
    }

    pub fn to_json(&self) -> Option<Value> {
        if self.calls == 0 {
            return None;
        }
        if self.calls == 1 {
            if let Some(Value::Object(mut raw)) = self.first_raw.clone() {
                raw.entry("input_tokens".to_string())
                    .or_insert_with(|| json!(self.input_tokens));
                raw.entry("output_tokens".to_string())
                    .or_insert_with(|| json!(self.output_tokens));
                raw.entry("total_tokens".to_string())
                    .or_insert_with(|| json!(self.total_tokens));
                return Some(Value::Object(raw));
            }
        }
        let mut out = json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "total_tokens": self.total_tokens,
        });
        if self.has_input_details {
            let mut det = json!({
                "text_tokens": self.text_input_tokens,
                "image_tokens": self.image_input_tokens,
            });
            if self.cached_tokens > 0 || self.cached_image_tokens > 0 {
                det["cached_tokens"] = json!(self.cached_tokens);
                det["cached_tokens_details"] = json!({
                    "image_tokens": self.cached_image_tokens,
                });
            }
            out["input_tokens_details"] = det;
        }
        if self.has_output_details {
            out["output_tokens_details"] = json!({
                "image_tokens": self.output_image_tokens,
                "text_tokens": self.output_text_tokens,
            });
        }
        Some(out)
    }
}

pub(crate) fn format_bridged_images_as_responses(parsed: &Value, model_name: &str, wants_stream: bool) -> Response {
    let urls: Vec<String> = parsed
        .get("data")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|it| {
                    it.get("url")
                        .and_then(|u| u.as_str())
                        .or_else(|| it.get("b64_json").and_then(|b| b.as_str()))
                        .map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let md_lines: Vec<String> = urls
        .iter()
        .map(|u| {
            if u.starts_with("http://") || u.starts_with("https://") || u.starts_with("data:") {
                format!("![image]({})", u)
            } else {
                format!("![image](data:image/png;base64,{})", u)
            }
        })
        .collect();
    let content_md = md_lines.join("\n\n");
    let created_sec = (now_unix_ms() / 1000).max(0);
    let rid = format!("resp_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]);
    let msg_id = format!("msg_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]);
    let usage_obj = parsed.get("usage").and_then(|u| u.as_object()).map(|u| {
        let p_tok = u.get("input_tokens").or_else(|| u.get("prompt_tokens")).and_then(|v| v.as_u64()).unwrap_or(0);
        let c_tok = u.get("output_tokens").or_else(|| u.get("completion_tokens")).and_then(|v| v.as_u64()).unwrap_or(0);
        let t_tok = u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(p_tok + c_tok);
        json!({
            "input_tokens": p_tok,
            "output_tokens": c_tok,
            "total_tokens": t_tok
        })
    });

    let mut output_items: Vec<Value> = Vec::new();
    for (idx, u) in urls.iter().enumerate() {
        output_items.push(json!({
            "id": format!("ig_{}_{}", &uuid::Uuid::new_v4().simple().to_string()[..12], idx),
            "type": "image_generation_call",
            "status": "completed",
            "result": u
        }));
    }
    let msg_item = json!({
        "id": msg_id,
        "type": "message",
        "role": "assistant",
        "status": "completed",
        "content": [{
            "type": "output_text",
            "text": content_md,
            "annotations": []
        }]
    });
    output_items.push(msg_item.clone());

    let mut final_resp = json!({
        "id": rid,
        "object": "response",
        "created_at": created_sec,
        "status": "completed",
        "model": model_name,
        "output": output_items,
        "output_text": content_md
    });
    if let Some(u) = usage_obj {
        final_resp["usage"] = u;
    }
    for meta_k in ["requested_n", "delivered_n", "partial"] {
        if let Some(v) = parsed.get(meta_k) {
            final_resp[meta_k] = v.clone();
        }
    }

    if wants_stream {
        let mut sse = String::new();
        let created_ev = json!({
            "type": "response.created",
            "response": {
                "id": rid,
                "object": "response",
                "created_at": created_sec,
                "status": "in_progress",
                "model": model_name,
                "output": []
            }
        });
        sse.push_str(&format!("event: response.created\ndata: {}\n\n", created_ev));
        for (idx, item) in output_items.iter().enumerate() {
            let done_ev = json!({
                "type": "response.output_item.done",
                "output_index": idx,
                "item": item
            });
            sse.push_str(&format!("event: response.output_item.done\ndata: {}\n\n", done_ev));
        }
        let delta_ev = json!({
            "type": "response.output_text.delta",
            "item_id": msg_id,
            "output_index": output_items.len().saturating_sub(1),
            "content_index": 0,
            "delta": content_md
        });
        sse.push_str(&format!("event: response.output_text.delta\ndata: {}\n\n", delta_ev));
        let completed_ev = json!({
            "type": "response.completed",
            "response": final_resp
        });
        sse.push_str(&format!("event: response.completed\ndata: {}\n\n", completed_ev));
        sse.push_str("data: [DONE]\n\n");
        return crate::relay::finalize_response(
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache"),
            Body::from(sse),
        );
    }

    (StatusCode::OK, Json(final_resp)).into_response()
}

async fn normalize_oai_image_data_array(
    arr: &mut Vec<Value>,
    caller_wants_b64: bool,
    hint_mime: &str,
    folder: &str,
    public_origin: &str,
    route_cfg: &RouteConfig,
    state: &GatewayState,
) {
    for item in arr.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        if !caller_wants_b64 {
            if let Some(b64_str) = obj.get("b64_json").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                if !b64_str.is_empty() {
                    if let Ok(decoded) = decode_base64_flexible(&b64_str) {
                        if let Ok(r2u) = state
                            .storage
                            .store_generated_image(Bytes::from(decoded), hint_mime, folder, public_origin)
                            .await
                        {
                            obj.remove("b64_json");
                            obj.insert("url".into(), Value::String(r2u));
                        }
                    }
                }
            } else if let Some(u) = obj.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                if u.starts_with("data:image/") {
                    if let Some(comma) = u.find(',') {
                        let meta_mime = u[5..comma].split(';').next().unwrap_or(hint_mime);
                        if let Ok(decoded) = decode_base64_flexible(&u[comma + 1..]) {
                            if let Ok(r2u) = state
                                .storage
                                .store_generated_image(Bytes::from(decoded), meta_mime, folder, public_origin)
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
                        && !route_cfg.keep_external_url
                    {
                        if let Some((bytes, ct)) = fetch_oai_output_image(state, route_cfg, &u).await {
                            let use_mime = if ct.is_empty() { hint_mime } else { &ct };
                            if let Ok(r2u) = state.storage.store_generated_image(bytes, use_mime, folder, public_origin).await {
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
                        obj.insert("b64_json".into(), Value::String(u[comma + 1..].to_string()));
                        obj.remove("url");
                    }
                } else if u.starts_with("http://") || u.starts_with("https://") {
                    if let Some((bytes, _)) = fetch_oai_output_image(state, route_cfg, &u).await {
                        obj.insert("b64_json".into(), Value::String(encode_base64(&bytes)));
                        obj.remove("url");
                    }
                }
            }
        }
    }
}

fn is_clearly_pure_text_llm(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return false;
    }
    if m.contains("image")
        || m.contains("img")
        || m.contains("draw")
        || m.contains("paint")
        || m.contains("art")
        || m.contains("banana")
        || m.contains("dall-e")
        || m.contains("dalle")
        || m.contains("flux")
        || m.contains("seedream")
        || m.contains("imagine")
        || m.contains("midjourney")
        || m.contains("mj")
        || m.contains("sdxl")
        || m.contains("stable-diffusion")
        || m.contains("ideogram")
        || m.contains("recraft")
        || m.contains("kolors")
        || m.contains("wanx")
    {
        return false;
    }
    m.starts_with("gpt-3")
        || m.starts_with("gpt-4")
        || m.starts_with("gpt-5")
        || m.starts_with("gpt-6")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.starts_with("claude-")
        || m.starts_with("deepseek-")
}

fn should_bridge_oai_chat_or_responses_to_images(payload: &Value, model_name: &str, route_cfg: &RouteConfig) -> bool {
    if route_cfg.in_draw_group {
        return true;
    }
    if payload
        .get("tools")
        .and_then(|v| v.as_array())
        .map_or(false, |arr| {
            arr.iter()
                .any(|t| t.get("type").and_then(|x| x.as_str()) == Some("image_generation"))
        })
    {
        return true;
    }
    !is_clearly_pure_text_llm(model_name)
}

pub async fn handle_oai_relay(
    state: &GatewayState,
    req: Request,
    route_cfg: &RouteConfig,
    sub_path: &str,
    query: &str,
    site: &str,
    tracker: &mut RequestTracker,
) -> Response {
    let (headers, method, raw_bytes) = match read_body_bytes(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let Some((auth, caller_raw_key)) =
        crate::relay::video_adapter::extract_unified_caller_credentials(&headers, query)
    else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Missing Authorization or x-goog-api-key header",
            "authentication_error",
        );
    };
    let clean_oai_query = if query.contains("key=") {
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
    let query = clean_oai_query.as_str();

    let rule = state.cfg.resolve_route_rule(route_cfg);
    let mut default_primary_origin = route_cfg.primary_origin.clone();
    let mut primary_auth = auth.clone();
    let mut primary_pool_id = String::new();
    let mut primary_pool_model_map: Option<HashMap<String, String>> = None;
    if (!route_cfg.upstreams.is_empty() || !route_cfg.primary_pools.is_empty()) && !headers.contains_key("x-upstream-origin") {
        if let Some(resolved) = state.ops.peek_primary_pool_for_route(route_cfg) {
            primary_pool_id = resolved.pool_id;
            default_primary_origin = resolved.origin;
            if !resolved.api_key.is_empty() {
                primary_auth = format!("Bearer {}", resolved.api_key);
            }
            if !resolved.model_map.is_empty() {
                primary_pool_model_map = Some(resolved.model_map);
            }
        }
    }

    let upstream_origin = match resolve_dynamic_upstream_origin(&headers, &state.cfg, &default_primary_origin, true) {
        Ok(o) => o,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, &msg, "invalid_request_error"),
    };
    let public_origin = extract_public_origin(&headers, &state.cfg);
    let model_map = build_effective_model_map_with_pool(
        &rule.compat.model_map,
        primary_pool_model_map.as_ref(),
        &route_cfg.model_map,
        &headers,
    );

    // 1. Official Google Gemini `:predictLongRunning` and `/v1beta/operations/{id}` video endpoints
    //    (supported natively on `gemini-video` rules and bridged automatically on `video-standard` / `[video_async]` rules)
    if let Some(gem_action) = crate::relay::video_adapter::match_gemini_video_action(&method, sub_path) {
        return crate::relay::video_adapter::handle_gemini_video_endpoint(
            state,
            gem_action,
            &headers,
            raw_bytes,
            route_cfg,
            &rule,
            &upstream_origin,
            &primary_auth,
            &primary_pool_id,
            &auth,
            &caller_raw_key,
            &public_origin,
            model_map.as_ref(),
            site,
            tracker,
        )
        .await;
    }

    // 1b. Gemini Files API streaming passthrough (`/v1beta/files/{id}:download?alt=media`, `/upload/v1beta/files`)
    //     for zero-R2 direct Google account Drive streaming on `gemini-video` / `video-standard` routes
    if crate::relay::video_adapter::is_gemini_files_sub_path(sub_path) {
        let primary_goog_key = primary_auth
            .strip_prefix("Bearer ")
            .or_else(|| primary_auth.strip_prefix("bearer "))
            .unwrap_or(&primary_auth)
            .trim();
        return crate::relay::video_adapter::handle_gemini_files_passthrough(
            state,
            &method,
            &headers,
            raw_bytes,
            route_cfg,
            sub_path,
            query,
            &upstream_origin,
            &primary_auth,
            primary_goog_key,
            &auth,
            &public_origin,
            tracker,
        )
        .await;
    }

    // 2. OpenAI `/v1/videos` endpoints handled by `video_adapter` when:
    //    - `[video_async]` declarative third-party adapter is active, OR
    //    - upstream protocol is `gemini_video` (OpenAI `/v1/videos` -> Gemini `:predictLongRunning` bridge), OR
    //    - polling / streaming / deleting a gateway-bridged `vid_<uuid>` task ID
    if let Some(action) = crate::relay::video_adapter::match_video_adapter_action(&method, sub_path) {
        let is_gemini_video_proto = matches!(
            rule.protocol.trim().to_ascii_lowercase().as_str(),
            "gemini_video" | "gemini-video"
        );
        let is_bridged_vid_task = match &action {
            crate::relay::video_adapter::VideoAdapterAction::Submit => false,
            crate::relay::video_adapter::VideoAdapterAction::Poll(tid)
            | crate::relay::video_adapter::VideoAdapterAction::Content(tid)
            | crate::relay::video_adapter::VideoAdapterAction::Delete(tid) => {
                crate::tasks::TaskStore::is_video_task_id(tid)
            }
        };
        if rule.video_async.is_active() || is_gemini_video_proto || is_bridged_vid_task {
            return crate::relay::video_adapter::handle_video_async_adapter(
                state,
                action,
                &headers,
                &method,
                raw_bytes,
                route_cfg,
                &rule,
                &upstream_origin,
                &primary_auth,
                &primary_pool_id,
                &auth,
                &caller_raw_key,
                &public_origin,
                model_map.as_ref(),
                false,
                site,
                tracker,
            )
            .await;
        }
    }

    // 3. Declarative async-image submit + poll adapter (`[image_async]`, e.g. Midjourney / Flux async APIs)
    if rule.image_async.is_active() {
        return crate::relay::image_async::handle_image_async_relay(
            state,
            &headers,
            &method,
            raw_bytes,
            route_cfg,
            &rule,
            sub_path,
            &upstream_origin,
            &primary_auth,
            &auth,
            &public_origin,
            model_map.as_ref(),
            site,
            tracker,
        )
        .await;
    }

    let raw_ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let gem_image_action = if rule.compat.bridge_chat_to_images {
        crate::relay::image_async::match_gemini_image_action(&method, sub_path)
    } else {
        None
    };
    let mut is_images = sub_path.contains("/images/");
    let is_videos = sub_path.contains("/videos") || sub_path.contains("/video/");
    let is_chat = sub_path.contains("/chat/completions");
    let is_responses = sub_path.contains("/responses");
    let sub_low_oai = sub_path.to_ascii_lowercase();
    let is_interactions = sub_low_oai == "/v1beta/interactions"
        || sub_low_oai.starts_with("/v1beta/interactions/")
        || sub_low_oai == "/v1/interactions"
        || sub_low_oai.starts_with("/v1/interactions/");
    let is_json_url_mode = rule.compat.upstream_input_media.eq_ignore_ascii_case("json_url");
    let mut bridge_mode = ImageBridgeMode::None;
    let mut bridge_wants_stream = false;

    let mut target_sub_path = sub_path.to_string();
    let mut caller_wants_b64 = false;
    let max_batch_n = state.cfg.active_max_image_batch_n();
    let allow_batch_fanout = state.cfg.active_image_batch_fanout() && rule.compat.fanout_multi_n;
    let mut requested_n = 1usize;
    let mut model_name = String::new();
    let mut usage_prompt_hint = String::new();
    let mut usage_input_media_count = 0usize;
    let allow_usage_backfill = should_backfill_image_usage(&headers, &state.cfg);
    let mut forward_ct = raw_ct.clone();
    let mut forward_body = raw_bytes.clone();

    if method != Method::GET && method != Method::HEAD {
        if raw_ct.to_ascii_lowercase().contains("application/json") {
            if let Ok(mut payload) = serde_json::from_slice::<Value>(&raw_bytes) {
                let mut mutated = false;
                if let Some((ref gem_m, gem_stream)) = gem_image_action {
                    let (oai_v, _, _, inline_b64) =
                        crate::relay::image_async::extract_gemini_generate_content_to_oai_json(&payload, gem_m);
                    payload = oai_v;
                    is_images = true;
                    target_sub_path = "/v1/images/generations".into();
                    bridge_mode = ImageBridgeMode::Gemini { inline_b64 };
                    bridge_wants_stream = gem_stream;
                    mutated = true;
                }
                if let Some(m) = payload
                    .get("model")
                    .or_else(|| payload.get("agent"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().strip_prefix("models/").unwrap_or(s.trim()).to_string())
                    .filter(|s| !s.is_empty())
                {
                    let has_model_field = payload.get("model").is_some();
                    if let Some(mapped) = lookup_model_map_ci(model_map.as_ref(), &m)
                        .or_else(|| state.cfg.oai_primary_model_map.get(&m.trim().to_ascii_lowercase()).cloned())
                    {
                        if has_model_field {
                            payload["model"] = Value::String(mapped.clone());
                        } else {
                            payload["agent"] = Value::String(mapped.clone());
                        }
                        mutated = true;
                        tracker.set_model(&mapped);
                        model_name = mapped;
                    } else {
                        tracker.set_model(&m);
                        model_name = m;
                    }
                }
                if is_chat || is_responses {
                    bridge_wants_stream = payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
                }

                {
                    let guard = state.cfg.active_content_guard();
                    if guard.config.enabled {
                        let m_low = model_name.to_ascii_lowercase();
                        let guard_scope = if is_videos {
                            crate::moderation::GuardScope::Video
                        } else if is_images
                            || route_cfg.in_draw_group
                            || m_low.contains("image")
                            || m_low.contains("banana")
                            || m_low.contains("flux")
                            || m_low.contains("seedream")
                            || m_low.contains("dall-e")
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
                                    if model_name.is_empty() { &route_cfg.id } else { &model_name },
                                    verdict.stage,
                                    verdict.reason
                                ),
                            );
                            return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                        }
                    }
                }

                if is_images {
                    if payload
                        .get("response_format")
                        .and_then(|v| v.as_str())
                        .map(|s| s.eq_ignore_ascii_case("b64_json"))
                        .unwrap_or(false)
                    {
                        caller_wants_b64 = true;
                    }
                    if let Some(nv) = payload
                        .get("n")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
                    {
                        requested_n = (nv as usize).clamp(1, max_batch_n);
                        if !allow_batch_fanout && (nv as usize) != requested_n {
                            payload["n"] = json!(requested_n);
                            mutated = true;
                        }
                    }
                    let prompt_str = payload.get("prompt").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    usage_prompt_hint = prompt_str.clone();
                    let accept_oai_aliases =
                        rule.compat.accept_oai_image_aliases || route_cfg.inject_ratio_prompt || route_cfg.keep_ext_fields;
                    let spec = parse_oai_dim_spec(&payload, &prompt_str, accept_oai_aliases);
                    if route_cfg.inject_ratio_prompt && (spec.has_explicit_dim || !spec.tier.is_empty()) {
                        let enhanced = build_ratio_enhanced_prompt(&prompt_str, &spec, &rule.compat.prompt_template);
                        if enhanced != prompt_str {
                            payload["prompt"] = Value::String(enhanced);
                            mutated = true;
                        }
                        if !spec.canonical_oai_size.is_empty() {
                            payload["size"] = Value::String(spec.canonical_oai_size.clone());
                            mutated = true;
                        }
                    } else if !route_cfg.keep_ext_fields && !is_json_url_mode && !spec.canonical_oai_size.is_empty() {
                        let has_wxh = payload
                            .get("size")
                            .and_then(|v| v.as_str())
                            .map_or(false, |s| s.contains('x') || s.contains('X'));
                        if !has_wxh {
                            payload["size"] = Value::String(spec.canonical_oai_size.clone());
                            mutated = true;
                        }
                    }
                    if let Some(obj) = payload.as_object_mut() {
                        if !is_json_url_mode && obj.remove("response_format").is_some() {
                            mutated = true;
                        }
                        if !route_cfg.keep_ext_fields {
                            for k in ["aspect_ratio", "aspectRatio", "image_size", "imageSize", "resolution", "response_format"] {
                                if obj.remove(k).is_some() {
                                    mutated = true;
                                }
                            }
                        }
                    }

                    let refs = collect_json_ref_candidates_with_compat(&payload, accept_oai_aliases);
                    let mask_ref = payload
                        .get("mask")
                        .and_then(|v| v.as_str().or_else(|| v.get("url").or_else(|| v.get("image_url")).and_then(|x| x.as_str())))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    usage_input_media_count = refs.len();
                    let mut sent_as_multipart = false;
                    if is_json_url_mode {
                        target_sub_path = "/v1/images/generations".into();
                        if !refs.is_empty() {
                            let mut urls = Vec::with_capacity(refs.len());
                            for r in &refs {
                                if let Some(u) = resolve_to_public_media_url(r, state, &public_origin).await {
                                    urls.push(u);
                                }
                            }
                            if !urls.is_empty() {
                                rule.compat.apply_json_reference_urls(&mut payload, urls);
                                mutated = true;
                            }
                        }
                        if requested_n > 1 && allow_batch_fanout {
                            payload["n"] = json!(1);
                            mutated = true;
                        }
                    } else if !refs.is_empty() {
                        let resolved_futs = refs.iter().map(|r| resolve_input_media_bytes(r, state));
                        let resolved_list: Vec<_> = join_all(resolved_futs).await.into_iter().flatten().collect();
                        if !resolved_list.is_empty() {
                            let _ = rule.compat.apply_request_json_mappings(&mut payload);
                            let mut fields = Vec::new();
                            if let Some(obj) = payload.as_object() {
                                for (k, v) in obj {
                                    if matches!(
                                        k.as_str(),
                                        "image"
                                            | "images"
                                            | "image_url"
                                            | "reference_images"
                                            | "file"
                                            | "files"
                                            | "file_url"
                                            | "video"
                                            | "video_url"
                                            | "youtube_url"
                                            | "mask"
                                            | "n"
                                            | "response_format"
                                    ) {
                                        continue;
                                    }
                                    match v {
                                        Value::String(s) if !s.is_empty() => fields.push((k.clone(), s.clone())),
                                        Value::Number(num) => fields.push((k.clone(), num.to_string())),
                                        Value::Bool(b) => fields.push((k.clone(), b.to_string())),
                                        _ => {}
                                    }
                                }
                            }
                            fields.push((
                                "n".into(),
                                if allow_batch_fanout {
                                    "1".into()
                                } else {
                                    requested_n.to_string()
                                },
                            ));
                            let mut files: Vec<_> = resolved_list
                                .into_iter()
                                .enumerate()
                                .map(|(idx, r)| ("image".to_string(), format!("ref-{}.{}", idx, r.ext), r.mime, r.bytes))
                                .collect();
                            if let Some(m_str) = mask_ref {
                                if let Some(mr) = resolve_input_media_bytes(&m_str, state).await {
                                    files.push(("mask".to_string(), format!("mask.{}", mr.ext), mr.mime, mr.bytes));
                                }
                            }
                            let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                            target_sub_path = "/v1/images/edits".into();
                            forward_ct = mp_ct;
                            forward_body = mp_body;
                            mutated = false;
                            sent_as_multipart = true;
                        }
                    } else {
                        if target_sub_path.ends_with("/images/edits") {
                            target_sub_path = "/v1/images/generations".into();
                        }
                        if requested_n > 1 && allow_batch_fanout {
                            payload["n"] = json!(1);
                            mutated = true;
                        }
                    }
                    if !sent_as_multipart && rule.compat.apply_request_json_mappings(&mut payload) {
                        mutated = true;
                    }
                } else if (is_chat || is_responses)
                    && rule.compat.bridge_chat_to_images
                    && should_bridge_oai_chat_or_responses_to_images(&payload, &model_name, route_cfg)
                {
                    let target_mode = if is_chat {
                        ImageBridgeMode::Chat
                    } else {
                        ImageBridgeMode::Responses
                    };
                    if let Some((b_path, b_ct, b_body, b_prompt, b_imgs, b_n)) = build_bridged_image_request(
                        &payload,
                        target_mode,
                        &model_name,
                        route_cfg,
                        &rule,
                        is_json_url_mode,
                        max_batch_n,
                        allow_batch_fanout,
                        state,
                        &public_origin,
                    )
                    .await
                    {
                        target_sub_path = b_path;
                        forward_ct = b_ct;
                        forward_body = b_body;
                        usage_prompt_hint = b_prompt;
                        usage_input_media_count = b_imgs;
                        requested_n = b_n;
                        bridge_mode = target_mode;
                        mutated = false;
                    }
                } else if route_cfg.inject_ratio_prompt && is_chat {
                    if apply_codex_ratio_to_chat(&mut payload, &rule.compat.prompt_template) {
                        mutated = true;
                    }
                } else if route_cfg.inject_ratio_prompt && is_responses {
                    if apply_codex_ratio_to_responses(&mut payload, &rule.compat.prompt_template) {
                        mutated = true;
                    }
                }

                if mutated {
                    forward_ct = "application/json".into();
                    forward_body = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
                }
            }
        } else if raw_ct.to_ascii_lowercase().contains("multipart/form-data") && is_images {
            if let Ok(parts) = parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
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
                                    &route_cfg.id,
                                    verdict.stage,
                                    verdict.reason
                                ),
                            );
                            return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                        }
                    }
                }
                if is_json_url_mode {
                    let mut obj = serde_json::Map::new();
                    let mut uploaded_urls = Vec::new();
                    for p in parts {
                        if p.filename.is_some() || (!p.content_type.is_empty() && !p.content_type.starts_with("text/")) {
                            let (mime, ext) = resolve_mime_and_ext(
                                &p.content_type,
                                p.filename.as_deref().unwrap_or(""),
                                &p.bytes[..p.bytes.len().min(64)],
                            );
                            let key = crate::r2::MediaStorage::make_object_key(&ext);
                            if state.storage.put_media_object(&key, p.bytes, &mime).await.is_ok() {
                                uploaded_urls.push(format!("{}/f/{}", public_origin, key));
                            }
                        } else if !p.name.is_empty() {
                            let field = p.name.trim_end_matches("[]").to_string();
                            let mut val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                            if field == "model" {
                                if let Some(mapped) = lookup_model_map_ci(model_map.as_ref(), &val) {
                                    val = mapped;
                                }
                                tracker.set_model(&val);
                                model_name = val.clone();
                            } else if field == "prompt" {
                                usage_prompt_hint = val.clone();
                            } else if field == "response_format" && val.eq_ignore_ascii_case("b64_json") {
                                caller_wants_b64 = true;
                            } else if field == "n" {
                                if let Ok(nv) = val.parse::<usize>() {
                                    requested_n = nv.clamp(1, max_batch_n);
                                    obj.insert(
                                        "n".into(),
                                        json!(if allow_batch_fanout { 1 } else { requested_n }),
                                    );
                                    continue;
                                }
                            }
                            if !val.is_empty() {
                                obj.insert(field, Value::String(val));
                            }
                        }
                    }
                    usage_input_media_count = uploaded_urls.len();
                    let mut json_val = Value::Object(obj);
                    if !uploaded_urls.is_empty() {
                        rule.compat.apply_json_reference_urls(&mut json_val, uploaded_urls);
                    }
                    let _ = rule.compat.apply_request_json_mappings(&mut json_val);
                    target_sub_path = "/v1/images/generations".into();
                    forward_ct = "application/json".into();
                    forward_body = Bytes::from(serde_json::to_vec(&json_val).unwrap_or_default());
                } else {
                    let mut needs_rebuild = false;
                    let mut fields: Vec<(String, String)> = Vec::new();
                    let mut files = Vec::new();
                    let mut text_media_refs: Vec<(String, String)> = Vec::new();
                    let mut dim_probe = serde_json::Map::new();
                    for p in parts {
                        if let Some(fname) = p.filename {
                            let (mime, _) = resolve_mime_and_ext(&p.content_type, &fname, &p.bytes[..p.bytes.len().min(64)]);
                            files.push((
                                if p.name.is_empty() { "image".into() } else { p.name },
                                fname,
                                mime,
                                p.bytes,
                            ));
                        } else {
                            let field_clean = p.name.trim_end_matches("[]").to_string();
                            let mut val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                            if matches!(
                                field_clean.as_str(),
                                "image" | "images" | "image_url" | "reference_images" | "mask"
                            ) && (val.starts_with("http://")
                                || val.starts_with("https://")
                                || val.starts_with("data:image/")
                                || val.len() >= 64)
                            {
                                let target_f = if field_clean == "mask" { "mask" } else { "image" };
                                text_media_refs.push((target_f.to_string(), val));
                                needs_rebuild = true;
                                continue;
                            }
                            if p.name == "model" {
                                if let Some(mapped) = lookup_model_map_ci(model_map.as_ref(), &val) {
                                    val = mapped;
                                    needs_rebuild = true;
                                }
                                tracker.set_model(&val);
                                model_name = val.clone();
                            } else if p.name == "prompt" {
                                usage_prompt_hint = val.clone();
                            } else if matches!(
                                p.name.as_str(),
                                "size" | "aspect_ratio" | "aspectRatio" | "image_size" | "imageSize" | "resolution"
                            ) {
                                dim_probe.insert(p.name.clone(), Value::String(val.clone()));
                                if p.name != "size" && !route_cfg.keep_ext_fields {
                                    needs_rebuild = true;
                                    continue;
                                }
                            } else if p.name == "response_format" {
                                if val.eq_ignore_ascii_case("b64_json") {
                                    caller_wants_b64 = true;
                                }
                                if !route_cfg.keep_ext_fields {
                                    needs_rebuild = true;
                                    continue;
                                }
                            } else if p.name == "n" {
                                if let Ok(nv) = val.parse::<usize>() {
                                    requested_n = nv.clamp(1, max_batch_n);
                                    if requested_n > 1 && allow_batch_fanout {
                                        val = "1".into();
                                        needs_rebuild = true;
                                    } else if nv != requested_n {
                                        val = requested_n.to_string();
                                        needs_rebuild = true;
                                    }
                                }
                            }
                            fields.push((p.name, val));
                        }
                    }
                    if !text_media_refs.is_empty() {
                        let futs = text_media_refs
                            .iter()
                            .map(|(_, ref_val)| resolve_input_media_bytes(ref_val, state));
                        let resolved = join_all(futs).await;
                        for (idx, ((fname_key, _), res_opt)) in text_media_refs.into_iter().zip(resolved).enumerate() {
                            if let Some(r) = res_opt {
                                let out_fname = if fname_key == "mask" {
                                    format!("mask.{}", r.ext)
                                } else {
                                    format!("ref-{}.{}", idx, r.ext)
                                };
                                files.push((fname_key, out_fname, r.mime, r.bytes));
                            }
                        }
                    }
                    usage_input_media_count = files.iter().filter(|(k, _, _, _)| k != "mask").count();
                    if route_cfg.inject_ratio_prompt {
                        let spec = parse_oai_dim_spec(&Value::Object(dim_probe), &usage_prompt_hint, true);
                        if spec.has_explicit_dim || !spec.tier.is_empty() {
                            let enhanced = build_ratio_enhanced_prompt(&usage_prompt_hint, &spec, &rule.compat.prompt_template);
                            if enhanced != usage_prompt_hint {
                                if let Some((_, pv)) = fields.iter_mut().find(|(k, _)| k == "prompt") {
                                    *pv = enhanced;
                                    needs_rebuild = true;
                                }
                            }
                            if !spec.canonical_oai_size.is_empty() {
                                if let Some((_, sv)) = fields.iter_mut().find(|(k, _)| k == "size") {
                                    if *sv != spec.canonical_oai_size {
                                        *sv = spec.canonical_oai_size.clone();
                                        needs_rebuild = true;
                                    }
                                } else {
                                    fields.push(("size".into(), spec.canonical_oai_size));
                                    needs_rebuild = true;
                                }
                            }
                        }
                    }
                    if needs_rebuild {
                        let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                        forward_ct = mp_ct;
                        forward_body = mp_body;
                    }
                }
            }
        } else if raw_ct.to_ascii_lowercase().contains("multipart/form-data") && is_videos {
            let guard = state.cfg.active_content_guard();
            if guard.config.enabled {
                if let Ok(parts) = parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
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
                        state.ops.push_event_for_site(
                            site,
                            "content_blocked",
                            &format!(
                                "前置内容拦截 [{}] `{}` ({}) | {}",
                                site,
                                &route_cfg.id,
                                verdict.stage,
                                verdict.reason
                            ),
                        );
                        return crate::moderation::build_guard_block_response(false, &guard.config, &verdict.reason);
                    }
                }
            }
        } else if raw_ct.to_ascii_lowercase().contains("multipart/form-data") {
            // Non-/images/ multipart endpoints (e.g. POST /v1/videos image-to-video, POST /v1/audio/transcriptions):
            // extract `model` zero-copy for telemetry & failover pool selection while preserving binary parts untouched.
            if let Ok(parts) = parse_multipart_zero_copy(raw_bytes.clone(), &raw_ct) {
                let mut needs_rebuild = false;
                let mut fields = Vec::new();
                let mut files = Vec::new();
                for p in parts {
                    if let Some(fname) = p.filename {
                        let (mime, _) = resolve_mime_and_ext(&p.content_type, &fname, &p.bytes[..p.bytes.len().min(64)]);
                        files.push((p.name, fname, mime, p.bytes));
                    } else {
                        let mut val = String::from_utf8_lossy(&p.bytes).trim().to_string();
                        if p.name == "model" {
                            if let Some(mapped) = model_map.as_ref().and_then(|mm| mm.get(&val)) {
                                val = mapped.clone();
                                needs_rebuild = true;
                            }
                            tracker.set_model(&val);
                            model_name = val.clone();
                        }
                        fields.push((p.name, val));
                    }
                }
                if needs_rebuild {
                    let (mp_ct, mp_body) = build_multipart_body(&fields, &files);
                    forward_ct = mp_ct;
                    forward_body = mp_body;
                }
            }
        }
    }

    if (is_images || bridge_mode != ImageBridgeMode::None) && !rule.compat.custom_endpoint.trim().is_empty() {
        let ep = rule.compat.custom_endpoint.trim();
        target_sub_path = if ep.starts_with('/') {
            ep.to_string()
        } else {
            format!("/{}", ep)
        };
    }

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::POST);
    let accept_val = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let range_val = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let extra_hdrs = rule.compat.extra_headers.clone();

    let explicit_group_tag = crate::relay::extract_request_group_tag(&headers, &state.cfg);
    let raw_grp_name = if let Some(ig) = explicit_group_tag.as_deref() {
        crate::relay::canonicalize_group_tag(ig, &state.cfg)
    } else if !route_cfg.fallback_group.is_empty() {
        crate::relay::canonicalize_group_tag(&route_cfg.fallback_group, &state.cfg)
    } else if !route_cfg.label.trim().is_empty() {
        route_cfg.label.trim().to_string()
    } else if !route_cfg.id.is_empty() {
        route_cfg.id.clone()
    } else {
        "oai_default".to_string()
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

    let effective_chain = state.ops.effective_fallback_chain(route_cfg);
    let mut effective_upstream_origin = upstream_origin.clone();
    let mut effective_primary_auth = primary_auth.clone();
    let mut pinned_existing_video_task = false;
    if is_videos && !headers.contains_key("x-upstream-origin") {
        if let Some(
            crate::relay::video_adapter::VideoAdapterAction::Poll(ref raw_vid)
            | crate::relay::video_adapter::VideoAdapterAction::Content(ref raw_vid)
            | crate::relay::video_adapter::VideoAdapterAction::Delete(ref raw_vid),
        ) = crate::relay::video_adapter::match_video_adapter_action(&method, sub_path)
        {
            if let Some(binding) = state.tasks.get_video_binding(&route_cfg.prefix, raw_vid).await {
                if !binding.upstream_origin.trim().is_empty() {
                    effective_upstream_origin = binding.upstream_origin.trim().trim_end_matches('/').to_string();
                    let (bound_bearer, _) = crate::relay::video_adapter::resolve_bound_upstream_auth(
                        state,
                        route_cfg,
                        &binding,
                        &auth,
                    );
                    if !bound_bearer.is_empty() {
                        effective_primary_auth = bound_bearer;
                    }
                    pinned_existing_video_task = true;
                }
            }
        }
    }
    if is_interactions && !pinned_existing_video_task && !headers.contains_key("x-upstream-origin") {
        let path_int_id = sub_path
            .strip_prefix("/v1beta/interactions/")
            .or_else(|| sub_path.strip_prefix("/v1/interactions/"))
            .map(|rest| rest.split('/').next().unwrap_or("").trim().to_string())
            .filter(|s| !s.is_empty());
        let body_prev_id = if path_int_id.is_none()
            && method == Method::POST
            && raw_ct.to_ascii_lowercase().contains("application/json")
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
                    effective_upstream_origin = binding.upstream_origin.trim().trim_end_matches('/').to_string();
                    let (bound_bearer, _) = crate::relay::video_adapter::resolve_bound_upstream_auth(
                        state,
                        route_cfg,
                        &binding,
                        &auth,
                    );
                    if !bound_bearer.is_empty() {
                        effective_primary_auth = bound_bearer;
                    }
                    pinned_existing_video_task = true;
                }
            }
        }
    }
    let routed_direct_to_backup = false;
    let can_failover = !pinned_existing_video_task
        && cap_ok
        && route_cfg.enable_fallback
        && (!effective_chain.is_empty() || route_cfg.has_explicit_chain())
        && state.cfg.controls.read().fallback_enabled;

    let target_url = format!("{}{}{}", effective_upstream_origin.trim_end_matches('/'), target_sub_path, query);
    let oai_start_ms = now_unix_ms();
    let oai_deadline_ms = oai_start_ms + state.cfg.effective_route_upstream_timeout_ms(route_cfg) as i64;
    let configured_hop_ms = state.cfg.effective_route_hop_timeout_ms(route_cfg);
    let compute_hop_timeout_ms = |has_failover: bool| -> u64 {
        let rem = (oai_deadline_ms - now_unix_ms()).max(5_000) as u64;
        if has_failover {
            if let Some(hop_cap) = configured_hop_ms {
                return rem.min(hop_cap);
            }
        }
        rem
    };

    // Multi-image fanout when requested_n > 1 on /v1/images/* or bridged Chat/Responses
    if (is_images || bridge_mode != ImageBridgeMode::None) && requested_n > 1 && method == Method::POST && allow_batch_fanout {
        let futs = (0..requested_n).map(|_| {
            let http = state.http.clone();
            let ops = state.ops.clone();
            let orig_cl = effective_upstream_origin.clone();
            let pfx_cl = route_cfg.prefix.clone();
            let u = target_url.clone();
            let a = effective_primary_auth.clone();
            let acc = accept_val.clone();
            let ct = forward_ct.clone();
            let b = forward_body.clone();
            let xh = extra_hdrs.clone();
            let hop_ms = compute_hop_timeout_ms(routed_direct_to_backup || can_failover);
            let req_to = std::time::Duration::from_millis(hop_ms);
            async move {
                let mut last_res = None;
                for attempt in 0..2usize {
                    let up_guard = ops.begin_upstream_attempt(&orig_cl, &pfx_cl, routed_direct_to_backup);
                    let use_fresh = attempt > 0;
                    let client: &reqwest::Client = if use_fresh {
                        crate::relay::fresh_relay_http_client()
                    } else {
                        &http
                    };
                    let mut rb = client
                        .post(&u)
                        .timeout(req_to)
                        .header("Authorization", a.clone())
                        .header("Accept", acc.clone())
                        .header("Content-Type", ct.clone());
                    if use_fresh {
                        rb = rb.header("Connection", "close");
                    }
                    for (hk, hv) in &xh {
                        if !hk.trim().is_empty() && !hv.trim().is_empty() {
                            rb = rb.header(hk.trim(), hv.trim());
                        }
                    }
                    let t0 = std::time::Instant::now();
                    let send_res = match rb.body(b.clone()).send().await {
                        Ok(r) => Ok(r),
                        Err(e) if !use_fresh && t0.elapsed() < std::time::Duration::from_millis(2500) && !crate::relay::is_reqwest_timeout(&e) => {
                            let mut rb_fresh = crate::relay::fresh_relay_http_client()
                                .post(&u)
                                .timeout(req_to)
                                .header("Authorization", a.clone())
                                .header("Accept", acc.clone())
                                .header("Content-Type", ct.clone())
                                .header("Connection", "close");
                            for (hk, hv) in &xh {
                                if !hk.trim().is_empty() && !hv.trim().is_empty() {
                                    rb_fresh = rb_fresh.header(hk.trim(), hv.trim());
                                }
                            }
                            rb_fresh.body(b.clone()).send().await
                        }
                        Err(e) => Err(e),
                    };
                    match send_res {
                        Ok(r) => {
                            let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                            let txt = r.text().await.unwrap_or_default();
                            up_guard.finish(st.as_u16(), st.as_u16() == 504, if st.is_success() { "" } else { &txt });
                            if st.is_success() || attempt == 1 || !matches!(st.as_u16(), 429 | 500 | 502 | 503 | 504) {
                                return Ok((st, txt));
                            }
                            last_res = Some(Ok((st, txt)));
                        }
                        Err(e) => {
                            let is_to = crate::relay::is_reqwest_timeout(&e);
                            up_guard.finish(if is_to { 504 } else { 502 }, is_to, &e.to_string());
                            if attempt == 1 {
                                return Err(e);
                            }
                            last_res = Some(Err(e));
                        }
                    }
                }
                last_res.unwrap_or_else(|| Ok((StatusCode::BAD_GATEWAY, String::new())))
            }
        });
        let responses = join_all(futs).await;
        let mut merged_data = Vec::new();
        let mut last_err_resp: Option<(StatusCode, String)> = None;
        let mut last_net_err: Option<reqwest::Error> = None;
        let mut hit_safety_451 = false;
        let mut hint_mime = String::new();
        let mut usage_acc = ImageUsageAccumulator::default();

        for res in responses {
            match res {
                Ok((code, txt)) => {
                    if code.as_u16() == 451 {
                        hit_safety_451 = true;
                        continue;
                    }
                    if code.is_success() {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&txt) {
                            if hint_mime.is_empty() {
                                if let Some(fmt) = parsed.get("output_format").and_then(|v| v.as_str()) {
                                    hint_mime = fmt_to_mime(fmt).to_string();
                                }
                            }
                            if let Some(u) = parsed.get("usage") {
                                usage_acc.ingest(u);
                            }
                            if let Some(arr) = parsed.get("data").and_then(|v| v.as_array()) {
                                if let Some(last) = arr.last() {
                                    merged_data.push(last.clone());
                                }
                            } else if let Some(custom_items) = rule.compat.extract_custom_response_images(&parsed) {
                                if let Some(last) = custom_items.last() {
                                    merged_data.push(last.clone());
                                }
                            }
                        }
                    } else if last_err_resp.is_none() {
                        last_err_resp = Some((code, txt));
                    }
                }
                Err(e) => {
                    if last_net_err.is_none() {
                        last_net_err = Some(e);
                    }
                }
            }
        }

        if hit_safety_451 {
            let gcfg = &state.cfg.active_content_guard().config;
            return crate::moderation::build_upstream_safety_response(false, gcfg);
        }

        if !merged_data.is_empty() {
            let cap_n = requested_n.max(1);
            if merged_data.len() > cap_n {
                let drop_n = merged_data.len() - cap_n;
                merged_data.drain(0..drop_n);
            }
            normalize_oai_image_data_array(
                &mut merged_data,
                caller_wants_b64,
                &hint_mime,
                &route_cfg.folder,
                &public_origin,
                route_cfg,
                state,
            )
            .await;
            let delivered = merged_data.len();
            let mut merged_resp = json!({
                "created": chrono::Utc::now().timestamp(),
                "data": merged_data,
                "requested_n": requested_n,
                "delivered_n": delivered,
            });
            if delivered < requested_n {
                merged_resp["partial"] = json!(true);
            }
            if let Some(u_json) = usage_acc.to_json() {
                merged_resp["usage"] = u_json;
            } else {
                ensure_openai_images_usage(&mut merged_resp, &usage_prompt_hint, usage_input_media_count, allow_usage_backfill);
            }
            if bridge_mode == ImageBridgeMode::Chat {
                return format_bridged_images_as_chat(&merged_resp, &model_name, bridge_wants_stream);
            }
            if bridge_mode == ImageBridgeMode::Responses {
                return format_bridged_images_as_responses(&merged_resp, &model_name, bridge_wants_stream);
            }
            return (StatusCode::OK, Json(merged_resp)).into_response();
        }
        if let Some((code, txt)) = last_err_resp {
            if let Some(fault) = crate::config::detect_upstream_ops_fault(code.as_u16(), &txt) {
                state.ops.spawn_upstream_ops_fault_alert(
                    site,
                    &route_cfg.label,
                    &model_name,
                    code.as_u16(),
                    fault,
                    &txt,
                );
                return json_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Upstream service temporarily busy, please retry shortly",
                    "server_error",
                );
            }
            let scrubbed = state.cfg.scrub_text(&txt, Some(&effective_upstream_origin));
            return crate::relay::finalize_response(
                Response::builder()
                    .status(code)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
                Body::from(scrubbed),
            );
        }
        if let Some(e) = last_net_err {
            return build_oai_net_error_response(&e);
        }
    }

    let send_single = |orig: &str, use_auth: &str, sub_p: &str, ct_val: &str, body_val: Bytes, is_fb: bool| {
        let url = format!("{}{}{}", orig.trim_end_matches('/'), sub_p, query);
        let http_cl = state.http.clone();
        let ops_cl = state.ops.clone();
        let orig_s = orig.to_string();
        let pfx_s = route_cfg.prefix.clone();
        let rm_cl = req_method.clone();
        let auth_s = use_auth.to_string();
        let acc_s = accept_val.clone();
        let ct_s = ct_val.to_string();
        let body_cl = body_val;
        let is_body = method != Method::GET && method != Method::HEAD;
        let xh_cl = extra_hdrs.clone();
        let rng_cl = range_val.clone();
        let hop_ms = compute_hop_timeout_ms(is_fb || can_failover);
        let req_to = std::time::Duration::from_millis(hop_ms);
        async move {
            let up_guard = ops_cl.begin_upstream_attempt(&orig_s, &pfx_s, is_fb);
            let make_rb = |force_fresh: bool| {
                let client: &reqwest::Client = if force_fresh {
                    crate::relay::fresh_relay_http_client()
                } else {
                    &http_cl
                };
                let mut rb = client
                    .request(rm_cl.clone(), &url)
                    .timeout(req_to)
                    .header("Authorization", &auth_s)
                    .header("Accept", &acc_s);
                if !is_body && !rng_cl.is_empty() {
                    rb = rb.header("Range", &rng_cl);
                }
                for (hk, hv) in &xh_cl {
                    if !hk.trim().is_empty() && !hv.trim().is_empty() {
                        rb = rb.header(hk.trim(), hv.trim());
                    }
                }
                if force_fresh {
                    rb = rb.header("Connection", "close");
                }
                if !ct_s.is_empty() {
                    rb = rb.header("Content-Type", &ct_s);
                }
                if is_body {
                    rb = rb.body(body_cl.clone());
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

    let is_video_content_fetch = is_videos
        && (method == Method::GET || method == Method::HEAD)
        && target_sub_path.contains("/content");
    let vmode = rule.compat.video_delivery_mode.trim().to_ascii_lowercase();
    let force_video_rehost = vmode == "force_r2" || vmode == "force_rehost";
    let global_video_rehost = state.cfg.controls.read().video_rehost_enabled;
    let solidify_video_content = is_video_content_fetch
        && !route_cfg.keep_external_url
        && vmode != "passthrough"
        && (force_video_rehost || global_video_rehost);
    let full_upstream_content_url = if solidify_video_content {
        format!("{}{}{}", effective_upstream_origin.trim_end_matches('/'), target_sub_path, query)
    } else {
        String::new()
    };
    let skip_trusted_video_cdn = !force_video_rehost;
    let video_folder_hint = if route_cfg.folder.trim().is_empty() {
        "vid".to_string()
    } else {
        route_cfg.folder.trim().to_string()
    };

    if solidify_video_content {
        if let Some(cached) = state.storage.lookup_cached_ingest(&full_upstream_content_url) {
            if cached.rehosted {
                if let Some(r2_resp) = state
                    .storage
                    .serve_ingested_url_http(&cached.url, method == Method::HEAD, &headers)
                    .await
                {
                    return r2_resp;
                }
            }
        }
        if method == Method::GET && (range_val.is_empty() || range_val.eq_ignore_ascii_case("bytes=0-")) {
            let mut ingest_hdrs = HashMap::new();
            if !effective_primary_auth.is_empty() {
                ingest_hdrs.insert("Authorization".to_string(), effective_primary_auth.clone());
            }
            for (hk, hv) in &extra_hdrs {
                if !hk.trim().is_empty() && !hv.trim().is_empty() {
                    ingest_hdrs.insert(hk.trim().to_string(), hv.trim().to_string());
                }
            }
            if let Ok(meta) = state
                .storage
                .ingest_external_media_url(
                    &full_upstream_content_url,
                    &video_folder_hint,
                    Some(&ingest_hdrs),
                    skip_trusted_video_cdn,
                    &public_origin,
                )
                .await
            {
                if meta.rehosted {
                    if let Some(r2_resp) = state
                        .storage
                        .serve_ingested_url_http(&meta.url, false, &headers)
                        .await
                    {
                        return r2_resp;
                    }
                }
            }
        }
    }

    let mut active_upstream_origin = effective_upstream_origin.clone();
    let mut winning_auth = effective_primary_auth.clone();
    let mut winning_pool_id = primary_pool_id.clone();
    let mut winning_used_fb_key = false;
    let mut buffered_json_resp: Option<(StatusCode, String, String)> = None;
    let mut primary_net_err_reason = String::new();
    let mut primary_net_pub_err: Option<(StatusCode, &'static str)> = None;
    let mut oai_plan: Option<crate::ops::dispatcher::UpstreamDispatchPlan> = None;
    let mut pri_target_oai: Option<crate::ops::dispatcher::ResolvedUpstreamTarget> = None;
    let mut proactive_skip_target: Option<crate::ops::dispatcher::ResolvedUpstreamTarget> = None;
    let mut proactive_skip_tag: Option<&'static str> = None;
    let mut primary_send_body = forward_body.clone();

    if !pinned_existing_video_task && !routed_direct_to_backup && !headers.contains_key("x-upstream-origin") {
        let has_avail_fb = can_failover && !rule.failover.matches_excluded_model(&model_name);
        let mut plan = state.ops.begin_upstream_dispatch(route_cfg, &model_name, has_avail_fb);
        if !plan.entries().is_empty() {
            if let Some(first_t) = plan.next_target(None, "", None, has_avail_fb) {
                if first_t.is_top_tier && !plan.had_skip() {
                    effective_upstream_origin = first_t.origin.clone();
                    active_upstream_origin = first_t.origin.clone();
                    effective_primary_auth = if !first_t.api_key.is_empty() {
                        format!("Bearer {}", first_t.api_key)
                    } else {
                        auth.clone()
                    };
                    winning_auth = effective_primary_auth.clone();
                    winning_pool_id = first_t.pool_id.clone().unwrap_or_default();
                    if !first_t.model_map.is_empty() && forward_ct.to_ascii_lowercase().contains("application/json") {
                        if let Some(mapped) = first_t
                            .model_map
                            .iter()
                            .find(|(k, _)| k.trim().eq_ignore_ascii_case(model_name.trim()))
                            .map(|(_, v)| v.trim())
                            .filter(|v| !v.is_empty())
                        {
                            if let Ok(mut v) = serde_json::from_slice::<Value>(&primary_send_body) {
                                if v.get("model").is_some() {
                                    v["model"] = Value::String(mapped.to_string());
                                    primary_send_body = Bytes::from(serde_json::to_vec(&v).unwrap_or_default());
                                }
                            }
                        }
                    }
                    pri_target_oai = Some(first_t);
                } else {
                    proactive_skip_tag = plan.skipped_reasons().first().map(|r| r.as_tag()).or(Some("overflow"));
                    proactive_skip_target = Some(first_t);
                }
            }
            oai_plan = Some(plan);
        }
    }

    let mut upstream_resp_opt = if proactive_skip_target.is_some() {
        None
    } else {
        match send_single(&effective_upstream_origin, &effective_primary_auth, &target_sub_path, &forward_ct, primary_send_body, routed_direct_to_backup).await {
            Ok(r) => Some(r),
            Err(e) => {
                let (pub_st, pub_msg) = crate::relay::classify_reqwest_transport_error(&e);
                let net_reason = crate::ops::format_reqwest_error_reason(
                    &e,
                    &state.cfg.scrubber,
                    Some(&effective_upstream_origin),
                );
                if let Some(pt) = pri_target_oai.take() {
                    pt.finish_circuit_guard(
                        &state.ops,
                        site,
                        pub_st.as_u16(),
                        &rule,
                        &net_reason,
                        &net_reason,
                        &model_name,
                    );
                }
                if !can_failover || rule.failover.matches_excluded_model(&model_name) {
                    return build_oai_net_error_response(&e);
                }
                primary_net_pub_err = Some((pub_st, pub_msg));
                primary_net_err_reason = net_reason;
                None
            }
        }
    };

    if let Some(resp) = upstream_resp_opt.take() {
        let st = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_string();

        if st.is_success() && ct.to_ascii_lowercase().contains("event-stream") {
            if let Some(pt) = pri_target_oai.take() {
                pt.finish_circuit_guard(&state.ops, site, st.as_u16(), &rule, "", "ok", &model_name);
            }
            return crate::relay::finalize_response(
                Response::builder()
                    .status(st)
                    .header(header::CONTENT_TYPE, ct)
                    .header(header::CACHE_CONTROL, "no-cache"),
                Body::from_stream(resp.bytes_stream()),
            );
        }

        if ct.to_ascii_lowercase().contains("json") || !st.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            let emb_err = if st.is_success() {
                serde_json::from_str::<Value>(&txt)
                    .ok()
                    .and_then(|v| extract_embedded_upstream_error(&v))
            } else {
                None
            };
            let fail_code = emb_err.as_ref().map(|(c, _)| *c).unwrap_or(st.as_u16());
            let is_failed = !st.is_success() || emb_err.is_some();

            if let Some(pt) = pri_target_oai.take() {
                if !is_failed {
                    pt.finish_circuit_guard(&state.ops, site, st.as_u16(), &rule, "", "ok", &model_name);
                } else if pt.should_trip_circuit(fail_code, &rule, &txt, &model_name)
                    || crate::config::detect_upstream_ops_fault(fail_code, &txt).is_some()
                {
                    let cb_reason = crate::ops::format_upstream_error_reason(
                        fail_code,
                        &txt,
                        &state.cfg.scrubber,
                        Some(&effective_upstream_origin),
                    );
                    if let Some(ev) = pt.lease.record_failure(fail_code, &cb_reason) {
                        state.ops.push_event_for_site(site, ev.kind, &ev.summary);
                    }
                } else if let Some(ev) = pt.lease.record_neutral() {
                    state.ops.push_event_for_site(site, ev.kind, &ev.summary);
                }
            }

            if is_failed && can_failover && rule.failover.should_retry_on_error(fail_code, &txt, &model_name) {
                buffered_json_resp = Some((StatusCode::from_u16(fail_code).unwrap_or(st), ct, txt));
            } else {
                buffered_json_resp = Some((st, ct, txt));
            }
        } else {
            if let Some(pt) = pri_target_oai.take() {
                pt.finish_circuit_guard(&state.ops, site, st.as_u16(), &rule, "", "ok", &model_name);
            }
            if solidify_video_content
                && st.is_success()
                && state.storage.try_claim_background_ingest(&full_upstream_content_url)
            {
                let bg_storage = state.storage.clone();
                let bg_url = full_upstream_content_url.clone();
                let bg_fld = video_folder_hint.clone();
                let bg_pub = public_origin.clone();
                let bg_auth = effective_primary_auth.clone();
                let bg_xh = extra_hdrs.clone();
                tokio::spawn(async move {
                    let mut hdrs = HashMap::new();
                    if !bg_auth.is_empty() {
                        hdrs.insert("Authorization".to_string(), bg_auth);
                    }
                    for (hk, hv) in &bg_xh {
                        if !hk.trim().is_empty() && !hv.trim().is_empty() {
                            hdrs.insert(hk.trim().to_string(), hv.trim().to_string());
                        }
                    }
                    let _ = bg_storage
                        .ingest_external_media_url(&bg_url, &bg_fld, Some(&hdrs), skip_trusted_video_cdn, &bg_pub)
                        .await;
                    bg_storage.finish_background_ingest(&bg_url);
                });
            }
            let mut builder = Response::builder().status(st).header(header::CONTENT_TYPE, ct);
            for passthrough_hdr in ["content-disposition", "content-range", "accept-ranges", "content-length"] {
                if let Some(hv) = resp.headers().get(passthrough_hdr).and_then(|v| v.to_str().ok()) {
                    builder = builder.header(passthrough_hdr, hv);
                }
            }
            return crate::relay::finalize_response(builder, Body::from_stream(resp.bytes_stream()));
        }
    }

    if let Some((st, _, txt)) = buffered_json_resp.as_ref() {
        if !st.is_success() {
            if let Some(fault) = crate::config::detect_upstream_ops_fault(st.as_u16(), txt) {
                state.ops.spawn_upstream_ops_fault_alert(
                    site,
                    &route_cfg.label,
                    &model_name,
                    st.as_u16(),
                    fault,
                    txt,
                );
            }
        }
    }

    let reason_preview = buffered_json_resp
        .as_ref()
        .map(|(st, _, txt)| {
            crate::ops::format_upstream_error_reason(
                st.as_u16(),
                txt,
                &state.cfg.scrubber,
                Some(&effective_upstream_origin),
            )
        })
        .unwrap_or_else(|| {
            if primary_net_err_reason.is_empty() {
                "网络异常".into()
            } else {
                primary_net_err_reason.clone()
            }
        });
    let trigger_status = buffered_json_resp.as_ref().map(|(st, _, _)| st.as_u16());
    let step_explicit = buffered_json_resp.as_ref().map_or(false, |(st, _, txt)| {
        !st.is_success()
            && st.as_u16() != 451
            && !rule.failover.matches_abort_keyword(txt)
            && oai_plan
                .as_ref()
                .map_or_else(
                    || effective_chain.iter().any(|s| s.explicitly_matches_trigger(Some(st.as_u16()), &reason_preview)),
                    |p| p.any_lower_tier_explicitly_matches(Some(st.as_u16()), &reason_preview),
                )
    });
    let is_proactive_skip = proactive_skip_target.is_some();
    let any_step_accepts = is_proactive_skip
        || oai_plan.as_ref().map_or_else(
            || {
                effective_chain
                    .iter()
                    .any(|s| s.enabled && !s.is_empty_target() && s.allows_trigger(trigger_status, &reason_preview))
            },
            |p| p.any_lower_tier_accepts(trigger_status, &reason_preview),
        );

    let need_fb_attempt = is_proactive_skip
        || (can_failover
            && any_step_accepts
            && (buffered_json_resp.is_none()
                || step_explicit
                || buffered_json_resp
                    .as_ref()
                    .map_or(false, |(st, _, txt)| {
                        !st.is_success()
                            && (rule.failover.should_retry_on_error(st.as_u16(), txt, &model_name)
                                || crate::config::detect_upstream_ops_fault(st.as_u16(), txt).is_some())
                    })));

    if need_fb_attempt {
        let reason = if let Some(tag) = proactive_skip_tag {
            tag.to_string()
        } else {
            reason_preview
        };
        let lease_ok = if is_proactive_skip {
            Ok(None)
        } else {
            state
                .ops
                .try_acquire_fallback_lease(site, fb_grp, &model_name)
                .map(Some)
        };
        if let Ok(_lease) = lease_ok {
            if !is_proactive_skip {
                state.ops.record_upstream_failover_out(&effective_upstream_origin);
            }
            let fb_start = now_unix_ms();
            let mut prev_key: Option<String> = None;
            let mut rescued = false;
            let mut safety_451 = false;
            let mut active_plan = oai_plan.take().unwrap_or_else(|| {
                let mut p = state.ops.begin_upstream_dispatch(route_cfg, &model_name, true);
                p.mark_origin_tried(&upstream_origin);
                p.mark_origin_tried(&effective_upstream_origin);
                p
            });
            let max_attempts = route_cfg
                .effective_fallback_retries(rule.failover.max_retries)
                .max(active_plan.entries().len().min(6))
                .clamp(1, 8);
            let mut last_fb_outcome = String::from("no_matching_pool");
            let mut cascade_status = if is_proactive_skip { None } else { trigger_status };
            let mut cascade_reason = if is_proactive_skip { String::new() } else { reason.clone() };

            for _attempt_idx in 0..max_attempts {
                if now_unix_ms() >= oai_deadline_ms - 5_000 {
                    if last_fb_outcome == "no_matching_pool" {
                        last_fb_outcome = "deadline_exceeded".into();
                    }
                    break;
                }
                let candidate = proactive_skip_target.take().or_else(|| {
                    active_plan.next_target(cascade_status, &cascade_reason, prev_key.as_deref(), true)
                });

                let Some(cand) = candidate else {
                    break;
                };
                let cand_pool_id = cand.pool_id.clone().unwrap_or_default();
                let cand_orig = cand.origin.clone();
                let mut cand_used_global_fb = false;
                let cand_auth = if cand.api_key.is_empty() {
                    auth.clone()
                } else {
                    if cand_pool_id.is_empty() {
                        prev_key = Some(cand.api_key.clone());
                        if cand.entry.api_key.trim() != cand.api_key.trim() {
                            cand_used_global_fb = true;
                        }
                    }
                    format!("Bearer {}", cand.api_key)
                };
                let mut attempt_body = forward_body.clone();
                if !cand.model_map.is_empty() && forward_ct.to_ascii_lowercase().contains("application/json") {
                    if let Some(mapped) = cand
                        .model_map
                        .iter()
                        .find(|(k, _)| k.trim().eq_ignore_ascii_case(model_name.trim()))
                        .map(|(_, v)| v.trim())
                        .filter(|v| !v.is_empty())
                    {
                        if let Ok(mut v) = serde_json::from_slice::<Value>(&attempt_body) {
                            if v.get("model").is_some() {
                                v["model"] = Value::String(mapped.to_string());
                                attempt_body = Bytes::from(serde_json::to_vec(&v).unwrap_or_default());
                            }
                        }
                    }
                }

                match send_single(&cand_orig, &cand_auth, &target_sub_path, &forward_ct, attempt_body, true).await {
                    Ok(fb_r) => {
                        let fb_st = StatusCode::from_u16(fb_r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                        let fb_ct = fb_r
                            .headers()
                            .get(reqwest::header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("application/json")
                            .to_string();
                        if fb_st.is_success() && fb_ct.to_ascii_lowercase().contains("event-stream") {
                            cand.finish_circuit_guard(&state.ops, site, fb_st.as_u16(), &rule, "", "ok", &model_name);
                            if !is_proactive_skip {
                                let dur = (now_unix_ms() - fb_start).max(0) as u64;
                                state
                                    .ops
                                    .record_fallback_end_with_detail(site, fb_grp, &model_name, &reason, "ok", true, false, dur);
                                state.ops.record_channel_fallback_outcome(&route_cfg.prefix, true, false);
                            }
                            return crate::relay::finalize_response(
                                Response::builder()
                                    .status(fb_st)
                                    .header(header::CONTENT_TYPE, fb_ct)
                                    .header(header::CACHE_CONTROL, "no-cache"),
                                Body::from_stream(fb_r.bytes_stream()),
                            );
                        }
                        if fb_st.is_success() && !fb_ct.to_ascii_lowercase().contains("json") {
                            cand.finish_circuit_guard(&state.ops, site, fb_st.as_u16(), &rule, "", "ok", &model_name);
                            if !is_proactive_skip {
                                let dur = (now_unix_ms() - fb_start).max(0) as u64;
                                state
                                    .ops
                                    .record_fallback_end_with_detail(site, fb_grp, &model_name, &reason, "ok", true, false, dur);
                                state.ops.record_channel_fallback_outcome(&route_cfg.prefix, true, false);
                            }
                            let mut builder = Response::builder().status(fb_st).header(header::CONTENT_TYPE, fb_ct);
                            for passthrough_hdr in ["content-disposition", "content-range", "accept-ranges", "content-length"] {
                                if let Some(hv) = fb_r.headers().get(passthrough_hdr).and_then(|v| v.to_str().ok()) {
                                    builder = builder.header(passthrough_hdr, hv);
                                }
                            }
                            return crate::relay::finalize_response(builder, Body::from_stream(fb_r.bytes_stream()));
                        }
                        let fb_txt = fb_r.text().await.unwrap_or_default();
                        let emb_err = if fb_st.is_success() {
                            serde_json::from_str::<Value>(&fb_txt)
                                .ok()
                                .and_then(|v| extract_embedded_upstream_error(&v))
                        } else {
                            None
                        };
                        if fb_st.is_success() && emb_err.is_none() {
                            cand.finish_circuit_guard(&state.ops, site, fb_st.as_u16(), &rule, "", "ok", &model_name);
                            active_upstream_origin = cand_orig;
                            winning_auth = cand_auth;
                            winning_pool_id = cand_pool_id;
                            winning_used_fb_key = cand_used_global_fb;
                            buffered_json_resp = Some((fb_st, fb_ct, fb_txt));
                            rescued = true;
                            last_fb_outcome = "ok".into();
                            break;
                        }
                        let code = emb_err.map(|(c, _)| c).unwrap_or(fb_st.as_u16());
                        if is_proactive_skip {
                            active_upstream_origin = cand_orig.clone();
                            buffered_json_resp = Some((StatusCode::from_u16(code).unwrap_or(fb_st), fb_ct.clone(), fb_txt.clone()));
                        }
                        last_fb_outcome = crate::ops::format_upstream_error_reason(
                            code,
                            &fb_txt,
                            &state.cfg.scrubber,
                            Some(&cand_orig),
                        );
                        cand.finish_circuit_guard(
                            &state.ops,
                            site,
                            code,
                            &rule,
                            &fb_txt,
                            &last_fb_outcome,
                            &model_name,
                        );
                        if code == 451 {
                            active_upstream_origin = cand_orig;
                            buffered_json_resp = Some((StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, fb_ct, fb_txt));
                            safety_451 = true;
                            break;
                        }
                        let is_hard_abort_kw = rule.failover.matches_abort_keyword(&fb_txt);
                        let should_continue_same_hop =
                            rule.failover.should_retry_on_error(code, &fb_txt, &model_name)
                                || crate::config::detect_upstream_ops_fault(code, &fb_txt).is_some();
                        cascade_status = Some(code);
                        cascade_reason = last_fb_outcome.clone();
                        let has_more_hops = active_plan.any_lower_tier_accepts(cascade_status, &cascade_reason);
                        if is_hard_abort_kw || (!should_continue_same_hop && !has_more_hops) {
                            break;
                        }
                    }
                    Err(e) => {
                        let (pub_st, pub_msg) = crate::relay::classify_reqwest_transport_error(&e);
                        if is_proactive_skip {
                            primary_net_pub_err = Some((pub_st, pub_msg));
                        }
                        last_fb_outcome = crate::ops::format_reqwest_error_reason(
                            &e,
                            &state.cfg.scrubber,
                            Some(&cand_orig),
                        );
                        cand.finish_circuit_guard(
                            &state.ops,
                            site,
                            pub_st.as_u16(),
                            &rule,
                            &last_fb_outcome,
                            &last_fb_outcome,
                            &model_name,
                        );
                        cascade_status = Some(pub_st.as_u16());
                        cascade_reason = last_fb_outcome.clone();
                    }
                }
            }
            if !is_proactive_skip {
                let dur = (now_unix_ms() - fb_start).max(0) as u64;
                state
                    .ops
                    .record_fallback_end_with_detail(site, fb_grp, &model_name, &reason, &last_fb_outcome, rescued, safety_451, dur);
                state.ops.record_channel_fallback_outcome(&route_cfg.prefix, rescued, safety_451);
            }
        }
    }

    let Some((status, up_ct, mut raw_text)) = buffered_json_resp else {
        let (st, msg) = primary_net_pub_err.unwrap_or((
            StatusCode::BAD_GATEWAY,
            "Upstream network transport error, please retry",
        ));
        let err_type = if st == StatusCode::SERVICE_UNAVAILABLE {
            "server_error"
        } else {
            "api_error"
        };
        return json_error(st, msg, err_type);
    };

    if up_ct.to_ascii_lowercase().contains("json") {
        if status.is_success() {
            let (restored_raw, parsed_opt) = crate::relay::parse_json_str_nonblocking(raw_text).await;
            raw_text = restored_raw;
            if let Some(mut parsed) = parsed_opt {
                if let Some((emb_st, _)) = extract_embedded_upstream_error(&parsed) {
                    if emb_st == 451 {
                        let gcfg = &state.cfg.active_content_guard().config;
                        return crate::moderation::build_upstream_safety_response(false, gcfg);
                    }
                    if let Some(fault) = crate::config::detect_upstream_ops_fault(emb_st, &raw_text) {
                        state.ops.spawn_upstream_ops_fault_alert(
                            site,
                            &route_cfg.label,
                            &model_name,
                            emb_st,
                            fault,
                            &raw_text,
                        );
                        return json_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Upstream service temporarily busy, please retry shortly",
                            "server_error",
                        );
                    }
                    let scrubbed = state.cfg.scrub_text(&raw_text, Some(&active_upstream_origin));
                    return crate::relay::finalize_response(
                        Response::builder()
                            .status(StatusCode::from_u16(emb_st).unwrap_or(StatusCode::BAD_GATEWAY))
                            .header(header::CONTENT_TYPE, "application/json; charset=utf-8"),
                        Body::from(scrubbed),
                    );
                }

                if is_images || bridge_mode != ImageBridgeMode::None {
                    if parsed.get("data").and_then(|v| v.as_array()).is_none() {
                        if let Some(custom_items) = rule.compat.extract_custom_response_images(&parsed) {
                            parsed["data"] = Value::Array(custom_items);
                        }
                    }
                    let hint_mime = parsed
                        .get("output_format")
                        .and_then(|v| v.as_str())
                        .map(fmt_to_mime)
                        .unwrap_or("")
                        .to_string();
                    if let Some(arr) = parsed.get_mut("data").and_then(|v| v.as_array_mut()) {
                        let cap_n = requested_n.max(1);
                        if arr.len() > cap_n {
                            let drop_n = arr.len() - cap_n;
                            arr.drain(0..drop_n);
                        }
                        normalize_oai_image_data_array(
                            arr,
                            caller_wants_b64,
                            &hint_mime,
                            &route_cfg.folder,
                            &public_origin,
                            route_cfg,
                            state,
                        )
                        .await;
                        let delivered = arr.len();
                        if requested_n > 1 {
                            parsed["requested_n"] = json!(requested_n);
                            parsed["delivered_n"] = json!(delivered);
                            if delivered < requested_n {
                                parsed["partial"] = json!(true);
                            }
                        }
                        ensure_openai_images_usage(&mut parsed, &usage_prompt_hint, usage_input_media_count, allow_usage_backfill);
                        match bridge_mode {
                            ImageBridgeMode::Chat => {
                                return format_bridged_images_as_chat(&parsed, &model_name, bridge_wants_stream);
                            }
                            ImageBridgeMode::Responses => {
                                return format_bridged_images_as_responses(&parsed, &model_name, bridge_wants_stream);
                            }
                            ImageBridgeMode::Gemini { inline_b64 } => {
                                let force_gem_url =
                                    !matches!(route_cfg.kind, crate::config::RouteKind::OpenAi) && route_cfg.force_url;
                                return crate::relay::image_async::format_bridged_images_as_gemini(
                                    &parsed,
                                    &model_name,
                                    bridge_wants_stream,
                                    inline_b64,
                                    force_gem_url,
                                    state,
                                    route_cfg,
                                )
                                .await;
                            }
                            ImageBridgeMode::None => {}
                        }
                        return (status, Json(parsed)).into_response();
                    }
                }

                if is_chat {
                    if let Some(choices) = parsed.get_mut("choices").and_then(|v| v.as_array_mut()) {
                        static DATA_URI_RE: OnceLock<Regex> = OnceLock::new();
                        let re = DATA_URI_RE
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
                                    static OAI_MD_IMG_RE: OnceLock<Regex> = OnceLock::new();
                                    let md_re = OAI_MD_IMG_RE.get_or_init(|| {
                                        Regex::new(r#"!\[[^\]]*\]\(\s*(https?://[^\s\)\"']+?)\s*\)"#).unwrap()
                                    });
                                    let active_pub_media = state.cfg.active_public_media_origin();
                                    let active_pub_img = state.cfg.active_public_image_origin();
                                    let mut rehosted: HashMap<String, String> = HashMap::new();
                                    let snap_txt = updated.clone();
                                    for cap in md_re.captures_iter(&snap_txt) {
                                        let Some(u) = cap.get(1).map(|m| m.as_str().to_string()) else {
                                            continue;
                                        };
                                        if (!active_pub_media.is_empty() && u.starts_with(&active_pub_media))
                                            || (!active_pub_img.is_empty() && u.starts_with(&active_pub_img))
                                            || (!public_origin.is_empty() && u.starts_with(&public_origin))
                                        {
                                            continue;
                                        }
                                        if let Some(r2u) = rehosted.get(&u) {
                                            updated = updated.replace(&u, r2u);
                                            continue;
                                        }
                                        if let Some((bytes, ct)) = fetch_oai_output_image(state, route_cfg, &u).await {
                                            if ct.to_ascii_lowercase().starts_with("image/")
                                                || crate::media::extract_image_dimensions(&bytes).is_some()
                                            {
                                                let use_mime = if ct.is_empty() {
                                                    "image/png"
                                                } else {
                                                    ct.split(';').next().unwrap_or("image/png").trim()
                                                };
                                                if let Ok(r2u) = state
                                                    .storage
                                                    .store_generated_image(bytes, use_mime, &route_cfg.folder, &public_origin)
                                                    .await
                                                {
                                                    updated = updated.replace(&u, &r2u);
                                                    rehosted.insert(u, r2u);
                                                }
                                            }
                                        }
                                    }
                                }
                                choice["message"]["content"] = Value::String(updated);
                            }
                        }
                        return (status, Json(parsed)).into_response();
                    }
                }

                if is_responses {
                    if let Some(outputs) = parsed.get_mut("output").and_then(|v| v.as_array_mut()) {
                        for item in outputs {
                            if item.get("type").and_then(|v| v.as_str()) == Some("image_generation_call") {
                                if let Some(b64) = item.get("result").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                                    if b64.len() > 256 && !b64.starts_with("http") {
                                        if let Ok(decoded) = decode_base64_flexible(&b64) {
                                            if let Ok(r2u) = state
                                                .storage
                                                .store_generated_image(
                                                    Bytes::from(decoded),
                                                    "image/png",
                                                    &route_cfg.folder,
                                                    &public_origin,
                                                )
                                                .await
                                            {
                                                item["result"] = Value::String(r2u);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        return (status, Json(parsed)).into_response();
                    }
                }

                if is_videos {
                    if method == Method::POST {
                        if let Some(vid_id) = parsed
                            .get("id")
                            .or_else(|| parsed.get("task_id"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                        {
                            let now_sec = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let auth_hash = crate::tasks::TaskStore::hash_auth(if caller_raw_key.is_empty() {
                                &auth
                            } else {
                                &caller_raw_key
                            });
                            let _ = state
                                .tasks
                                .put_video_binding(&crate::tasks::VideoTaskBinding {
                                    route_prefix: route_cfg.prefix.clone(),
                                    raw_id: vid_id,
                                    upstream_op_name: String::new(),
                                    upstream_origin: active_upstream_origin.clone(),
                                    pool_id: winning_pool_id.clone(),
                                    use_fallback_key: winning_used_fb_key,
                                    self_pool_semantics: true,
                                    model: model_name.clone(),
                                    auth_hash,
                                    created_at: now_sec,
                                })
                                .await;
                        }
                    }
                    let _ = crate::relay::cdn::solidify_video_response_json(
                        &mut parsed,
                        state,
                        route_cfg,
                        &rule,
                        &active_upstream_origin,
                        &winning_auth,
                        "",
                        &public_origin,
                    )
                    .await;
                    return (status, Json(parsed)).into_response();
                }
                if is_interactions && method == Method::POST {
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
                        let auth_hash = crate::tasks::TaskStore::hash_auth(if caller_raw_key.is_empty() {
                            &auth
                        } else {
                            &caller_raw_key
                        });
                        let _ = state
                            .tasks
                            .put_video_binding(&crate::tasks::VideoTaskBinding {
                                route_prefix: route_cfg.prefix.clone(),
                                raw_id: int_id,
                                upstream_op_name: String::new(),
                                upstream_origin: active_upstream_origin.clone(),
                                pool_id: winning_pool_id.clone(),
                                use_fallback_key: winning_used_fb_key,
                                self_pool_semantics: true,
                                model: model_name.clone(),
                                auth_hash,
                                created_at: now_sec,
                            })
                            .await;
                    }
                }
            }
        }
        if !status.is_success() {
            if status.as_u16() == 451 {
                let gcfg = &state.cfg.active_content_guard().config;
                return crate::moderation::build_upstream_safety_response(false, gcfg);
            }
            if let Some(fault) = crate::config::detect_upstream_ops_fault(status.as_u16(), &raw_text) {
                state.ops.spawn_upstream_ops_fault_alert(
                    site,
                    &route_cfg.label,
                    &model_name,
                    status.as_u16(),
                    fault,
                    &raw_text,
                );
                return json_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Upstream service temporarily busy, please retry shortly",
                    "server_error",
                );
            }
        }
        let scrubbed = state.cfg.scrub_text(&raw_text, Some(&active_upstream_origin));
        return crate::relay::finalize_response(
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, up_ct),
            Body::from(scrubbed),
        );
    }

    if !status.is_success() {
        if status.as_u16() == 451 {
            let gcfg = &state.cfg.active_content_guard().config;
            return crate::moderation::build_upstream_safety_response(false, gcfg);
        }
        if let Some(fault) = crate::config::detect_upstream_ops_fault(status.as_u16(), &raw_text) {
            state.ops.spawn_upstream_ops_fault_alert(
                site,
                &route_cfg.label,
                &model_name,
                status.as_u16(),
                fault,
                &raw_text,
            );
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Upstream service temporarily busy, please retry shortly",
                "server_error",
            );
        }
    }
    let scrubbed = state.cfg.scrub_text(&raw_text, Some(&active_upstream_origin));
    crate::relay::finalize_response(
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, up_ct),
        Body::from(scrubbed),
    )
}

fn fmt_to_mime(fmt: &str) -> &'static str {
    match fmt.trim().to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_usage_accumulator_preserves_and_sums_token_details() {
        let mut single = ImageUsageAccumulator::default();
        single.ingest(&json!({
            "input_tokens": 2278,
            "output_tokens": 1809,
            "total_tokens": 4087,
            "input_tokens_details": {
                "text_tokens": 290,
                "image_tokens": 1988,
                "cached_tokens": 0
            }
        }));
        let single_out = single.to_json().expect("single usage");
        assert_eq!(single_out["input_tokens"], 2278);
        assert_eq!(single_out["output_tokens"], 1809);
        assert_eq!(single_out["input_tokens_details"]["text_tokens"], 290);
        assert_eq!(single_out["input_tokens_details"]["image_tokens"], 1988);

        let mut multi = ImageUsageAccumulator::default();
        for _ in 0..2 {
            multi.ingest(&json!({
                "prompt_tokens": 500,
                "completion_tokens": 1056,
                "prompt_tokens_details": {
                    "text_tokens": 100,
                    "image_tokens": 400,
                    "cached_tokens": 50,
                    "cached_tokens_details": { "image_tokens": 30 }
                }
            }));
        }
        let multi_out = multi.to_json().expect("multi usage");
        assert_eq!(multi_out["input_tokens"], 1000);
        assert_eq!(multi_out["output_tokens"], 2112);
        assert_eq!(multi_out["total_tokens"], 3112);
        assert_eq!(multi_out["input_tokens_details"]["text_tokens"], 200);
        assert_eq!(multi_out["input_tokens_details"]["image_tokens"], 800);
        assert_eq!(multi_out["input_tokens_details"]["cached_tokens"], 100);
        assert_eq!(multi_out["input_tokens_details"]["cached_tokens_details"]["image_tokens"], 60);
    }
}
