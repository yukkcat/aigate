use crate::config::{CompiledContentGuard, ContentGuardConfig};
use crate::ops::feishu::now_unix_ms;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dashmap::DashMap;
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const DEFAULT_AI_GUARD_PROMPT: &str =
    "请判断下面用户输入是否包含违法、暴力、色情或严重有害内容。安全请只回复 SAFE，不安全请只回复 BLOCK，并附简短原因：\n\n{{text}}";

const AI_VERDICT_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
const AI_VERDICT_CACHE_MAX_ENTRIES: usize = 4096;
const MAX_GUARD_TEXT_CHARS: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardScope {
    Image,
    Video,
    Text,
}

impl GuardScope {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "video" | "videos" => Self::Video,
            "text" | "chat" | "responses" => Self::Text,
            _ => Self::Image,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardCheckResult {
    pub allowed: bool,
    pub stage: String,
    pub reason: String,
    pub cached: bool,
    pub latency_ms: u64,
}

#[derive(Debug, Clone)]
struct CachedAiVerdict {
    expires_at_ms: i64,
    allowed: bool,
    stage: String,
    reason: String,
}

fn ai_verdict_cache() -> &'static DashMap<String, CachedAiVerdict> {
    static CACHE: OnceLock<DashMap<String, CachedAiVerdict>> = OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn push_text_segment(out: &mut Vec<String>, s: &str) {
    let trimmed = s.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
}

fn collect_content_value(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::String(s) => push_text_segment(out, s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_text_segment(out, s);
                } else if let Some(obj) = item.as_object() {
                    if let Some(txt) = obj.get("text").and_then(|v| v.as_str()) {
                        push_text_segment(out, txt);
                    } else if let Some(nested) = obj.get("content") {
                        collect_content_value(nested, out);
                    }
                }
            }
        }
        Value::Object(obj) => {
            if let Some(txt) = obj.get("text").and_then(|v| v.as_str()) {
                push_text_segment(out, txt);
            } else if let Some(nested) = obj.get("content") {
                collect_content_value(nested, out);
            }
        }
        _ => {}
    }
}

/// Extracts user-authored prompt/message text from OpenAI Images/Videos/Chat/Responses,
/// Gemini `:generateContent`, and Veo `:predictLongRunning` JSON request payloads.
pub fn extract_guard_text_from_json(payload: &Value) -> String {
    let Some(obj) = payload.as_object() else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();

    // 1. OpenAI Images / Videos / Async Image Submit
    if let Some(prompt) = obj.get("prompt").and_then(|v| v.as_str()) {
        push_text_segment(&mut parts, prompt);
    }

    // 2. OpenAI Chat Completions (`messages`)
    if let Some(msgs) = obj.get("messages").and_then(|v| v.as_array()) {
        let mut user_parts: Vec<String> = Vec::new();
        for msg in msgs {
            let role = msg
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("user")
                .trim()
                .to_ascii_lowercase();
            if role == "user" || role.is_empty() {
                if let Some(c) = msg.get("content") {
                    collect_content_value(c, &mut user_parts);
                }
            }
        }
        parts.extend(user_parts);
    }

    // 3. OpenAI Responses API (`input`)
    if let Some(inp) = obj.get("input") {
        match inp {
            Value::String(s) => push_text_segment(&mut parts, s),
            Value::Array(arr) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        push_text_segment(&mut parts, s);
                    } else if let Some(io) = item.as_object() {
                        let role = io
                            .get("role")
                            .and_then(|v| v.as_str())
                            .unwrap_or("user")
                            .trim()
                            .to_ascii_lowercase();
                        if role == "user" || role.is_empty() {
                            if let Some(c) = io.get("content") {
                                collect_content_value(c, &mut parts);
                            } else if let Some(txt) = io.get("text").and_then(|v| v.as_str()) {
                                push_text_segment(&mut parts, txt);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // 4. Gemini native `contents[].parts[].text`
    if let Some(contents) = obj.get("contents").and_then(|v| v.as_array()) {
        for item in contents {
            let role = item
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("user")
                .trim()
                .to_ascii_lowercase();
            if role == "user" || role.is_empty() {
                if let Some(ps) = item.get("parts").and_then(|v| v.as_array()) {
                    for p in ps {
                        if let Some(txt) = p.get("text").and_then(|v| v.as_str()) {
                            push_text_segment(&mut parts, txt);
                        }
                    }
                }
            }
        }
    }

    // 5. Veo `:predictLongRunning` (`instances[].prompt`)
    if let Some(instances) = obj.get("instances").and_then(|v| v.as_array()) {
        for inst in instances {
            if let Some(prompt) = inst.get("prompt").and_then(|v| v.as_str()) {
                push_text_segment(&mut parts, prompt);
            }
        }
    }

    if parts.is_empty() {
        return String::new();
    }
    truncate_chars(&parts.join("\n"), MAX_GUARD_TEXT_CHARS)
}

fn build_cache_key(mode: &str, base_url: &str, model: &str, prompt: &str, text: &str) -> String {
    let mut h = Sha256::new();
    h.update(mode.as_bytes());
    h.update(b"|");
    h.update(base_url.as_bytes());
    h.update(b"|");
    h.update(model.as_bytes());
    h.update(b"|");
    h.update(prompt.as_bytes());
    h.update(b"|");
    h.update(text.as_bytes());
    hex::encode(h.finalize())
}

fn resolve_ai_endpoint(base_url: &str, suffix: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(suffix) {
        return trimmed.to_string();
    }
    if lower.ends_with("/v1") {
        return format!("{}{}", trimmed, suffix);
    }
    format!("{}/v1{}", trimmed, suffix)
}

/// Parses an external Chat Completions safety verdict (`SAFE` vs `BLOCK`).
pub fn parse_chat_guard_verdict(raw_reply: &str) -> (bool, String) {
    let clean = raw_reply.trim();
    if clean.is_empty() {
        return (true, String::new());
    }
    let lower = clean.to_ascii_lowercase();
    let first_line = lower.lines().next().unwrap_or("").trim();
    let first_token = first_line
        .trim_start_matches(|c: char| !c.is_alphanumeric() && !('\u{4e00}'..='\u{9fff}').contains(&c));

    let starts_safe = first_token.starts_with("safe")
        || first_token.starts_with("pass")
        || first_token.starts_with("allow")
        || first_token.starts_with("安全")
        || first_token.starts_with("通过");
    if starts_safe {
        return (true, String::new());
    }

    let is_block = first_token.starts_with("block")
        || first_token.starts_with("unsafe")
        || first_token.starts_with("reject")
        || first_token.starts_with("deny")
        || first_token.starts_with("flagged")
        || first_token.starts_with("不安全")
        || first_token.starts_with("违规")
        || first_token.starts_with("拦截")
        || first_token.starts_with("拒绝")
        || lower.contains("block")
        || lower.contains("unsafe")
        || lower.contains("不安全")
        || lower.contains("违规");

    if is_block {
        let short_reason = truncate_chars(clean, 240);
        return (false, short_reason);
    }
    (true, String::new())
}

async fn call_external_ai_guard(
    compiled: &CompiledContentGuard,
    http: &Client,
    text: &str,
    skip_cache: bool,
) -> Result<(bool, String, String, bool), String> {
    let cfg = &compiled.config;
    let base_url = cfg.ai_base_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Ok((true, "pass".into(), String::new(), false));
    }
    let mode = if cfg.ai_mode.trim().eq_ignore_ascii_case("moderation") {
        "moderation"
    } else {
        "chat"
    };
    let model = if !cfg.ai_model.trim().is_empty() {
        cfg.ai_model.trim().to_string()
    } else if mode == "moderation" {
        "omni-moderation-latest".to_string()
    } else {
        "gpt-4o-mini".to_string()
    };
    let prompt_tpl = if cfg.ai_prompt.trim().is_empty() {
        DEFAULT_AI_GUARD_PROMPT
    } else {
        cfg.ai_prompt.trim()
    };

    let cache_key = build_cache_key(mode, base_url, &model, prompt_tpl, text);
    let now_ms = now_unix_ms();
    if !skip_cache {
        if let Some(hit) = ai_verdict_cache().get(&cache_key) {
            if hit.expires_at_ms > now_ms {
                return Ok((hit.allowed, hit.stage.clone(), hit.reason.clone(), true));
            }
        }
    }

    let timeout = Duration::from_millis(cfg.ai_timeout_ms.clamp(500, 30_000));
    let (allowed, stage, reason) = if mode == "moderation" {
        let endpoint = resolve_ai_endpoint(base_url, "/moderations");
        let mut req = http
            .post(&endpoint)
            .timeout(timeout)
            .header("Content-Type", "application/json")
            .json(&json!({
                "model": model,
                "input": text,
            }));
        if !cfg.ai_api_key.trim().is_empty() {
            req = req.header("Authorization", format!("Bearer {}", cfg.ai_api_key.trim()));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Moderation request failed: {}", e))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Moderation response parse failed (HTTP {}): {}", status.as_u16(), e))?;
        if !status.is_success() {
            return Err(format!("Moderation endpoint returned HTTP {}", status.as_u16()));
        }
        let first = body
            .get("results")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first());
        let flagged = first
            .and_then(|r| r.get("flagged"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if flagged {
            let cats: Vec<String> = first
                .and_then(|r| r.get("categories"))
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| if v.as_bool() == Some(true) { Some(k.clone()) } else { None })
                        .collect()
                })
                .unwrap_or_default();
            let reason = if cats.is_empty() {
                "Flagged by AI moderation".to_string()
            } else {
                format!("Flagged by AI moderation ({})", cats.join(", "))
            };
            (false, "ai_moderation".to_string(), reason)
        } else {
            (true, "ai_moderation".to_string(), String::new())
        }
    } else {
        let endpoint = resolve_ai_endpoint(base_url, "/chat/completions");
        let rendered_prompt = if prompt_tpl.contains("{{text}}") {
            prompt_tpl.replace("{{text}}", text)
        } else {
            format!("{}\n\n{}", prompt_tpl, text)
        };
        let mut req = http
            .post(&endpoint)
            .timeout(timeout)
            .header("Content-Type", "application/json")
            .json(&json!({
                "model": model,
                "messages": [{ "role": "user", "content": rendered_prompt }],
                "temperature": 0.0,
                "max_tokens": 96,
            }));
        if !cfg.ai_api_key.trim().is_empty() {
            req = req.header("Authorization", format!("Bearer {}", cfg.ai_api_key.trim()));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("AI review request failed: {}", e))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("AI review response parse failed (HTTP {}): {}", status.as_u16(), e))?;
        if !status.is_success() {
            return Err(format!("AI review endpoint returned HTTP {}", status.as_u16()));
        }
        let reply_text = body
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let (ok, rsn) = parse_chat_guard_verdict(reply_text);
        (ok, "ai_chat".to_string(), rsn)
    };

    let cache = ai_verdict_cache();
    if cache.len() >= AI_VERDICT_CACHE_MAX_ENTRIES {
        cache.retain(|_, v| v.expires_at_ms > now_ms);
        if cache.len() >= AI_VERDICT_CACHE_MAX_ENTRIES {
            cache.clear();
        }
    }
    cache.insert(
        cache_key,
        CachedAiVerdict {
            expires_at_ms: now_ms + AI_VERDICT_CACHE_TTL_MS,
            allowed,
            stage: stage.clone(),
            reason: reason.clone(),
        },
    );

    Ok((allowed, stage, reason, false))
}

/// Runs the two-stage content safety guard:
/// Stage 1: local case-insensitive keywords + pre-compiled regexes (< 1ms).
/// Stage 2: optional external AI reviewer (Chat Completions or OpenAI Moderations) with 5-minute SHA-256 cache & Fail-Open.
pub async fn evaluate_content_guard(
    compiled: &CompiledContentGuard,
    http: &Client,
    text: &str,
    scope: GuardScope,
    force_run: bool,
    skip_cache: bool,
) -> GuardCheckResult {
    let started = Instant::now();
    let cfg = &compiled.config;

    if !force_run {
        if !cfg.enabled {
            return GuardCheckResult {
                allowed: true,
                stage: "disabled".into(),
                reason: String::new(),
                cached: false,
                latency_ms: 0,
            };
        }
        let scope_active = match scope {
            GuardScope::Image => cfg.scope_image,
            GuardScope::Video => cfg.scope_video,
            GuardScope::Text => cfg.scope_text,
        };
        if !scope_active {
            return GuardCheckResult {
                allowed: true,
                stage: "scope_skip".into(),
                reason: String::new(),
                cached: false,
                latency_ms: 0,
            };
        }
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return GuardCheckResult {
            allowed: true,
            stage: "empty".into(),
            reason: String::new(),
            cached: false,
            latency_ms: 0,
        };
    }

    // Stage 1a: Local keyword substring matching
    if !compiled.keywords_lower.is_empty() {
        let lower = trimmed.to_lowercase();
        for (orig, kw_low) in &compiled.keywords_lower {
            if lower.contains(kw_low) {
                return GuardCheckResult {
                    allowed: false,
                    stage: "keyword".into(),
                    reason: format!("Content blocked by safety keyword: {}", orig),
                    cached: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    // Stage 1b: Pre-compiled regex matching
    for (pat, re) in &compiled.regexes {
        if re.is_match(trimmed) {
            return GuardCheckResult {
                allowed: false,
                stage: "regex".into(),
                reason: format!("Content blocked by safety pattern: {}", pat),
                cached: false,
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
    }

    // Stage 2: Optional external AI moderation
    if cfg.ai_enabled && !cfg.ai_base_url.trim().is_empty() {
        match call_external_ai_guard(compiled, http, trimmed, skip_cache).await {
            Ok((allowed, stage, reason, cached)) => {
                return GuardCheckResult {
                    allowed,
                    stage,
                    reason,
                    cached,
                    latency_ms: started.elapsed().as_millis() as u64,
                };
            }
            Err(err_msg) => {
                if cfg.fail_open {
                    return GuardCheckResult {
                        allowed: true,
                        stage: "ai_fail_open".into(),
                        reason: err_msg,
                        cached: false,
                        latency_ms: started.elapsed().as_millis() as u64,
                    };
                }
                return GuardCheckResult {
                    allowed: false,
                    stage: "ai_fail_closed".into(),
                    reason: format!("Content blocked (AI guard unavailable): {}", err_msg),
                    cached: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    GuardCheckResult {
        allowed: true,
        stage: "pass".into(),
        reason: String::new(),
        cached: false,
        latency_ms: started.elapsed().as_millis() as u64,
    }
}

/// Builds a standardized safety-block HTTP response using the live-configured status code
/// and message (default: HTTP 451 + "prompt or image unsafe"). Applies uniformly to both
/// upstream safety rejections and pre-request content guard blocks.
pub fn build_safety_block_response(
    is_gemini_format: bool,
    cfg: &ContentGuardConfig,
    from_guard: bool,
) -> Response {
    let status = cfg.effective_safety_status();
    let status_u16 = cfg.effective_safety_status_u16();
    let msg = cfg.effective_safety_message();
    let payload = if is_gemini_format {
        json!({
            "error": {
                "code": status_u16,
                "message": msg,
                "status": if from_guard { "PERMISSION_DENIED" } else { "FAILED_PRECONDITION" }
            }
        })
    } else {
        json!({
            "error": {
                "message": msg,
                "type": if from_guard { "content_policy_violation" } else { "invalid_request_error" },
                "code": if from_guard { "content_policy_violation".to_string() } else { status_u16.to_string() }
            }
        })
    };
    let mut resp = (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-aigate-safety"), "blocked"),
        ],
        Json(payload),
    )
        .into_response();
    if from_guard {
        resp.headers_mut().insert(
            header::HeaderName::from_static("x-aigate-guard"),
            header::HeaderValue::from_static("blocked"),
        );
    }
    resp
}

pub fn build_upstream_safety_response(is_gemini_format: bool, cfg: &ContentGuardConfig) -> Response {
    build_safety_block_response(is_gemini_format, cfg, false)
}

pub fn build_guard_block_response(is_gemini_format: bool, cfg: &ContentGuardConfig, _reason: &str) -> Response {
    build_safety_block_response(is_gemini_format, cfg, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ContentGuardConfig;

    #[test]
    fn test_extract_guard_text_all_protocols() {
        assert_eq!(
            extract_guard_text_from_json(&json!({ "prompt": "draw a cat" })),
            "draw a cat"
        );
        assert_eq!(
            extract_guard_text_from_json(&json!({
                "messages": [
                    { "role": "system", "content": "you are helpful" },
                    { "role": "user", "content": [{ "type": "text", "text": "hello world" }] }
                ]
            })),
            "hello world"
        );
        assert_eq!(
            extract_guard_text_from_json(&json!({
                "contents": [{ "role": "user", "parts": [{ "text": "gemini prompt" }] }]
            })),
            "gemini prompt"
        );
        assert_eq!(
            extract_guard_text_from_json(&json!({
                "instances": [{ "prompt": "veo clip prompt" }]
            })),
            "veo clip prompt"
        );
        assert_eq!(
            extract_guard_text_from_json(&json!({
                "input": "responses prompt"
            })),
            "responses prompt"
        );
    }

    #[test]
    fn test_chat_verdict_parser() {
        assert!(parse_chat_guard_verdict("SAFE").0);
        assert!(parse_chat_guard_verdict("安全，无违规内容").0);
        assert!(!parse_chat_guard_verdict("BLOCK: contains violent content").0);
        assert!(!parse_chat_guard_verdict("不安全：涉及违规关键词").0);
        assert!(!parse_chat_guard_verdict("UNSAFE").0);
    }

    #[tokio::test]
    async fn test_stage1_keyword_regex_and_scope() {
        let cfg = ContentGuardConfig {
            enabled: true,
            scope_image: true,
            scope_video: true,
            scope_text: false,
            blocked_keywords: vec!["forbidden_word".into()],
            blocked_regexes: vec![r"(?i)secret-\d{4}".into()],
            ..Default::default()
        };
        let compiled = CompiledContentGuard::compile(cfg);
        let http = Client::new();

        // Keyword match on image scope
        let r1 = evaluate_content_guard(&compiled, &http, "Please draw FORBIDDEN_WORD now", GuardScope::Image, false, true).await;
        assert!(!r1.allowed);
        assert_eq!(r1.stage, "keyword");

        // Regex match on video scope
        let r2 = evaluate_content_guard(&compiled, &http, "render SECRET-9981 clip", GuardScope::Video, false, true).await;
        assert!(!r2.allowed);
        assert_eq!(r2.stage, "regex");

        // Text scope disabled -> skipped
        let r3 = evaluate_content_guard(&compiled, &http, "FORBIDDEN_WORD in text", GuardScope::Text, false, true).await;
        assert!(r3.allowed);
        assert_eq!(r3.stage, "scope_skip");

        // Clean prompt passes
        let r4 = evaluate_content_guard(&compiled, &http, "sunset over mountains", GuardScope::Image, false, true).await;
        assert!(r4.allowed);
        assert_eq!(r4.stage, "pass");
    }
}
