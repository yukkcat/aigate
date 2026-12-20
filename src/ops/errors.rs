//! Upstream error formatting, origin normalization, and ops event/shrink record types.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub fn normalize_origin_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(u) = reqwest::Url::parse(trimmed) {
        if let Some(host) = u.host_str() {
            let scheme = u.scheme().to_ascii_lowercase();
            let host_low = host.to_ascii_lowercase();
            return match u.port() {
                Some(p) if !((scheme == "http" && p == 80) || (scheme == "https" && p == 443)) => {
                    format!("{}://{}:{}", scheme, host_low, p)
                }
                _ => format!("{}://{}", scheme, host_low),
            };
        }
    }
    trimmed.to_ascii_lowercase()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpsEvent {
    pub time: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub site: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShrinkRecord {
    pub time: String,
    pub ts_ms: i64,
    pub site: String,
    pub route: String,
    pub model: String,
    pub expected_tier: String,
    pub expected_min: u64,
    pub actual_dims: String,
    pub upstream: String,
    pub intercepted: bool,
}

pub fn format_upstream_error_reason(
    status: u16,
    raw_body: &str,
    scrubber: &crate::config::UpstreamScrubber,
    upstream_origin: Option<&str>,
) -> String {
    let mut text = raw_body.trim();
    // Strip leading New-API `status_code=XXX,` or `status_code=XXX:` wrapper when present
    if let Some(rest) = text
        .strip_prefix("status_code=")
        .or_else(|| text.strip_prefix("status_code:"))
    {
        if let Some(sep_idx) = rest.find([',', ':']) {
            let num_part = rest[..sep_idx].trim();
            if !num_part.is_empty() && num_part.chars().all(|c| c.is_ascii_digit()) {
                text = rest[sep_idx + 1..].trim();
            }
        }
    }

    let mut extracted = String::new();
    // Extract concise error text from JSON payloads (OpenAI / Gemini / New-API / custom)
    if let Some(brace_pos) = text.find('{') {
        let json_slice = &text[brace_pos..];
        if let Ok(v) = serde_json::from_str::<Value>(json_slice) {
            for ptr in [
                "/error/message",
                "/message",
                "/detail",
                "/error/detail",
                "/error",
                "/error/status",
            ] {
                if let Some(s) = v.pointer(ptr).and_then(|x| x.as_str()) {
                    let t = s.trim();
                    if !t.is_empty() {
                        extracted = t.to_string();
                        break;
                    }
                }
            }
        }
    }

    if extracted.is_empty() {
        let lower_head: String = text.chars().take(64).collect::<String>().to_ascii_lowercase();
        if lower_head.contains("<!doctype html") || lower_head.contains("<html") {
            let lower_full = text.to_ascii_lowercase();
            if let (Some(ts), Some(te)) = (lower_full.find("<title>"), lower_full.find("</title>")) {
                let start = ts + 7;
                if te > start && te <= text.len() && text.is_char_boundary(start) && text.is_char_boundary(te) {
                    extracted = text[start..te].trim().to_string();
                }
            }
            if extracted.is_empty() {
                extracted = "upstream HTML error page".to_string();
            }
        } else {
            extracted = text.to_string();
        }
    }

    // Strip dynamic trailing `(request id: ...)` / `(trace id: ...)` so identical causes aggregate cleanly
    for marker in ["(request id:", "(request_id:", "(trace id:", "(trace_id:"] {
        let low = extracted.to_ascii_lowercase();
        if let Some(idx) = low.find(marker) {
            if extracted.is_char_boundary(idx) {
                if let Some(end_rel) = extracted[idx..].find(')') {
                    let mut rebuilt = String::with_capacity(extracted.len());
                    rebuilt.push_str(extracted[..idx].trim_end());
                    let after = extracted[idx + end_rel + 1..].trim_start();
                    if !after.is_empty() {
                        rebuilt.push(' ');
                        rebuilt.push_str(after);
                    }
                    extracted = rebuilt;
                } else {
                    extracted = extracted[..idx].trim_end().to_string();
                }
            }
        }
    }

    let scrubbed = scrubber.scrub(&extracted, upstream_origin);
    let collapsed: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = if collapsed.chars().count() > 140 {
        format!("{}...", collapsed.chars().take(137).collect::<String>())
    } else {
        collapsed
    };

    if status > 0 {
        if clipped.is_empty() {
            format!("HTTP {}", status)
        } else if clipped.to_ascii_uppercase().starts_with(&format!("HTTP {}", status)) {
            clipped
        } else {
            format!("HTTP {}: {}", status, clipped)
        }
    } else if clipped.is_empty() {
        "上游未知错误".to_string()
    } else {
        clipped
    }
}

pub fn format_reqwest_error_reason(
    err: &reqwest::Error,
    scrubber: &crate::config::UpstreamScrubber,
    upstream_origin: Option<&str>,
) -> String {
    let prefix = if crate::relay::is_reqwest_timeout(err) {
        "连接超时"
    } else if err.is_connect() {
        "上游连接失败"
    } else if err.is_body() || err.is_decode() {
        "上游响应中断"
    } else {
        "网络异常"
    };
    let raw = err.to_string();
    let without_url = if let Some(idx) = raw.find(" for url (") {
        let head = raw[..idx].trim();
        if let Some(end_rel) = raw[idx..].find(')') {
            let tail = raw[idx + end_rel + 1..].trim();
            if tail.is_empty() {
                head.to_string()
            } else {
                format!("{} {}", head, tail)
            }
        } else {
            head.to_string()
        }
    } else {
        raw
    };
    let scrubbed = scrubber.scrub(&without_url, upstream_origin);
    let collapsed: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = if collapsed.chars().count() > 110 {
        format!("{}...", collapsed.chars().take(107).collect::<String>())
    } else {
        collapsed
    };
    if clipped.is_empty() {
        prefix.to_string()
    } else {
        format!("{}: {}", prefix, clipped)
    }
}
