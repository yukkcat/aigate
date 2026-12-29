use crate::ops::poller::PoolConfigEntry;
use crate::rules::{
    is_builtin_rule_id, is_valid_rule_id, legacy_custom_rule_template, load_rule_registry_multi, RuleDef,
};
use anyhow::{anyhow, Context, Result};
use parking_lot::RwLock;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tracing::warn;
use url::Url;
use uuid::Uuid;

pub const SERVICE_NAME: &str = "aigate";
pub const SERVICE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    All,
    Gateway,
    Monitor,
}

impl RunMode {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "gateway" | "bridge" | "proxy" => Self::Gateway,
            "monitor" | "ops" | "dashboard" => Self::Monitor,
            _ => Self::All,
        }
    }

    pub fn runs_gateway(self) -> bool {
        matches!(self, Self::All | Self::Gateway)
    }

    pub fn runs_monitor(self) -> bool {
        matches!(self, Self::All | Self::Monitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    #[serde(rename = "gemini_dual", alias = "gemini-dual", alias = "gemini")]
    GeminiDual,
    #[serde(
        rename = "openai",
        alias = "openai_images",
        alias = "open_ai_images",
        alias = "openai-images",
        alias = "seedream",
        alias = "grok",
        alias = "custom_json",
        alias = "custom-json"
    )]
    OpenAi,
}

fn default_route_kind() -> RouteKind {
    RouteKind::OpenAi
}

fn default_true_bool() -> bool {
    true
}

fn default_wildcard_vec() -> Vec<String> {
    vec!["*".to_string()]
}

/// Virtual Gateway API Key (`sk-aigate-...`) unifying multiple aggregated upstream pools
/// behind a single credential, optional caller site attribution, route/model scoping, and concurrency cap.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GatewayKeyEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key: String,
    #[serde(default, alias = "has_key")]
    pub has_key: bool,
    #[serde(default, skip_serializing_if = "String::is_empty", alias = "masked_key")]
    pub masked_key: String,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub site: String,
    #[serde(default, alias = "default_route")]
    pub default_route: String,
    #[serde(default = "default_wildcard_vec", alias = "allowed_routes")]
    pub allowed_routes: Vec<String>,
    #[serde(default, alias = "allowed_models")]
    pub allowed_models: Vec<String>,
    #[serde(default, alias = "max_inflight")]
    pub max_inflight: usize,
}

impl Default for GatewayKeyEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            key: String::new(),
            has_key: false,
            masked_key: String::new(),
            enabled: true,
            site: String::new(),
            default_route: String::new(),
            allowed_routes: default_wildcard_vec(),
            allowed_models: Vec::new(),
            max_inflight: 0,
        }
    }
}

impl GatewayKeyEntry {
    pub fn mask_secret_key(raw: &str) -> String {
        let t = raw.trim();
        if t.is_empty() {
            return String::new();
        }
        let chars: Vec<char> = t.chars().collect();
        let n = chars.len();
        if n <= 10 {
            return format!("{}****", chars.iter().take(3.min(n)).collect::<String>());
        }
        let head_len = if t.starts_with("sk-") { 14.min(n - 4) } else { 6.min(n - 4) };
        let head: String = chars[..head_len].iter().collect();
        let tail: String = chars[n - 4..].iter().collect();
        format!("{}****{}", head, tail)
    }

    pub fn generate_random_key(brand_slug: &str) -> String {
        const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let clean_slug: String = brand_slug
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(16)
            .collect();
        let pfx = if clean_slug.trim_matches('-').is_empty() {
            "aigate".to_string()
        } else {
            clean_slug.trim_matches('-').to_string()
        };
        let u1 = Uuid::new_v4().into_bytes();
        let u2 = Uuid::new_v4().into_bytes();
        let u3 = Uuid::new_v4().into_bytes();
        let mut raw = [0u8; 36];
        raw[..16].copy_from_slice(&u1);
        raw[16..32].copy_from_slice(&u2);
        raw[32..36].copy_from_slice(&u3[..4]);
        let mut token = String::with_capacity(36);
        for &b in &raw {
            token.push(BASE62[(b as usize) % 62] as char);
        }
        format!("sk-{}-{}", pfx, token)
    }

    pub fn allows_route(&self, route_prefix: &str) -> bool {
        if self.allowed_routes.is_empty() {
            return true;
        }
        let target = format!("/{}", route_prefix.trim().trim_matches('/'));
        self.allowed_routes.iter().any(|r| {
            let clean = r.trim();
            clean == "*"
                || format!("/{}", clean.trim_matches('/')).eq_ignore_ascii_case(&target)
        })
    }

    pub fn allows_model(&self, model: &str) -> bool {
        let m = model.trim();
        if m.is_empty() || self.allowed_models.is_empty() {
            return true;
        }
        self.allowed_models.iter().any(|pat| {
            let p = pat.trim();
            p == "*" || (!p.is_empty() && crate::rules::wildcard_match_ci(p, m))
        })
    }

    pub fn sanitized_for_admin(&self) -> Self {
        let clean_k = self.key.trim();
        Self {
            id: self.id.clone(),
            name: self.name.clone(),
            key: String::new(),
            has_key: !clean_k.is_empty(),
            masked_key: Self::mask_secret_key(clean_k),
            enabled: self.enabled,
            site: self.site.clone(),
            default_route: self.default_route.clone(),
            allowed_routes: self.allowed_routes.clone(),
            allowed_models: self.allowed_models.clone(),
            max_inflight: self.max_inflight,
        }
    }
}

pub fn normalize_gateway_keys(items: Vec<GatewayKeyEntry>) -> Vec<GatewayKeyEntry> {
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (idx, mut item) in items.into_iter().enumerate() {
        item.key = item.key.trim().to_string();
        if item.key.is_empty() {
            continue;
        }
        let raw_id = item.id.trim().to_string();
        let mut eid = if raw_id.is_empty() {
            format!("gk_{}", idx + 1)
        } else {
            raw_id
        };
        if used_ids.contains(&eid) {
            eid = format!("{}_{}", eid, idx + 1);
        }
        used_ids.insert(eid.clone());
        item.id = eid.clone();
        item.name = if item.name.trim().is_empty() {
            eid
        } else {
            item.name.trim().to_string()
        };
        item.has_key = true;
        item.masked_key = GatewayKeyEntry::mask_secret_key(&item.key);
        item.site = item.site.trim().to_string();
        let dr = item.default_route.trim().trim_end_matches('/').to_string();
        item.default_route = if dr.is_empty() || dr == "*" {
            String::new()
        } else if dr.starts_with('/') {
            dr
        } else {
            format!("/{}", dr)
        };
        let mut norm_routes = Vec::new();
        for r in item.allowed_routes {
            let t = r.trim().trim_end_matches('/');
            if t.is_empty() {
                continue;
            }
            if t == "*" {
                norm_routes = vec!["*".to_string()];
                break;
            }
            let p = if t.starts_with('/') {
                t.to_string()
            } else {
                format!("/{}", t)
            };
            if !norm_routes.iter().any(|x: &String| x.eq_ignore_ascii_case(&p)) {
                norm_routes.push(p);
            }
        }
        if norm_routes.is_empty() {
            norm_routes.push("*".to_string());
        }
        if !item.default_route.is_empty()
            && !norm_routes.iter().any(|r| r == "*" || r.eq_ignore_ascii_case(&item.default_route))
        {
            norm_routes.push(item.default_route.clone());
        }
        item.allowed_routes = norm_routes;
        let mut norm_models = Vec::new();
        for m in item.allowed_models {
            let clean = m.trim().to_string();
            if !clean.is_empty() && !norm_models.iter().any(|x: &String| x.eq_ignore_ascii_case(&clean)) {
                norm_models.push(clean);
            }
        }
        item.allowed_models = norm_models;
        item.max_inflight = item.max_inflight.min(5000);
        out.push(item);
    }
    out
}

fn default_upstream_priority() -> u32 {
    1
}

fn default_upstream_weight() -> u32 {
    1
}

pub(crate) fn matches_model_patterns(
    models: &[String],
    model_map: &HashMap<String, String>,
    model_name: &str,
    cfg: &AppConfig,
    is_gemini_dual: bool,
) -> bool {
    if models.is_empty() {
        return true;
    }
    let raw = model_name.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return true;
    }
    let mut candidates = vec![
        raw.clone(),
        normalize_policy_model_key(model_name).to_ascii_lowercase(),
    ];
    if is_gemini_dual {
        let typo = crate::relay::banana::normalize_banana_model_typo(model_name).to_ascii_lowercase();
        candidates.push(typo.clone());
        for k in [&candidates[1].clone(), &typo] {
            if let Some(m1) = cfg.self_pool_model_map.get(k) {
                candidates.push(m1.to_ascii_lowercase());
            }
            if let Some(m2) = cfg.gemini_primary_model_map.get(k) {
                candidates.push(m2.to_ascii_lowercase());
            }
        }
    }
    for (mk, mv) in model_map {
        if candidates.iter().any(|c| c.eq_ignore_ascii_case(mk.trim())) {
            candidates.push(mv.trim().to_ascii_lowercase());
        }
    }
    for pat_raw in models {
        let pat = pat_raw.trim();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" || candidates.iter().any(|c| crate::rules::wildcard_match_ci(pat, c)) {
            return true;
        }
    }
    false
}

pub(crate) fn allows_trigger_filters(
    retry_status: &[u16],
    abort_status: &[u16],
    retry_keywords: &[String],
    abort_keywords: &[String],
    status_code: Option<u16>,
    reason_text: &str,
) -> bool {
    let lower_reason = if !reason_text.trim().is_empty()
        && (!abort_keywords.is_empty() || !retry_keywords.is_empty())
    {
        reason_text.to_lowercase()
    } else {
        String::new()
    };

    if !abort_keywords.is_empty() && !lower_reason.is_empty() {
        for kw in abort_keywords {
            let k = kw.trim().to_lowercase();
            if !k.is_empty() && lower_reason.contains(&k) {
                return false;
            }
        }
    }

    if !retry_keywords.is_empty() && !lower_reason.is_empty() {
        for kw in retry_keywords {
            let k = kw.trim().to_lowercase();
            if !k.is_empty() && lower_reason.contains(&k) {
                return true;
            }
        }
    }

    if let Some(code) = status_code {
        if abort_status.contains(&code) {
            return false;
        }
        if !retry_status.is_empty() {
            return retry_status.contains(&code);
        }
    }
    true
}

pub(crate) fn explicitly_matches_trigger_filters(
    enabled: bool,
    is_empty: bool,
    retry_status: &[u16],
    abort_status: &[u16],
    retry_keywords: &[String],
    abort_keywords: &[String],
    status_code: Option<u16>,
    reason_text: &str,
) -> bool {
    if !enabled || is_empty {
        return false;
    }
    if !allows_trigger_filters(
        retry_status,
        abort_status,
        retry_keywords,
        abort_keywords,
        status_code,
        reason_text,
    ) {
        return false;
    }
    if !retry_keywords.is_empty() && !reason_text.trim().is_empty() {
        let low = reason_text.to_lowercase();
        if retry_keywords.iter().any(|kw| {
            let k = kw.trim().to_lowercase();
            !k.is_empty() && low.contains(&k)
        }) {
            return true;
        }
    }
    if let Some(code) = status_code {
        if !retry_status.is_empty() && retry_status.contains(&code) {
            return true;
        }
    }
    false
}

/// One flat, symmetric upstream row in a route's unified dispatch table.
/// Smaller `priority` runs first (`1 -> 2 -> 3`); entries sharing the same `priority`
/// load-balance by `weight` (`1..=100`). Every row independently supports concurrency caps
/// (`max_inflight`) and 3-state per-model circuit breaking (`circuit_breaker_enabled`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RouteUpstreamEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_upstream_priority")]
    pub priority: u32,
    #[serde(default = "default_upstream_weight")]
    pub weight: u32,
    #[serde(default)]
    pub pool_id: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub max_inflight: usize,
    #[serde(default)]
    pub circuit_breaker_enabled: bool,
    #[serde(default)]
    pub circuit_breaker_threshold: u32,
    #[serde(default)]
    pub circuit_breaker_cooldown_sec: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub circuit_breaker_status: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_map: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_status: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub abort_status: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub abort_keywords: Vec<String>,
    #[serde(default = "default_true_bool")]
    pub self_pool_semantics: bool,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
}

impl Default for RouteUpstreamEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            priority: default_upstream_priority(),
            weight: default_upstream_weight(),
            pool_id: String::new(),
            origin: String::new(),
            api_key: String::new(),
            has_api_key: false,
            label: String::new(),
            max_inflight: 0,
            circuit_breaker_enabled: false,
            circuit_breaker_threshold: 0,
            circuit_breaker_cooldown_sec: 0,
            circuit_breaker_status: Vec::new(),
            models: Vec::new(),
            model_map: HashMap::new(),
            retry_status: Vec::new(),
            abort_status: Vec::new(),
            retry_keywords: Vec::new(),
            abort_keywords: Vec::new(),
            self_pool_semantics: true,
            enabled: true,
        }
    }
}

impl RouteUpstreamEntry {
    pub fn is_empty_target(&self) -> bool {
        self.pool_id.trim().is_empty() && self.origin.trim().is_empty()
    }

    pub fn effective_priority(&self) -> u32 {
        self.priority.clamp(1, 99)
    }

    pub fn effective_weight(&self) -> u32 {
        self.weight.clamp(1, 100)
    }

    pub fn effective_id(&self, idx: usize) -> String {
        let clean = self.id.trim();
        if !clean.is_empty() {
            clean.to_string()
        } else {
            format!("u_{}", idx + 1)
        }
    }

    pub fn matches_model(&self, model_name: &str, cfg: &AppConfig, is_gemini_dual: bool) -> bool {
        matches_model_patterns(&self.models, &self.model_map, model_name, cfg, is_gemini_dual)
    }

    pub fn allows_trigger(&self, status_code: Option<u16>, reason_text: &str) -> bool {
        allows_trigger_filters(
            &self.retry_status,
            &self.abort_status,
            &self.retry_keywords,
            &self.abort_keywords,
            status_code,
            reason_text,
        )
    }

    pub fn explicitly_matches_trigger(&self, status_code: Option<u16>, reason_text: &str) -> bool {
        explicitly_matches_trigger_filters(
            self.enabled,
            self.is_empty_target(),
            &self.retry_status,
            &self.abort_status,
            &self.retry_keywords,
            &self.abort_keywords,
            status_code,
            reason_text,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteConfig {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub prefix: String,
    #[serde(default = "default_route_kind")]
    pub kind: RouteKind,
    #[serde(default)]
    pub rule: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_map: BTreeMap<String, String>,
    #[serde(default)]
    pub oss_origin: String,
    #[serde(default)]
    pub upstreams: Vec<RouteUpstreamEntry>,
    #[serde(default)]
    pub fallback_group: String,
    #[serde(default)]
    pub oai_fallback_group: String,
    #[serde(default)]
    pub direct_fallback_models: Vec<String>,
    #[serde(default)]
    pub direct_fallback_sites: Vec<String>,
    #[serde(default)]
    pub asset_proxy_prefix: String,
    #[serde(default)]
    pub async_model_prefixes: Vec<String>,
    #[serde(default = "default_folder")]
    pub folder: String,
    #[serde(default, alias = "gemini_extended_config")]
    pub is_self_pool: bool,
    #[serde(default)]
    pub dual_protocol: bool,
    #[serde(default)]
    pub force_base64: bool,
    #[serde(default)]
    pub force_url: bool,
    #[serde(default)]
    pub allow_text_modality_url: bool,
    #[serde(default)]
    pub keep_external_url: bool,
    #[serde(default)]
    pub inject_ratio_prompt: bool,
    #[serde(default)]
    pub keep_ext_fields: bool,
    #[serde(default)]
    pub enable_fallback: bool,
    #[serde(default)]
    pub size_intercept_enabled: bool,
    #[serde(default)]
    pub enable_reverse_fallback: bool,
    #[serde(default)]
    pub fallback_retries: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<u64>,
    #[serde(default = "default_circuit_breaker_threshold")]
    pub circuit_breaker_threshold: u32,
    #[serde(default = "default_circuit_breaker_cooldown_sec")]
    pub circuit_breaker_cooldown_sec: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub circuit_breaker_status: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_resilience: Vec<RouteModelResilienceRule>,
    #[serde(default)]
    pub metric_route_id: String,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub in_draw_group: bool,
    #[serde(default)]
    pub internal_alias: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RouteModelResilienceRule {
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inflight: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker_threshold: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker_cooldown_sec: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveModelResilience {
    /// Optional per-model inflight cap (`Some(0)` = explicitly unlimited / exempt from entry cap;
    /// `Some(n)` with `n > 0` = per-model cap; `None` = inherit entry cap only).
    pub model_max_inflight: Option<usize>,
    pub circuit_breaker_enabled: Option<bool>,
    pub threshold: u32,
    pub cooldown_sec: u64,
}

impl RouteConfig {
    pub fn effective_cb_threshold(&self) -> u32 {
        if self.circuit_breaker_threshold == 0 {
            5
        } else {
            self.circuit_breaker_threshold.clamp(1, 50)
        }
    }

    pub fn effective_cb_cooldown_sec(&self) -> u64 {
        if self.circuit_breaker_cooldown_sec == 0 {
            1800
        } else {
            self.circuit_breaker_cooldown_sec.clamp(15, 86400)
        }
    }

    pub fn first_origin(&self) -> &str {
        self.upstreams
            .iter()
            .filter(|u| u.enabled && !u.origin.trim().is_empty())
            .min_by_key(|u| u.effective_priority())
            .map(|u| u.origin.trim())
            .unwrap_or("")
    }

    /// Resolves effective per-model concurrency and circuit-breaker overrides for `model`.
    /// First matching rule in `model_resilience` (exact or `*` wildcard, case-insensitive) wins;
    /// omitted fields inherit the upstream row and route defaults.
    pub fn resolve_model_resilience(&self, model: &str) -> EffectiveModelResilience {
        let mut out = EffectiveModelResilience {
            model_max_inflight: None,
            circuit_breaker_enabled: None,
            threshold: self.effective_cb_threshold(),
            cooldown_sec: self.effective_cb_cooldown_sec(),
        };
        let clean = model.trim();
        if clean.is_empty() || self.model_resilience.is_empty() {
            return out;
        }
        if let Some(rule) = self
            .model_resilience
            .iter()
            .find(|r| !r.model.trim().is_empty() && crate::rules::wildcard_match_ci(&r.model, clean))
        {
            if let Some(cap) = rule.max_inflight {
                out.model_max_inflight = Some(cap.min(2000));
            }
            if let Some(en) = rule.circuit_breaker_enabled {
                out.circuit_breaker_enabled = Some(en);
            }
            if let Some(th) = rule.circuit_breaker_threshold.filter(|&v| v >= 1) {
                out.threshold = th.clamp(1, 50);
            }
            if let Some(cd) = rule.circuit_breaker_cooldown_sec.filter(|&v| v >= 15) {
                out.cooldown_sec = cd.clamp(15, 86400);
            }
        }
        out
    }

    pub fn matches_direct_fallback_model(&self, model_name: &str, site: &str) -> bool {
        if self.direct_fallback_models.is_empty() || model_name.trim().is_empty() {
            return false;
        }
        if !self.direct_fallback_sites.is_empty()
            && !self
                .direct_fallback_sites
                .iter()
                .any(|s| s.trim().eq_ignore_ascii_case(site) || s.trim() == "*")
        {
            return false;
        }
        self.direct_fallback_models
            .iter()
            .any(|pat| crate::rules::wildcard_match_ci(pat, model_name))
    }

    pub fn matches_async_model(&self, model_name: &str) -> bool {
        if self.async_model_prefixes.is_empty() || model_name.trim().is_empty() {
            return false;
        }
        self.async_model_prefixes
            .iter()
            .any(|pat| crate::rules::wildcard_match_ci(pat, model_name))
    }

    pub fn effective_fallback_retries(&self, rule_max_retries: usize) -> usize {
        self.fallback_retries
            .filter(|&n| n >= 1)
            .unwrap_or(rule_max_retries)
            .clamp(1, 5)
    }

    pub fn has_explicit_chain(&self) -> bool {
        self.upstreams
            .iter()
            .filter(|u| u.enabled && !u.is_empty_target())
            .count()
            >= 2
    }

    pub fn has_failover_target(&self) -> bool {
        self.has_explicit_chain() || self.enable_reverse_fallback
    }
}

fn default_folder() -> String {
    "img".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FallbackGroupDef {
    pub key: String,
    pub label: String,
    pub default_enabled: bool,
}

pub const DEFAULT_MAX_IMAGE_BATCH_N: usize = 10;
pub const DEFAULT_UPSTREAM_TIMEOUT_SEC: u64 = 600;

fn default_max_image_batch_n() -> usize {
    DEFAULT_MAX_IMAGE_BATCH_N
}

fn default_upstream_timeout_sec() -> u64 {
    DEFAULT_UPSTREAM_TIMEOUT_SEC
}

fn default_fault_hit_threshold() -> u32 {
    3
}

fn default_fault_cooldown_min() -> u32 {
    60
}

fn default_group_min_samples() -> u64 {
    15
}

fn default_group_fail_rate_pct() -> f64 {
    80.0
}

fn default_group_consecutive_checks() -> u32 {
    2
}

fn default_group_cooldown_min() -> u32 {
    30
}

fn default_pool_fail_streak() -> u32 {
    3
}

fn default_pool_cooldown_min() -> u32 {
    30
}

fn default_low_balance_cooldown_min() -> u32 {
    360
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertPolicy {
    #[serde(default = "default_site_enabled")]
    pub notify_upstream_fault: bool,
    #[serde(default = "default_site_enabled")]
    pub notify_group_health: bool,
    #[serde(default = "default_site_enabled")]
    pub notify_pool_health: bool,
    #[serde(default = "default_site_enabled")]
    pub notify_low_balance: bool,
    #[serde(default)]
    pub notify_recovery: bool,
    #[serde(default = "default_fault_hit_threshold")]
    pub fault_hit_threshold: u32,
    #[serde(default = "default_fault_cooldown_min")]
    pub fault_cooldown_min: u32,
    #[serde(default = "default_group_min_samples")]
    pub group_min_samples: u64,
    #[serde(default = "default_group_fail_rate_pct")]
    pub group_fail_rate_pct: f64,
    #[serde(default = "default_group_consecutive_checks")]
    pub group_consecutive_checks: u32,
    #[serde(default = "default_group_cooldown_min")]
    pub group_cooldown_min: u32,
    #[serde(default = "default_pool_fail_streak")]
    pub pool_fail_streak: u32,
    #[serde(default = "default_pool_cooldown_min")]
    pub pool_cooldown_min: u32,
    #[serde(default = "default_low_balance_cooldown_min")]
    pub low_balance_cooldown_min: u32,
}

impl Default for AlertPolicy {
    fn default() -> Self {
        Self {
            notify_upstream_fault: true,
            notify_group_health: true,
            notify_pool_health: true,
            notify_low_balance: true,
            notify_recovery: false,
            fault_hit_threshold: default_fault_hit_threshold(),
            fault_cooldown_min: default_fault_cooldown_min(),
            group_min_samples: default_group_min_samples(),
            group_fail_rate_pct: default_group_fail_rate_pct(),
            group_consecutive_checks: default_group_consecutive_checks(),
            group_cooldown_min: default_group_cooldown_min(),
            pool_fail_streak: default_pool_fail_streak(),
            pool_cooldown_min: default_pool_cooldown_min(),
            low_balance_cooldown_min: default_low_balance_cooldown_min(),
        }
    }
}

impl AlertPolicy {
    pub fn normalized(&self) -> Self {
        Self {
            notify_upstream_fault: self.notify_upstream_fault,
            notify_group_health: self.notify_group_health,
            notify_pool_health: self.notify_pool_health,
            notify_low_balance: self.notify_low_balance,
            notify_recovery: self.notify_recovery,
            fault_hit_threshold: self.fault_hit_threshold.clamp(1, 50),
            fault_cooldown_min: self.fault_cooldown_min.clamp(5, 1440),
            group_min_samples: self.group_min_samples.clamp(1, 1000),
            group_fail_rate_pct: if self.group_fail_rate_pct.is_finite() {
                self.group_fail_rate_pct.clamp(10.0, 99.0)
            } else {
                default_group_fail_rate_pct()
            },
            group_consecutive_checks: self.group_consecutive_checks.clamp(1, 10),
            group_cooldown_min: self.group_cooldown_min.clamp(5, 1440),
            pool_fail_streak: self.pool_fail_streak.clamp(1, 10),
            pool_cooldown_min: self.pool_cooldown_min.clamp(5, 1440),
            low_balance_cooldown_min: self.low_balance_cooldown_min.clamp(15, 4320),
        }
    }
}

fn default_circuit_breaker_threshold() -> u32 {
    5
}

fn default_circuit_breaker_cooldown_sec() -> u64 {
    1800
}

pub fn default_health_exclude_codes() -> Vec<String> {
    vec!["400".to_string(), "451".to_string()]
}

pub fn normalize_health_exclude_codes(codes: &[String]) -> Vec<String> {
    let mut has_400 = false;
    let mut has_451 = false;
    let mut has_429 = false;
    for raw in codes {
        match raw.trim().to_ascii_lowercase().as_str() {
            "400" | "4xx" | "client" => has_400 = true,
            "451" | "safety" => has_451 = true,
            "429" | "ratelimit" | "rate_limit" => has_429 = true,
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(3);
    if has_400 {
        out.push("400".to_string());
    }
    if has_451 {
        out.push("451".to_string());
    }
    if has_429 {
        out.push("429".to_string());
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthExcludeMask {
    pub exclude_400: bool,
    pub exclude_451: bool,
    pub exclude_429: bool,
}

impl Default for HealthExcludeMask {
    fn default() -> Self {
        Self {
            exclude_400: true,
            exclude_451: true,
            exclude_429: false,
        }
    }
}

impl HealthExcludeMask {
    pub fn from_codes(codes: &[String]) -> Self {
        let mut mask = Self {
            exclude_400: false,
            exclude_451: false,
            exclude_429: false,
        };
        for raw in codes {
            match raw.trim().to_ascii_lowercase().as_str() {
                "400" | "4xx" | "client" => mask.exclude_400 = true,
                "451" | "safety" => mask.exclude_451 = true,
                "429" | "ratelimit" | "rate_limit" => mask.exclude_429 = true,
                _ => {}
            }
        }
        mask
    }

    pub fn count_errors(&self, s400: u64, s451: u64, s429: u64, s5xx: u64) -> u64 {
        let mut errs = s5xx;
        if !self.exclude_400 {
            errs = errs.saturating_add(s400);
        }
        if !self.exclude_451 {
            errs = errs.saturating_add(s451);
        }
        if !self.exclude_429 {
            errs = errs.saturating_add(s429);
        }
        errs
    }

    pub fn valid_total(&self, ok2xx: u64, s400: u64, s451: u64, s429: u64, s5xx: u64) -> u64 {
        ok2xx.saturating_add(self.count_errors(s400, s451, s429, s5xx))
    }

    pub fn is_excluded_status(&self, status: u16) -> bool {
        if status == 451 {
            self.exclude_451
        } else if status == 429 {
            self.exclude_429
        } else if (400..500).contains(&status) {
            self.exclude_400
        } else {
            false
        }
    }

    pub fn label_codes(&self) -> String {
        let mut parts = Vec::with_capacity(3);
        if self.exclude_400 {
            parts.push("400");
        }
        if self.exclude_451 {
            parts.push("451");
        }
        if self.exclude_429 {
            parts.push("429");
        }
        parts.join("/")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeControls {
    pub fallback_enabled: bool,
    #[serde(default, skip_serializing)]
    pub fallback_groups: BTreeMap<String, bool>,
    #[serde(default, skip_serializing)]
    pub fallback_models: BTreeMap<String, bool>,
    #[serde(default, skip_serializing)]
    pub group_models: BTreeMap<String, BTreeMap<String, bool>>,
    #[serde(default, skip_serializing)]
    pub prefer_self_pool_sites: BTreeMap<String, bool>,
    #[serde(default)]
    pub guest_mode_enabled: bool,
    #[serde(default)]
    pub guest_hidden_sites: Vec<String>,
    #[serde(default)]
    pub video_rehost_enabled: bool,
    #[serde(default, skip_serializing)]
    pub size_detect_groups: BTreeMap<String, bool>,
    #[serde(default, skip_serializing)]
    pub size_intercept_groups: BTreeMap<String, bool>,
    #[serde(default, skip_serializing)]
    pub size_intercept_models: BTreeMap<String, bool>,
    pub fallback_concurrency_limit: usize,
    #[serde(default = "default_max_image_batch_n")]
    pub max_image_batch_n: usize,
    #[serde(default = "default_upstream_timeout_sec")]
    pub upstream_timeout_sec: u64,
    #[serde(default)]
    pub hop_timeout_sec: u64,
    #[serde(default = "default_site_enabled")]
    pub image_batch_fanout: bool,
    pub size_detect_enabled: bool,
    #[serde(default, skip_serializing)]
    pub size_intercept_enabled: bool,
    pub alerts_enabled: bool,
    pub alerts_muted_until_ms: i64,
    #[serde(default)]
    pub alert_policy: AlertPolicy,
    #[serde(default = "default_health_exclude_codes")]
    pub health_exclude_codes: Vec<String>,
    #[serde(default)]
    pub trusted_cdn_domains: Vec<String>,
}

impl Default for RuntimeControls {
    fn default() -> Self {
        Self {
            fallback_enabled: false,
            fallback_groups: BTreeMap::new(),
            fallback_models: BTreeMap::new(),
            group_models: BTreeMap::new(),
            prefer_self_pool_sites: BTreeMap::new(),
            guest_mode_enabled: false,
            guest_hidden_sites: Vec::new(),
            video_rehost_enabled: false,
            size_detect_groups: BTreeMap::new(),
            size_intercept_groups: BTreeMap::new(),
            size_intercept_models: BTreeMap::new(),
            fallback_concurrency_limit: 0,
            max_image_batch_n: DEFAULT_MAX_IMAGE_BATCH_N,
            upstream_timeout_sec: DEFAULT_UPSTREAM_TIMEOUT_SEC,
            hop_timeout_sec: 0,
            image_batch_fanout: true,
            size_detect_enabled: false,
            size_intercept_enabled: false,
            alerts_enabled: false,
            alerts_muted_until_ms: 0,
            alert_policy: AlertPolicy::default(),
            health_exclude_codes: default_health_exclude_codes(),
            trusted_cdn_domains: Vec::new(),
        }
    }
}

fn default_site_provider() -> String {
    "new-api".to_string()
}

pub fn normalize_site_provider(raw: &str) -> &'static str {
    let clean = raw.trim();
    if clean.eq_ignore_ascii_case("sub2api") || clean.eq_ignore_ascii_case("sub2-api") {
        "sub2api"
    } else {
        "new-api"
    }
}

fn default_site_user_id() -> String {
    "1".to_string()
}

fn default_site_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorSiteEntry {
    pub id: String,
    pub name: String,
    #[serde(default = "default_site_provider", alias = "site_provider", alias = "type")]
    pub provider: String,
    pub origin: String,
    #[serde(default = "default_site_user_id", alias = "user_id")]
    pub user_id: String,
    #[serde(default, alias = "access_token")]
    pub access_token: String,
    #[serde(default, skip_serializing, alias = "ops_key")]
    pub ops_key: String,
    #[serde(default = "default_site_enabled")]
    pub enabled: bool,
    #[serde(default, alias = "enabled_groups")]
    pub enabled_groups: Vec<String>,
    #[serde(default, alias = "hidden_groups")]
    pub hidden_groups: Vec<String>,
}

impl MonitorSiteEntry {
    pub fn effective_provider(&self) -> &'static str {
        normalize_site_provider(&self.provider)
    }

    pub fn is_sub2api(&self) -> bool {
        self.effective_provider() == "sub2api"
    }
    pub fn is_group_visible(&self, group_name: &str, default_visible: bool) -> bool {
        let g = group_name.trim();
        if g.is_empty() {
            return false;
        }
        if self.hidden_groups.iter().any(|x| x.trim().eq_ignore_ascii_case(g)) {
            return false;
        }
        if self.enabled_groups.iter().any(|x| x.trim().eq_ignore_ascii_case(g)) {
            return true;
        }
        default_visible
    }

    pub fn set_group_visible(&mut self, group_name: &str, visible: bool) {
        let g = group_name.trim();
        if g.is_empty() {
            return;
        }
        self.enabled_groups.retain(|x| !x.trim().eq_ignore_ascii_case(g));
        self.hidden_groups.retain(|x| !x.trim().eq_ignore_ascii_case(g));
        if visible {
            self.enabled_groups.push(g.to_string());
        } else {
            self.hidden_groups.push(g.to_string());
        }
    }
}

pub const DEFAULT_SAFETY_RESPONSE_STATUS: u16 = 451;
pub const DEFAULT_SAFETY_RESPONSE_MESSAGE: &str = "prompt or image unsafe";

fn default_ai_guard_mode() -> String {
    "chat".to_string()
}

fn default_ai_guard_timeout_ms() -> u64 {
    12_000
}

fn default_safety_response_status() -> u16 {
    DEFAULT_SAFETY_RESPONSE_STATUS
}

fn default_safety_response_message() -> String {
    DEFAULT_SAFETY_RESPONSE_MESSAGE.to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageOverrideConfig {
    /// "local" | "r2" | "" (auto: uses r2 if configured, else local)
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default)]
    pub secret_access_key: String,
    #[serde(default)]
    pub media_bucket: String,
    #[serde(default)]
    pub image_bucket: String,
    #[serde(default)]
    pub public_image_origin: String,
    #[serde(default)]
    pub public_media_origin: String,
    #[serde(default)]
    pub local_media_ttl_hours: Option<u64>,
    #[serde(default)]
    pub max_video_ingest_mb: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentGuardConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_site_enabled")]
    pub scope_image: bool,
    #[serde(default = "default_site_enabled")]
    pub scope_video: bool,
    #[serde(default)]
    pub scope_text: bool,
    #[serde(default)]
    pub blocked_keywords: Vec<String>,
    #[serde(default)]
    pub blocked_regexes: Vec<String>,
    #[serde(default)]
    pub ai_enabled: bool,
    #[serde(default = "default_ai_guard_mode")]
    pub ai_mode: String,
    #[serde(default)]
    pub ai_base_url: String,
    #[serde(default)]
    pub ai_api_key: String,
    #[serde(default)]
    pub ai_model: String,
    #[serde(default)]
    pub ai_prompt: String,
    #[serde(default = "default_ai_guard_timeout_ms")]
    pub ai_timeout_ms: u64,
    #[serde(default = "default_site_enabled")]
    pub fail_open: bool,
    #[serde(default = "default_safety_response_status")]
    pub safety_response_status: u16,
    #[serde(default = "default_safety_response_message")]
    pub safety_response_message: String,
}

impl ContentGuardConfig {
    pub fn effective_safety_status_u16(&self) -> u16 {
        if (400..=499).contains(&self.safety_response_status) {
            self.safety_response_status
        } else {
            DEFAULT_SAFETY_RESPONSE_STATUS
        }
    }

    pub fn effective_safety_status(&self) -> axum::http::StatusCode {
        axum::http::StatusCode::from_u16(self.effective_safety_status_u16())
            .unwrap_or(axum::http::StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS)
    }

    pub fn effective_safety_message(&self) -> String {
        let t = self.safety_response_message.trim();
        if t.is_empty() {
            DEFAULT_SAFETY_RESPONSE_MESSAGE.to_string()
        } else {
            t.to_string()
        }
    }
}

impl Default for ContentGuardConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            scope_image: true,
            scope_video: true,
            scope_text: false,
            blocked_keywords: Vec::new(),
            blocked_regexes: Vec::new(),
            ai_enabled: false,
            ai_mode: default_ai_guard_mode(),
            ai_base_url: String::new(),
            ai_api_key: String::new(),
            ai_model: String::new(),
            ai_prompt: String::new(),
            ai_timeout_ms: default_ai_guard_timeout_ms(),
            fail_open: true,
            safety_response_status: default_safety_response_status(),
            safety_response_message: default_safety_response_message(),
        }
    }
}

#[derive(Debug)]
pub struct CompiledContentGuard {
    pub config: ContentGuardConfig,
    pub keywords_lower: Vec<(String, String)>,
    pub regexes: Vec<(String, Regex)>,
}

impl CompiledContentGuard {
    pub fn compile(cfg: ContentGuardConfig) -> Self {
        let keywords_lower = cfg
            .blocked_keywords
            .iter()
            .filter_map(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some((trimmed.to_string(), trimmed.to_lowercase()))
                }
            })
            .collect();
        let regexes = cfg
            .blocked_regexes
            .iter()
            .filter_map(|raw| {
                let pat = raw.trim();
                if pat.is_empty() {
                    return None;
                }
                match Regex::new(pat) {
                    Ok(re) => Some((pat.to_string(), re)),
                    Err(e) => {
                        warn!("Ignoring invalid content guard regex `{}`: {}", pat, e);
                        None
                    }
                }
            })
            .collect();
        Self {
            config: cfg,
            keywords_lower,
            regexes,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSettingsOverride {
    #[serde(default)]
    pub routes: Option<Vec<RouteConfig>>,
    #[serde(default)]
    pub monitor_sites: Option<Vec<MonitorSiteEntry>>,
    #[serde(default)]
    pub dedicated_site_origin: Option<String>,
    #[serde(default)]
    pub dedicated_site_access_token: Option<String>,
    #[serde(default)]
    pub dedicated_site_user_id: Option<String>,
    #[serde(default)]
    pub api_site_origin: Option<String>,
    #[serde(default)]
    pub api_site_access_token: Option<String>,
    #[serde(default)]
    pub api_site_user_id: Option<String>,
    #[serde(default)]
    pub feishu_webhook_url: Option<String>,
    #[serde(default)]
    pub ops_password: Option<String>,
    #[serde(default)]
    pub backfill_image_usage: Option<bool>,
    #[serde(default)]
    pub storage: Option<StorageOverrideConfig>,
    #[serde(default)]
    pub content_guard: Option<ContentGuardConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_keys: Option<Vec<GatewayKeyEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_gateway_key: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_trusted_peers_compat: Option<bool>,
    #[serde(default)]
    pub custom_groups: Vec<String>,
    #[serde(default)]
    pub custom_models: Vec<String>,
}

fn lookup_ci_bool(map: &BTreeMap<String, bool>, key: &str) -> Option<bool> {
    let k = key.trim();
    if k.is_empty() {
        return None;
    }
    if let Some(v) = map.get(k) {
        return Some(*v);
    }
    let low = k.to_ascii_lowercase();
    if let Some(v) = map.get(&low) {
        return Some(*v);
    }
    map.iter()
        .find(|(mk, _)| mk.eq_ignore_ascii_case(k))
        .map(|(_, v)| *v)
}

fn lookup_ci_nested_bool(
    outer: &BTreeMap<String, BTreeMap<String, bool>>,
    outer_key: &str,
    inner_key: &str,
) -> Option<bool> {
    let ok = outer_key.trim();
    let ik = inner_key.trim();
    if ok.is_empty() || ik.is_empty() {
        return None;
    }
    if let Some(sub) = outer.get(ok) {
        if let Some(v) = lookup_ci_bool(sub, ik) {
            return Some(v);
        }
    }
    for (k, sub) in outer {
        if k.eq_ignore_ascii_case(ok) {
            if let Some(v) = lookup_ci_bool(sub, ik) {
                return Some(v);
            }
        }
    }
    None
}

fn is_legacy_magic_model_bucket(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "banana1" | "banana2" | "banana21" | "banana3" | "pro" | "other"
    )
}

pub fn normalize_policy_model_key(raw: &str) -> String {
    raw.trim().to_string()
}

/// Validates that an API key / token can safely be placed into an HTTP header (`Authorization` / `x-goog-api-key`).
/// Trims outer whitespace and rejects internal whitespace, newlines, control chars, or non-ASCII characters
/// (e.g. accidentally pasted Chinese text or extra lines) that would otherwise trigger HTTP `builder error`.
pub fn validate_ascii_header_key(label: &str, raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(format!(
            "{} 包含空白、换行或非 ASCII 字符，请检查是否误粘多余内容",
            label
        ));
    }
    Ok(trimmed.to_string())
}

pub fn make_policy_group_key(site: &str, group_name: &str) -> String {
    let g = group_name.trim();
    let s = site.trim();
    if g.is_empty() {
        return String::new();
    }
    if let Some((pfx, rest)) = g.split_once(':') {
        if !pfx.trim().is_empty() && !rest.trim().is_empty() {
            return format!("{}:{}", pfx.trim().to_ascii_lowercase(), rest.trim());
        }
    }
    if s.is_empty() || s.eq_ignore_ascii_case("custom") || s.eq_ignore_ascii_case("all") {
        g.to_string()
    } else {
        format!("{}:{}", s.to_ascii_lowercase(), g)
    }
}

fn candidate_group_lookup_keys(grp: &str, legacy_alias: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(3);
    let g = grp.trim();
    if !g.is_empty() {
        out.push(g.to_string());
        if let Some((_, bare_grp)) = g.split_once(':') {
            let bare = bare_grp.trim();
            if !bare.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(bare)) {
                out.push(bare.to_string());
            }
        }
    }
    if let Some(alias) = legacy_alias {
        let a = alias.trim();
        if !a.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            out.push(a.to_string());
        }
    }
    out
}

impl RuntimeControls {
    pub fn classify_model_bucket(model_hint: &str) -> &'static str {
        let m = model_hint.trim().to_ascii_lowercase();
        if m.contains("3.1-pro-image") || m.ends_with("-3") {
            "banana3"
        } else if m.contains("3-pro-image") || m.ends_with("-pro") {
            "pro"
        } else if m.contains("2.1") {
            "banana21"
        } else if m.contains("2.5-flash") || m.contains("lite") {
            "banana1"
        } else if m.contains("3.1-flash-image") || m.ends_with("-2") {
            "banana2"
        } else {
            "other"
        }
    }

    pub fn has_explicit_group_policy(&self, grp: &str) -> bool {
        lookup_ci_bool(&self.fallback_groups, grp).is_some()
            || lookup_ci_bool(&self.size_detect_groups, grp).is_some()
            || lookup_ci_bool(&self.size_intercept_groups, grp).is_some()
            || self.group_models.keys().any(|k| k.eq_ignore_ascii_case(grp.trim()))
    }

    pub fn effective_group_fallback(&self, grp: &str, legacy_alias: Option<&str>, default_val: bool) -> bool {
        if !self.fallback_enabled {
            return false;
        }
        for ck in candidate_group_lookup_keys(grp, legacy_alias) {
            if let Some(v) = lookup_ci_bool(&self.fallback_groups, &ck) {
                return v;
            }
        }
        default_val
    }

    pub fn effective_group_model_fallback(&self, grp: &str, legacy_alias: Option<&str>, model: &str) -> bool {
        let norm_m = normalize_policy_model_key(model);
        if norm_m.is_empty() || is_legacy_magic_model_bucket(&norm_m) {
            return true;
        }
        for ck in candidate_group_lookup_keys(grp, legacy_alias) {
            if let Some(v) = lookup_ci_nested_bool(&self.group_models, &ck, &norm_m) {
                return v;
            }
        }
        if !is_legacy_magic_model_bucket(&norm_m) {
            if let Some(v) = lookup_ci_bool(&self.fallback_models, &norm_m) {
                return v;
            }
        }
        true
    }

    pub fn effective_model_fallback(&self, model: &str, grp: &str) -> bool {
        self.effective_group_model_fallback(grp, None, model)
    }

    pub fn effective_size_detect(&self, grp: &str, legacy_alias: Option<&str>) -> bool {
        if !self.size_detect_enabled {
            return false;
        }
        for ck in candidate_group_lookup_keys(grp, legacy_alias) {
            if let Some(v) = lookup_ci_bool(&self.size_detect_groups, &ck) {
                return v;
            }
        }
        true
    }

    pub fn effective_size_intercept(&self, grp: &str, legacy_alias: Option<&str>, model: &str) -> bool {
        if !self.effective_size_detect(grp, legacy_alias) {
            return false;
        }
        let mut grp_opt = None;
        for ck in candidate_group_lookup_keys(grp, legacy_alias) {
            if let Some(v) = lookup_ci_bool(&self.size_intercept_groups, &ck) {
                grp_opt = Some(v);
                break;
            }
        }
        let grp_ok = grp_opt.unwrap_or(self.size_intercept_enabled);
        if !grp_ok {
            return false;
        }
        let norm_m = normalize_policy_model_key(model);
        if !norm_m.is_empty() && !is_legacy_magic_model_bucket(&norm_m) {
            if let Some(v) = lookup_ci_bool(&self.size_intercept_models, &norm_m) {
                return v;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TomlFileConfig {
    #[serde(default)]
    auth: Option<TomlAuth>,
    #[serde(default)]
    branding: Option<TomlBranding>,
    #[serde(default)]
    monitor: Option<TomlMonitor>,
    #[serde(default)]
    fallback: Option<TomlFallback>,
    #[serde(default)]
    gateway_keys: Vec<GatewayKeyEntry>,
    #[serde(default)]
    pools: Vec<PoolConfigEntry>,
    #[serde(default)]
    routes: Vec<RouteConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TomlAuth {
    ops_password: Option<String>,
    bridge_secret: Option<String>,
    require_gateway_key: Option<bool>,
    allow_trusted_peers_compat: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TomlMonitor {
    newapi_origin: Option<String>,
    newapi_access_token: Option<String>,
    newapi_user_id: Option<String>,
    dedicated_origin: Option<String>,
    dedicated_access_token: Option<String>,
    dedicated_user_id: Option<String>,
    api_origin: Option<String>,
    api_access_token: Option<String>,
    api_user_id: Option<String>,
    #[serde(default)]
    sites: Vec<MonitorSiteEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TomlBranding {
    title: Option<String>,
    slug: Option<String>,
    logo_path: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TomlFallback {
    enabled: Option<bool>,
    origin: Option<String>,
    #[serde(default)]
    keys: Vec<String>,
    timeout_ms: Option<u64>,
    concurrency_limit: Option<usize>,
    size_detect_enabled: Option<bool>,
    size_intercept_enabled: Option<bool>,
    #[serde(default)]
    groups: Vec<TomlFallbackGroup>,
    #[serde(default)]
    group_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
struct TomlFallbackGroup {
    key: String,
    label: Option<String>,
    #[serde(default = "bool_true")]
    enabled: bool,
}

fn bool_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct R2Config {
    pub account_id: String,
    pub endpoint: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub media_bucket: String,
    pub image_bucket: String,
}

impl R2Config {
    pub fn is_media_configured(&self) -> bool {
        !self.endpoint.is_empty()
            && !self.access_key_id.is_empty()
            && !self.secret_access_key.is_empty()
            && !self.media_bucket.is_empty()
    }

    pub fn is_image_configured(&self) -> bool {
        !self.endpoint.is_empty()
            && !self.access_key_id.is_empty()
            && !self.secret_access_key.is_empty()
            && !self.image_bucket.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct FeishuConfig {
    pub app_id: String,
    pub app_secret: String,
    pub group_chat_id: String,
    pub receive_id: String,
    pub receive_id_type: String,
    pub webhook_url: String,
    pub verify_token: String,
    pub encrypt_key: String,
}

impl FeishuConfig {
    pub fn is_configured(&self) -> bool {
        (!self.app_id.is_empty()
            && !self.app_secret.is_empty()
            && (!self.group_chat_id.is_empty() || !self.receive_id.is_empty()))
            || !self.webhook_url.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpstreamOpsFault {
    pub code: &'static str,
    pub label: &'static str,
    pub advice: &'static str,
}

/// Detects upstream account, billing, key/group, or vendor host overload errors that must NOT
/// leak verbatim to end users (e.g. upstream remaining quota, deleted vendor group name, or host OOM).
pub fn detect_upstream_ops_fault(status: u16, raw_text: &str) -> Option<UpstreamOpsFault> {
    if status == 451 || raw_text.trim().is_empty() {
        return None;
    }
    let low = raw_text.to_ascii_lowercase();
    if low.contains("not enough quota")
        || low.contains("insufficient_quota")
        || low.contains("insufficient quota")
        || low.contains("credit balance is too low")
        || low.contains("exceeded your current quota")
        || low.contains("pre-consume")
        || raw_text.contains("余额不足")
        || raw_text.contains("额度不足")
        || raw_text.contains("可用额度不足")
    {
        return Some(UpstreamOpsFault {
            code: "upstream_quota_exhausted",
            label: "上游余额/额度不足",
            advice: "请尽快为对应上游账号充值或切换至备用渠道",
        });
    }
    if low.contains("group_deleted")
        || raw_text.contains("所属分组已删除")
        || low.contains("invalid_api_key")
        || low.contains("incorrect api key")
        || low.contains("api key expired")
        || low.contains("account_deactivated")
        || low.contains("account suspended")
        || raw_text.contains("令牌已过期")
        || raw_text.contains("无效的令牌")
    {
        return Some(UpstreamOpsFault {
            code: "upstream_auth_or_group",
            label: "上游密钥失效或分组已删",
            advice: "请检查上游渠道 API Key 与分组绑定状态或重新签发密钥",
        });
    }
    if raw_text.contains("无可用渠道")
        || low.contains("no available channel")
        || low.contains("system memory overloaded")
        || (status == 503 && low.contains("model_not_found"))
    {
        return Some(UpstreamOpsFault {
            code: "upstream_channel_unavailable",
            label: "上游无可用渠道或节点过载",
            advice: "请检查上游渠道状态并视情况切换备用供应商",
        });
    }
    None
}

#[derive(Debug)]
pub struct UpstreamScrubber {
    url_patterns: Vec<Regex>,
    word_patterns: Vec<Regex>,
    extra_keywords: Vec<String>,
    replacement_slug: String,
}

impl UpstreamScrubber {
    pub fn new(origins: &[String], extra_keywords: &[String], replacement_slug: &str) -> Self {
        let mut hosts = HashSet::new();
        for orig in origins {
            let trimmed = orig.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(u) = Url::parse(trimmed) {
                if let Some(h) = u.host_str() {
                    let hl = h.to_ascii_lowercase();
                    if hl != "127.0.0.1" && hl != "localhost" && hl != "0.0.0.0" {
                        hosts.insert(hl);
                    }
                }
            }
        }

        let mut url_patterns = Vec::new();
        let mut word_patterns = Vec::new();

        for h in &hosts {
            let esc = regex::escape(h);
            if let Ok(re) = Regex::new(&format!(r#"(?i)https?://{}(?::\d+)?[^\s"'<>]*"#, esc)) {
                url_patterns.push(re);
            }
            if let Ok(re) = Regex::new(&format!(r"(?i){}", esc)) {
                word_patterns.push(re);
            }
        }

        for kw in extra_keywords {
            let k = kw.trim();
            if k.len() >= 3 {
                let esc = regex::escape(k);
                if let Ok(re) = Regex::new(&format!(r#"(?i)https?://(?:[a-z0-9-]+\.)?{}(?::\d+)?[^\s"'<>]*"#, esc)) {
                    url_patterns.push(re);
                }
                if let Ok(re) = Regex::new(&format!(r"(?i){}", esc)) {
                    word_patterns.push(re);
                }
            }
        }

        Self {
            url_patterns,
            word_patterns,
            extra_keywords: extra_keywords.to_vec(),
            replacement_slug: if replacement_slug.trim().is_empty() {
                "aigate".to_string()
            } else {
                replacement_slug.trim().to_string()
            },
        }
    }

    pub fn scrub(&self, input: &str, dynamic_origin: Option<&str>) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut out = input.to_string();
        if let Some(orig) = dynamic_origin {
            if let Ok(u) = Url::parse(orig) {
                if let Some(host) = u.host_str() {
                    if host != "127.0.0.1" && host != "localhost" {
                        let esc = regex::escape(host);
                        if let Ok(re_u) = Regex::new(&format!(r#"(?i)https?://{}(?::\d+)?[^\s"'<>]*"#, esc)) {
                            out = re_u.replace_all(&out, "[url]").into_owned();
                        }
                        if let Ok(re_h) = Regex::new(&format!(r"(?i){}", esc)) {
                            out = re_h.replace_all(&out, self.replacement_slug.as_str()).into_owned();
                        }
                    }
                }
            }
        }
        for re in &self.url_patterns {
            out = re.replace_all(&out, "[url]").into_owned();
        }
        for re in &self.word_patterns {
            out = re.replace_all(&out, self.replacement_slug.as_str()).into_owned();
        }
        out
    }
}

#[derive(Debug)]
pub struct HotConfig {
    pub ops_secret: String,
    pub direct_peer_allow_ips: HashSet<String>,
    pub dedicated_peer_ips: HashSet<String>,
    pub gemini_primary_origin: String,
    pub fallback_origin: String,
    pub fallback_keys: Vec<String>,
    pub fallback_timeout_ms: u64,
    pub group_aliases: BTreeMap<String, String>,
    pub routes: Vec<RouteConfig>,
    pub rule_registry: HashMap<String, RuleDef>,
    pub toml_pools: Vec<PoolConfigEntry>,
    pub allowed_upstream_origins: HashSet<String>,
    pub scrubber: UpstreamScrubber,
    pub dedicated_site_origin: String,
    pub dedicated_site_ops_key: String,
    pub dedicated_site_access_token: String,
    pub dedicated_site_user_id: String,
    pub api_site_origin: String,
    pub api_site_ops_key: String,
    pub api_site_access_token: String,
    pub api_site_user_id: String,
    pub monitor_sites: Option<Vec<MonitorSiteEntry>>,
    pub backfill_image_usage: bool,
    pub r2: R2Config,
    pub public_image_origin: String,
    pub public_media_origin: String,
    pub local_media_ttl_hours: u64,
    pub max_video_ingest_bytes: u64,
    pub content_guard: Arc<CompiledContentGuard>,
    pub gateway_keys: Vec<GatewayKeyEntry>,
    pub require_gateway_key: bool,
    pub allow_trusted_peers_compat: bool,
    pub reload_generation: u64,
}

pub struct AppConfig {
    pub run_mode: RunMode,
    pub host: String,
    pub port: u16,
    pub direct_peer_host: String,
    pub direct_peer_port: u16,
    pub direct_peer_allow_ips: HashSet<String>,
    pub dedicated_peer_ips: HashSet<String>,
    pub monitor_host: String,
    pub monitor_port: u16,
    pub brand_title: String,
    pub brand_slug: String,
    pub brand_logo_path: Option<PathBuf>,
    pub bridge_secret: String,
    pub ops_token: String,
    pub internal_ops_key: String,
    pub tasks_dir: PathBuf,
    pub data_dir: PathBuf,
    pub local_storage_dir: PathBuf,
    pub public_media_origin: String,
    pub public_image_origin: String,
    pub public_dashboard_base: String,
    pub r2: R2Config,
    pub gemini_primary_origin: String,
    pub fallback_origin: String,
    pub fallback_keys: Vec<String>,
    pub fallback_key_cursor: AtomicUsize,
    pub fallback_timeout_ms: u64,
    pub routes: Vec<RouteConfig>,
    pub fallback_group_defs: Vec<FallbackGroupDef>,
    pub allowed_upstream_origins: HashSet<String>,
    pub gemini_primary_model_map: HashMap<String, String>,
    pub oai_primary_model_map: HashMap<String, String>,
    pub self_pool_model_map: HashMap<String, String>,
    pub controls: RwLock<RuntimeControls>,
    pub scrubber: UpstreamScrubber,
    pub feishu: FeishuConfig,
    pub media_bridge_poll_origin: String,
    pub dedicated_site_origin: String,
    pub dedicated_site_ops_key: String,
    pub api_site_origin: String,
    pub api_site_ops_key: String,
    pub backfill_image_usage: bool,
    pub hot: RwLock<Option<Arc<HotConfig>>>,
    pub web_overrides_cache: RwLock<Option<WebSettingsOverride>>,
    pub persist_seq: std::sync::atomic::AtomicU64,
}

fn env_str(keys: &[&str], default: &str) -> String {
    for k in keys {
        if let Ok(v) = env::var(k) {
            let t = v.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    default.to_string()
}

fn env_bool(keys: &[&str], default: bool) -> bool {
    for k in keys {
        if let Ok(v) = env::var(k) {
            let t = v.trim().to_ascii_lowercase();
            if t == "true" || t == "1" || t == "yes" {
                return true;
            }
            if t == "false" || t == "0" || t == "no" {
                return false;
            }
        }
    }
    default
}

fn env_usize(keys: &[&str], default: usize) -> usize {
    for k in keys {
        if let Ok(v) = env::var(k) {
            if let Ok(n) = v.trim().parse::<usize>() {
                return n;
            }
        }
    }
    default
}

fn trim_slash(s: &str) -> String {
    s.trim().trim_end_matches('/').to_string()
}

fn collect_route_and_disk_pool_origins(
    data_dir: &Path,
    routes: &[RouteConfig],
    allowed: &mut HashSet<String>,
    scrub_list: &mut Vec<String>,
) {
    for r in routes {
        let oss = trim_slash(&r.oss_origin);
        if !oss.is_empty() {
            allowed.insert(oss.clone());
            scrub_list.push(oss);
        }
        for u in &r.upstreams {
            let clean = trim_slash(&u.origin);
            if !clean.is_empty() {
                allowed.insert(clean.clone());
                scrub_list.push(clean);
            }
        }
    }
    for candidate in [
        data_dir.join("ops-pools-config.json"),
        data_dir.join("ops-pools-config-v44.json"),
    ] {
        if candidate.exists() {
            if let Ok(raw) = fs::read_to_string(&candidate) {
                if let Ok(parsed) = serde_json::from_str::<Vec<PoolConfigEntry>>(&raw) {
                    for p in parsed {
                        for orig in [p.origin.clone(), p.effective_relay_origin()] {
                            let clean = trim_slash(&orig);
                            if !clean.is_empty() {
                                allowed.insert(clean.clone());
                                scrub_list.push(clean);
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
}

pub fn resolve_effective_storage(
    base_r2: &R2Config,
    base_public_image_origin: &str,
    base_public_media_origin: &str,
    base_ttl_hours: u64,
    base_max_video_mb: u64,
    ov_opt: Option<&StorageOverrideConfig>,
) -> (R2Config, String, String, u64, u64) {
    let ov = match ov_opt {
        Some(v) => v,
        None => {
            return (
                base_r2.clone(),
                trim_slash(base_public_image_origin),
                trim_slash(base_public_media_origin),
                base_ttl_hours,
                base_max_video_mb.clamp(16, 1024) * 1024 * 1024,
            );
        }
    };
    let mode = ov.mode.trim().to_ascii_lowercase();
    let ttl_hours = ov.local_media_ttl_hours.unwrap_or(base_ttl_hours).min(8760);
    let max_mb = ov.max_video_ingest_mb.unwrap_or(base_max_video_mb).clamp(16, 1024);
    let pub_media = if !ov.public_media_origin.trim().is_empty() {
        trim_slash(&ov.public_media_origin)
    } else {
        trim_slash(base_public_media_origin)
    };
    let pub_img = if !ov.public_image_origin.trim().is_empty() {
        trim_slash(&ov.public_image_origin)
    } else {
        trim_slash(base_public_image_origin)
    };
    if mode == "local" {
        return (
            R2Config {
                account_id: String::new(),
                endpoint: String::new(),
                region: "auto".into(),
                access_key_id: String::new(),
                secret_access_key: String::new(),
                media_bucket: String::new(),
                image_bucket: String::new(),
            },
            String::new(),
            pub_media,
            ttl_hours,
            max_mb * 1024 * 1024,
        );
    }
    let endpoint = if !ov.endpoint.trim().is_empty() {
        trim_slash(&ov.endpoint)
    } else {
        trim_slash(&base_r2.endpoint)
    };
    let region = if !ov.region.trim().is_empty() {
        ov.region.trim().to_string()
    } else if !base_r2.region.trim().is_empty() {
        base_r2.region.trim().to_string()
    } else {
        "auto".into()
    };
    let access_key_id = if !ov.access_key_id.trim().is_empty() {
        ov.access_key_id.trim().to_string()
    } else {
        base_r2.access_key_id.clone()
    };
    let secret_access_key = if !ov.secret_access_key.trim().is_empty() {
        ov.secret_access_key.trim().to_string()
    } else {
        base_r2.secret_access_key.clone()
    };
    let mut image_bucket = if !ov.image_bucket.trim().is_empty() {
        ov.image_bucket.trim().to_string()
    } else {
        base_r2.image_bucket.clone()
    };
    let mut media_bucket = if !ov.media_bucket.trim().is_empty() {
        ov.media_bucket.trim().to_string()
    } else {
        base_r2.media_bucket.clone()
    };
    if media_bucket.is_empty() && !image_bucket.is_empty() {
        media_bucket = image_bucket.clone();
    } else if image_bucket.is_empty() && !media_bucket.is_empty() {
        image_bucket = media_bucket.clone();
    }
    let r2 = R2Config {
        account_id: base_r2.account_id.clone(),
        endpoint,
        region,
        access_key_id,
        secret_access_key,
        media_bucket,
        image_bucket,
    };
    (r2, pub_img, pub_media, ttl_hours, max_mb * 1024 * 1024)
}

fn resolve_config_file_path(explicit_cfg: &str, data_dir: &Path) -> Option<PathBuf> {
    let exp = explicit_cfg.trim();
    if !exp.is_empty() && Path::new(exp).exists() {
        return Some(PathBuf::from(exp));
    }
    let cwd_cfg = PathBuf::from("config.toml");
    if cwd_cfg.exists() {
        return Some(cwd_cfg);
    }
    let data_cfg = data_dir.join("config.toml");
    if data_cfg.exists() {
        return Some(data_cfg);
    }
    None
}

impl AppConfig {
    pub fn from_env_and_args(cli_mode: Option<&str>) -> Result<Arc<Self>> {
        let _ = dotenvy::dotenv();

        let tasks_dir = PathBuf::from(env_str(&["TASKS_DIR"], "./tasks"));
        let data_dir = PathBuf::from(env_str(&["DATA_DIR"], "./data"));
        let local_storage_dir = PathBuf::from(env_str(&["LOCAL_STORAGE_DIR"], "./storage"));
        let _ = fs::create_dir_all(&tasks_dir);
        let _ = fs::create_dir_all(&data_dir);
        let _ = fs::create_dir_all(&local_storage_dir);

        let config_path_raw = env_str(&["CONFIG_FILE", "AIGATE_CONFIG"], "");
        let toml_cfg: TomlFileConfig = if let Some(cfg_p) = resolve_config_file_path(&config_path_raw, &data_dir) {
            let raw = fs::read_to_string(&cfg_p)
                .with_context(|| format!("Failed reading config file {}", cfg_p.display()))?;
            toml::from_str(&raw).with_context(|| format!("Invalid TOML in {}", cfg_p.display()))?
        } else {
            TomlFileConfig::default()
        };

        let mode_raw = cli_mode
            .map(|s| s.to_string())
            .unwrap_or_else(|| env_str(&["RUN_MODE", "AIGATE_MODE"], "all"));
        let run_mode = RunMode::from_str_loose(&mode_raw);

        let host = env_str(&["HOST", "GATEWAY_HOST"], "127.0.0.1");
        let port = env_usize(&["PORT", "GATEWAY_PORT"], 18787) as u16;
        let direct_peer_host = env_str(&["DIRECT_PEER_HOST"], "0.0.0.0");
        let direct_peer_port = env_usize(&["DIRECT_PEER_PORT"], 18780) as u16;
        let monitor_host = env_str(&["MONITOR_HOST"], "127.0.0.1");
        let monitor_port = env_usize(&["MONITOR_PORT", "OPS_PORT"], 18788) as u16;

        let mut direct_peer_allow_ips = HashSet::new();
        for part in env_str(&["DIRECT_PEER_ALLOW_IPS"], "").split(',') {
            let ip = part.trim();
            if !ip.is_empty() {
                direct_peer_allow_ips.insert(ip.to_string());
            }
        }
        let mut dedicated_peer_ips = HashSet::new();
        for part in env_str(&["DEDICATED_PEER_IPS"], "").split(',') {
            let ip = part.trim();
            if !ip.is_empty() {
                dedicated_peer_ips.insert(ip.to_string());
            }
        }

        let brand_title = toml_cfg
            .branding
            .as_ref()
            .and_then(|b| b.title.clone())
            .unwrap_or_else(|| env_str(&["BRAND_TITLE"], "AIGate"));
        let brand_slug = toml_cfg
            .branding
            .as_ref()
            .and_then(|b| b.slug.clone())
            .unwrap_or_else(|| env_str(&["BRAND_SLUG"], "aigate"));
        let logo_raw = toml_cfg
            .branding
            .as_ref()
            .and_then(|b| b.logo_path.clone())
            .unwrap_or_else(|| env_str(&["BRAND_LOGO_PATH"], ""));
        let brand_logo_path = if !logo_raw.is_empty() && Path::new(&logo_raw).exists() {
            Some(PathBuf::from(logo_raw))
        } else if Path::new("logo.png").exists() {
            Some(PathBuf::from("logo.png"))
        } else {
            None
        };

        let bridge_secret = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.bridge_secret.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| env_str(&["BRIDGE_SECRET"], ""));
        let configured_ops_secret = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.ops_password.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| env_str(&["OPS_PASSWORD", "OPS_DASHBOARD_TOKEN", "OPS_API_TOKEN"], ""));
        let ops_token = if configured_ops_secret.trim().is_empty() {
            let generated = Uuid::new_v4().simple().to_string()[..16].to_string();
            warn!(
                "[{}] No OPS_PASSWORD configured; generated random dashboard password: {}",
                SERVICE_NAME, generated
            );
            generated
        } else {
            configured_ops_secret
        };
        let internal_ops_key = env_str(&["INTERNAL_OPS_KEY", "OPS_METRICS_KEY"], "aigate_internal_ops_key");
        let rules_dir = PathBuf::from(env_str(&["RULES_DIR"], "./rules"));
        let data_rules_dir = data_dir.join("rules");
        let mut rule_registry = load_rule_registry_multi(&[rules_dir.as_path(), data_rules_dir.as_path()]);

        let public_media_origin = trim_slash(&env_str(&["PUBLIC_MEDIA_ORIGIN"], &format!("http://127.0.0.1:{}", port)));
        let public_image_origin = trim_slash(&env_str(&["PUBLIC_IMAGE_ORIGIN"], ""));
        let public_dashboard_base = trim_slash(&env_str(&["PUBLIC_DASHBOARD_ORIGIN", "PUBLIC_MEDIA_ORIGIN"], &public_media_origin));

        let r2_account_id = env_str(&["R2_ACCOUNT_ID"], "");
        let r2_endpoint = trim_slash(&env_str(
            &["R2_ENDPOINT", "S3_ENDPOINT"],
            &if r2_account_id.is_empty() {
                String::new()
            } else {
                format!("https://{}.r2.cloudflarestorage.com", r2_account_id)
            },
        ));
        let r2 = R2Config {
            account_id: r2_account_id,
            endpoint: r2_endpoint,
            region: env_str(&["R2_REGION", "S3_REGION"], "auto"),
            access_key_id: env_str(&["R2_ACCESS_KEY_ID", "S3_ACCESS_KEY_ID"], ""),
            secret_access_key: env_str(&["R2_SECRET_ACCESS_KEY", "S3_SECRET_ACCESS_KEY"], ""),
            media_bucket: env_str(&["R2_MEDIA_BUCKET", "S3_MEDIA_BUCKET"], ""),
            image_bucket: env_str(&["R2_IMAGE_BUCKET", "S3_IMAGE_BUCKET"], ""),
        };

        let gemini_primary_origin = trim_slash(&env_str(
            &["GEMINI_UPSTREAM_ORIGIN", "GEMINI_PRIMARY_ORIGIN"],
            "https://generativelanguage.googleapis.com",
        ));
        let openai_primary_origin = trim_slash(&env_str(
            &["OPENAI_UPSTREAM_ORIGIN", "OPENAI_PRIMARY_ORIGIN"],
            "https://api.openai.com",
        ));
        let fallback_origin = trim_slash(
            &toml_cfg
                .fallback
                .as_ref()
                .and_then(|f| f.origin.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| env_str(&["FALLBACK_UPSTREAM_ORIGIN"], "")),
        );
        let raw_fb_keys = env_str(&["FALLBACK_UPSTREAM_KEY"], "");
        let mut fallback_keys: Vec<String> = toml_cfg
            .fallback
            .as_ref()
            .map(|f| {
                f.keys
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if fallback_keys.is_empty() && !raw_fb_keys.is_empty() {
            fallback_keys = raw_fb_keys
                .replace(',', "\n")
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        let fallback_timeout_ms = toml_cfg
            .fallback
            .as_ref()
            .and_then(|f| f.timeout_ms)
            .unwrap_or_else(|| env_usize(&["FALLBACK_TIMEOUT_MS"], (DEFAULT_UPSTREAM_TIMEOUT_SEC * 1000) as usize) as u64);

        let group_aliases = toml_cfg
            .fallback
            .as_ref()
            .map(|f| f.group_aliases.clone())
            .unwrap_or_default();

        let mut routes = if !toml_cfg.routes.is_empty() {
            toml_cfg.routes.clone()
        } else {
            build_default_routes(&openai_primary_origin, &gemini_primary_origin, &fallback_origin)
        };
        materialize_referenced_legacy_custom_rules(&data_rules_dir, &mut routes, &mut rule_registry);
        apply_rule_defaults_to_routes(&mut routes, &rule_registry);

        let fallback_group_defs = if let Some(fb) = &toml_cfg.fallback {
            if !fb.groups.is_empty() {
                fb.groups
                    .iter()
                    .map(|g| FallbackGroupDef {
                        key: g.key.clone(),
                        label: g.label.clone().unwrap_or_else(|| g.key.clone()),
                        default_enabled: g.enabled,
                    })
                    .collect()
            } else {
                default_fallback_group_defs()
            }
        } else {
            default_fallback_group_defs()
        };

        let mut fb_groups_map = BTreeMap::new();
        for g in &fallback_group_defs {
            fb_groups_map.insert(g.key.clone(), g.default_enabled);
        }
        let fb_models_map = default_fallback_models();

        let mut initial_controls = RuntimeControls {
            fallback_enabled: toml_cfg
                .fallback
                .as_ref()
                .and_then(|f| f.enabled)
                .unwrap_or_else(|| env_bool(&["FALLBACK_ENABLED"], true)),
            fallback_groups: fb_groups_map,
            fallback_models: fb_models_map,
            group_models: BTreeMap::new(),
            prefer_self_pool_sites: BTreeMap::new(),
            guest_mode_enabled: env_bool(&["GUEST_MODE_ENABLED"], false),
            guest_hidden_sites: env_str(&["GUEST_HIDDEN_SITES"], "")
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty() && s != "all")
                .collect(),
            video_rehost_enabled: env_bool(&["VIDEO_REHOST_ENABLED"], false),
            size_detect_groups: BTreeMap::new(),
            size_intercept_groups: BTreeMap::new(),
            size_intercept_models: BTreeMap::new(),
            fallback_concurrency_limit: toml_cfg
                .fallback
                .as_ref()
                .and_then(|f| f.concurrency_limit)
                .unwrap_or_else(|| env_usize(&["FALLBACK_CONCURRENCY_LIMIT"], 60))
                .min(500),
            max_image_batch_n: env_usize(&["MAX_IMAGE_BATCH_N"], DEFAULT_MAX_IMAGE_BATCH_N).clamp(1, 20),
            upstream_timeout_sec: env_usize(
                &["UPSTREAM_TIMEOUT_SEC"],
                (fallback_timeout_ms / 1000).clamp(30, 1800) as usize,
            )
            .clamp(30, 1800) as u64,
            hop_timeout_sec: {
                let raw = env_usize(&["HOP_TIMEOUT_SEC", "FAILOVER_HOP_TIMEOUT_SEC"], 0);
                if raw == 0 {
                    0
                } else {
                    raw.clamp(15, 1800) as u64
                }
            },
            image_batch_fanout: env_bool(&["IMAGE_BATCH_FANOUT"], true),
            size_detect_enabled: toml_cfg
                .fallback
                .as_ref()
                .and_then(|f| f.size_detect_enabled)
                .unwrap_or_else(|| env_bool(&["SIZE_DETECT_ENABLED"], true)),
            size_intercept_enabled: toml_cfg
                .fallback
                .as_ref()
                .and_then(|f| f.size_intercept_enabled)
                .unwrap_or_else(|| env_bool(&["SIZE_INTERCEPT_ENABLED"], false)),
            alerts_enabled: env_bool(&["ALERTS_ENABLED"], true),
            alerts_muted_until_ms: 0,
            alert_policy: AlertPolicy::default(),
            health_exclude_codes: default_health_exclude_codes(),
            trusted_cdn_domains: env_str(&["TRUSTED_CDN_DOMAINS"], "")
                .split(',')
                .filter_map(normalize_trusted_cdn_domain)
                .collect(),
        };

        // Load persisted runtime controls if present in data_dir or tasks_dir
        for persisted_path in [
            data_dir.join("ops-monitor-config.json"),
            data_dir.join("ops-monitor-config-v41.json"),
            tasks_dir.join("_ops_runtime_config.json"),
        ] {
            if persisted_path.exists() {
                if let Ok(raw) = fs::read_to_string(&persisted_path) {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                        apply_controls_patch(&mut initial_controls, &val);
                        break;
                    }
                }
            }
        }
        // Keep passive 2K/4K/8K pixel sniffing enabled unless explicitly turned off in env
        if env_bool(&["SIZE_DETECT_ENABLED"], true) {
            initial_controls.size_detect_enabled = true;
        }

        let mut allowed_origins = HashSet::new();
        let mut all_origins_for_scrub = Vec::new();
        collect_route_and_disk_pool_origins(&data_dir, &routes, &mut allowed_origins, &mut all_origins_for_scrub);
        for p in &toml_cfg.pools {
            for orig in [p.origin.clone(), p.effective_relay_origin()] {
                let clean = trim_slash(&orig);
                if !clean.is_empty() {
                    allowed_origins.insert(clean.clone());
                    all_origins_for_scrub.push(clean);
                }
            }
        }
        for orig in [&gemini_primary_origin, &openai_primary_origin, &fallback_origin] {
            let clean = trim_slash(orig);
            if !clean.is_empty() {
                allowed_origins.insert(clean.clone());
                all_origins_for_scrub.push(clean);
            }
        }
        for extra in env_str(&["ALLOWED_UPSTREAM_ORIGINS"], "").split(',') {
            let clean = trim_slash(extra);
            if !clean.is_empty() {
                allowed_origins.insert(clean.clone());
                all_origins_for_scrub.push(clean);
            }
        }
        let extra_scrub_kw: Vec<String> = env_str(&["SCRUB_KEYWORDS"], "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let web_ov: WebSettingsOverride = fs::read_to_string(data_dir.join("ops-web-overrides.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        if let Some(mut ov_routes) = web_ov.routes.clone() {
            if !ov_routes.is_empty() {
                for tr in &routes {
                    if tr.internal_alias && !ov_routes.iter().any(|nr| nr.prefix == tr.prefix) {
                        ov_routes.push(tr.clone());
                    }
                }
                ov_routes.sort_by(|a, b| b.prefix.len().cmp(&a.prefix.len()));
                materialize_referenced_legacy_custom_rules(&data_rules_dir, &mut ov_routes, &mut rule_registry);
                apply_rule_defaults_to_routes(&mut ov_routes, &rule_registry);
                collect_route_and_disk_pool_origins(&data_dir, &ov_routes, &mut allowed_origins, &mut all_origins_for_scrub);
                routes = ov_routes;
            }
        }

        let mut feishu = FeishuConfig {
            app_id: env_str(&["FEISHU_APP_ID"], ""),
            app_secret: env_str(&["FEISHU_APP_SECRET"], ""),
            group_chat_id: env_str(&["FEISHU_GROUP_CHAT_ID"], ""),
            receive_id: env_str(&["FEISHU_OWNER_OPEN_ID", "FEISHU_RECEIVE_ID"], ""),
            receive_id_type: env_str(&["FEISHU_RECEIVE_ID_TYPE"], "open_id"),
            webhook_url: env_str(&["FEISHU_WEBHOOK_URL"], ""),
            verify_token: env_str(&["FEISHU_VERIFY_TOKEN"], ""),
            encrypt_key: env_str(&["FEISHU_ENCRYPT_KEY"], ""),
        };
        if let Some(wh) = web_ov.feishu_webhook_url.as_ref() {
            feishu.webhook_url = wh.trim().to_string();
        }

        let mon_toml = toml_cfg.monitor.as_ref();
        let toml_monitor_sites = mon_toml
            .map(|m| m.sites.clone())
            .filter(|v| !v.is_empty());
        let mut dedicated_site_origin = trim_slash(
            &mon_toml
                .and_then(|m| m.dedicated_origin.clone().or_else(|| m.newapi_origin.clone()))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| env_str(&["NEWAPI_ORIGIN"], "")),
        );
        let dedicated_site_ops_key = env_str(&["INTERNAL_OPS_KEY"], "");
        let mut dedicated_site_access_token = mon_toml
            .and_then(|m| m.dedicated_access_token.clone().or_else(|| m.newapi_access_token.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| env_str(&["NEWAPI_ACCESS_TOKEN"], ""));
        let mut dedicated_site_user_id = mon_toml
            .and_then(|m| m.dedicated_user_id.clone().or_else(|| m.newapi_user_id.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| env_str(&["NEWAPI_USER_ID"], "1"));

        let mut api_site_origin = trim_slash(
            &mon_toml
                .and_then(|m| m.api_origin.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default(),
        );
        let api_site_ops_key = String::new();
        let mut api_site_access_token = mon_toml
            .and_then(|m| m.api_access_token.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_default();
        let mut api_site_user_id = mon_toml
            .and_then(|m| m.api_user_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "1".into());

        let mut backfill_image_usage = env_bool(&["BACKFILL_IMAGE_USAGE"], false);
        let mut eff_ops_secret = ops_token.clone();
        let mut require_gateway_key = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.require_gateway_key)
            .unwrap_or_else(|| env_bool(&["REQUIRE_GATEWAY_KEY"], true));
        let mut allow_trusted_peers_compat = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.allow_trusted_peers_compat)
            .unwrap_or_else(|| env_bool(&["ALLOW_TRUSTED_PEERS_COMPAT"], true));
        let mut gateway_keys = normalize_gateway_keys(toml_cfg.gateway_keys.clone());

        if let Some(v) = &web_ov.dedicated_site_origin {
            dedicated_site_origin = trim_slash(v);
        }
        if let Some(v) = &web_ov.dedicated_site_access_token {
            if !v.trim().is_empty() {
                dedicated_site_access_token = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.dedicated_site_user_id {
            if !v.trim().is_empty() {
                dedicated_site_user_id = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.api_site_origin {
            api_site_origin = trim_slash(v);
        }
        if let Some(v) = &web_ov.api_site_access_token {
            if !v.trim().is_empty() {
                api_site_access_token = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.api_site_user_id {
            if !v.trim().is_empty() {
                api_site_user_id = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.ops_password {
            if !v.trim().is_empty() {
                eff_ops_secret = v.trim().to_string();
            }
        }
        if let Some(b) = web_ov.backfill_image_usage {
            backfill_image_usage = b;
        }
        if let Some(b) = web_ov.require_gateway_key {
            require_gateway_key = b;
        }
        if let Some(b) = web_ov.allow_trusted_peers_compat {
            allow_trusted_peers_compat = b;
        }
        if let Some(ref ov_keys) = web_ov.gateway_keys {
            gateway_keys = normalize_gateway_keys(ov_keys.clone());
        }
        let mut extra_scrub_kw = extra_scrub_kw;
        for gk in &gateway_keys {
            if gk.key.len() >= 8 {
                extra_scrub_kw.push(gk.key.clone());
            }
        }

        let scrubber = UpstreamScrubber::new(&all_origins_for_scrub, &extra_scrub_kw, &brand_slug);

        let initial_monitor_sites = web_ov.monitor_sites.clone().or(toml_monitor_sites);
        let base_ttl_hours = env_usize(&["LOCAL_MEDIA_TTL_HOURS"], 48) as u64;
        let base_max_video_mb = env_usize(&["MAX_VIDEO_INGEST_MB"], 300).clamp(16, 1024) as u64;
        let (eff_r2, eff_pub_img, eff_pub_media, eff_ttl_hours, eff_max_video_bytes) = resolve_effective_storage(
            &r2,
            &public_image_origin,
            &public_media_origin,
            base_ttl_hours,
            base_max_video_mb,
            web_ov.storage.as_ref(),
        );
        let eff_guard = Arc::new(CompiledContentGuard::compile(
            web_ov.content_guard.clone().unwrap_or_default(),
        ));
        let initial_hot = Arc::new(HotConfig {
            ops_secret: eff_ops_secret,
            direct_peer_allow_ips: direct_peer_allow_ips.clone(),
            dedicated_peer_ips: dedicated_peer_ips.clone(),
            gemini_primary_origin: gemini_primary_origin.clone(),
            fallback_origin: fallback_origin.clone(),
            fallback_keys: fallback_keys.clone(),
            fallback_timeout_ms,
            group_aliases,
            routes: routes.clone(),
            rule_registry,
            toml_pools: toml_cfg.pools.clone(),
            allowed_upstream_origins: allowed_origins.clone(),
            scrubber: UpstreamScrubber::new(&all_origins_for_scrub, &extra_scrub_kw, &brand_slug),
            dedicated_site_origin: dedicated_site_origin.clone(),
            dedicated_site_ops_key: dedicated_site_ops_key.clone(),
            dedicated_site_access_token,
            dedicated_site_user_id,
            api_site_origin: api_site_origin.clone(),
            api_site_ops_key: api_site_ops_key.clone(),
            api_site_access_token,
            api_site_user_id,
            monitor_sites: initial_monitor_sites,
            backfill_image_usage,
            r2: eff_r2,
            public_image_origin: eff_pub_img,
            public_media_origin: eff_pub_media,
            local_media_ttl_hours: eff_ttl_hours,
            max_video_ingest_bytes: eff_max_video_bytes,
            content_guard: eff_guard,
            gateway_keys,
            require_gateway_key,
            allow_trusted_peers_compat,
            reload_generation: 1,
        });

        Ok(Arc::new(Self {
            run_mode,
            host,
            port,
            direct_peer_host,
            direct_peer_port,
            direct_peer_allow_ips,
            dedicated_peer_ips,
            monitor_host,
            monitor_port,
            brand_title,
            brand_slug,
            brand_logo_path,
            bridge_secret,
            ops_token,
            internal_ops_key,
            tasks_dir,
            data_dir,
            local_storage_dir,
            public_media_origin,
            public_image_origin,
            public_dashboard_base,
            r2,
            gemini_primary_origin,
            fallback_origin,
            fallback_keys,
            fallback_key_cursor: AtomicUsize::new(0),
            fallback_timeout_ms,
            routes,
            fallback_group_defs,
            allowed_upstream_origins: allowed_origins,
            gemini_primary_model_map: parse_env_kv_model_map(&env_str(&["GEMINI_PRIMARY_MODEL_MAP"], "")),
            oai_primary_model_map: parse_env_kv_model_map(&env_str(&["OPENAI_PRIMARY_MODEL_MAP"], "")),
            self_pool_model_map: parse_env_kv_model_map(&env_str(&["SELF_POOL_MODEL_MAP"], "")),
            controls: RwLock::new(initial_controls),
            scrubber,
            feishu,
            media_bridge_poll_origin: trim_slash(&env_str(&["MEDIA_BRIDGE_ORIGIN"], &format!("http://127.0.0.1:{}", port))),
            dedicated_site_origin,
            dedicated_site_ops_key,
            api_site_origin,
            api_site_ops_key,
            backfill_image_usage,
            hot: RwLock::new(Some(initial_hot)),
            web_overrides_cache: RwLock::new(Some(web_ov)),
            persist_seq: std::sync::atomic::AtomicU64::new(1),
        }))
    }

    /// Thread-safe zero-drop in-memory hot reload of `.env` (or an explicit `.env` file path) and optional TOML routes.
    /// Does not mutate global process `std::env` variables, avoiding any multi-threaded `setenv` hazard.
    pub fn reload_from_env_file(&self, explicit_env_path: Option<&Path>) -> Result<u64> {
        let mut overlay: HashMap<String, String> = HashMap::new();
        let candidate_path = explicit_env_path
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".env"));
        if candidate_path.exists() {
            for item in dotenvy::from_path_iter(&candidate_path)
                .with_context(|| format!("Failed parsing {}", candidate_path.display()))?
            {
                let (k, v) = item.with_context(|| format!("Malformed entry in {}", candidate_path.display()))?;
                overlay.insert(k, v);
            }
        }

        let get_str = |keys: &[&str], default: &str| -> String {
            for k in keys {
                if let Some(v) = overlay.get(*k) {
                    let t = v.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
            for k in keys {
                if let Ok(v) = env::var(k) {
                    let t = v.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
            default.to_string()
        };
        let get_bool = |keys: &[&str], default: bool| -> bool {
            let raw = get_str(keys, "");
            match raw.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => true,
                "false" | "0" | "no" => false,
                _ => default,
            }
        };
        let get_usize = |keys: &[&str], default: usize| -> usize {
            let raw = get_str(keys, "");
            raw.parse::<usize>().unwrap_or(default)
        };

        let config_path_raw = get_str(&["CONFIG_FILE", "AIGATE_CONFIG"], "");
        let toml_cfg: TomlFileConfig = if let Some(cfg_p) = resolve_config_file_path(&config_path_raw, &self.data_dir) {
            let raw = fs::read_to_string(&cfg_p)
                .with_context(|| format!("Failed reading config file {}", cfg_p.display()))?;
            toml::from_str(&raw).with_context(|| format!("Invalid TOML in {}", cfg_p.display()))?
        } else {
            TomlFileConfig::default()
        };

        let mut direct_peer_allow_ips = HashSet::new();
        for part in get_str(&["DIRECT_PEER_ALLOW_IPS"], "").split(',') {
            let ip = part.trim();
            if !ip.is_empty() {
                direct_peer_allow_ips.insert(ip.to_string());
            }
        }
        let mut dedicated_peer_ips = HashSet::new();
        for part in get_str(&["DEDICATED_PEER_IPS"], "").split(',') {
            let ip = part.trim();
            if !ip.is_empty() {
                dedicated_peer_ips.insert(ip.to_string());
            }
        }

        let gemini_primary_origin = trim_slash(&get_str(
            &["GEMINI_UPSTREAM_ORIGIN", "GEMINI_PRIMARY_ORIGIN"],
            &self.gemini_primary_origin,
        ));
        let openai_primary_origin = trim_slash(&get_str(
            &["OPENAI_UPSTREAM_ORIGIN", "OPENAI_PRIMARY_ORIGIN"],
            "https://api.openai.com",
        ));
        let fallback_origin = trim_slash(
            &toml_cfg
                .fallback
                .as_ref()
                .and_then(|f| f.origin.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| get_str(&["FALLBACK_UPSTREAM_ORIGIN"], &self.fallback_origin)),
        );
        let raw_fb_keys = get_str(&["FALLBACK_UPSTREAM_KEY"], "");
        let toml_fb_keys: Vec<String> = toml_cfg
            .fallback
            .as_ref()
            .map(|f| {
                f.keys
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let fallback_keys: Vec<String> = if !toml_fb_keys.is_empty() {
            toml_fb_keys
        } else if !raw_fb_keys.is_empty() {
            raw_fb_keys
                .replace(',', "\n")
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            self.fallback_keys.clone()
        };
        let fallback_timeout_ms = toml_cfg
            .fallback
            .as_ref()
            .and_then(|f| f.timeout_ms)
            .unwrap_or_else(|| get_usize(&["FALLBACK_TIMEOUT_MS"], self.fallback_timeout_ms as usize) as u64);
        let group_aliases = toml_cfg
            .fallback
            .as_ref()
            .map(|f| f.group_aliases.clone())
            .unwrap_or_default();

        let rules_dir = PathBuf::from(get_str(&["RULES_DIR"], "./rules"));
        let data_rules_dir = self.data_dir.join("rules");
        let mut rule_registry = load_rule_registry_multi(&[rules_dir.as_path(), data_rules_dir.as_path()]);

        let mut routes = if !toml_cfg.routes.is_empty() {
            toml_cfg.routes
        } else {
            build_default_routes(&openai_primary_origin, &gemini_primary_origin, &fallback_origin)
        };
        materialize_referenced_legacy_custom_rules(&data_rules_dir, &mut routes, &mut rule_registry);
        apply_rule_defaults_to_routes(&mut routes, &rule_registry);

        let mut allowed_origins = HashSet::new();
        let mut all_origins_for_scrub = Vec::new();
        collect_route_and_disk_pool_origins(&self.data_dir, &routes, &mut allowed_origins, &mut all_origins_for_scrub);
        for p in &toml_cfg.pools {
            for orig in [p.origin.clone(), p.effective_relay_origin()] {
                let clean = trim_slash(&orig);
                if !clean.is_empty() {
                    allowed_origins.insert(clean.clone());
                    all_origins_for_scrub.push(clean);
                }
            }
        }
        for orig in [&gemini_primary_origin, &openai_primary_origin, &fallback_origin] {
            let clean = trim_slash(orig);
            if !clean.is_empty() {
                allowed_origins.insert(clean.clone());
                all_origins_for_scrub.push(clean);
            }
        }
        for extra in get_str(&["ALLOWED_UPSTREAM_ORIGINS"], "").split(',') {
            let clean = trim_slash(extra);
            if !clean.is_empty() {
                allowed_origins.insert(clean.clone());
                all_origins_for_scrub.push(clean);
            }
        }
        let extra_scrub_kw: Vec<String> = get_str(&["SCRUB_KEYWORDS"], "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let mon_toml = toml_cfg.monitor.as_ref();
        let toml_monitor_sites = mon_toml
            .map(|m| m.sites.clone())
            .filter(|v| !v.is_empty());
        let mut dedicated_site_origin = trim_slash(
            &mon_toml
                .and_then(|m| m.dedicated_origin.clone().or_else(|| m.newapi_origin.clone()))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| get_str(&["NEWAPI_ORIGIN"], &self.dedicated_site_origin)),
        );
        let dedicated_site_ops_key = get_str(&["INTERNAL_OPS_KEY"], &self.dedicated_site_ops_key);
        let mut dedicated_site_access_token = mon_toml
            .and_then(|m| m.dedicated_access_token.clone().or_else(|| m.newapi_access_token.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| get_str(&["NEWAPI_ACCESS_TOKEN"], ""));
        let mut dedicated_site_user_id = mon_toml
            .and_then(|m| m.dedicated_user_id.clone().or_else(|| m.newapi_user_id.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| get_str(&["NEWAPI_USER_ID"], "1"));

        let mut api_site_origin = trim_slash(
            &mon_toml
                .and_then(|m| m.api_origin.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.api_site_origin.clone()),
        );
        let api_site_ops_key = self.api_site_ops_key.clone();
        let mut api_site_access_token = mon_toml
            .and_then(|m| m.api_access_token.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_default();
        let mut api_site_user_id = mon_toml
            .and_then(|m| m.api_user_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "1".into());

        let mut ops_secret = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.ops_password.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| get_str(&["OPS_PASSWORD", "OPS_DASHBOARD_TOKEN", "OPS_API_TOKEN"], &self.ops_token));
        let mut backfill_image_usage = get_bool(&["BACKFILL_IMAGE_USAGE"], self.backfill_image_usage);
        let mut require_gateway_key = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.require_gateway_key)
            .unwrap_or_else(|| get_bool(&["REQUIRE_GATEWAY_KEY"], true));
        let mut allow_trusted_peers_compat = toml_cfg
            .auth
            .as_ref()
            .and_then(|a| a.allow_trusted_peers_compat)
            .unwrap_or_else(|| get_bool(&["ALLOW_TRUSTED_PEERS_COMPAT"], true));
        let mut gateway_keys = normalize_gateway_keys(toml_cfg.gateway_keys.clone());

        *self.web_overrides_cache.write() = None;
        let web_ov = self.load_web_overrides();
        if let Some(mut ov_routes) = web_ov.routes {
            if !ov_routes.is_empty() {
                for tr in &routes {
                    if tr.internal_alias && !ov_routes.iter().any(|nr| nr.prefix == tr.prefix) {
                        ov_routes.push(tr.clone());
                    }
                }
                ov_routes.sort_by(|a, b| b.prefix.len().cmp(&a.prefix.len()));
                materialize_referenced_legacy_custom_rules(&data_rules_dir, &mut ov_routes, &mut rule_registry);
                apply_rule_defaults_to_routes(&mut ov_routes, &rule_registry);
                collect_route_and_disk_pool_origins(&self.data_dir, &ov_routes, &mut allowed_origins, &mut all_origins_for_scrub);
                routes = ov_routes;
            }
        }
        if let Some(v) = &web_ov.dedicated_site_origin {
            dedicated_site_origin = trim_slash(v);
        }
        if let Some(v) = &web_ov.dedicated_site_access_token {
            if !v.trim().is_empty() {
                dedicated_site_access_token = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.dedicated_site_user_id {
            if !v.trim().is_empty() {
                dedicated_site_user_id = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.api_site_origin {
            api_site_origin = trim_slash(v);
        }
        if let Some(v) = &web_ov.api_site_access_token {
            if !v.trim().is_empty() {
                api_site_access_token = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.api_site_user_id {
            if !v.trim().is_empty() {
                api_site_user_id = v.trim().to_string();
            }
        }
        if let Some(v) = &web_ov.ops_password {
            if !v.trim().is_empty() {
                ops_secret = v.trim().to_string();
            }
        }
        if let Some(b) = web_ov.backfill_image_usage {
            backfill_image_usage = b;
        }
        if let Some(b) = web_ov.require_gateway_key {
            require_gateway_key = b;
        }
        if let Some(b) = web_ov.allow_trusted_peers_compat {
            allow_trusted_peers_compat = b;
        }
        if let Some(ref ov_keys) = web_ov.gateway_keys {
            gateway_keys = normalize_gateway_keys(ov_keys.clone());
        }
        let mut extra_scrub_kw = extra_scrub_kw;
        for gk in &gateway_keys {
            if gk.key.len() >= 8 {
                extra_scrub_kw.push(gk.key.clone());
            }
        }
        let scrubber = UpstreamScrubber::new(&all_origins_for_scrub, &extra_scrub_kw, &self.brand_slug);
        let base_r2_acc = get_str(&["R2_ACCOUNT_ID"], &self.r2.account_id);
        let base_r2_ep = trim_slash(&get_str(
            &["R2_ENDPOINT", "S3_ENDPOINT"],
            if !self.r2.endpoint.is_empty() {
                &self.r2.endpoint
            } else if !base_r2_acc.is_empty() {
                ""
            } else {
                ""
            },
        ));
        let base_r2_ep = if base_r2_ep.is_empty() && !base_r2_acc.is_empty() {
            format!("https://{}.r2.cloudflarestorage.com", base_r2_acc)
        } else {
            base_r2_ep
        };
        let env_r2 = R2Config {
            account_id: base_r2_acc,
            endpoint: base_r2_ep,
            region: get_str(&["R2_REGION", "S3_REGION"], &self.r2.region),
            access_key_id: get_str(&["R2_ACCESS_KEY_ID", "S3_ACCESS_KEY_ID"], &self.r2.access_key_id),
            secret_access_key: get_str(&["R2_SECRET_ACCESS_KEY", "S3_SECRET_ACCESS_KEY"], &self.r2.secret_access_key),
            media_bucket: get_str(&["R2_MEDIA_BUCKET", "S3_MEDIA_BUCKET"], &self.r2.media_bucket),
            image_bucket: get_str(&["R2_IMAGE_BUCKET", "S3_IMAGE_BUCKET"], &self.r2.image_bucket),
        };
        let env_pub_img = trim_slash(&get_str(&["PUBLIC_IMAGE_ORIGIN"], &self.public_image_origin));
        let env_pub_media = trim_slash(&get_str(&["PUBLIC_MEDIA_ORIGIN"], &self.public_media_origin));
        let env_ttl_hours = get_usize(&["LOCAL_MEDIA_TTL_HOURS"], 48) as u64;
        let env_max_video_mb = get_usize(&["MAX_VIDEO_INGEST_MB"], 300).clamp(16, 1024) as u64;
        let (eff_r2, eff_pub_img, eff_pub_media, eff_ttl_hours, eff_max_video_bytes) = resolve_effective_storage(
            &env_r2,
            &env_pub_img,
            &env_pub_media,
            env_ttl_hours,
            env_max_video_mb,
            web_ov.storage.as_ref(),
        );
        let eff_guard = Arc::new(CompiledContentGuard::compile(
            web_ov.content_guard.clone().unwrap_or_default(),
        ));

        let next_gen = {
            let mut guard = self.hot.write();
            let prev_gen = guard.as_ref().map_or(1, |h| h.reload_generation);
            let gen = prev_gen + 1;
            *guard = Some(Arc::new(HotConfig {
                ops_secret,
                direct_peer_allow_ips,
                dedicated_peer_ips,
                gemini_primary_origin,
                fallback_origin,
                fallback_keys,
                fallback_timeout_ms,
                group_aliases,
                routes,
                rule_registry,
                toml_pools: toml_cfg.pools,
                allowed_upstream_origins: allowed_origins,
                scrubber,
                dedicated_site_origin,
                dedicated_site_ops_key,
                dedicated_site_access_token,
                dedicated_site_user_id,
                api_site_origin,
                api_site_ops_key,
                api_site_access_token,
                api_site_user_id,
                monitor_sites: web_ov.monitor_sites.or(toml_monitor_sites),
                backfill_image_usage,
                r2: eff_r2,
                public_image_origin: eff_pub_img,
                public_media_origin: eff_pub_media,
                local_media_ttl_hours: eff_ttl_hours,
                max_video_ingest_bytes: eff_max_video_bytes,
                content_guard: eff_guard,
                gateway_keys,
                require_gateway_key,
                allow_trusted_peers_compat,
                reload_generation: gen,
            }));
            gen
        };
        Ok(next_gen)
    }

    pub fn active_ops_secret(&self) -> String {
        if let Some(h) = self.hot.read().as_ref() {
            if !h.ops_secret.is_empty() {
                return h.ops_secret.clone();
            }
        }
        self.ops_token.clone()
    }

    pub fn active_toml_pools(&self) -> Vec<PoolConfigEntry> {
        if let Some(h) = self.hot.read().as_ref() {
            return h.toml_pools.clone();
        }
        Vec::new()
    }

    pub fn active_gateway_keys(&self) -> Vec<GatewayKeyEntry> {
        if let Some(h) = self.hot.read().as_ref() {
            return h.gateway_keys.clone();
        }
        if let Some(ov_keys) = self.load_web_overrides().gateway_keys {
            return normalize_gateway_keys(ov_keys);
        }
        Vec::new()
    }

    pub fn active_require_gateway_key(&self) -> bool {
        if let Some(h) = self.hot.read().as_ref() {
            return h.require_gateway_key;
        }
        self.load_web_overrides().require_gateway_key.unwrap_or(true)
    }

    pub fn active_allow_trusted_peers_compat(&self) -> bool {
        if let Some(h) = self.hot.read().as_ref() {
            return h.allow_trusted_peers_compat;
        }
        self.load_web_overrides().allow_trusted_peers_compat.unwrap_or(true)
    }

    pub fn find_matching_gateway_key(&self, candidate_secret: &str) -> Option<GatewayKeyEntry> {
        let cand = candidate_secret.trim();
        if cand.is_empty() {
            return None;
        }
        let keys = self.active_gateway_keys();
        let mut matched: Option<GatewayKeyEntry> = None;
        for entry in keys {
            if verify_secret_constant_time(cand, &entry.key) && matched.is_none() {
                matched = Some(entry);
            }
        }
        matched
    }

    pub fn is_explicitly_configured_peer_ip(&self, ip: IpAddr) -> bool {
        let canonical = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        let s = canonical.to_string();
        if let Some(h) = self.hot.read().as_ref() {
            return h.direct_peer_allow_ips.contains(&s) || h.dedicated_peer_ips.contains(&s);
        }
        self.direct_peer_allow_ips.contains(&s) || self.dedicated_peer_ips.contains(&s)
    }

    pub fn active_dedicated_newapi_auth(&self) -> (String, String, String) {
        if let Some(h) = self.hot.read().as_ref() {
            return (
                h.dedicated_site_origin.clone(),
                h.dedicated_site_access_token.clone(),
                h.dedicated_site_user_id.clone(),
            );
        }
        (self.dedicated_site_origin.clone(), String::new(), "1".into())
    }

    pub fn active_api_newapi_auth(&self) -> (String, String, String) {
        if let Some(h) = self.hot.read().as_ref() {
            return (
                h.api_site_origin.clone(),
                h.api_site_access_token.clone(),
                h.api_site_user_id.clone(),
            );
        }
        (self.api_site_origin.clone(), String::new(), "1".into())
    }

    pub fn active_monitor_sites(&self) -> Vec<MonitorSiteEntry> {
        if let Some(h) = self.hot.read().as_ref() {
            if let Some(sites) = &h.monitor_sites {
                return sites.clone();
            }
        }
        let (ded_orig, ded_tok, ded_uid) = self.active_dedicated_newapi_auth();
        let (_, ded_ops) = self.active_dedicated_site();
        let (api_orig, api_tok, api_uid) = self.active_api_newapi_auth();
        let (_, api_ops) = self.active_api_site();
        let mut out = Vec::new();
        if !ded_orig.trim().is_empty() {
            out.push(MonitorSiteEntry {
                id: "dedicated".into(),
                name: "默认主站".into(),
                provider: "new-api".into(),
                origin: ded_orig,
                user_id: if ded_uid.trim().is_empty() { "1".into() } else { ded_uid },
                access_token: ded_tok,
                ops_key: ded_ops,
                enabled: true,
                enabled_groups: Vec::new(),
                hidden_groups: Vec::new(),
            });
        }
        if !api_orig.trim().is_empty() {
            out.push(MonitorSiteEntry {
                id: "api".into(),
                name: "扩展站点".into(),
                provider: "new-api".into(),
                origin: api_orig,
                user_id: if api_uid.trim().is_empty() { "1".into() } else { api_uid },
                access_token: api_tok,
                ops_key: api_ops,
                enabled: true,
                enabled_groups: Vec::new(),
                hidden_groups: Vec::new(),
            });
        }
        out
    }

    pub fn resolve_route_rule(&self, rc: &RouteConfig) -> RuleDef {
        let raw_rule = rc.rule.trim();
        let mapped_rule = match raw_rule {
            "openai-strict" => "openai-image",
            "seedream" => "openai-json-url",
            "grok" => "openai-json-single",
            other => other,
        };
        let rule_id = if !mapped_rule.is_empty() {
            mapped_rule
        } else {
            match rc.kind {
                RouteKind::GeminiDual => "gemini-dual",
                RouteKind::OpenAi => {
                    if !rc.oss_origin.trim().is_empty() {
                        "openai-json-url"
                    } else if rc.inject_ratio_prompt {
                        "openai-codex"
                    } else if rc.keep_ext_fields {
                        "openai-ext"
                    } else {
                        "openai-image"
                    }
                }
            }
        };
        if let Some(h) = self.hot.read().as_ref() {
            if let Some(found) = h.rule_registry.get(rule_id) {
                return found.clone();
            }
        }
        let data_rules_dir = self.data_dir.join("rules");
        let loaded = load_rule_registry_multi(&[Path::new("./rules"), data_rules_dir.as_path()]);
        loaded
            .get(rule_id)
            .cloned()
            .or_else(|| legacy_custom_rule_template(rule_id))
            .unwrap_or_else(|| RuleDef {
                id: rule_id.to_string(),
                name: rule_id.to_string(),
                description: String::new(),
                protocol: "openai".into(),
                builtin: false,
                compat: Default::default(),
                image_async: Default::default(),
                video_async: Default::default(),
                failover: Default::default(),
            })
    }

    pub fn resolve_group_alias(&self, site: &str, group_name: &str) -> Option<String> {
        let pol = make_policy_group_key(site, group_name);
        if let Some(h) = self.hot.read().as_ref() {
            if let Some(v) = h.group_aliases.get(&pol).or_else(|| h.group_aliases.get(group_name.trim())) {
                if !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    }

    pub fn reverse_resolve_group_alias(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if let Some(h) = self.hot.read().as_ref() {
            for (canon, alias) in &h.group_aliases {
                if alias.eq_ignore_ascii_case(trimmed) {
                    return canon.clone();
                }
            }
        }
        trimmed.to_string()
    }

    pub fn active_routes(&self) -> Vec<RouteConfig> {
        if let Some(h) = self.hot.read().as_ref() {
            return h.routes.clone();
        }
        self.routes.clone()
    }

    pub fn active_gemini_primary_origin(&self) -> String {
        if let Some(h) = self.hot.read().as_ref() {
            return h.gemini_primary_origin.clone();
        }
        self.gemini_primary_origin.clone()
    }

    pub fn active_fallback_origin(&self) -> String {
        if let Some(h) = self.hot.read().as_ref() {
            return h.fallback_origin.clone();
        }
        self.fallback_origin.clone()
    }

    pub fn active_fallback_key_count(&self) -> usize {
        if let Some(h) = self.hot.read().as_ref() {
            return h.fallback_keys.len();
        }
        self.fallback_keys.len()
    }

    pub fn active_fallback_timeout_ms(&self) -> u64 {
        if let Some(h) = self.hot.read().as_ref() {
            return h.fallback_timeout_ms;
        }
        self.fallback_timeout_ms
    }

    pub fn active_dedicated_site(&self) -> (String, String) {
        if let Some(h) = self.hot.read().as_ref() {
            return (h.dedicated_site_origin.clone(), h.dedicated_site_ops_key.clone());
        }
        (self.dedicated_site_origin.clone(), self.dedicated_site_ops_key.clone())
    }

    pub fn active_api_site(&self) -> (String, String) {
        if let Some(h) = self.hot.read().as_ref() {
            return (h.api_site_origin.clone(), h.api_site_ops_key.clone());
        }
        (self.api_site_origin.clone(), self.api_site_ops_key.clone())
    }

    pub fn active_backfill_image_usage(&self) -> bool {
        if let Some(h) = self.hot.read().as_ref() {
            return h.backfill_image_usage;
        }
        self.backfill_image_usage
    }

    pub fn reload_generation(&self) -> u64 {
        self.hot.read().as_ref().map_or(1, |h| h.reload_generation)
    }

    pub fn is_allowed_upstream_origin(&self, origin: &str) -> bool {
        if let Some(h) = self.hot.read().as_ref() {
            return h.allowed_upstream_origins.contains(origin);
        }
        self.allowed_upstream_origins.contains(origin)
    }

    pub fn has_trusted_origin_prefix(&self, url: &str) -> bool {
        if let Some(h) = self.hot.read().as_ref() {
            return h
                .allowed_upstream_origins
                .iter()
                .any(|orig| !orig.is_empty() && url.starts_with(orig));
        }
        self.allowed_upstream_origins
            .iter()
            .any(|orig| !orig.is_empty() && url.starts_with(orig))
    }

    pub fn scrub_text(&self, input: &str, dynamic_origin: Option<&str>) -> String {
        if let Some(h) = self.hot.read().as_ref() {
            return h.scrubber.scrub(input, dynamic_origin);
        }
        self.scrubber.scrub(input, dynamic_origin)
    }

    pub fn header_site(&self) -> String {
        format!("x-{}-site", self.brand_slug.trim().to_ascii_lowercase())
    }

    pub fn header_fb_group(&self) -> String {
        format!("x-{}-fb-group", self.brand_slug.trim().to_ascii_lowercase())
    }

    pub fn header_group(&self) -> String {
        format!("x-{}-group", self.brand_slug.trim().to_ascii_lowercase())
    }

    pub fn header_ops_key(&self) -> String {
        format!("x-{}-ops-key", self.brand_slug.trim().to_ascii_lowercase())
    }

    pub fn part_token_prefix(&self) -> String {
        format!("__{}_part__:", self.brand_slug.trim().to_ascii_lowercase())
    }

    pub fn b64_token_prefix(&self) -> String {
        format!("__{}_b64__:", self.brand_slug.trim().to_ascii_lowercase())
    }

    pub fn pick_fallback_key(&self, exclude: Option<&str>) -> Option<String> {
        let hot_guard = self.hot.read();
        let keys = match hot_guard.as_ref() {
            Some(h) => &h.fallback_keys,
            None => &self.fallback_keys,
        };
        if keys.is_empty() {
            return None;
        }
        let len = keys.len();
        let start = self.fallback_key_cursor.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let candidate = &keys[(start + offset) % len];
            if exclude.map_or(true, |ex| ex != candidate) {
                return Some(candidate.clone());
            }
        }
        Some(keys[start].clone())
    }

    pub fn is_allowed_direct_peer_ip(&self, ip: IpAddr) -> bool {
        let canonical = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        if canonical.is_loopback() {
            return true;
        }
        if let IpAddr::V4(v4) = canonical {
            let oct = v4.octets();
            if oct[0] == 10
                || (oct[0] == 172 && (16..=31).contains(&oct[1]))
                || (oct[0] == 192 && oct[1] == 168)
                || (oct[0] == 100 && (64..=127).contains(&oct[1]))
            {
                return true;
            }
        }
        let s = canonical.to_string();
        if let Some(h) = self.hot.read().as_ref() {
            return h.direct_peer_allow_ips.contains(&s) || h.dedicated_peer_ips.contains(&s);
        }
        self.direct_peer_allow_ips.contains(&s) || self.dedicated_peer_ips.contains(&s)
    }

    pub fn classify_peer_site(&self, ip: IpAddr) -> &'static str {
        let canonical = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        if canonical.is_loopback() {
            return "dedicated";
        }
        if let IpAddr::V4(v4) = canonical {
            let oct = v4.octets();
            if oct[0] == 10 || (oct[0] == 172 && (16..=31).contains(&oct[1])) || (oct[0] == 192 && oct[1] == 168) {
                return "dedicated";
            }
        }
        let s = canonical.to_string();
        if let Some(h) = self.hot.read().as_ref() {
            if h.dedicated_peer_ips.contains(&s) {
                return "dedicated";
            }
            return "api";
        }
        if self.dedicated_peer_ips.contains(&s) {
            return "dedicated";
        }
        "api"
    }

    pub fn load_web_overrides(&self) -> WebSettingsOverride {
        if let Some(cached) = self.web_overrides_cache.read().as_ref() {
            return cached.clone();
        }
        let p = self.data_dir.join("ops-web-overrides.json");
        let loaded: WebSettingsOverride = fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        *self.web_overrides_cache.write() = Some(loaded.clone());
        loaded
    }

    pub fn save_web_overrides(&self, ov: &WebSettingsOverride) -> Result<()> {
        *self.web_overrides_cache.write() = Some(ov.clone());
        let s = serde_json::to_string_pretty(ov)?;
        let seq = self.persist_seq.fetch_add(1, Ordering::Relaxed);
        let path = self.data_dir.join("ops-web-overrides.json");
        let tmp = self.data_dir.join(format!("ops-web-overrides.json.tmp.{}", seq));
        fs::write(&tmp, s)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn local_media_ttl_hours(&self) -> u64 {
        if let Some(h) = self.hot.read().as_ref() {
            return h.local_media_ttl_hours;
        }
        env_usize(&["LOCAL_MEDIA_TTL_HOURS"], 48) as u64
    }

    pub fn max_video_ingest_bytes(&self) -> u64 {
        if let Some(h) = self.hot.read().as_ref() {
            return h.max_video_ingest_bytes;
        }
        let mb = env_usize(&["MAX_VIDEO_INGEST_MB"], 300).clamp(16, 1024) as u64;
        mb * 1024 * 1024
    }

    pub fn active_r2(&self) -> R2Config {
        if let Some(h) = self.hot.read().as_ref() {
            return h.r2.clone();
        }
        self.r2.clone()
    }

    pub fn active_public_image_origin(&self) -> String {
        if let Some(h) = self.hot.read().as_ref() {
            return h.public_image_origin.clone();
        }
        self.public_image_origin.clone()
    }

    pub fn active_public_media_origin(&self) -> String {
        if let Some(h) = self.hot.read().as_ref() {
            return h.public_media_origin.clone();
        }
        self.public_media_origin.clone()
    }

    pub fn active_content_guard(&self) -> Arc<CompiledContentGuard> {
        if let Some(h) = self.hot.read().as_ref() {
            return h.content_guard.clone();
        }
        Arc::new(CompiledContentGuard::compile(ContentGuardConfig::default()))
    }

    pub fn active_max_image_batch_n(&self) -> usize {
        let raw = self.controls.read().max_image_batch_n;
        if raw == 0 {
            DEFAULT_MAX_IMAGE_BATCH_N
        } else {
            raw.clamp(1, 20)
        }
    }

    pub fn active_upstream_timeout_sec(&self) -> u64 {
        let raw = self.controls.read().upstream_timeout_sec;
        if raw == 0 {
            (self.active_fallback_timeout_ms() / 1000).clamp(30, 1800)
        } else {
            raw.clamp(30, 1800)
        }
    }

    pub fn active_upstream_timeout_ms(&self) -> u64 {
        self.active_upstream_timeout_sec().saturating_mul(1000)
    }

    pub fn active_hop_timeout_sec(&self) -> u64 {
        let raw = self.controls.read().hop_timeout_sec;
        if raw == 0 {
            0
        } else {
            raw.clamp(15, 1800)
        }
    }

    pub fn active_hop_timeout_ms(&self) -> Option<u64> {
        let sec = self.active_hop_timeout_sec();
        if sec == 0 {
            None
        } else {
            Some(sec.saturating_mul(1000))
        }
    }

    pub fn effective_route_upstream_timeout_sec(&self, rc: &RouteConfig) -> u64 {
        match rc.timeout_sec.filter(|&s| s > 0) {
            Some(s) => s.clamp(30, 1800),
            None => self.active_upstream_timeout_sec(),
        }
    }

    pub fn effective_route_upstream_timeout_ms(&self, rc: &RouteConfig) -> u64 {
        self.effective_route_upstream_timeout_sec(rc).saturating_mul(1000)
    }

    pub fn effective_route_hop_timeout_ms(&self, rc: &RouteConfig) -> Option<u64> {
        let hop_ms = self.active_hop_timeout_ms()?;
        // If a route explicitly requests a larger per-route budget than the global default (e.g. long video tasks),
        // do not artificially cut off its hops at a shorter global hop timeout.
        if let Some(route_sec) = rc.timeout_sec.filter(|&s| s > 0) {
            let clamped = route_sec.clamp(30, 1800);
            if clamped > self.active_upstream_timeout_sec() {
                return None;
            }
        }
        Some(hop_ms)
    }

    pub fn active_image_batch_fanout(&self) -> bool {
        self.controls.read().image_batch_fanout
    }

    pub fn is_trusted_cdn_host(&self, raw_host: &str) -> bool {
        let h = raw_host.trim().trim_matches('.').to_ascii_lowercase();
        if h.is_empty() {
            return false;
        }
        let guard = self.controls.read();
        for dom in &guard.trusted_cdn_domains {
            let d = dom.trim().trim_matches('.').to_ascii_lowercase();
            if d.is_empty() {
                continue;
            }
            if h == d || (h.len() > d.len() && h.ends_with(&format!(".{}", d))) {
                return true;
            }
        }
        false
    }

    pub fn list_available_rule_defs(&self) -> Vec<RuleDef> {
        let map = if let Some(h) = self.hot.read().as_ref() {
            h.rule_registry.clone()
        } else {
            let data_rules_dir = self.data_dir.join("rules");
            load_rule_registry_multi(&[Path::new("./rules"), data_rules_dir.as_path()])
        };
        let mut out: Vec<RuleDef> = map
            .into_values()
            .map(|mut r| {
                if r.name.trim().is_empty() {
                    r.name = r.id.clone();
                }
                r
            })
            .collect();
        let order_rank = |id: &str| -> usize {
            match id {
                "openai-image" => 0,
                "gemini-dual" => 1,
                "video-standard" => 2,
                "gemini-video" => 3,
                "openai-standard" => 4,
                "gemini-standard" => 5,
                _ => 20,
            }
        };
        out.sort_by(|a, b| order_rank(&a.id).cmp(&order_rank(&b.id)).then_with(|| a.id.cmp(&b.id)));
        out
    }

    pub fn list_available_rules(&self) -> Vec<(String, String, String, String)> {
        self.list_available_rule_defs()
            .into_iter()
            .map(|r| (r.id, r.name, r.description, r.protocol))
            .collect()
    }

    pub fn upsert_custom_rule(&self, mut rule: RuleDef) -> Result<RuleDef> {
        let id = rule.id.trim().to_string();
        if !is_valid_rule_id(&id) {
            return Err(anyhow!("规则 ID 仅允许字母、数字、连字符与下划线（长度 1-48，不可由符号开头）"));
        }
        if is_builtin_rule_id(&id) {
            return Err(anyhow!("内置预设规则 `{}` 不可直接覆盖，请修改规则 ID 另存为新规则", id));
        }
        rule.id = id.clone();
        if rule.name.trim().is_empty() {
            rule.name = id.clone();
        }
        let proto = rule.protocol.trim().to_ascii_lowercase();
        rule.protocol = match proto.as_str() {
            "gemini_dual" | "gemini" | "gemini-dual" => "gemini_dual".into(),
            "gemini_standard" | "gemini-standard" => "gemini_standard".into(),
            "openai_standard" | "openai-standard" => "openai_standard".into(),
            "openai_video" | "openai-video" | "video" => "openai_video".into(),
            "gemini_video" | "gemini-video" => "gemini_video".into(),
            _ => "openai".into(),
        };
        rule.builtin = false;

        let dir = self.data_dir.join("rules");
        fs::create_dir_all(&dir)?;
        let raw_toml = toml::to_string_pretty(&rule).context("序列化 TOML 规则失败")?;
        let seq = self.persist_seq.fetch_add(1, Ordering::Relaxed);
        let final_p = dir.join(format!("{}.toml", id));
        let tmp_p = dir.join(format!(".{}.toml.tmp.{}", id, seq));
        fs::write(&tmp_p, raw_toml)?;
        fs::rename(&tmp_p, &final_p)?;

        self.refresh_rule_registry_live();
        Ok(rule)
    }

    pub fn delete_custom_rule(&self, rule_id: &str) -> Result<()> {
        let id = rule_id.trim();
        if !is_valid_rule_id(id) {
            return Err(anyhow!("规则 ID 无效"));
        }
        if is_builtin_rule_id(id) {
            return Err(anyhow!("内置预设规则 `{}` 不可删除", id));
        }
        if self.active_routes().iter().any(|r| !r.internal_alias && r.rule.trim() == id) {
            return Err(anyhow!("规则 `{}` 当前正被渠道引用，请先切换对应渠道的规则后再删除", id));
        }
        let p = self.data_dir.join("rules").join(format!("{}.toml", id));
        if p.exists() {
            fs::remove_file(&p)?;
        }
        self.refresh_rule_registry_live();
        Ok(())
    }

    fn refresh_rule_registry_live(&self) {
        let rules_dir = PathBuf::from(env_str(&["RULES_DIR"], "./rules"));
        let data_rules_dir = self.data_dir.join("rules");
        let next_reg = load_rule_registry_multi(&[rules_dir.as_path(), data_rules_dir.as_path()]);
        let mut guard = self.hot.write();
        if let Some(cur) = guard.as_ref().cloned() {
            let mut next_routes = cur.routes.clone();
            apply_rule_defaults_to_routes(&mut next_routes, &next_reg);
            let next_hot = HotConfig {
                ops_secret: cur.ops_secret.clone(),
                direct_peer_allow_ips: cur.direct_peer_allow_ips.clone(),
                dedicated_peer_ips: cur.dedicated_peer_ips.clone(),
                gemini_primary_origin: cur.gemini_primary_origin.clone(),
                fallback_origin: cur.fallback_origin.clone(),
                fallback_keys: cur.fallback_keys.clone(),
                fallback_timeout_ms: cur.fallback_timeout_ms,
                group_aliases: cur.group_aliases.clone(),
                routes: next_routes,
                rule_registry: next_reg,
                toml_pools: cur.toml_pools.clone(),
                allowed_upstream_origins: cur.allowed_upstream_origins.clone(),
                scrubber: UpstreamScrubber::new(
                    &cur.allowed_upstream_origins.iter().cloned().collect::<Vec<_>>(),
                    &self.scrubber.extra_keywords,
                    &self.brand_slug,
                ),
                dedicated_site_origin: cur.dedicated_site_origin.clone(),
                dedicated_site_ops_key: cur.dedicated_site_ops_key.clone(),
                dedicated_site_access_token: cur.dedicated_site_access_token.clone(),
                dedicated_site_user_id: cur.dedicated_site_user_id.clone(),
                api_site_origin: cur.api_site_origin.clone(),
                api_site_ops_key: cur.api_site_ops_key.clone(),
                api_site_access_token: cur.api_site_access_token.clone(),
                api_site_user_id: cur.api_site_user_id.clone(),
                monitor_sites: cur.monitor_sites.clone(),
                backfill_image_usage: cur.backfill_image_usage,
                r2: cur.r2.clone(),
                public_image_origin: cur.public_image_origin.clone(),
                public_media_origin: cur.public_media_origin.clone(),
                local_media_ttl_hours: cur.local_media_ttl_hours,
                max_video_ingest_bytes: cur.max_video_ingest_bytes,
                content_guard: cur.content_guard.clone(),
                gateway_keys: cur.gateway_keys.clone(),
                require_gateway_key: cur.require_gateway_key,
                allow_trusted_peers_compat: cur.allow_trusted_peers_compat,
                reload_generation: cur.reload_generation + 1,
            };
            *guard = Some(Arc::new(next_hot));
        }
    }

    pub fn apply_web_overrides_live(&self, ov: &WebSettingsOverride) {
        let mut guard = self.hot.write();
        let data_rules_dir = self.data_dir.join("rules");
        let cur = guard.as_ref().cloned().unwrap_or_else(|| {
            Arc::new(HotConfig {
                ops_secret: self.ops_token.clone(),
                direct_peer_allow_ips: self.direct_peer_allow_ips.clone(),
                dedicated_peer_ips: self.dedicated_peer_ips.clone(),
                gemini_primary_origin: self.gemini_primary_origin.clone(),
                fallback_origin: self.fallback_origin.clone(),
                fallback_keys: self.fallback_keys.clone(),
                fallback_timeout_ms: self.fallback_timeout_ms,
                group_aliases: BTreeMap::new(),
                routes: self.routes.clone(),
                rule_registry: load_rule_registry_multi(&[Path::new("./rules"), data_rules_dir.as_path()]),
                toml_pools: Vec::new(),
                allowed_upstream_origins: self.allowed_upstream_origins.clone(),
                scrubber: UpstreamScrubber::new(&[], &self.scrubber.extra_keywords, &self.brand_slug),
                dedicated_site_origin: self.dedicated_site_origin.clone(),
                dedicated_site_ops_key: self.dedicated_site_ops_key.clone(),
                dedicated_site_access_token: String::new(),
                dedicated_site_user_id: "1".into(),
                api_site_origin: self.api_site_origin.clone(),
                api_site_ops_key: self.api_site_ops_key.clone(),
                api_site_access_token: String::new(),
                api_site_user_id: "1".into(),
                monitor_sites: None,
                backfill_image_usage: self.backfill_image_usage,
                r2: self.r2.clone(),
                public_image_origin: self.public_image_origin.clone(),
                public_media_origin: self.public_media_origin.clone(),
                local_media_ttl_hours: env_usize(&["LOCAL_MEDIA_TTL_HOURS"], 48) as u64,
                max_video_ingest_bytes: (env_usize(&["MAX_VIDEO_INGEST_MB"], 300).clamp(16, 1024) as u64) * 1024 * 1024,
                content_guard: Arc::new(CompiledContentGuard::compile(ContentGuardConfig::default())),
                gateway_keys: Vec::new(),
                require_gateway_key: true,
                allow_trusted_peers_compat: true,
                reload_generation: 1,
            })
        });

        let mut next_reg = cur.rule_registry.clone();
        let mut next_routes = ov.routes.clone().unwrap_or_else(|| cur.routes.clone());
        materialize_referenced_legacy_custom_rules(&data_rules_dir, &mut next_routes, &mut next_reg);
        apply_rule_defaults_to_routes(&mut next_routes, &next_reg);

        let next_gateway_keys = match ov.gateway_keys.as_ref() {
            Some(list) => normalize_gateway_keys(list.clone()),
            None => cur.gateway_keys.clone(),
        };
        let mut scrub_kw = self.scrubber.extra_keywords.clone();
        for gk in &next_gateway_keys {
            if gk.key.len() >= 8 {
                scrub_kw.push(gk.key.clone());
            }
        }
        let mut allowed = cur.allowed_upstream_origins.clone();
        let mut scrub_list: Vec<String> = allowed.iter().cloned().collect();
        collect_route_and_disk_pool_origins(&self.data_dir, &next_routes, &mut allowed, &mut scrub_list);
        let next_scrubber = UpstreamScrubber::new(&scrub_list, &scrub_kw, &self.brand_slug);
        let base_ttl = env_usize(&["LOCAL_MEDIA_TTL_HOURS"], 48) as u64;
        let base_max_mb = env_usize(&["MAX_VIDEO_INGEST_MB"], 300).clamp(16, 1024) as u64;
        let (eff_r2, eff_pub_img, eff_pub_media, eff_ttl_hours, eff_max_video_bytes) = resolve_effective_storage(
            &self.r2,
            &self.public_image_origin,
            &self.public_media_origin,
            base_ttl,
            base_max_mb,
            ov.storage.as_ref(),
        );
        let eff_guard = match ov.content_guard.as_ref() {
            Some(g) => Arc::new(CompiledContentGuard::compile(g.clone())),
            None => cur.content_guard.clone(),
        };

        let next_hot = HotConfig {
            ops_secret: ov
                .ops_password
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cur.ops_secret.clone()),
            direct_peer_allow_ips: cur.direct_peer_allow_ips.clone(),
            dedicated_peer_ips: cur.dedicated_peer_ips.clone(),
            gemini_primary_origin: cur.gemini_primary_origin.clone(),
            fallback_origin: cur.fallback_origin.clone(),
            fallback_keys: cur.fallback_keys.clone(),
            fallback_timeout_ms: cur.fallback_timeout_ms,
            group_aliases: cur.group_aliases.clone(),
            routes: next_routes,
            rule_registry: next_reg,
            toml_pools: cur.toml_pools.clone(),
            allowed_upstream_origins: allowed,
            scrubber: next_scrubber,
            dedicated_site_origin: ov
                .dedicated_site_origin
                .as_ref()
                .map(|s| trim_slash(s))
                .unwrap_or_else(|| cur.dedicated_site_origin.clone()),
            dedicated_site_ops_key: cur.dedicated_site_ops_key.clone(),
            dedicated_site_access_token: ov
                .dedicated_site_access_token
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cur.dedicated_site_access_token.clone()),
            dedicated_site_user_id: ov
                .dedicated_site_user_id
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cur.dedicated_site_user_id.clone()),
            api_site_origin: ov
                .api_site_origin
                .as_ref()
                .map(|s| trim_slash(s))
                .unwrap_or_else(|| cur.api_site_origin.clone()),
            api_site_ops_key: cur.api_site_ops_key.clone(),
            api_site_access_token: ov
                .api_site_access_token
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cur.api_site_access_token.clone()),
            api_site_user_id: ov
                .api_site_user_id
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cur.api_site_user_id.clone()),
            monitor_sites: ov.monitor_sites.clone().or_else(|| cur.monitor_sites.clone()),
            backfill_image_usage: ov.backfill_image_usage.unwrap_or(cur.backfill_image_usage),
            r2: eff_r2,
            public_image_origin: eff_pub_img,
            public_media_origin: eff_pub_media,
            local_media_ttl_hours: eff_ttl_hours,
            max_video_ingest_bytes: eff_max_video_bytes,
            content_guard: eff_guard,
            gateway_keys: next_gateway_keys,
            require_gateway_key: ov.require_gateway_key.unwrap_or(cur.require_gateway_key),
            allow_trusted_peers_compat: ov
                .allow_trusted_peers_compat
                .unwrap_or(cur.allow_trusted_peers_compat),
            reload_generation: cur.reload_generation + 1,
        };
        *guard = Some(Arc::new(next_hot));
    }

    pub fn persist_controls(&self) {
        let snap = self.controls.read().clone();
        let Ok(json_str) = serde_json::to_string_pretty(&snap) else {
            return;
        };
        let seq = self.persist_seq.fetch_add(1, Ordering::Relaxed);
        let p1 = self.data_dir.join("ops-monitor-config.json");
        let tmp = self.data_dir.join(format!("ops-monitor-config.json.tmp.{}", seq));
        if fs::write(&tmp, &json_str).is_ok() {
            let _ = fs::rename(&tmp, &p1);
        }
    }
}

pub fn apply_controls_patch(ctrl: &mut RuntimeControls, patch: &serde_json::Value) {
    if let Some(v) = patch.get("fallbackEnabled").and_then(|v| v.as_bool()) {
        ctrl.fallback_enabled = v;
    }
    if let Some(obj) = patch.get("fallbackGroups").and_then(|v| v.as_object()) {
        for (k, val) in obj {
            if let Some(b) = val.as_bool() {
                ctrl.fallback_groups.insert(k.clone(), b);
            }
        }
    }
    if let Some(obj) = patch.get("fallbackModels").and_then(|v| v.as_object()) {
        for (k, val) in obj {
            if let Some(b) = val.as_bool() {
                ctrl.fallback_models.insert(k.clone(), b);
            }
        }
    }
    if let Some(outer) = patch.get("groupModels").and_then(|v| v.as_object()) {
        for (grp_k, inner_val) in outer {
            let clean_grp = grp_k.trim();
            if clean_grp.is_empty() {
                continue;
            }
            if let Some(inner_obj) = inner_val.as_object() {
                let entry = ctrl.group_models.entry(clean_grp.to_string()).or_default();
                for (mk, mval) in inner_obj {
                    let norm_m = normalize_policy_model_key(mk);
                    if !norm_m.is_empty() {
                        if let Some(b) = mval.as_bool() {
                            entry.insert(norm_m, b);
                        }
                    }
                }
            }
        }
    }
    if let Some(v) = patch.get("guestModeEnabled").and_then(|v| v.as_bool()) {
        ctrl.guest_mode_enabled = v;
    }
    if let Some(arr) = patch.get("guestHiddenSites").and_then(|v| v.as_array()) {
        let mut next: Vec<String> = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                let clean = s.trim().to_ascii_lowercase();
                if !clean.is_empty() && clean != "all" && !next.iter().any(|x| x == &clean) {
                    next.push(clean);
                }
            }
        }
        ctrl.guest_hidden_sites = next;
    }
    if let Some(v) = patch.get("videoRehostEnabled").and_then(|v| v.as_bool()) {
        ctrl.video_rehost_enabled = v;
    }
    if let Some(obj) = patch.get("preferSelfPoolSites").and_then(|v| v.as_object()) {
        for (k, val) in obj {
            let clean_site = k.trim().to_ascii_lowercase();
            if !clean_site.is_empty() {
                if let Some(b) = val.as_bool() {
                    ctrl.prefer_self_pool_sites.insert(clean_site, b);
                }
            }
        }
    }
    if let Some(obj) = patch.get("sizeDetectGroups").and_then(|v| v.as_object()) {
        for (k, val) in obj {
            if let Some(b) = val.as_bool() {
                ctrl.size_detect_groups.insert(k.clone(), b);
                if !b {
                    ctrl.size_intercept_groups.insert(k.clone(), false);
                }
            }
        }
    }
    if let Some(obj) = patch.get("sizeInterceptGroups").and_then(|v| v.as_object()) {
        for (k, val) in obj {
            if let Some(b) = val.as_bool() {
                ctrl.size_intercept_groups.insert(k.clone(), b);
                if b {
                    ctrl.size_detect_groups.insert(k.clone(), true);
                    ctrl.size_detect_enabled = true;
                }
            }
        }
    }
    if let Some(obj) = patch.get("sizeInterceptModels").and_then(|v| v.as_object()) {
        for (k, val) in obj {
            if let Some(b) = val.as_bool() {
                ctrl.size_intercept_models.insert(k.clone(), b);
            }
        }
    }
    if let Some(n) = patch.get("fallbackConcurrencyLimit").and_then(|v| v.as_i64()) {
        ctrl.fallback_concurrency_limit = if n <= 0 { 0 } else { (n as usize).clamp(1, 500) };
    }
    if let Some(n) = patch
        .get("maxImageBatchN")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
    {
        ctrl.max_image_batch_n = (n.max(1) as usize).clamp(1, 20);
    }
    if let Some(n) = patch
        .get("upstreamTimeoutSec")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
    {
        ctrl.upstream_timeout_sec = (n.max(30) as u64).clamp(30, 1800);
    }
    if let Some(n) = patch
        .get("hopTimeoutSec")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
    {
        ctrl.hop_timeout_sec = if n <= 0 { 0 } else { (n as u64).clamp(15, 1800) };
    }
    if let Some(v) = patch.get("imageBatchFanout").and_then(|v| v.as_bool()) {
        ctrl.image_batch_fanout = v;
    }
    if let Some(v) = patch.get("sizeDetectEnabled").and_then(|v| v.as_bool()) {
        ctrl.size_detect_enabled = v;
    }
    if let Some(v) = patch.get("sizeInterceptEnabled").and_then(|v| v.as_bool()) {
        ctrl.size_intercept_enabled = v;
        if v {
            ctrl.size_detect_enabled = true;
        }
    }
    if let Some(arr) = patch.get("healthExcludeCodes").and_then(|v| v.as_array()) {
        let raw: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()).or_else(|| v.as_u64().map(|n| n.to_string())))
            .collect();
        ctrl.health_exclude_codes = normalize_health_exclude_codes(&raw);
    }
    if let Some(v) = patch.get("alertsEnabled").and_then(|v| v.as_bool()) {
        ctrl.alerts_enabled = v;
        if v {
            ctrl.alerts_muted_until_ms = 0;
        }
    }
    if let Some(v) = patch.get("alertsMutedUntilMs").and_then(|v| v.as_i64()) {
        ctrl.alerts_muted_until_ms = v;
    }
    if let Some(ap) = patch.get("alertPolicy").and_then(|v| v.as_object()) {
        let p = &mut ctrl.alert_policy;
        let read_u64 = |k: &str| -> Option<u64> {
            ap.get(k).and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_i64().filter(|&n| n >= 0).map(|n| n as u64))
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
        };
        let read_f64 = |k: &str| -> Option<f64> {
            ap.get(k).and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            })
        };
        if let Some(b) = ap.get("notifyUpstreamFault").and_then(|v| v.as_bool()) {
            p.notify_upstream_fault = b;
        }
        if let Some(b) = ap.get("notifyGroupHealth").and_then(|v| v.as_bool()) {
            p.notify_group_health = b;
        }
        if let Some(b) = ap.get("notifyPoolHealth").and_then(|v| v.as_bool()) {
            p.notify_pool_health = b;
        }
        if let Some(b) = ap.get("notifyLowBalance").and_then(|v| v.as_bool()) {
            p.notify_low_balance = b;
        }
        if let Some(b) = ap.get("notifyRecovery").and_then(|v| v.as_bool()) {
            p.notify_recovery = b;
        }
        if let Some(n) = read_u64("faultHitThreshold") {
            p.fault_hit_threshold = (n as u32).clamp(1, 50);
        }
        if let Some(n) = read_u64("faultCooldownMin") {
            p.fault_cooldown_min = (n as u32).clamp(5, 1440);
        }
        if let Some(n) = read_u64("groupMinSamples") {
            p.group_min_samples = n.clamp(1, 1000);
        }
        if let Some(f) = read_f64("groupFailRatePct") {
            if f.is_finite() {
                p.group_fail_rate_pct = f.clamp(10.0, 99.0);
            }
        }
        if let Some(n) = read_u64("groupConsecutiveChecks") {
            p.group_consecutive_checks = (n as u32).clamp(1, 10);
        }
        if let Some(n) = read_u64("groupCooldownMin") {
            p.group_cooldown_min = (n as u32).clamp(5, 1440);
        }
        if let Some(n) = read_u64("poolFailStreak") {
            p.pool_fail_streak = (n as u32).clamp(1, 10);
        }
        if let Some(n) = read_u64("poolCooldownMin") {
            p.pool_cooldown_min = (n as u32).clamp(5, 1440);
        }
        if let Some(n) = read_u64("lowBalanceCooldownMin") {
            p.low_balance_cooldown_min = (n as u32).clamp(15, 4320);
        }
        ctrl.alert_policy = ctrl.alert_policy.normalized();
    }
    if let Some(raw_cdns) = patch.get("trustedCdnDomains") {
        let mut parsed_domains: Vec<String> = Vec::new();
        if let Some(arr) = raw_cdns.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if let Some(d) = normalize_trusted_cdn_domain(s) {
                        if !parsed_domains.contains(&d) {
                            parsed_domains.push(d);
                        }
                    }
                }
            }
            ctrl.trusted_cdn_domains = parsed_domains;
        } else if let Some(csv) = raw_cdns.as_str() {
            for part in csv.split([',', '\n', ';']) {
                if let Some(d) = normalize_trusted_cdn_domain(part) {
                    if !parsed_domains.contains(&d) {
                        parsed_domains.push(d);
                    }
                }
            }
            ctrl.trusted_cdn_domains = parsed_domains;
        }
    }
}

pub fn normalize_trusted_cdn_domain(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(after) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        s = after.to_string();
    }
    if let Some((host_part, _)) = s.split_once('/') {
        s = host_part.to_string();
    }
    if let Some((host_only, _)) = s.split_once(':') {
        s = host_only.to_string();
    }
    while let Some(stripped) = s.strip_prefix("*.").or_else(|| s.strip_prefix('.')) {
        s = stripped.to_string();
    }
    let clean = s.trim_matches('.').to_string();
    if clean.len() < 3
        || !clean.contains('.')
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return None;
    }
    Some(clean)
}

pub fn verify_secret_constant_time(provided: &str, expected: &str) -> bool {
    if provided.is_empty() || expected.is_empty() {
        return false;
    }
    let ha = Sha256::digest(provided.as_bytes());
    let hb = Sha256::digest(expected.as_bytes());
    ha.ct_eq(&hb).into()
}

pub fn is_private_or_local_host(hostname: &str) -> bool {
    let h = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
    {
        return true;
    }
    if h.contains(':') {
        return true;
    }
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit())) {
        if let (Ok(a), Ok(b), Ok(c)) = (parts[0].parse::<u16>(), parts[1].parse::<u16>(), parts[2].parse::<u16>()) {
            if a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 168 || (b == 0 && c == 0)))
                || (a == 100 && (64..=127).contains(&b))
            {
                return true;
            }
        }
    }
    false
}

pub fn default_fallback_group_defs() -> Vec<FallbackGroupDef> {
    Vec::new()
}

fn default_fallback_models() -> BTreeMap<String, bool> {
    BTreeMap::new()
}

pub fn parse_env_kv_model_map(raw: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in raw.split([',', ';', '\n']) {
        if let Some((k, v)) = pair.split_once('=').or_else(|| pair.split_once(':')) {
            let kt = k.trim().to_ascii_lowercase();
            let vt = v.trim().to_string();
            if !kt.is_empty() && !vt.is_empty() {
                out.insert(kt, vt);
            }
        }
    }
    out
}

pub fn default_gemini_primary_model_map() -> HashMap<String, String> {
    HashMap::new()
}

pub fn default_oai_primary_model_map() -> HashMap<String, String> {
    HashMap::new()
}

pub fn default_self_pool_model_map() -> HashMap<String, String> {
    HashMap::new()
}

pub fn build_default_routes(
    openai_primary: &str,
    gemini_primary: &str,
    fallback_origin: &str,
) -> Vec<RouteConfig> {
    let oai_orig = if openai_primary.trim().is_empty() {
        "https://api.openai.com"
    } else {
        openai_primary.trim()
    };
    let gem_orig = if gemini_primary.trim().is_empty() {
        "https://generativelanguage.googleapis.com"
    } else {
        gemini_primary.trim()
    };
    let fb_orig = fallback_origin.trim();

    let mut gem_upstreams = vec![RouteUpstreamEntry {
        id: "u_1".into(),
        priority: 1,
        weight: 1,
        origin: gem_orig.into(),
        self_pool_semantics: false,
        enabled: true,
        ..Default::default()
    }];
    if !fb_orig.is_empty() {
        gem_upstreams.push(RouteUpstreamEntry {
            id: "u_2".into(),
            priority: 2,
            weight: 1,
            origin: fb_orig.into(),
            self_pool_semantics: true,
            enabled: true,
            ..Default::default()
        });
    }

    vec![
        RouteConfig {
            id: "openai_main".into(),
            label: "OpenAI 官方标准渠道".into(),
            prefix: "/openai".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-image".into(),
            model_map: BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: oai_orig.into(),
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: String::new(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "oai".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: true,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: false,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: default_circuit_breaker_threshold(),
            circuit_breaker_cooldown_sec: default_circuit_breaker_cooldown_sec(),
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "openai_main".into(),
            family: "gpt_image".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "gemini_main".into(),
            label: "Gemini 原生双协议渠道".into(),
            prefix: "/gemini".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
            model_map: BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: gem_upstreams,
            fallback_group: String::new(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "gem".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: false,
            enable_fallback: !fb_orig.is_empty(),
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: default_circuit_breaker_threshold(),
            circuit_breaker_cooldown_sec: default_circuit_breaker_cooldown_sec(),
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "gemini_main".into(),
            family: "banana".into(),
            in_draw_group: false,
            internal_alias: false,
        },
    ]
}

pub fn materialize_referenced_legacy_custom_rules(
    data_rules_dir: &Path,
    routes: &mut [RouteConfig],
    registry: &mut HashMap<String, RuleDef>,
) {
    for rc in routes.iter_mut() {
        match rc.rule.trim() {
            "openai-strict" => rc.rule = "openai-image".to_string(),
            "seedream" => rc.rule = "openai-json-url".to_string(),
            "grok" => rc.rule = "openai-json-single".to_string(),
            _ => {}
        }
        let rid = rc.rule.trim().to_string();
        if rid.is_empty() || registry.contains_key(&rid) {
            continue;
        }
        if let Some(tpl) = legacy_custom_rule_template(&rid) {
            let dst = data_rules_dir.join(format!("{}.toml", rid));
            if !dst.exists() {
                if fs::create_dir_all(data_rules_dir).is_ok() {
                    if let Ok(raw) = toml::to_string_pretty(&tpl) {
                        let _ = fs::write(&dst, raw);
                    }
                }
            }
            registry.insert(rid, tpl);
        }
    }
}

pub fn apply_rule_defaults_to_routes(routes: &mut [RouteConfig], registry: &HashMap<String, RuleDef>) {
    for rc in routes.iter_mut() {
        if rc.id.trim().is_empty() {
            rc.id = rc.prefix.trim_start_matches('/').replace('/', "_");
        }
        if rc.label.trim().is_empty() {
            rc.label = rc.id.clone();
        }
        match rc.rule.trim() {
            "openai-strict" => rc.rule = "openai-image".to_string(),
            "seedream" => rc.rule = "openai-json-url".to_string(),
            "grok" => rc.rule = "openai-json-single".to_string(),
            _ => {}
        }
        let rule_key = rc.rule.trim();
        if !rule_key.is_empty() {
            let resolved_opt = registry
                .get(rule_key)
                .cloned()
                .or_else(|| legacy_custom_rule_template(rule_key));
            if let Some(rule) = resolved_opt {
                rc.kind = match rule.protocol.trim().to_ascii_lowercase().as_str() {
                    "gemini_dual" | "gemini" | "gemini_standard" | "gemini-standard" => RouteKind::GeminiDual,
                    _ => RouteKind::OpenAi,
                };
                if rule.compat.gemini_extended_config {
                    rc.is_self_pool = true;
                }
                if rule.compat.size_mode.eq_ignore_ascii_case("prompt_inject") {
                    rc.inject_ratio_prompt = true;
                }
                if rule.compat.size_mode.eq_ignore_ascii_case("passthrough") && matches!(rc.kind, RouteKind::OpenAi) {
                    rc.keep_ext_fields = true;
                }
                match rule.compat.delivery_mode.to_ascii_lowercase().as_str() {
                    "protocol_adaptive" => {
                        rc.dual_protocol = true;
                        rc.allow_text_modality_url = true;
                    }
                    "base64" => rc.force_base64 = true,
                    "passthrough" => rc.keep_external_url = true,
                    "r2_url" => rc.force_url = true,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_constant_time_secret_and_ssrf_guard() {
        assert!(verify_secret_constant_time("my-secret-123", "my-secret-123"));
        assert!(!verify_secret_constant_time("my-secret-123", "my-secret-124"));
        assert!(!verify_secret_constant_time("", "my-secret-123"));

        assert!(is_private_or_local_host("localhost"));
        assert!(is_private_or_local_host("127.0.0.1"));
        assert!(is_private_or_local_host("169.254.169.254"));
        assert!(is_private_or_local_host("10.0.0.8"));
        assert!(is_private_or_local_host("172.18.0.1"));
        assert!(is_private_or_local_host("192.168.1.1"));
        assert!(!is_private_or_local_host("api.example.com"));
    }

    #[test]
    fn test_dynamic_scrubber_strips_configured_upstreams() {
        let scrubber = UpstreamScrubber::new(
            &["https://vendor-alpha.example.org".into()],
            &["secretvendor".into()],
            "aigate",
        );
        let raw = "Error calling https://vendor-alpha.example.org/v1/images (node secretvendor-01)";
        let cleaned = scrubber.scrub(raw, Some("https://dyn-node.example.net"));
        assert!(!cleaned.contains("vendor-alpha.example.org"));
        assert!(!cleaned.contains("secretvendor"));
        assert!(cleaned.contains("[url]"));
        assert!(cleaned.contains("aigate"));
    }

    #[test]
    fn test_example_toml_and_rule_templates_deserialize_cleanly() {
        for cfg_file in ["config.example.toml", "config.example.zh-CN.toml"] {
            let cfg_raw = std::fs::read_to_string(cfg_file).expect(cfg_file);
            let parsed: TomlFileConfig = toml::from_str(&cfg_raw).expect(cfg_file);
            let mon = parsed.monitor.expect("monitor section");
            assert_eq!(mon.sites.len(), 1);
            assert_eq!(mon.sites[0].user_id, "1");
            assert!(!parsed.routes.is_empty());
            assert!(!parsed.pools.is_empty());
        }

        for rule_file in [
            "examples/rules/rule.example.toml",
            "examples/rules/rule.example.zh-CN.toml",
            "examples/rules/json-url-object-array.toml",
            "examples/rules/json-url-single-and-multi.toml",
            "examples/rules/openai-extended-passthrough.toml",
            "examples/rules/prompt-ratio-inject.toml",
            "examples/rules/video-async-adapter.toml",
            "examples/rules/gemini-extended-pool.toml",
        ] {
            let rule_raw = std::fs::read_to_string(rule_file).expect(rule_file);
            let rule_def: crate::rules::RuleDef = toml::from_str(&rule_raw).expect(rule_file);
            assert!(!rule_def.name.is_empty());
            assert!(!rule_def.description.is_empty());
        }
    }

    #[test]
    fn test_detect_upstream_ops_fault_classifies_billing_group_and_overload() {
        let f_quota = detect_upstream_ops_fault(
            403,
            r#"{"error":{"message":"Not enough quota, remaining $0.93 for pre-consume"}}"#,
        )
        .expect("must catch quota exhaustion");
        assert_eq!(f_quota.code, "upstream_quota_exhausted");

        let f_zh_quota = detect_upstream_ops_fault(403, "用户余额不足，请及时充值").expect("zh quota");
        assert_eq!(f_zh_quota.code, "upstream_quota_exhausted");

        let f_grp = detect_upstream_ops_fault(
            403,
            r#"{"error":{"code":"GROUP_DELETED","message":"当前所属分组已删除"}}"#,
        )
        .expect("must catch group deleted");
        assert_eq!(f_grp.code, "upstream_auth_or_group");

        let f_chan = detect_upstream_ops_fault(503, "当前分组无可用渠道或 system memory overloaded")
            .expect("must catch no channel / host overload");
        assert_eq!(f_chan.code, "upstream_channel_unavailable");

        // Must NEVER mask 451 safety blocks or normal 400 parameter errors
        assert!(detect_upstream_ops_fault(451, "Not enough quota").is_none());
        assert!(detect_upstream_ops_fault(400, "Unsupported image_size '4096x4096'").is_none());
        assert!(detect_upstream_ops_fault(400, "invalid base64 image data").is_none());
        assert!(detect_upstream_ops_fault(500, "").is_none());
    }

    #[test]
    fn test_alert_policy_patch_clamps_bounds() {
        let mut ctrl = RuntimeControls::default();
        assert_eq!(ctrl.alert_policy.fault_hit_threshold, 3);
        assert_eq!(ctrl.alert_policy.fault_cooldown_min, 60);
        assert_eq!(ctrl.alert_policy.group_cooldown_min, 30);
        assert!(!ctrl.alert_policy.notify_recovery);

        apply_controls_patch(
            &mut ctrl,
            &serde_json::json!({
                "alertPolicy": {
                    "notifyUpstreamFault": false,
                    "notifyRecovery": true,
                    "faultHitThreshold": 999,
                    "faultCooldownMin": 1,
                    "groupMinSamples": 0,
                    "groupFailRatePct": 120.0,
                    "groupConsecutiveChecks": 0,
                    "groupCooldownMin": 45,
                    "poolFailStreak": 4,
                    "poolCooldownMin": 90,
                    "lowBalanceCooldownMin": 120
                }
            }),
        );
        assert!(!ctrl.alert_policy.notify_upstream_fault);
        assert!(ctrl.alert_policy.notify_recovery);
        assert_eq!(ctrl.alert_policy.fault_hit_threshold, 50);
        assert_eq!(ctrl.alert_policy.fault_cooldown_min, 5);
        assert_eq!(ctrl.alert_policy.group_min_samples, 1);
        assert!((ctrl.alert_policy.group_fail_rate_pct - 99.0).abs() < 0.01);
        assert_eq!(ctrl.alert_policy.group_consecutive_checks, 1);
        assert_eq!(ctrl.alert_policy.group_cooldown_min, 45);
        assert_eq!(ctrl.alert_policy.pool_fail_streak, 4);
        assert_eq!(ctrl.alert_policy.pool_cooldown_min, 90);
        assert_eq!(ctrl.alert_policy.low_balance_cooldown_min, 120);
    }

    #[test]
    fn test_plugins_single_source_and_marketplace_sha256_parity() {
        use sha2::{Digest, Sha256};

        let pairs = [
            (
                "plugins/new-api/aigate-async-image.js",
                "plugins/marketplace/plugins/tasks/aigate-async-image/1.0.2/plugin.js",
            ),
            (
                "plugins/new-api/aigate-async-video.js",
                "plugins/marketplace/plugins/tasks/aigate-async-video/1.0.1/plugin.js",
            ),
            (
                "plugins/new-api/aigate-dual-protocol.js",
                "plugins/marketplace/plugins/tasks/aigate-dual-protocol/1.0.1/plugin.js",
            ),
        ];
        for (src, dst) in pairs {
            let a = std::fs::read_to_string(src).expect(src);
            let b = std::fs::read_to_string(dst).expect(dst);
            assert_eq!(a, b, "Plugin drift between {} and {}", src, dst);
            assert!(
                !a.to_ascii_lowercase().contains("image-alias"),
                "Plugin {} must not hardcode custom model aliases",
                src
            );
        }

        let idx_raw = std::fs::read_to_string("plugins/marketplace/index.json").expect("index.json");
        assert!(!idx_raw.to_ascii_lowercase().contains("image-alias"));
        let idx_val: serde_json::Value = serde_json::from_str(&idx_raw).expect("valid index.json");

        fn verify_hashes(v: &serde_json::Value) {
            match v {
                serde_json::Value::Object(map) => {
                    if let (Some(p), Some(expected)) = (
                        map.get("path").and_then(|x| x.as_str()),
                        map.get("sha256").and_then(|x| x.as_str()),
                    ) {
                        let full = format!("plugins/marketplace/{}", p);
                        let bytes = std::fs::read(&full).expect(&full);
                        let actual = hex::encode(Sha256::digest(&bytes));
                        assert_eq!(actual, expected, "SHA-256 mismatch for {}", full);
                    }
                    for val in map.values() {
                        verify_hashes(val);
                    }
                }
                serde_json::Value::Array(arr) => {
                    for item in arr {
                        verify_hashes(item);
                    }
                }
                _ => {}
            }
        }
        verify_hashes(&idx_val);
    }
}
