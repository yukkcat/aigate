//! Pure Banana/Gemini image model classification, resolution tier & aspect-ratio parsing,
//! safety-block detection, thinking config, and search-tool normalization helpers.

use crate::config::RouteConfig;
use crate::relay::GatewayState;
use axum::http::HeaderMap;
use serde_json::{json, Value};
use std::collections::HashMap;

// Aspect-ratio-invariant total pixel area (`width * height`) thresholds for 2K / 4K / 8K tiers:
// - 1K across all ratios (1:1 1024x1024, 16:9 1376x768, 4:1 2048x512, 8:1 2896x362, 3:2 1536x1024) is ~0.64M - 1.57M px
// - 2K across all ratios (5:1 3000x600 = 1.80M, HD 1920x1080 = 2.07M, 1:1 2048x2048 = 4.19M, 21:9 3168x1344 = 4.26M) is ~1.80M - 4.30M px
// - 4K across all ratios (6:1 6000x1000 = 6.00M, 5:1 6000x1200 = 7.20M, UHD 3840x2160 = 8.29M, 1:1 4096x4096 = 16.78M) is >= 6.00M px
// - 8K across all ratios (UHD 7680x4320 = 33.18M, 1:1 8192x8192 = 67.11M) is ~33.18M - 67.11M px
pub(crate) const MIN_PIXELS_8K: u64 = 28_000_000;
pub(crate) const MIN_PIXELS_4K: u64 = 6_000_000;
pub(crate) const MIN_PIXELS_2K: u64 = 1_600_000;

pub(crate) fn tier_from_min_pixels(min_pixels: u64) -> &'static str {
    if min_pixels >= MIN_PIXELS_8K {
        "8K"
    } else if min_pixels >= MIN_PIXELS_4K {
        "4K"
    } else {
        "2K"
    }
}

pub(crate) fn is_gemini_thought_part(part: &Value) -> bool {
    part.get("thought").and_then(|v| v.as_bool()).unwrap_or(false)
}

pub(crate) fn parse_pixel_wxh(s: &str) -> Option<(u32, u32)> {
    let (w_s, h_s) = s.split_once('x').or_else(|| s.split_once('X'))?;
    if !(2..=5).contains(&w_s.len()) || !(2..=5).contains(&h_s.len()) {
        return None;
    }
    let w = w_s.parse::<u32>().ok()?;
    let h = h_s.parse::<u32>().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

pub fn is_upstream_safety_block(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    low.contains("prompt or image unsafe")
        || low.contains("image_prohibited_content")
        || low.contains("prohibited_content")
        || low.contains("image_safety")
        || low.contains("image_other")
        || low.contains("unable to show the generated")
        || low.contains("image generation blocked")
        || low.contains("request blocked for an unspecified policy reason")
        || low.contains("request blocked due to prohibited content")
        || low.contains("input blocked:")
        || low.contains("prohibited use policy")
        || low.contains("content policy violation")
        || low.contains("safety_violation")
        || low.contains("recitation")
}

pub(crate) fn extract_gemini_prompt_feedback_block_reason(data: &Value) -> Option<String> {
    let reason = data
        .pointer("/promptFeedback/blockReason")
        .or_else(|| data.pointer("/prompt_feedback/block_reason"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("BLOCK_REASON_UNSPECIFIED"))?;
    Some(reason.to_string())
}

pub(crate) fn is_gemini_text_only_safety_refusal(data: &Value) -> bool {
    let Some(parts) = data.pointer("/candidates/0/content/parts").and_then(|v| v.as_array()) else {
        return false;
    };
    let mut combined = String::new();
    for p in parts {
        if is_gemini_thought_part(p) {
            continue;
        }
        if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
            if !t.trim().is_empty() {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(t.trim());
            }
        }
    }
    if combined.is_empty() {
        return false;
    }
    if is_upstream_safety_block(&combined) {
        return true;
    }
    let low = combined.to_ascii_lowercase();
    let has_refusal_verb = low.contains("cannot generate")
        || low.contains("can't generate")
        || low.contains("unable to generate")
        || low.contains("cannot create")
        || low.contains("can't create")
        || combined.contains("无法生成")
        || combined.contains("不能生成")
        || combined.contains("抱歉，我无法");
    let has_policy_reason = low.contains("policy")
        || low.contains("policies")
        || low.contains("guideline")
        || low.contains("safety")
        || low.contains("unsafe")
        || low.contains("explicit")
        || low.contains("nudity")
        || low.contains("harmful")
        || low.contains("prohibited")
        || combined.contains("政策")
        || combined.contains("安全")
        || combined.contains("色情")
        || combined.contains("裸露")
        || combined.contains("违规");
    has_refusal_verb && has_policy_reason
}

pub fn normalize_banana_model_typo(model: &str) -> String {
    model.trim().to_string()
}

pub fn is_banana3_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.contains("3.1-pro-image") || m.ends_with("-3") || m.ends_with("3")
}

pub fn is_banana2_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    matches!(
        m.as_str(),
        "gemini-3.1-flash-image-preview" | "gemini-3.1-flash-image"
    ) || m.ends_with("-2")
}

pub fn is_1k_only_banana_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    matches!(
        m.as_str(),
        "gemini-2.5-flash-image"
            | "gemini-2.5-flash-image-preview"
            | "gemini-3.1-flash-lite-image"
            | "nano-banana"
            | "nano-banana-1"
    ) || m.ends_with("-lite")
        || m.contains("-lite-")
}

pub fn is_banana_image_generation_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    !m.is_empty() && (m.contains("image") || m.contains("banana") || m.contains("imagen"))
}

pub fn is_primary_line_banana_model(model: &str) -> bool {
    let m = normalize_banana_model_typo(model).to_ascii_lowercase();
    if m.is_empty() || m == "banana" || m == "gemini-files" {
        return true;
    }
    if m.contains("lite") {
        return false;
    }
    if is_banana3_model(&m) || m.contains("pro") || m.contains("2.1") || is_banana2_model(&m) {
        return true;
    }
    false
}

pub fn classify_banana_fallback_bucket(model: &str) -> &'static str {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return "other";
    }
    if is_banana3_model(&m) {
        return "banana3";
    }
    if m.contains("pro") {
        return "pro";
    }
    if m.contains("2.1") {
        return "banana21";
    }
    if !m.contains("lite") && (m.contains("3.1-flash") || m.contains("banana-2") || m.contains("banana2")) {
        return "banana2";
    }
    "banana1"
}

pub fn parse_banana_tier_token(val: &str, model: &str) -> Option<&'static str> {
    let s = val.trim().to_ascii_uppercase();
    match s.as_str() {
        "512" | "512PX" | "0.5K" | "IMAGE_SIZE_FIVE_TWELVE" => Some("512"),
        "1K" | "1024" | "1024PX" | "IMAGE_SIZE_ONE_K" => Some("1K"),
        "2K" | "2048" | "2048PX" | "IMAGE_SIZE_TWO_K" => Some("2K"),
        "4K" | "4096" | "4096PX" | "IMAGE_SIZE_FOUR_K" => Some("4K"),
        "8K" | "8192" | "8192PX" | "IMAGE_SIZE_EIGHT_K" => {
            if is_banana3_model(model) {
                Some("8K")
            } else {
                Some("4K")
            }
        }
        _ => None,
    }
}

pub(crate) fn is_valid_banana_ratio(s: &str) -> bool {
    matches!(
        s,
        "1:1"
            | "16:9"
            | "9:16"
            | "4:3"
            | "3:4"
            | "3:2"
            | "2:3"
            | "4:5"
            | "5:4"
            | "21:9"
            | "1:4"
            | "4:1"
            | "1:8"
            | "8:1"
    )
}

pub(crate) fn extract_gemini_response_format_image(payload: &Value) -> Option<&serde_json::Map<String, Value>> {
    let gen_cfg = payload.get("generationConfig").or_else(|| payload.get("generation_config"))?;
    let rf = gen_cfg.get("responseFormat").or_else(|| gen_cfg.get("response_format"))?;
    rf.get("image").and_then(|v| v.as_object())
}

pub(crate) fn gemini_requests_uri_delivery(payload: &Value) -> bool {
    extract_gemini_response_format_image(payload)
        .and_then(|img| img.get("delivery"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().eq_ignore_ascii_case("uri"))
        .unwrap_or(false)
}

pub(crate) fn tier_rank(tier: &str) -> u8 {
    match tier {
        "512" => 0,
        "1K" => 1,
        "2K" => 2,
        "4K" => 3,
        "8K" => 4,
        _ => 1,
    }
}

pub(crate) fn higher_tier(a: Option<&'static str>, b: Option<&'static str>) -> Option<&'static str> {
    match (a, b) {
        (Some(x), Some(y)) => {
            if tier_rank(y) > tier_rank(x) {
                Some(y)
            } else {
                Some(x)
            }
        }
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

pub(crate) fn parse_wxh_tier(raw_pixel_size: &str, model: &str) -> Option<&'static str> {
    let (ws, hs) = raw_pixel_size.split_once('x').or_else(|| raw_pixel_size.split_once('X'))?;
    let w = ws.trim().parse::<u64>().ok()?;
    let h = hs.trim().parse::<u64>().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let area = w.saturating_mul(h);
    if area >= MIN_PIXELS_8K {
        return Some(if is_banana3_model(model) { "8K" } else { "4K" });
    }
    if area >= MIN_PIXELS_4K {
        return Some("4K");
    }
    if area >= MIN_PIXELS_2K {
        return Some("2K");
    }
    let geo = ((w as f64) * (h as f64)).sqrt();
    if geo <= 560.0 {
        return Some("512");
    }
    Some("1K")
}

pub(crate) fn parse_quality_tier(raw_quality: &str, model: &str, accept_oai_aliases: bool) -> Option<&'static str> {
    match raw_quality.trim().to_ascii_lowercase().as_str() {
        "xhigh" | "max" if accept_oai_aliases => Some(if is_banana3_model(model) { "8K" } else { "4K" }),
        "high" => Some("4K"),
        "medium" | "hd" => Some("2K"),
        "low" | "standard" => Some("1K"),
        _ => None,
    }
}

pub(crate) fn extract_banana_model_hint(
    sub_path: &str,
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
) -> String {
    if let Some(idx) = sub_path.find("/models/") {
        let after = &sub_path[idx + 8..];
        let end = after.find([':', '/']).unwrap_or(after.len());
        let cand = after[..end].trim();
        if !cand.is_empty() {
            return normalize_banana_model_typo(cand);
        }
    }
    if let Some(p) = payload {
        if let Some(m) = p
            .get("model")
            .or_else(|| p.get("agent"))
            .and_then(|v| v.as_str())
        {
            let clean = m.trim().strip_prefix("models/").unwrap_or(m.trim());
            if !clean.is_empty() {
                return normalize_banana_model_typo(clean);
            }
        }
    }
    if let Some(ff) = form_fields {
        if let Some(m) = ff.get("model") {
            if !m.trim().is_empty() {
                return normalize_banana_model_typo(m);
            }
        }
    }
    String::new()
}

#[allow(dead_code)]
pub(crate) fn detect_requested_min_pixels(
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
    model: &str,
) -> u64 {
    detect_requested_min_pixels_with_compat(payload, form_fields, model, true)
}

pub(crate) fn detect_requested_min_pixels_with_compat(
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
    model: &str,
    accept_oai_aliases: bool,
) -> u64 {
    match detect_requested_tier_with_compat(payload, form_fields, model, accept_oai_aliases) {
        "8K" => MIN_PIXELS_8K,
        "4K" => MIN_PIXELS_4K,
        "2K" => MIN_PIXELS_2K,
        _ => 0,
    }
}

#[allow(dead_code)]
pub(crate) fn detect_requested_tier(
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
    model: &str,
) -> &'static str {
    detect_requested_tier_with_compat(payload, form_fields, model, true)
}

pub(crate) fn detect_requested_tier_with_compat(
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
    model: &str,
    accept_oai_aliases: bool,
) -> &'static str {
    let mut explicit_tier: Option<&'static str> = None;
    let mut raw_pixel_size = String::new();

    if let Some(p) = payload {
        let gen_cfg = p.get("generationConfig").or_else(|| p.get("generation_config"));
        let img_cfg = gen_cfg.and_then(|g| g.get("imageConfig").or_else(|| g.get("image_config")));
        let rf_img = extract_gemini_response_format_image(p);
        // Official Gemini imageSize fields always apply regardless of OpenAI alias toggle.
        for c in [
            img_cfg.and_then(|c| c.get("imageSize")).and_then(|v| v.as_str()),
            img_cfg.and_then(|c| c.get("image_size")).and_then(|v| v.as_str()),
            rf_img.and_then(|c| c.get("imageSize")).and_then(|v| v.as_str()),
            rf_img.and_then(|c| c.get("image_size")).and_then(|v| v.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(t) = parse_banana_tier_token(c, model) {
                explicit_tier = Some(t);
                break;
            }
        }
        // OpenAI ingress convenience aliases (`image_size` / `resolution` / tier token inside `size`)
        if explicit_tier.is_none() && accept_oai_aliases {
            for c in [
                p.get("imageSize").and_then(|v| v.as_str()),
                p.get("image_size").and_then(|v| v.as_str()),
                p.get("resolution").and_then(|v| v.as_str()),
                p.get("size").and_then(|v| v.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(t) = parse_banana_tier_token(c, model) {
                    explicit_tier = Some(t);
                    break;
                }
            }
        }
        if let Some(sz) = p.get("size").and_then(|v| v.as_str()) {
            raw_pixel_size = sz.trim().to_string();
        }
    }

    if let Some(ff) = form_fields {
        if explicit_tier.is_none() && accept_oai_aliases {
            for k in ["image_size", "imageSize", "resolution", "size"] {
                if let Some(v) = ff.get(k) {
                    if let Some(t) = parse_banana_tier_token(v, model) {
                        explicit_tier = Some(t);
                        break;
                    }
                }
            }
        }
        if raw_pixel_size.is_empty() {
            if let Some(sz) = ff.get("size") {
                raw_pixel_size = sz.trim().to_string();
            }
        }
    }

    let resolved = if let Some(t) = explicit_tier {
        t
    } else {
        let wxh_tier = parse_wxh_tier(&raw_pixel_size, model);
        let q = payload
            .and_then(|p| p.get("quality").and_then(|v| v.as_str()))
            .or_else(|| form_fields.and_then(|f| f.get("quality").map(|s| s.as_str())))
            .unwrap_or("");
        let qual_tier = parse_quality_tier(q, model, accept_oai_aliases);
        higher_tier(wxh_tier, qual_tier).unwrap_or("1K")
    };

    if is_1k_only_banana_model(model) && matches!(resolved, "2K" | "4K" | "8K") {
        "1K"
    } else {
        resolved
    }
}

#[allow(dead_code)]
pub(crate) fn extract_aspect_ratio_hint(
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
) -> String {
    extract_aspect_ratio_hint_with_compat(payload, form_fields, true)
}

pub(crate) fn extract_aspect_ratio_hint_with_compat(
    payload: Option<&Value>,
    form_fields: Option<&HashMap<String, String>>,
    accept_oai_aliases: bool,
) -> String {
    let mut ratio_candidates: Vec<String> = Vec::new();
    let mut wxh_candidates: Vec<String> = Vec::new();
    if let Some(p) = payload {
        let gen_cfg = p.get("generationConfig").or_else(|| p.get("generation_config"));
        let img_cfg = gen_cfg.and_then(|g| g.get("imageConfig").or_else(|| g.get("image_config")));
        let rf_img = extract_gemini_response_format_image(p);
        for c in [
            img_cfg.and_then(|c| c.get("aspectRatio")).and_then(|v| v.as_str()),
            img_cfg.and_then(|c| c.get("aspect_ratio")).and_then(|v| v.as_str()),
            rf_img.and_then(|c| c.get("aspectRatio")).and_then(|v| v.as_str()),
            rf_img.and_then(|c| c.get("aspect_ratio")).and_then(|v| v.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            ratio_candidates.push(c.trim().to_string());
        }
        if accept_oai_aliases {
            for c in [
                p.get("aspect_ratio").and_then(|v| v.as_str()),
                p.get("aspectRatio").and_then(|v| v.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                ratio_candidates.push(c.trim().to_string());
            }
        }
        if let Some(sz) = p.get("size").and_then(|v| v.as_str()) {
            let trimmed = sz.trim().to_string();
            if accept_oai_aliases {
                ratio_candidates.push(trimmed.clone());
            }
            wxh_candidates.push(trimmed);
        }
    }
    if let Some(ff) = form_fields {
        if accept_oai_aliases {
            for k in ["aspect_ratio", "aspectRatio"] {
                if let Some(v) = ff.get(k) {
                    ratio_candidates.push(v.trim().to_string());
                }
            }
        }
        if let Some(v) = ff.get("size") {
            let trimmed = v.trim().to_string();
            if accept_oai_aliases {
                ratio_candidates.push(trimmed.clone());
            }
            wxh_candidates.push(trimmed);
        }
    }

    const ALL_RATIOS: [(&str, f64, f64); 14] = [
        ("1:1", 1.0, 1.0),
        ("16:9", 16.0, 9.0),
        ("9:16", 9.0, 16.0),
        ("4:3", 4.0, 3.0),
        ("3:4", 3.0, 4.0),
        ("3:2", 3.0, 2.0),
        ("2:3", 2.0, 3.0),
        ("4:5", 4.0, 5.0),
        ("5:4", 5.0, 4.0),
        ("21:9", 21.0, 9.0),
        ("1:4", 1.0, 4.0),
        ("4:1", 4.0, 1.0),
        ("1:8", 1.0, 8.0),
        ("8:1", 8.0, 1.0),
    ];

    for s in ratio_candidates {
        if s.is_empty() {
            continue;
        }
        if is_valid_banana_ratio(&s) {
            return s;
        }
    }
    for s in wxh_candidates {
        if let Some((w, h)) = parse_pixel_wxh(&s) {
            let target_log = (w as f64).ln() - (h as f64).ln();
            if let Some((best_name, _, _)) = ALL_RATIOS.iter().min_by(|a, b| {
                let da = (target_log - (a.1.ln() - a.2.ln())).abs();
                let db = (target_log - (b.1.ln() - b.2.ln())).abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            }) {
                return (*best_name).to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn resolve_banana_policy_group(
    headers: &HeaderMap,
    site: &str,
    route_cfg: &RouteConfig,
    sub_path: &str,
    _model_name: &str,
    cfg: &crate::config::AppConfig,
    _ctrl: &crate::config::RuntimeControls,
) -> (String, Option<String>) {
    let is_oai_sub = sub_path.contains("/images/")
        || sub_path.contains("/chat/completions")
        || sub_path.contains("/responses");
    let canon_grp = if let Some(raw_hdr) = crate::relay::extract_request_group_tag(headers, cfg) {
        crate::relay::canonicalize_group_tag(&raw_hdr, cfg)
    } else if is_oai_sub && !route_cfg.oai_fallback_group.trim().is_empty() {
        crate::relay::canonicalize_group_tag(&route_cfg.oai_fallback_group, cfg)
    } else if !route_cfg.fallback_group.trim().is_empty() {
        crate::relay::canonicalize_group_tag(&route_cfg.fallback_group, cfg)
    } else if !route_cfg.label.trim().is_empty() {
        route_cfg.label.trim().to_string()
    } else {
        route_cfg.id.trim().to_string()
    };

    let pol_key = crate::config::make_policy_group_key(site, &canon_grp);
    let leg_alias = cfg.resolve_group_alias(site, &canon_grp);
    (pol_key, leg_alias)
}

pub(crate) fn should_auto_switch_to_self_pool(
    model_name: &str,
    route_cfg: &RouteConfig,
    _sub_path: &str,
    site: &str,
    _headers: &HeaderMap,
    state: &GatewayState,
    _payload: Option<&Value>,
    _form_fields: Option<&HashMap<String, String>>,
    _ctrl_snap: &crate::config::RuntimeControls,
    is_internal_fallback: bool,
) -> bool {
    let has_fb_cap = route_cfg.has_explicit_chain()
        || !route_cfg.fallback_pools.is_empty()
        || !route_cfg.fallback_origin.trim().is_empty()
        || state.cfg.pick_fallback_key(None).is_some();
    if is_internal_fallback || route_cfg.is_self_pool || route_cfg.keep_external_url || !has_fb_cap {
        return false;
    }
    route_cfg.matches_direct_fallback_model(model_name, site)
}

pub(crate) fn map_self_pool_model_name(model: &str, state: &GatewayState) -> String {
    let norm = normalize_banana_model_typo(model);
    state
        .cfg
        .self_pool_model_map
        .get(&norm.to_ascii_lowercase())
        .cloned()
        .unwrap_or(norm)
}

pub(crate) fn resolve_target_gemini_model(
    model_hint: &str,
    is_self_pool: bool,
    model_map: Option<&HashMap<String, String>>,
    state: &GatewayState,
) -> String {
    let norm = normalize_banana_model_typo(model_hint);
    if let Some(mm) = model_map {
        let mapped_opt = mm.get(&norm).or_else(|| {
            mm.iter()
                .find(|(k, _)| {
                    k.trim().eq_ignore_ascii_case(&norm) || k.trim().eq_ignore_ascii_case(model_hint.trim())
                })
                .map(|(_, v)| v)
        });
        if let Some(mapped) = mapped_opt {
            let m = mapped.trim();
            if !m.is_empty() {
                return m.to_string();
            }
        }
    }
    if is_self_pool {
        return map_self_pool_model_name(&norm, state);
    }
    state
        .cfg
        .gemini_primary_model_map
        .get(&norm.to_ascii_lowercase())
        .cloned()
        .unwrap_or_else(|| {
            if norm.is_empty() {
                "gemini-3.1-flash-image-preview".into()
            } else {
                norm
            }
        })
}

pub(crate) fn build_thinking_config_from_json(src: &Value) -> Option<Value> {
    if let Some(raw_cfg) = src.get("thinkingConfig").or_else(|| src.get("thinking_config")) {
        if let Some(obj) = raw_cfg.as_object() {
            let mut out = obj.clone();
            if let Some(lv) = out
                .remove("thinking_level")
                .or_else(|| out.get("thinkingLevel").cloned())
                .and_then(|v| v.as_str().map(|s| s.trim().to_ascii_uppercase()))
            {
                if !lv.is_empty() {
                    out.insert("thinkingLevel".into(), Value::String(lv));
                }
            }
            if let Some(inc) = out.remove("include_thoughts") {
                out.entry("includeThoughts").or_insert(inc);
            }
            return Some(Value::Object(out));
        }
    }
    let raw_lv = src
        .get("thinking_level")
        .or_else(|| src.get("thinkingLevel"))
        .or_else(|| src.get("reasoning_effort"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if matches!(raw_lv.as_str(), "MINIMAL" | "LOW" | "MEDIUM" | "HIGH") {
        return Some(json!({ "thinkingLevel": raw_lv }));
    }
    None
}

pub(crate) fn build_thinking_config_from_form(ff: &HashMap<String, String>) -> Option<Value> {
    let raw_lv = ff
        .get("thinking_level")
        .or_else(|| ff.get("thinkingLevel"))
        .or_else(|| ff.get("reasoning_effort"))
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    if matches!(raw_lv.as_str(), "MINIMAL" | "LOW" | "MEDIUM" | "HIGH") {
        Some(json!({ "thinkingLevel": raw_lv }))
    } else {
        None
    }
}

pub(crate) fn is_truthy_value(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"),
        _ => false,
    }
}

pub(crate) fn is_truthy_str(v: Option<&String>) -> bool {
    v.map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false)
}

pub(crate) fn build_gemini_tools_from_json(src: &Value) -> Option<Value> {
    if let Some(arr) = src.get("tools").and_then(|v| v.as_array()) {
        if !arr.is_empty() {
            return Some(Value::Array(arr.clone()));
        }
    }
    if let Some(s) = src.get("tools").and_then(|v| v.as_str()) {
        if s.trim().starts_with('[') {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(s.trim()) {
                if !arr.is_empty() {
                    return Some(Value::Array(arr));
                }
            }
        }
    }
    if is_truthy_value(src.get("image_search")) || is_truthy_value(src.get("imageSearch")) {
        return Some(json!([{ "googleSearch": { "searchTypes": { "webSearch": {}, "imageSearch": {} } } }]));
    }
    if is_truthy_value(src.get("google_search"))
        || is_truthy_value(src.get("web_search"))
        || is_truthy_value(src.get("googleSearch"))
    {
        return Some(json!([{ "googleSearch": {} }]));
    }
    None
}

pub(crate) fn build_gemini_tools_from_form(ff: &HashMap<String, String>) -> Option<Value> {
    if let Some(s) = ff.get("tools") {
        if s.trim().starts_with('[') {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(s.trim()) {
                if !arr.is_empty() {
                    return Some(Value::Array(arr));
                }
            }
        }
    }
    if is_truthy_str(ff.get("image_search")) || is_truthy_str(ff.get("imageSearch")) {
        return Some(json!([{ "googleSearch": { "searchTypes": { "webSearch": {}, "imageSearch": {} } } }]));
    }
    if is_truthy_str(ff.get("google_search"))
        || is_truthy_str(ff.get("web_search"))
        || is_truthy_str(ff.get("googleSearch"))
    {
        return Some(json!([{ "googleSearch": {} }]));
    }
    None
}

pub(crate) fn has_explicit_text_only_modality(payload: &Value) -> bool {
    let Some(gen_cfg) = payload.get("generationConfig").or_else(|| payload.get("generation_config")) else {
        return false;
    };
    let Some(mods) = gen_cfg
        .get("responseModalities")
        .or_else(|| gen_cfg.get("response_modalities"))
        .and_then(|v| v.as_array())
    else {
        return false;
    };
    if mods.is_empty() {
        return false;
    }
    let mut has_text = false;
    let mut has_image = false;
    for m in mods {
        if let Some(s) = m.as_str() {
            let up = s.trim().to_ascii_uppercase();
            if up == "TEXT" {
                has_text = true;
            } else if up == "IMAGE" {
                has_image = true;
            }
        }
    }
    has_text && !has_image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_14_ratios_only_and_reject_9_21() {
        for r in [
            "1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "4:5", "5:4", "21:9", "1:4", "4:1", "1:8", "8:1",
        ] {
            assert!(is_valid_banana_ratio(r), "expected official ratio {}", r);
        }
        assert!(!is_valid_banana_ratio("9:21"));
    }

    #[test]
    fn size_and_quality_take_higher_tier_and_respect_alias_switch() {
        let p = json!({
            "model": "gemini-nano-banana-3",
            "size": "2048x2048",
            "quality": "high"
        });
        assert_eq!(detect_requested_tier_with_compat(Some(&p), None, "gemini-nano-banana-3", false), "4K");
        assert_eq!(detect_requested_min_pixels_with_compat(Some(&p), None, "gemini-nano-banana-3", false), MIN_PIXELS_4K);

        let p_strict = json!({
            "model": "gemini-nano-banana-3",
            "aspect_ratio": "16:9",
            "image_size": "4K",
            "quality": "xhigh",
            "size": "1536x1024"
        });
        // Strict official OpenAI mode ignores non-official aliases & xhigh, still maps official 1536x1024 -> 3:2 + 1K
        assert_eq!(detect_requested_tier_with_compat(Some(&p_strict), None, "gemini-nano-banana-3", false), "1K");
        assert_eq!(extract_aspect_ratio_hint_with_compat(Some(&p_strict), None, false), "3:2");

        // Alias-enabled mode honors explicit image_size & aspect_ratio
        assert_eq!(detect_requested_tier_with_compat(Some(&p_strict), None, "gemini-nano-banana-3", true), "4K");
        assert_eq!(extract_aspect_ratio_hint_with_compat(Some(&p_strict), None, true), "16:9");

        // xhigh maps to 8K on banana3 only when alias toggle is on
        let p_xhigh = json!({ "model": "gemini-nano-banana-3", "quality": "xhigh" });
        assert_eq!(detect_requested_tier_with_compat(Some(&p_xhigh), None, "gemini-nano-banana-3", true), "8K");
        assert_eq!(detect_requested_tier_with_compat(Some(&p_xhigh), None, "gemini-3-pro-image-preview", true), "4K");
        assert_eq!(detect_requested_tier_with_compat(Some(&p_xhigh), None, "gemini-nano-banana-3", false), "1K");

        // 1K-only models always clamp to 1K
        let p_1k = json!({ "model": "nano-banana", "image_size": "4K", "quality": "high" });
        assert_eq!(detect_requested_tier_with_compat(Some(&p_1k), None, "nano-banana", true), "1K");
    }

    #[test]
    fn official_gemini_response_format_image_and_uri_delivery() {
        let p = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "cat" }] }],
            "generationConfig": {
                "responseModalities": ["IMAGE"],
                "responseFormat": {
                    "image": {
                        "aspectRatio": "21:9",
                        "imageSize": "4K",
                        "delivery": "URI"
                    }
                }
            }
        });
        assert!(gemini_requests_uri_delivery(&p));
        // Official Gemini fields ALWAYS work even when OpenAI alias switch is false
        assert_eq!(detect_requested_tier_with_compat(Some(&p), None, "gemini-nano-banana-3", false), "4K");
        assert_eq!(extract_aspect_ratio_hint_with_compat(Some(&p), None, false), "21:9");
    }
}
