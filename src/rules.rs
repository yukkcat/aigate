use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

const BUILTIN_OPENAI_IMAGE: &str = include_str!("../rules/openai-image.toml");
const BUILTIN_GEMINI_DUAL: &str = include_str!("../rules/gemini-dual.toml");
const BUILTIN_VIDEO_STANDARD: &str = include_str!("../rules/video-standard.toml");
const BUILTIN_OPENAI_STANDARD: &str = include_str!("../rules/openai-standard.toml");
const BUILTIN_GEMINI_STANDARD: &str = include_str!("../rules/gemini-standard.toml");

const EXAMPLE_JSON_URL_OBJ_ARRAY: &str = include_str!("../examples/rules/json-url-object-array.toml");
const EXAMPLE_JSON_URL_SINGLE_MULTI: &str = include_str!("../examples/rules/json-url-single-and-multi.toml");
const EXAMPLE_OPENAI_EXTENDED: &str = include_str!("../examples/rules/openai-extended-passthrough.toml");
const EXAMPLE_PROMPT_RATIO_INJECT: &str = include_str!("../examples/rules/prompt-ratio-inject.toml");
const EXAMPLE_VIDEO_ASYNC_ADAPTER: &str = include_str!("../examples/rules/video-async-adapter.toml");

pub fn wildcard_match_ci(pattern: &str, candidate: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let m = candidate.trim().to_ascii_lowercase();
    if p.is_empty() || m.is_empty() {
        return false;
    }
    if p == "*" {
        return true;
    }
    if p.starts_with('*') && p.ends_with('*') && p.len() > 2 {
        m.contains(&p[1..p.len() - 1])
    } else if let Some(rest) = p.strip_prefix('*') {
        m.ends_with(rest)
    } else if let Some(rest) = p.strip_suffix('*') {
        m.starts_with(rest)
    } else {
        m == p
    }
}

pub fn is_valid_rule_id(id: &str) -> bool {
    let s = id.trim();
    !s.is_empty()
        && s.len() <= 48
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !s.starts_with('-')
        && !s.starts_with('_')
}

pub fn is_builtin_rule_id(id: &str) -> bool {
    matches!(
        id.trim(),
        "openai-image"
            | "gemini-dual"
            | "video-standard"
            | "openai-standard"
            | "gemini-standard"
    )
}

/// Returns an editable custom `RuleDef` (`builtin = false`) for legacy rule IDs previously used by
/// active routes so upgrading deployments automatically materialize them into `./data/rules/*.toml`
/// without polluting fresh open-source installations.
pub fn legacy_custom_rule_template(id: &str) -> Option<RuleDef> {
    let clean = id.trim();
    let raw = match clean {
        "openai-ext" => EXAMPLE_OPENAI_EXTENDED,
        "openai-codex" => EXAMPLE_PROMPT_RATIO_INJECT,
        "openai-json-url" => EXAMPLE_JSON_URL_OBJ_ARRAY,
        "openai-json-single" => EXAMPLE_JSON_URL_SINGLE_MULTI,
        "video-async-generic" => EXAMPLE_VIDEO_ASYNC_ADAPTER,
        _ => return None,
    };
    let mut parsed = toml::from_str::<RuleDef>(raw).ok()?;
    parsed.id = clean.to_string();
    parsed.builtin = false;
    Some(parsed)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleDef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default, skip_deserializing)]
    pub builtin: bool,
    #[serde(default)]
    pub compat: CompatRule,
    #[serde(default)]
    pub video_async: VideoAsyncRule,
    #[serde(default)]
    pub failover: FailoverRule,
}

fn default_protocol() -> String {
    "openai".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatRule {
    #[serde(default = "default_input_media")]
    pub upstream_input_media: String,
    /// Declarative dot-path for a single reference image URL when `upstream_input_media = "json_url"`
    /// (e.g. `"image"` or `"input.image_url"`). Leave empty `""` to always write into `multi_image_field`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub single_image_field: String,
    /// Declarative dot-path for reference image URL arrays when `upstream_input_media = "json_url"`
    /// (e.g. `"images"`, `"reference_images"`, `"input.image_urls"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub multi_image_field: String,
    /// Array element key name when `upstream_input_media = "json_url"`:
    /// empty `""` -> string array `["https://..."]`; non-empty `"image_url"` -> object array `[{"image_url": "https://..."}]`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image_object_key: String,
    /// Legacy 2-enum fallback (`"images_object"` | `"image"`), omitted when serializing new rules.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub json_url_field: String,
    #[serde(default = "default_size_mode")]
    pub size_mode: String,
    /// Optional prompt composition template when `size_mode = "prompt_inject"`
    /// (supports `{prompt}`, `{aspect}`, `{size}`, `{tier}` placeholders).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt_template: String,
    /// When `true` on `gemini_dual` / `gemini_standard` rules, allows extended `imageConfig` fields
    /// (`outputMimeType`, `outputCompressionQuality`, `background`, `task`, `responseFormat`) supported
    /// by extended Gemini pools; defaults to `false` (strict official Google Gemini schema).
    #[serde(default)]
    pub gemini_extended_config: bool,
    #[serde(default)]
    pub strip_fields: Vec<String>,
    #[serde(default = "bool_true")]
    pub fanout_multi_n: bool,
    /// Explicit switch for OpenAI image-only upstreams: when `true`, incoming `/v1/chat/completions`
    /// and `/v1/responses` requests are converted directly to `/v1/images/generations` or `/v1/images/edits`
    /// without probing upstream; when `false`, Chat and Responses pass through natively.
    #[serde(default)]
    pub bridge_chat_to_images: bool,
    #[serde(default = "default_delivery_mode")]
    pub delivery_mode: String,
    #[serde(default = "default_video_delivery_mode")]
    pub video_delivery_mode: String,
    /// Optional declarative model alias mapping (`{"client-alias": "upstream-model"}`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_map: BTreeMap<String, String>,
    /// Optional declarative value mapping for `size` / `aspect_ratio` / `image_size` / `resolution`
    /// (e.g. `{"2K": "2048x2048", "16:9": "landscape_16_9"}`).
    #[serde(default)]
    pub size_map: BTreeMap<String, String>,
    /// Optional request JSON field renaming (supports nested dot-paths on target, e.g. `{"prompt": "input.prompt", "aspect_ratio": "ratio"}`).
    #[serde(default)]
    pub rename_fields: BTreeMap<String, String>,
    /// Optional static JSON fields injected into every request (supports nested dot-paths, e.g. `{"watermark": false, "parameters.seed": 42}`).
    #[serde(default)]
    pub inject_fields: BTreeMap<String, Value>,
    /// Optional custom HTTP headers attached when calling the upstream.
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    /// Optional custom upstream endpoint path override for image generation/editing (e.g. `"/v2/images/generate"`).
    #[serde(default)]
    pub custom_endpoint: String,
    /// Optional dot-path extractors for non-standard upstream JSON responses (e.g. `["output.results.*.url", "images.*.url"]`).
    #[serde(default)]
    pub response_image_paths: Vec<String>,
    /// Optional dot-path selectors for non-standard upstream video JSON responses (e.g. `["output.video_url", "data.*.video_url"]`).
    #[serde(default)]
    pub response_video_paths: Vec<String>,
}

impl Default for CompatRule {
    fn default() -> Self {
        Self {
            upstream_input_media: default_input_media(),
            single_image_field: String::new(),
            multi_image_field: String::new(),
            image_object_key: String::new(),
            json_url_field: String::new(),
            size_mode: default_size_mode(),
            prompt_template: String::new(),
            gemini_extended_config: false,
            strip_fields: Vec::new(),
            fanout_multi_n: true,
            bridge_chat_to_images: false,
            delivery_mode: default_delivery_mode(),
            video_delivery_mode: default_video_delivery_mode(),
            model_map: BTreeMap::new(),
            size_map: BTreeMap::new(),
            rename_fields: BTreeMap::new(),
            inject_fields: BTreeMap::new(),
            extra_headers: BTreeMap::new(),
            custom_endpoint: String::new(),
            response_image_paths: Vec::new(),
            response_video_paths: Vec::new(),
        }
    }
}

impl CompatRule {
    /// Declaratively injects materialized reference image URLs into `payload` using
    /// `single_image_field`, `multi_image_field`, and `image_object_key` (supporting nested dot-paths
    /// and backwards-compatible `json_url_field`).
    pub fn apply_json_reference_urls(&self, payload: &mut Value, urls: Vec<String>) {
        if urls.is_empty() {
            return;
        }
        if let Some(obj) = payload.as_object_mut() {
            for k in ["image", "image_url", "images", "reference_images"] {
                obj.remove(k);
            }
        }
        let has_declarative = !self.single_image_field.trim().is_empty()
            || !self.multi_image_field.trim().is_empty()
            || !self.image_object_key.trim().is_empty();
        let (eff_single, eff_multi, eff_obj_key) = if has_declarative {
            (
                self.single_image_field.trim(),
                if self.multi_image_field.trim().is_empty() {
                    "images"
                } else {
                    self.multi_image_field.trim()
                },
                self.image_object_key.trim(),
            )
        } else if self.json_url_field.trim().eq_ignore_ascii_case("image") {
            ("image", "reference_images", "")
        } else {
            ("", "images", "image_url")
        };

        if urls.len() == 1 && !eff_single.is_empty() {
            set_json_dot_path(payload, eff_single, Value::String(urls.into_iter().next().unwrap()));
        } else {
            let arr_items: Vec<Value> = if eff_obj_key.is_empty() {
                urls.into_iter().map(Value::String).collect()
            } else {
                urls.into_iter()
                    .map(|u| {
                        let mut m = serde_json::Map::new();
                        m.insert(eff_obj_key.to_string(), Value::String(u));
                        Value::Object(m)
                    })
                    .collect()
            };
            set_json_dot_path(payload, eff_multi, Value::Array(arr_items));
        }
    }

    fn lookup_size_map(&self, raw_val: &str) -> Option<String> {
        let trimmed = raw_val.trim();
        if trimmed.is_empty() || self.size_map.is_empty() {
            return None;
        }
        if let Some(exact) = self.size_map.get(trimmed) {
            return Some(exact.clone());
        }
        self.size_map
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(trimmed))
            .map(|(_, v)| v.clone())
    }

    /// Applies `size_map`, `strip_fields`, `rename_fields` (supporting target dot-paths), and `inject_fields` to a JSON request object.
    pub fn apply_request_json_mappings(&self, payload: &mut Value) -> bool {
        let mut changed = false;
        if let Some(obj) = payload.as_object_mut() {
            if !self.size_map.is_empty() {
                let mut mapped_for_empty_size: Option<String> = None;
                for dim_key in ["size", "aspect_ratio", "aspectRatio", "image_size", "imageSize", "resolution"] {
                    if let Some(cur_s) = obj.get(dim_key).and_then(|v| v.as_str()).map(|s| s.to_string()) {
                        if let Some(mapped) = self.lookup_size_map(&cur_s) {
                            if dim_key != "size" && !obj.contains_key("size") && self.strip_fields.iter().any(|sf| sf == dim_key) {
                                mapped_for_empty_size = Some(mapped.clone());
                            }
                            if mapped != cur_s {
                                obj.insert(dim_key.to_string(), Value::String(mapped));
                                changed = true;
                            }
                        }
                    }
                }
                if let Some(sz) = mapped_for_empty_size {
                    obj.insert("size".to_string(), Value::String(sz));
                    changed = true;
                }
            }

            for k in &self.strip_fields {
                if obj.remove(k.as_str()).is_some() {
                    changed = true;
                }
            }
        }

        if !self.rename_fields.is_empty() {
            let mut extracted = Vec::new();
            if let Some(obj) = payload.as_object_mut() {
                for (src_k, dst_k) in &self.rename_fields {
                    let s = src_k.trim();
                    let d = dst_k.trim();
                    if s.is_empty() || d.is_empty() || s == d {
                        continue;
                    }
                    if let Some(val) = obj.remove(s) {
                        extracted.push((d.to_string(), val));
                    }
                }
            }
            for (dst_path, val) in extracted {
                set_json_dot_path(payload, &dst_path, val);
                changed = true;
            }
        }

        if !self.inject_fields.is_empty() {
            for (dst_path, val) in &self.inject_fields {
                let d = dst_path.trim();
                if !d.is_empty() {
                    set_json_dot_path(payload, d, val.clone());
                    changed = true;
                }
            }
        }

        changed
    }

    /// Extracts image URLs or Base64 strings from non-standard JSON responses using `response_image_paths`
    /// and converts them into standard OpenAI `data` items (`[{"url": ...}]` or `[{"b64_json": ...}]`).
    pub fn extract_custom_response_images(&self, parsed: &Value) -> Option<Vec<Value>> {
        if self.response_image_paths.is_empty() {
            return None;
        }
        let mut raw_hits = Vec::new();
        for path_expr in &self.response_image_paths {
            let trimmed = path_expr.trim();
            if trimmed.is_empty() {
                continue;
            }
            let segs: Vec<&str> = trimmed.split('.').filter(|s| !s.is_empty()).collect();
            if !segs.is_empty() {
                walk_json_segments(parsed, &segs, &mut raw_hits, 0);
            }
        }
        if raw_hits.is_empty() {
            return None;
        }
        let items: Vec<Value> = raw_hits
            .into_iter()
            .filter_map(|s| {
                let t = s.trim();
                if t.is_empty() {
                    return None;
                }
                if t.starts_with("http://") || t.starts_with("https://") || t.starts_with('/') {
                    Some(json!({ "url": t }))
                } else if t.len() > 16 && (t.starts_with("data:") || t.starts_with("DATA:")) {
                    if let Some(idx) = t.find(";base64,") {
                        Some(json!({ "b64_json": &t[idx + 8..] }))
                    } else {
                        Some(json!({ "b64_json": t }))
                    }
                } else {
                    Some(json!({ "b64_json": t }))
                }
            })
            .collect();
        if items.is_empty() {
            None
        } else {
            Some(items)
        }
    }
}

pub fn set_json_dot_path(root: &mut Value, dot_path: &str, val: Value) {
    let segs: Vec<&str> = dot_path.split('.').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() || segs.len() > 8 {
        return;
    }
    let mut cur = root;
    for seg in &segs[..segs.len() - 1] {
        if !cur.is_object() {
            *cur = Value::Object(serde_json::Map::new());
        }
        let obj = cur.as_object_mut().unwrap();
        cur = obj
            .entry((*seg).to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
    }
    if let Some(obj) = cur.as_object_mut() {
        obj.insert(segs[segs.len() - 1].to_string(), val);
    }
}

fn walk_json_segments(node: &Value, segs: &[&str], dst: &mut Vec<String>, depth: usize) {
    if depth > 16 || dst.len() >= 32 {
        return;
    }
    if segs.is_empty() {
        if let Some(s) = node.as_str() {
            if !s.trim().is_empty() {
                dst.push(s.trim().to_string());
            }
        } else if let Some(n) = node.as_i64() {
            dst.push(n.to_string());
        } else if let Some(n) = node.as_u64() {
            dst.push(n.to_string());
        } else if let Some(f) = node.as_f64() {
            if f.is_finite() {
                dst.push(format!("{}", f.round() as i64));
            }
        } else if let Some(arr) = node.as_array() {
            for child in arr {
                walk_json_segments(child, &[], dst, depth + 1);
            }
        }
        return;
    }
    let head = segs[0];
    let rest = &segs[1..];
    if head == "*" {
        match node {
            Value::Array(arr) => {
                for child in arr {
                    walk_json_segments(child, rest, dst, depth + 1);
                }
            }
            Value::Object(map) => {
                for child in map.values() {
                    walk_json_segments(child, rest, dst, depth + 1);
                }
            }
            _ => {}
        }
    } else if let Ok(idx) = head.parse::<usize>() {
        if let Some(arr) = node.as_array() {
            if let Some(child) = arr.get(idx) {
                walk_json_segments(child, rest, dst, depth + 1);
            }
        }
    } else if let Some(map) = node.as_object() {
        if let Some(child) = map.get(head) {
            walk_json_segments(child, rest, dst, depth + 1);
        }
    }
}

fn default_input_media() -> String {
    "multipart".to_string()
}

fn default_size_mode() -> String {
    "passthrough".to_string()
}

fn default_delivery_mode() -> String {
    "r2_url".to_string()
}

fn default_video_delivery_mode() -> String {
    "r2_url".to_string()
}

fn bool_true() -> bool {
    true
}

fn default_video_poll_method() -> String {
    "GET".to_string()
}

fn default_video_input_media_mode() -> String {
    "url_string".to_string()
}

fn default_video_task_id_paths() -> Vec<String> {
    vec![
        "id".into(),
        "task_id".into(),
        "data.id".into(),
        "data.task_id".into(),
        "request_id".into(),
        "output.task_id".into(),
    ]
}

fn default_video_status_paths() -> Vec<String> {
    vec![
        "status".into(),
        "state".into(),
        "task_status".into(),
        "data.status".into(),
        "data.task_status".into(),
        "output.task_status".into(),
    ]
}

fn default_video_progress_paths() -> Vec<String> {
    vec![
        "progress".into(),
        "data.progress".into(),
        "output.progress".into(),
    ]
}

fn default_video_url_paths() -> Vec<String> {
    vec![
        "video_url".into(),
        "url".into(),
        "data.video_url".into(),
        "data.url".into(),
        "data.videos.*.url".into(),
        "data.task_result.videos.*.url".into(),
        "output.video_url".into(),
        "content.video_url".into(),
        "video.url".into(),
        "result.video_url".into(),
    ]
}

fn default_video_error_paths() -> Vec<String> {
    vec![
        "error.message".into(),
        "error".into(),
        "fail_reason".into(),
        "failure_reason".into(),
        "message".into(),
        "data.task_status_msg".into(),
        "data.fail_reason".into(),
        "output.message".into(),
    ]
}

/// Declarative async video protocol adapter (`[video_async]`): translates any non-standard
/// submit + poll vendor video API into standard OpenAI `/v1/videos` (`POST /v1/videos`,
/// `GET /v1/videos/{id}`, `GET /v1/videos/{id}/content`) with zero vendor hardcoding.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoAsyncRule {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub submit_endpoint: String,
    #[serde(default)]
    pub i2v_submit_endpoint: String,
    #[serde(default)]
    pub poll_endpoint: String,
    #[serde(default = "default_video_poll_method")]
    pub poll_method: String,
    #[serde(default = "default_video_input_media_mode")]
    pub input_media_mode: String,
    #[serde(default)]
    pub media_target_field: String,
    #[serde(default)]
    pub media_object_key: String,
    #[serde(default = "default_video_task_id_paths")]
    pub task_id_paths: Vec<String>,
    #[serde(default = "default_video_status_paths")]
    pub status_paths: Vec<String>,
    #[serde(default = "default_video_progress_paths")]
    pub progress_paths: Vec<String>,
    #[serde(default = "default_video_url_paths")]
    pub video_url_paths: Vec<String>,
    #[serde(default = "default_video_error_paths")]
    pub error_paths: Vec<String>,
    #[serde(default)]
    pub status_map: BTreeMap<String, String>,
}

impl Default for VideoAsyncRule {
    fn default() -> Self {
        Self {
            enabled: false,
            submit_endpoint: String::new(),
            i2v_submit_endpoint: String::new(),
            poll_endpoint: String::new(),
            poll_method: default_video_poll_method(),
            input_media_mode: default_video_input_media_mode(),
            media_target_field: String::new(),
            media_object_key: String::new(),
            task_id_paths: default_video_task_id_paths(),
            status_paths: default_video_status_paths(),
            progress_paths: default_video_progress_paths(),
            video_url_paths: default_video_url_paths(),
            error_paths: default_video_error_paths(),
            status_map: BTreeMap::new(),
        }
    }
}

impl VideoAsyncRule {
    pub fn is_active(&self) -> bool {
        self.enabled && !self.submit_endpoint.trim().is_empty()
    }

    pub fn resolve_submit_path(&self, has_refs: bool, model: &str) -> String {
        let raw = if has_refs && !self.i2v_submit_endpoint.trim().is_empty() {
            self.i2v_submit_endpoint.trim()
        } else {
            self.submit_endpoint.trim()
        };
        let replaced = raw.replace("{model}", model.trim());
        if replaced.starts_with('/') {
            replaced
        } else {
            format!("/{}", replaced)
        }
    }

    pub fn resolve_poll_path(&self, upstream_id: &str, model: &str) -> String {
        let base = if !self.poll_endpoint.trim().is_empty() {
            self.poll_endpoint.trim().to_string()
        } else {
            format!("{}/{{id}}", self.submit_endpoint.trim().trim_end_matches('/'))
        };
        let with_id = if base.contains("{id}") {
            base.replace("{id}", upstream_id.trim())
        } else {
            format!("{}/{}", base.trim_end_matches('/'), upstream_id.trim())
        };
        let replaced = with_id.replace("{model}", model.trim());
        if replaced.starts_with('/') {
            replaced
        } else {
            format!("/{}", replaced)
        }
    }

    fn extract_first_by_paths(parsed: &Value, paths: &[String]) -> Option<String> {
        let mut hits = Vec::new();
        for p in paths {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                continue;
            }
            let segs: Vec<&str> = trimmed.split('.').filter(|s| !s.is_empty()).collect();
            if segs.is_empty() {
                continue;
            }
            hits.clear();
            walk_json_segments(parsed, &segs, &mut hits, 0);
            if let Some(first) = hits.iter().find(|s| !s.trim().is_empty()) {
                return Some(first.trim().to_string());
            }
        }
        None
    }

    pub fn extract_task_id(&self, parsed: &Value) -> Option<String> {
        let paths = if self.task_id_paths.is_empty() {
            default_video_task_id_paths()
        } else {
            self.task_id_paths.clone()
        };
        Self::extract_first_by_paths(parsed, &paths)
    }

    pub fn extract_raw_status(&self, parsed: &Value) -> Option<String> {
        let paths = if self.status_paths.is_empty() {
            default_video_status_paths()
        } else {
            self.status_paths.clone()
        };
        Self::extract_first_by_paths(parsed, &paths)
    }

    pub fn normalize_status(&self, raw_status: &str) -> &'static str {
        let trimmed = raw_status.trim();
        if trimmed.is_empty() {
            return "in_progress";
        }
        // User-configured status_map takes precedence (case-insensitive)
        for (k, v) in &self.status_map {
            if k.trim().eq_ignore_ascii_case(trimmed) {
                return match v.trim().to_ascii_lowercase().as_str() {
                    "queued" => "queued",
                    "in_progress" | "processing" | "running" => "in_progress",
                    "completed" | "succeeded" | "success" => "completed",
                    "failed" | "error" => "failed",
                    _ => "in_progress",
                };
            }
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "queued" | "pending" | "submitted" | "created" | "waiting" | "init" | "in_queue" | "not_start" => {
                "queued"
            }
            "in_progress" | "processing" | "running" | "generating" | "working" | "rendering" | "started" => {
                "in_progress"
            }
            "completed" | "complete" | "succeeded" | "succeed" | "success" | "done" | "finished" | "ready" => {
                "completed"
            }
            "failed" | "fail" | "error" | "errored" | "cancelled" | "canceled" | "expired" | "timeout" | "rejected" => {
                "failed"
            }
            _ => "in_progress",
        }
    }

    pub fn extract_progress(&self, parsed: &Value, normalized_status: &str) -> u64 {
        let paths = if self.progress_paths.is_empty() {
            default_video_progress_paths()
        } else {
            self.progress_paths.clone()
        };
        if let Some(raw) = Self::extract_first_by_paths(parsed, &paths) {
            let cleaned = raw.trim().trim_end_matches('%').trim();
            if let Ok(n) = cleaned.parse::<f64>() {
                if n.is_finite() {
                    let pct = if n > 0.0 && n <= 1.0 && raw.contains('.') {
                        (n * 100.0).round() as u64
                    } else {
                        n.round().clamp(0.0, 100.0) as u64
                    };
                    return pct.min(100);
                }
            }
        }
        match normalized_status {
            "completed" => 100,
            "queued" => 0,
            "failed" => 0,
            _ => 35,
        }
    }

    pub fn extract_video_url(&self, parsed: &Value, extra_compat_paths: &[String]) -> Option<String> {
        let mut combined: Vec<String> = Vec::new();
        combined.extend(extra_compat_paths.iter().cloned());
        if self.video_url_paths.is_empty() {
            combined.extend(default_video_url_paths());
        } else {
            combined.extend(self.video_url_paths.iter().cloned());
        }
        let mut hits = Vec::new();
        for p in &combined {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                continue;
            }
            let segs: Vec<&str> = trimmed.split('.').filter(|s| !s.is_empty()).collect();
            if segs.is_empty() {
                continue;
            }
            hits.clear();
            walk_json_segments(parsed, &segs, &mut hits, 0);
            if let Some(u) = hits
                .iter()
                .find(|s| s.starts_with("http://") || s.starts_with("https://") || s.starts_with('/'))
            {
                return Some(u.trim().to_string());
            }
        }
        None
    }

    pub fn extract_error_message(&self, parsed: &Value) -> Option<String> {
        let paths = if self.error_paths.is_empty() {
            default_video_error_paths()
        } else {
            self.error_paths.clone()
        };
        Self::extract_first_by_paths(parsed, &paths)
    }

    pub fn inject_materialized_media(&self, payload: &mut Value, urls: &[String]) {
        if urls.is_empty() {
            return;
        }
        let mode = self.input_media_mode.trim().to_ascii_lowercase();
        if mode == "passthrough" {
            return;
        }
        let target = self.media_target_field.trim();
        if target.is_empty() {
            return;
        }
        if let Some(obj) = payload.as_object_mut() {
            for k in [
                "input_reference",
                "image",
                "image_url",
                "images",
                "reference_images",
                "file",
                "file_url",
            ] {
                if k != target {
                    obj.remove(k);
                }
            }
        }
        let val = match mode.as_str() {
            "url_array" => Value::Array(urls.iter().cloned().map(Value::String).collect()),
            "object_array" => {
                let item_key = if self.media_object_key.trim().is_empty() {
                    "url"
                } else {
                    self.media_object_key.trim()
                };
                Value::Array(
                    urls.iter()
                        .map(|u| {
                            let mut m = serde_json::Map::new();
                            m.insert(item_key.to_string(), Value::String(u.clone()));
                            Value::Object(m)
                        })
                        .collect(),
                )
            }
            _ => Value::String(urls[0].clone()),
        };
        set_json_dot_path(payload, target, val);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailoverRule {
    #[serde(default = "default_retry_status", alias = "retry_on_status")]
    pub retry_status: Vec<u16>,
    #[serde(default = "default_abort_status", alias = "abort_on_status", alias = "never_retry_status")]
    pub abort_status: Vec<u16>,
    #[serde(default = "default_abort_keywords")]
    pub abort_keywords: Vec<String>,
    #[serde(default = "default_shrink_policy")]
    pub shrink_policy: String,
    #[serde(default)]
    pub exclude_models: Vec<String>,
    #[serde(default = "default_max_retries")]
    pub max_retries: usize,
}

impl Default for FailoverRule {
    fn default() -> Self {
        Self {
            retry_status: default_retry_status(),
            abort_status: default_abort_status(),
            abort_keywords: default_abort_keywords(),
            shrink_policy: default_shrink_policy(),
            exclude_models: Vec::new(),
            max_retries: default_max_retries(),
        }
    }
}

fn default_max_retries() -> usize {
    2
}

fn default_retry_status() -> Vec<u16> {
    vec![429, 500, 502, 503, 504]
}

fn default_abort_status() -> Vec<u16> {
    vec![400, 401, 403, 413, 422, 451]
}

fn default_abort_keywords() -> Vec<String> {
    vec![
        "safety".into(),
        "policy".into(),
        "nudity".into(),
        "prohibited".into(),
        "违反了".into(),
        "裸露".into(),
        "色情".into(),
    ]
}

fn default_shrink_policy() -> String {
    "audit".to_string()
}

impl FailoverRule {
    pub fn matches_excluded_model(&self, model: &str) -> bool {
        if model.trim().is_empty() {
            return false;
        }
        self.exclude_models
            .iter()
            .any(|pat| wildcard_match_ci(pat, model))
    }

    pub fn should_retry_on_error(&self, status: u16, err_text: &str, model: &str) -> bool {
        if self.matches_excluded_model(model) {
            return false;
        }
        if self.abort_status.contains(&status) {
            return false;
        }
        let lower_err = err_text.to_lowercase();
        for kw in &self.abort_keywords {
            let k = kw.trim().to_lowercase();
            if !k.is_empty() && lower_err.contains(&k) {
                return false;
            }
        }
        self.retry_status.contains(&status)
    }
}

fn load_rules_from_dir(dir: &Path, reg: &mut HashMap<String, RuleDef>) {
    if !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.ends_with(".toml")
            || fname.ends_with(".example.toml")
            || fname.contains(".example.")
        {
            continue;
        }
        let stem = fname.trim_end_matches(".toml");
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut parsed) = toml::from_str::<RuleDef>(&raw) {
                if parsed.id.trim().is_empty() {
                    parsed.id = stem.to_string();
                }
                let id_clean = parsed.id.trim().to_string();
                parsed.builtin = is_builtin_rule_id(&id_clean);
                reg.insert(id_clean, parsed);
            }
        }
    }
}

pub fn load_rule_registry_multi(dirs: &[&Path]) -> HashMap<String, RuleDef> {
    let mut reg = HashMap::new();
    for raw in [
        BUILTIN_OPENAI_IMAGE,
        BUILTIN_GEMINI_DUAL,
        BUILTIN_VIDEO_STANDARD,
        BUILTIN_OPENAI_STANDARD,
        BUILTIN_GEMINI_STANDARD,
    ] {
        if let Ok(mut parsed) = toml::from_str::<RuleDef>(raw) {
            if !parsed.id.trim().is_empty() {
                parsed.builtin = true;
                reg.insert(parsed.id.trim().to_string(), parsed);
            }
        }
    }

    for dir in dirs {
        load_rules_from_dir(dir, &mut reg);
    }
    reg
}

pub fn load_rule_registry(rules_dir: Option<&Path>) -> HashMap<String, RuleDef> {
    match rules_dir {
        Some(d) => load_rule_registry_multi(&[d]),
        None => load_rule_registry_multi(&[]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builtin_rules_and_failover_predicates() {
        let reg = load_rule_registry(None);
        assert_eq!(reg.len(), 5, "only 5 official standard protocol defaults are built-in");
        assert!(reg.contains_key("openai-image"));
        assert!(reg.contains_key("gemini-dual"));
        assert!(reg.contains_key("video-standard"));
        assert!(reg.contains_key("openai-standard"));
        assert!(reg.contains_key("gemini-standard"));
        assert!(!reg["openai-image"].description.is_empty());

        for legacy_id in ["openai-ext", "openai-codex", "openai-json-url", "openai-json-single", "video-async-generic"] {
            let tpl = legacy_custom_rule_template(legacy_id).expect(legacy_id);
            assert!(!tpl.builtin);
            assert_eq!(tpl.id, legacy_id);
        }
        assert!(legacy_custom_rule_template("video-async-generic").unwrap().video_async.is_active());

        let mut rule = reg["gemini-dual"].failover.clone();
        rule.exclude_models = vec!["*pro*".into()];
        assert!(rule.should_retry_on_error(504, "gateway timeout", "image-alias-3"));
        assert!(!rule.should_retry_on_error(504, "gateway timeout", "image-alias-pro"));
        assert!(!rule.should_retry_on_error(400, "invalid size", "image-alias-3"));
        assert!(!rule.should_retry_on_error(502, "blocked by safety policy", "image-alias-3"));
    }

    #[test]
    fn test_declarative_json_reference_image_url_injection() {
        // 1. Object array (`images: [{"image_url": ...}]`)
        let mut c_obj = CompatRule::default();
        c_obj.upstream_input_media = "json_url".into();
        c_obj.multi_image_field = "images".into();
        c_obj.image_object_key = "image_url".into();
        let mut body1 = json!({ "prompt": "edit", "image": "old" });
        c_obj.apply_json_reference_urls(&mut body1, vec!["https://cdn.test/1.png".into()]);
        assert!(body1.get("image").is_none());
        assert_eq!(body1["images"][0]["image_url"], "https://cdn.test/1.png");

        // 2. Single + multi string array (`image` vs `reference_images`)
        let mut c_sep = CompatRule::default();
        c_sep.single_image_field = "image".into();
        c_sep.multi_image_field = "reference_images".into();
        let mut body_single = json!({ "prompt": "edit" });
        c_sep.apply_json_reference_urls(&mut body_single, vec!["https://cdn.test/a.png".into()]);
        assert_eq!(body_single["image"], "https://cdn.test/a.png");
        let mut body_multi = json!({ "prompt": "edit" });
        c_sep.apply_json_reference_urls(
            &mut body_multi,
            vec!["https://cdn.test/a.png".into(), "https://cdn.test/b.png".into()],
        );
        assert_eq!(body_multi["reference_images"][0], "https://cdn.test/a.png");
        assert_eq!(body_multi["reference_images"][1], "https://cdn.test/b.png");

        // 3. Nested dot-path (`input.image_urls`)
        let mut c_nested = CompatRule::default();
        c_nested.multi_image_field = "input.image_urls".into();
        let mut body_nested = json!({ "prompt": "edit" });
        c_nested.apply_json_reference_urls(&mut body_nested, vec!["https://cdn.test/n.png".into()]);
        assert_eq!(body_nested["input"]["image_urls"][0], "https://cdn.test/n.png");
    }

    #[test]
    fn test_declarative_custom_request_and_response_mappings() {
        let mut compat = CompatRule::default();
        compat.size_map.insert("2K".into(), "2048*2048".into());
        compat.size_map.insert("16:9".into(), "landscape_16_9".into());
        compat.strip_fields = vec!["quality".into()];
        compat.rename_fields.insert("prompt".into(), "input.prompt".into());
        compat.rename_fields.insert("aspect_ratio".into(), "parameters.ratio".into());
        compat.inject_fields.insert("parameters.watermark".into(), json!(false));
        compat.response_image_paths = vec!["output.results.*.url".into(), "images.*".into()];

        let mut req_body = json!({
            "model": "custom-flux-v2",
            "prompt": "a neon cyberpunk city",
            "size": "2k",
            "aspect_ratio": "16:9",
            "quality": "hd"
        });
        assert!(compat.apply_request_json_mappings(&mut req_body));
        assert!(req_body.get("quality").is_none());
        assert!(req_body.get("prompt").is_none());
        assert_eq!(req_body["size"], "2048*2048");
        assert_eq!(req_body["input"]["prompt"], "a neon cyberpunk city");
        assert_eq!(req_body["parameters"]["ratio"], "landscape_16_9");
        assert_eq!(req_body["parameters"]["watermark"], false);

        let vendor_resp = json!({
            "request_id": "req-99",
            "output": {
                "results": [
                    { "url": "https://cdn.vendor.example/out1.png" },
                    { "url": "https://cdn.vendor.example/out2.png" }
                ]
            }
        });
        let extracted = compat.extract_custom_response_images(&vendor_resp).expect("extracted images");
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0]["url"], "https://cdn.vendor.example/out1.png");
        assert_eq!(extracted[1]["url"], "https://cdn.vendor.example/out2.png");
    }

    #[test]
    fn test_declarative_video_async_rule_extraction_and_status_mapping() {
        let mut va = VideoAsyncRule::default();
        va.enabled = true;
        va.submit_endpoint = "/api/v3/video/text2video".into();
        va.i2v_submit_endpoint = "/api/v3/video/image2video".into();
        va.poll_endpoint = "/api/v3/video/tasks/{id}".into();
        va.input_media_mode = "object_array".into();
        va.media_target_field = "input.image_list".into();
        va.media_object_key = "image_url".into();
        va.status_map.insert("CUSTOM_DONE".into(), "completed".into());

        assert_eq!(va.resolve_submit_path(false, "vid-pro"), "/api/v3/video/text2video");
        assert_eq!(va.resolve_submit_path(true, "vid-pro"), "/api/v3/video/image2video");
        assert_eq!(va.resolve_poll_path("upstream_998", "vid-pro"), "/api/v3/video/tasks/upstream_998");

        let mut req = json!({ "prompt": "flying whale", "input_reference": "https://a.test/ref.png" });
        va.inject_materialized_media(&mut req, &["https://cdn.test/ref.png".into()]);
        assert!(req.get("input_reference").is_none());
        assert_eq!(req["input"]["image_list"][0]["image_url"], "https://cdn.test/ref.png");

        let submit_resp = json!({ "code": 0, "data": { "task_id": "job_12345" } });
        assert_eq!(va.extract_task_id(&submit_resp).as_deref(), Some("job_12345"));

        let poll_resp = json!({
            "data": {
                "task_status": "CUSTOM_DONE",
                "progress": "100%",
                "task_result": { "videos": [{ "url": "https://vendor.cdn/final.mp4" }] }
            }
        });
        let raw_st = va.extract_raw_status(&poll_resp).unwrap();
        let norm_st = va.normalize_status(&raw_st);
        assert_eq!(norm_st, "completed");
        assert_eq!(va.extract_progress(&poll_resp, norm_st), 100);
        assert_eq!(va.extract_video_url(&poll_resp, &[]).as_deref(), Some("https://vendor.cdn/final.mp4"));
        assert_eq!(va.normalize_status("submitted"), "queued");
        assert_eq!(va.normalize_status("processing"), "in_progress");
        assert_eq!(va.normalize_status("succeed"), "completed");
        assert_eq!(va.normalize_status("FAILED"), "failed");
    }

    #[test]
    fn test_builtin_rules_explicit_bridge_chat_to_images_defaults() {
        let reg = load_rule_registry(None);
        assert!(reg["openai-image"].compat.bridge_chat_to_images);
        assert!(reg["gemini-dual"].compat.bridge_chat_to_images);
        assert!(!reg["openai-standard"].compat.bridge_chat_to_images);
        assert!(!reg["gemini-standard"].compat.bridge_chat_to_images);
        assert!(!reg["video-standard"].compat.bridge_chat_to_images);
    }
}
