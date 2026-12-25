use crate::config::{is_private_or_local_host, AppConfig};
use crate::ops::feishu::{format_cst_time, now_unix_ms};
use crate::ops::OpsState;
use anyhow::{anyhow, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

fn default_pool_site() -> String {
    "shared".to_string()
}

fn default_pool_provider() -> String {
    "standard-json".to_string()
}

fn default_pool_priority() -> i32 {
    100
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PoolDisplaySegment {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub tone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PoolDisplayProgress {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub total: f64,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub segments: Vec<PoolDisplaySegment>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PoolDisplayMetric {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub sub: String,
    #[serde(default)]
    pub tone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PoolDisplayRow {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub left_sub: String,
    #[serde(default)]
    pub right: String,
    #[serde(default)]
    pub tone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PoolDisplaySpec {
    #[serde(default)]
    pub badge: String,
    #[serde(default)]
    pub badge_tone: String,
    #[serde(default)]
    pub progress: Option<PoolDisplayProgress>,
    #[serde(default)]
    pub metrics: Vec<PoolDisplayMetric>,
    #[serde(default)]
    pub rows: Vec<PoolDisplayRow>,
    #[serde(default)]
    pub footer_left: String,
    #[serde(default)]
    pub footer_right: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomSegmentRule {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub tone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomMetricRule {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub sub_path: String,
    #[serde(default)]
    pub sub_text: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub scale: Option<f64>,
    #[serde(default)]
    pub decimals: Option<u8>,
    #[serde(default)]
    pub tone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PoolCustomMapping {
    #[serde(default)]
    pub auth_header: String,
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
    #[serde(default)]
    pub healthy_path: String,
    #[serde(default)]
    pub available_slots_path: String,
    #[serde(default)]
    pub badge_path: String,
    #[serde(default)]
    pub badge_text: String,
    #[serde(default)]
    pub progress_label: String,
    #[serde(default)]
    pub progress_total_path: String,
    #[serde(default)]
    pub progress_segments: Vec<CustomSegmentRule>,
    #[serde(default)]
    pub metrics: Vec<CustomMetricRule>,
    #[serde(default)]
    pub rows_path: String,
    #[serde(default)]
    pub row_title_path: String,
    #[serde(default)]
    pub row_right_path: String,
    #[serde(default)]
    pub footer_left: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolConfigEntry {
    pub id: String,
    pub name: String,
    #[serde(default = "default_pool_site")]
    pub site: String,
    #[serde(default = "default_pool_provider")]
    pub provider: String,
    pub origin: String,
    #[serde(default, alias = "relay_origin")]
    pub relay_origin: String,
    #[serde(default, alias = "relay_key")]
    pub relay_key: String,
    #[serde(default, alias = "origin_display")]
    pub origin_display: String,
    #[serde(default, alias = "auth_key")]
    pub auth_key: String,
    #[serde(default, alias = "api_user_id")]
    pub api_user_id: String,
    #[serde(default = "default_pool_priority")]
    pub priority: i32,
    #[serde(default, alias = "maxInflight")]
    pub max_inflight: usize,
    #[serde(default, alias = "allowed_models")]
    pub allowed_models: Vec<String>,
    #[serde(default, alias = "model_map")]
    pub model_map: HashMap<String, String>,
    #[serde(default, alias = "custom_mapping")]
    pub custom_mapping: Option<PoolCustomMapping>,
    #[serde(default, alias = "low_balance_usd")]
    pub low_balance_usd: f64,
    #[serde(default = "bool_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
}

impl PoolConfigEntry {
    pub fn effective_relay_origin(&self) -> String {
        let ro = self.relay_origin.trim().trim_end_matches('/');
        if !ro.is_empty() {
            return ro.to_string();
        }
        let orig = self.origin.trim().trim_end_matches('/');
        if matches!(
            self.provider.as_str(),
            "standard-json" | "relay-only" | "custom-json" | "new-api" | "sub2api"
        ) {
            if let Ok(u) = Url::parse(orig) {
                if !u.path().is_empty() && u.path() != "/" {
                    if let Some(h) = u.host_str() {
                        return match u.port() {
                            Some(p) => format!("{}://{}:{}", u.scheme(), h, p),
                            None => format!("{}://{}", u.scheme(), h),
                        };
                    }
                }
            }
        }
        orig.to_string()
    }

    pub fn effective_relay_key(&self) -> String {
        let rk = self.relay_key.trim();
        if !rk.is_empty() {
            rk.to_string()
        } else if self.provider == "new-api" && !self.api_user_id.trim().is_empty() {
            String::new()
        } else {
            self.auth_key.trim().to_string()
        }
    }

    pub fn is_relay_only(&self) -> bool {
        self.provider == "relay-only"
    }

    pub fn is_relay_upstream(&self) -> bool {
        matches!(self.provider.as_str(), "relay-only" | "new-api" | "sub2api")
    }

    /// True for commercial New-API / Sub2API upstream relays that speak standard
    /// Gemini/OpenAI wire semantics rather than local self-pool (`as2api`) extensions.
    pub fn is_commercial_api_relay(&self) -> bool {
        matches!(self.provider.as_str(), "new-api" | "sub2api")
    }

    pub fn has_explicit_model_allowlist(&self) -> bool {
        self.allowed_models.iter().any(|p| {
            let t = p.trim();
            !t.is_empty() && t != "*"
        })
    }

    pub fn resolve_mapped_model(&self, model_name: &str) -> Option<String> {
        let raw = model_name.trim();
        if raw.is_empty() || self.model_map.is_empty() {
            return None;
        }
        for (k, v) in &self.model_map {
            if k.trim().eq_ignore_ascii_case(raw) && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
        None
    }

    /// Returns true if this backup pool permits routing `model_name`.
    /// An empty `allowed_models` list means all models supported by upstream `/v1/models` are allowed.
    pub fn allows_model(&self, model_name: &str, cfg: &AppConfig, is_gemini_dual: bool) -> bool {
        if self.allowed_models.is_empty() {
            return true;
        }
        let raw = model_name.trim().to_ascii_lowercase();
        if raw.is_empty() {
            return true;
        }
        let mut candidates = vec![
            raw.clone(),
            crate::config::normalize_policy_model_key(model_name).to_ascii_lowercase(),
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
        for pat_raw in &self.allowed_models {
            let pat = pat_raw.trim().to_ascii_lowercase();
            if pat.is_empty() {
                continue;
            }
            if pat == "*" {
                return true;
            }
            if let Some(prefix) = pat.strip_suffix('*') {
                if candidates.iter().any(|c| c.starts_with(prefix)) {
                    return true;
                }
            } else if candidates.iter().any(|c| c == &pat) {
                return true;
            }
        }
        false
    }
}

fn bool_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolAccountsStat {
    pub total: u64,
    pub active: u64,
    pub limited: u64,
    pub abnormal: u64,
    pub disabled: u64,
    pub remaining_quota: u64,
    pub unlimited_count: u64,
    pub unknown_count: u64,
    pub last_checked_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolConcurrencyStat {
    pub inflight: u64,
    pub slot_limit: u64,
    pub available_slots: u64,
    pub local_inflight: u64,
    pub local_slot_limit: u64,
    pub account_inflight: u64,
    pub account_slot_limit: u64,
    pub account_concurrency: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolTraffic24hStat {
    pub total: u64,
    pub success: u64,
    pub failed: u64,
    pub rejected: u64,
    pub valid_success_pct: f64,
    pub avg_duration_sec: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubPoolStat {
    pub pool_id: String,
    pub total: u64,
    pub active: u64,
    pub limited: u64,
    pub abnormal: u64,
    pub disabled: u64,
    pub remaining_quota: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolBalanceStat {
    pub supported: bool,
    pub unlimited: bool,
    pub remaining_usd: f64,
    pub used_usd: f64,
    pub total_usd: f64,
    #[serde(default)]
    pub today_used_usd: f64,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub token_name: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub low_alert: bool,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolSnapshot {
    pub id: String,
    pub name: String,
    pub site: String,
    pub provider: String,
    pub origin_display: String,
    pub enabled: bool,
    pub builtin: bool,
    pub has_auth_key: bool,
    #[serde(default)]
    pub has_relay_key: bool,
    #[serde(default)]
    pub api_user_id: String,
    #[serde(default = "default_pool_priority")]
    pub priority: i32,
    #[serde(default)]
    pub max_inflight: usize,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub model_map: HashMap<String, String>,
    #[serde(default)]
    pub low_balance_usd: f64,
    pub connected: bool,
    #[serde(default)]
    pub probe_ms: u64,
    pub last_sync_cst: String,
    #[serde(skip)]
    pub last_sync_ms: i64,
    pub last_error: String,
    pub accounts: PoolAccountsStat,
    pub concurrency: PoolConcurrencyStat,
    pub traffic24h: PoolTraffic24hStat,
    pub sub_pools: Vec<SubPoolStat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<PoolDisplaySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<PoolBalanceStat>,
}

impl PoolSnapshot {
    pub fn empty_from_cfg(cfg: &PoolConfigEntry) -> Self {
        Self {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            site: cfg.site.clone(),
            provider: cfg.provider.clone(),
            origin_display: mask_origin_display(&cfg.origin, &cfg.origin_display),
            enabled: cfg.enabled,
            builtin: cfg.builtin,
            has_auth_key: !cfg.auth_key.is_empty(),
            has_relay_key: !cfg.relay_key.is_empty(),
            api_user_id: cfg.api_user_id.clone(),
            priority: cfg.priority,
            max_inflight: cfg.max_inflight,
            allowed_models: cfg.allowed_models.clone(),
            model_map: cfg.model_map.clone(),
            low_balance_usd: cfg.low_balance_usd,
            connected: false,
            probe_ms: 0,
            last_sync_cst: String::new(),
            last_sync_ms: 0,
            last_error: String::new(),
            accounts: PoolAccountsStat::default(),
            concurrency: PoolConcurrencyStat {
                account_concurrency: 1,
                ..Default::default()
            },
            traffic24h: PoolTraffic24hStat {
                valid_success_pct: 100.0,
                ..Default::default()
            },
            sub_pools: Vec::new(),
            display: None,
            balance: None,
        }
    }
}

pub fn mask_origin_display(origin: &str, explicit_display: &str) -> String {
    let exp = explicit_display.trim();
    if !exp.is_empty() && !exp.starts_with("http://") && !exp.starts_with("https://") {
        return exp.to_string();
    }
    if let Ok(u) = Url::parse(origin) {
        if let Some(h) = u.host_str() {
            if h == "127.0.0.1" || h == "localhost" {
                return format!("本地节点 :{}", u.port().unwrap_or(80));
            }
            let parts: Vec<&str> = h.split('.').collect();
            if parts.len() == 4 && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
                return format!("节点 {}.* :{}", parts[0], u.port().unwrap_or(80));
            }
            return h.to_string();
        }
    }
    "自定义节点".to_string()
}

pub fn validate_pool_origin_url(raw: &str) -> Result<String> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return Err(anyhow!("号池接口地址不能为空"));
    }
    let u = Url::parse(s).map_err(|_| anyhow!("号池接口地址格式无效，需以 http:// 或 https:// 开头"))?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err(anyhow!("仅支持 http 或 https 协议"));
    }
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "169.254.169.254" || host == "metadata.google.internal" {
        return Err(anyhow!("禁止访问云元数据地址"));
    }
    let _ = is_private_or_local_host(&host);
    Ok(s.to_string())
}

pub fn load_initial_pools(cfg: &AppConfig) -> Vec<PoolConfigEntry> {
    let toml_pools = cfg.active_toml_pools();
    let mut disk_pools: Vec<PoolConfigEntry> = Vec::new();
    for candidate in [
        cfg.data_dir.join("ops-pools-config.json"),
        cfg.data_dir.join("ops-pools-config-v44.json"),
    ] {
        if candidate.exists() {
            if let Ok(raw) = fs::read_to_string(&candidate) {
                if let Ok(parsed) = serde_json::from_str::<Vec<PoolConfigEntry>>(&raw) {
                    if !parsed.is_empty() {
                        disk_pools = parsed;
                        break;
                    }
                }
            }
        }
    }
    if !disk_pools.is_empty() {
        for tp in toml_pools {
            if !disk_pools.iter().any(|dp| dp.id == tp.id) {
                disk_pools.push(tp);
            }
        }
        return disk_pools;
    }
    toml_pools
}

pub fn save_pools_to_disk(cfg: &AppConfig, pools: &[PoolConfigEntry]) {
    if let Ok(s) = serde_json::to_string_pretty(pools) {
        let path = cfg.data_dir.join("ops-pools-config.json");
        let tmp = cfg.data_dir.join("ops-pools-config.json.tmp");
        if fs::write(&tmp, s).is_ok() {
            let _ = fs::rename(&tmp, &path);
            let ov = cfg.load_web_overrides();
            cfg.apply_web_overrides_live(&ov);
        }
    }
}

pub async fn poll_single_pool(http: &Client, entry: &PoolConfigEntry, prev: Option<&PoolSnapshot>) -> PoolSnapshot {
    if !entry.enabled {
        let mut s = PoolSnapshot::empty_from_cfg(entry);
        s.enabled = false;
        return s;
    }

    if entry.is_relay_upstream() {
        if let Some(p) = prev {
            let now_ms = now_unix_ms();
            let min_gap = if p.connected { 60_000 } else { 30_000 };
            if p.last_sync_ms > 0 && now_ms.saturating_sub(p.last_sync_ms) < min_gap {
                let mut cached = p.clone();
                cached.name = entry.name.clone();
                cached.site = entry.site.clone();
                cached.priority = entry.priority;
                cached.max_inflight = entry.max_inflight;
                cached.has_auth_key = !entry.auth_key.is_empty();
                cached.has_relay_key = !entry.relay_key.is_empty();
                cached.api_user_id = entry.api_user_id.clone();
                cached.allowed_models = entry.allowed_models.clone();
                cached.model_map = entry.model_map.clone();
                cached.low_balance_usd = entry.low_balance_usd;
                if let Some(ref mut bal) = cached.balance {
                    bal.low_alert = bal.supported
                        && !bal.unlimited
                        && entry.low_balance_usd > 0.0
                        && bal.remaining_usd < entry.low_balance_usd;
                }
                cached.enabled = true;
                return cached;
            }
        }
    }

    let poll_t0 = std::time::Instant::now();
    let res = if entry.provider == "new-api" {
        poll_newapi_upstream(http, entry).await
    } else if entry.provider == "sub2api" {
        poll_sub2api_upstream(http, entry).await
    } else if entry.provider == "relay-only" {
        poll_relay_only_pool(http, entry).await
    } else {
        poll_unified_pool(http, entry, prev).await
    };
    let elapsed_ms = poll_t0.elapsed().as_millis().min(u64::MAX as u128) as u64;

    let is_bal_prov = matches!(entry.provider.as_str(), "new-api" | "sub2api");
    match res {
        Ok(mut snap) => {
            if snap.probe_ms == 0 {
                snap.probe_ms = elapsed_ms.max(1);
            }
            snap.low_balance_usd = if is_bal_prov { entry.low_balance_usd } else { 0.0 };
            if !is_bal_prov {
                snap.balance = None;
            }
            snap
        }
        Err(err) => {
            let mut base = prev.cloned().unwrap_or_else(|| PoolSnapshot::empty_from_cfg(entry));
            base.name = entry.name.clone();
            base.site = entry.site.clone();
            base.provider = entry.provider.clone();
            base.origin_display = mask_origin_display(&entry.origin, &entry.origin_display);
            base.enabled = true;
            base.has_auth_key = !entry.auth_key.is_empty();
            base.priority = entry.priority;
            base.max_inflight = entry.max_inflight;
            base.allowed_models = entry.allowed_models.clone();
            base.model_map = entry.model_map.clone();
            base.low_balance_usd = if is_bal_prov { entry.low_balance_usd } else { 0.0 };
            if !is_bal_prov {
                base.balance = None;
            }
            base.connected = false;
            base.probe_ms = elapsed_ms;
            base.last_sync_ms = now_unix_ms();
            base.last_error = err.to_string();
            base
        }
    }
}

fn has_active_custom_mapping(cm: Option<&PoolCustomMapping>) -> bool {
    let Some(m) = cm else { return false };
    !m.metrics.is_empty() || !m.progress_segments.is_empty() || !m.rows_path.trim().is_empty()
}

async fn poll_unified_pool(http: &Client, entry: &PoolConfigEntry, prev: Option<&PoolSnapshot>) -> Result<PoolSnapshot> {
    if has_active_custom_mapping(entry.custom_mapping.as_ref()) || entry.provider == "custom-json" {
        return poll_custom_json_pool(http, entry).await;
    }
    if entry.provider == "gpt2api-go" {
        return poll_gpt2api_pool(http, entry, prev).await;
    }
    if entry.provider == "standard-json" {
        return poll_standard_json_pool(http, entry).await;
    }
    // Unified "pool" auto-detect: try direct JSON (aigate-pool-v2 / v1) first, fall back to panel runtime-status
    match poll_standard_json_pool(http, entry).await {
        Ok(snap) if snap.display.is_some() || snap.accounts.total > 0 || snap.concurrency.slot_limit > 0 => Ok(snap),
        first_res => match poll_gpt2api_pool(http, entry, prev).await {
            Ok(panel_snap) => Ok(panel_snap),
            Err(panel_err) => match first_res {
                Ok(snap) => Ok(snap),
                Err(std_err) => Err(anyhow!("自动探测失败 (直连 JSON: {}; 管理面板: {})", std_err, panel_err)),
            },
        },
    }
}

pub async fn preview_pool_probe(http: &Client, entry: &PoolConfigEntry) -> Value {
    let mut raw_sample = Value::Null;
    if !entry.is_relay_upstream() {
        let mut req = http.get(&entry.origin).timeout(Duration::from_secs(10));
        if !entry.auth_key.is_empty() {
            if let Some(cm) = entry.custom_mapping.as_ref() {
                let hdr = cm.auth_header.trim();
                if hdr.is_empty() || hdr.eq_ignore_ascii_case("authorization") {
                    req = req.bearer_auth(&entry.auth_key);
                } else {
                    req = req.header(hdr, &entry.auth_key);
                }
                for (hk, hv) in &cm.extra_headers {
                    if !hk.trim().is_empty() {
                        req = req.header(hk.trim(), hv.trim());
                    }
                }
            } else {
                req = req.bearer_auth(&entry.auth_key).header("X-Admin-Key", &entry.auth_key);
            }
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    raw_sample = v;
                }
            }
        }
    }
    let snap = poll_single_pool(http, entry, None).await;
    let raw_preview = if raw_sample.is_null() {
        String::new()
    } else {
        let pretty = serde_json::to_string_pretty(&raw_sample).unwrap_or_default();
        if pretty.len() > 1800 {
            format!("{}...", pretty.chars().take(1800).collect::<String>())
        } else {
            pretty
        }
    };
    json!({
        "ok": snap.connected,
        "error": snap.last_error,
        "snapshot": snap,
        "rawPreview": raw_preview,
    })
}

pub(crate) fn parse_newapi_billing_balance_json(v: &Value, low_balance_usd: f64) -> Option<PoolBalanceStat> {
    let rem_opt = v
        .get("available_balance")
        .and_then(value_as_f64)
        .or_else(|| v.pointer("/account/remaining").and_then(value_as_f64))
        .or_else(|| v.pointer("/data/available_balance").and_then(value_as_f64))
        .or_else(|| v.pointer("/data/account/remaining").and_then(value_as_f64));
    let remaining_usd = round_usd(rem_opt?.max(0.0));
    let used_usd = round_usd(
        v.pointer("/account/used")
            .and_then(value_as_f64)
            .or_else(|| v.pointer("/key/used").and_then(value_as_f64))
            .or_else(|| v.pointer("/data/account/used").and_then(value_as_f64))
            .unwrap_or(0.0)
            .max(0.0),
    );
    let total_usd = round_usd((remaining_usd + used_usd).max(remaining_usd));
    let unit = v
        .get("currency")
        .and_then(|x| x.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("USD")
        .to_string();
    let low_alert = low_balance_usd > 0.0 && remaining_usd < low_balance_usd;
    Some(PoolBalanceStat {
        supported: true,
        unlimited: false,
        remaining_usd,
        used_usd,
        total_usd,
        today_used_usd: 0.0,
        unit,
        source: "new-api-billing-balance".into(),
        token_name: String::new(),
        expires_at: 0,
        low_alert,
        error: String::new(),
    })
}

fn round_usd(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 100.0).round() / 100.0
}

fn make_relay_snapshot(
    entry: &PoolConfigEntry,
    base_origin: &str,
    has_key: bool,
    probe_ms: u64,
    balance: Option<PoolBalanceStat>,
) -> PoolSnapshot {
    let now_ms = now_unix_ms();
    PoolSnapshot {
        id: entry.id.clone(),
        name: entry.name.clone(),
        site: entry.site.clone(),
        provider: entry.provider.clone(),
        origin_display: mask_origin_display(base_origin, &entry.origin_display),
        enabled: true,
        builtin: entry.builtin,
        has_auth_key: has_key,
        has_relay_key: !entry.relay_key.is_empty(),
        api_user_id: entry.api_user_id.clone(),
        priority: entry.priority,
        max_inflight: entry.max_inflight,
        allowed_models: entry.allowed_models.clone(),
        model_map: entry.model_map.clone(),
        low_balance_usd: entry.low_balance_usd,
        connected: true,
        probe_ms: probe_ms.max(1),
        last_sync_cst: format_cst_time(now_ms),
        last_sync_ms: now_ms,
        last_error: String::new(),
        accounts: PoolAccountsStat::default(),
        concurrency: PoolConcurrencyStat {
            account_concurrency: 1,
            ..Default::default()
        },
        traffic24h: PoolTraffic24hStat {
            valid_success_pct: 100.0,
            ..Default::default()
        },
        sub_pools: Vec::new(),
        display: None,
        balance,
    }
}

async fn poll_relay_only_pool(http: &Client, entry: &PoolConfigEntry) -> Result<PoolSnapshot> {
    let t0 = std::time::Instant::now();
    let base = entry.effective_relay_origin();
    let probe_url = format!("{}/v1/models", base.trim_end_matches('/'));
    let mut req = http.get(&probe_url).timeout(Duration::from_secs(12));
    let key = entry.effective_relay_key();
    if !key.is_empty() {
        req = req.bearer_auth(&key);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {}", resp.status()));
    }
    Ok(make_relay_snapshot(
        entry,
        &base,
        !key.is_empty(),
        t0.elapsed().as_millis() as u64,
        None,
    ))
}

fn parse_newapi_user_self_json(v: &Value, low_threshold: f64) -> Option<PoolBalanceStat> {
    if v.get("success").and_then(|x| x.as_bool()) == Some(false) {
        return None;
    }
    let root = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    if root.get("quota").is_none() && root.get("used_quota").is_none() {
        return None;
    }
    let raw_quota = root.get("quota").and_then(value_as_f64).unwrap_or(0.0).max(0.0);
    let raw_used = root.get("used_quota").and_then(value_as_f64).unwrap_or(0.0).max(0.0);
    let explicit_qpu = root
        .get("quota_per_unit")
        .or_else(|| root.get("quota_unit"))
        .and_then(value_as_f64)
        .filter(|x| *x > 0.0);
    let divisor = if let Some(d) = explicit_qpu {
        d
    } else if raw_quota.fract() != 0.0 || raw_used.fract() != 0.0 {
        1.0
    } else {
        500_000.0
    };
    let remaining_usd = round_usd(raw_quota / divisor);
    let used_usd = round_usd(raw_used / divisor);
    let total_usd = round_usd((remaining_usd + used_usd).max(remaining_usd));
    let token_name = root
        .get("username")
        .or_else(|| root.get("display_name"))
        .or_else(|| root.get("group"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let low_alert = low_threshold > 0.0 && remaining_usd < low_threshold;
    Some(PoolBalanceStat {
        supported: true,
        unlimited: false,
        remaining_usd,
        used_usd,
        total_usd,
        today_used_usd: 0.0,
        unit: "USD".into(),
        source: "new-api-user-self".into(),
        token_name,
        expires_at: 0,
        low_alert,
        error: String::new(),
    })
}

fn parse_newapi_token_usage_json(v: &Value, low_threshold: f64) -> Option<PoolBalanceStat> {
    let root = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    let has_any = root.get("total_available").is_some()
        || root.get("total_granted").is_some()
        || root.get("total_used").is_some()
        || root.get("unlimited_quota").is_some();
    if !has_any {
        return None;
    }
    let unlimited = root
        .get("unlimited_quota")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let raw_avail = root.get("total_available").and_then(value_as_f64).unwrap_or(0.0).max(0.0);
    let raw_used = root.get("total_used").and_then(value_as_f64).unwrap_or(0.0).max(0.0);
    let raw_granted = root
        .get("total_granted")
        .and_then(value_as_f64)
        .unwrap_or(raw_avail + raw_used)
        .max(0.0);
    let explicit_qpu = root
        .get("quota_per_unit")
        .or_else(|| root.get("quota_unit"))
        .and_then(value_as_f64)
        .filter(|x| *x > 0.0);
    let divisor = if let Some(d) = explicit_qpu {
        d
    } else {
        let max_v = raw_avail.max(raw_used).max(raw_granted);
        if max_v >= 10_000.0 && raw_avail.fract() == 0.0 && raw_used.fract() == 0.0 {
            500_000.0
        } else {
            1.0
        }
    };
    let remaining_usd = round_usd(raw_avail / divisor);
    let used_usd = round_usd(raw_used / divisor);
    let total_usd = round_usd((raw_granted / divisor).max(remaining_usd + used_usd));
    let token_name = root.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let expires_at = root.get("expires_at").and_then(|x| x.as_i64()).unwrap_or(0);

    // Modern New-API returns `data.user_quota` when the token has `allow_user_quota_query=true`.
    // For unlimited tokens, `user_quota` represents the real personal wallet balance!
    if unlimited {
        if let Some(uq) = root.get("user_quota").filter(|u| u.is_object()) {
            if uq.get("total_available").is_some() || uq.get("total_used").is_some() {
                let u_avail = uq.get("total_available").and_then(value_as_f64).unwrap_or(0.0).max(0.0);
                let u_used = uq.get("total_used").and_then(value_as_f64).unwrap_or(0.0).max(0.0);
                let u_div = if let Some(d) = explicit_qpu {
                    d
                } else if u_avail.fract() != 0.0 || u_used.fract() != 0.0 {
                    1.0
                } else {
                    500_000.0
                };
                let u_rem_usd = round_usd(u_avail / u_div);
                let u_used_usd = round_usd(u_used / u_div);
                let u_tot_usd = round_usd((u_rem_usd + u_used_usd).max(u_rem_usd));
                let low_alert = low_threshold > 0.0 && u_rem_usd < low_threshold;
                return Some(PoolBalanceStat {
                    supported: true,
                    unlimited: false,
                    remaining_usd: u_rem_usd,
                    used_usd: u_used_usd,
                    total_usd: u_tot_usd,
                    today_used_usd: 0.0,
                    unit: "USD".into(),
                    source: "new-api-user-quota".into(),
                    token_name,
                    expires_at,
                    low_alert,
                    error: String::new(),
                });
            }
        }
    }

    let low_alert = !unlimited && low_threshold > 0.0 && remaining_usd < low_threshold;
    Some(PoolBalanceStat {
        supported: true,
        unlimited,
        remaining_usd,
        used_usd,
        total_usd,
        today_used_usd: 0.0,
        unit: "USD".into(),
        source: "new-api-token".into(),
        token_name,
        expires_at,
        low_alert,
        error: String::new(),
    })
}

async fn poll_newapi_upstream(http: &Client, entry: &PoolConfigEntry) -> Result<PoolSnapshot> {
    let t0 = std::time::Instant::now();
    let base = entry.effective_relay_origin();
    let base_clean = base.trim_end_matches('/');
    let key = entry.effective_relay_key();
    let user_id = entry.api_user_id.trim();
    let access_token = entry.auth_key.trim();
    let mut last_bal_err = String::new();

    // 0. Personal Account Balance via New-API / One-API /api/user/self (System Access Token + New-Api-User)
    if !user_id.is_empty() && !access_token.is_empty() {
        let self_url = format!("{}/api/user/self", base_clean);
        match http
            .get(&self_url)
            .bearer_auth(access_token)
            .header("New-Api-User", user_id)
            .timeout(Duration::from_secs(12))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(uv) = resp.json::<Value>().await {
                    if let Some(bal) = parse_newapi_user_self_json(&uv, entry.low_balance_usd) {
                        return Ok(make_relay_snapshot(
                            entry,
                            &base,
                            true,
                            t0.elapsed().as_millis() as u64,
                            Some(bal),
                        ));
                    }
                    let msg = uv.get("message").and_then(|x| x.as_str()).unwrap_or("").trim();
                    last_bal_err = if msg.is_empty() {
                        "/api/user/self 响应缺少 quota 字段".into()
                    } else {
                        format!("/api/user/self: {}", msg)
                    };
                }
            }
            Ok(resp) => {
                last_bal_err = format!("/api/user/self HTTP {}", resp.status().as_u16());
            }
            Err(e) => {
                last_bal_err = e.to_string();
            }
        }
    }

    if !key.is_empty() {
        // 1. Standard OpenAI/New-API billing endpoints (auto-scaled by upstream's QuotaPerUnit)
        let sub_url = format!("{}/v1/dashboard/billing/subscription", base_clean);
        match http.get(&sub_url).bearer_auth(&key).timeout(Duration::from_secs(12)).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(sub_json) = resp.json::<Value>().await {
                    let hard_opt = sub_json
                        .get("hard_limit_usd")
                        .or_else(|| sub_json.get("system_hard_limit_usd"))
                        .and_then(value_as_f64);
                    if let Some(hard_limit) = hard_opt {
                        let access_until = sub_json.get("access_until").and_then(|x| x.as_i64()).unwrap_or(0);
                        if hard_limit >= 99_000_000.0 {
                            // 1a. Try /api/usage/token (resolves personal user_quota when allow_user_quota_query is ON)
                            let mut tok_fallback: Option<PoolBalanceStat> = None;
                            let tok_url = format!("{}/api/usage/token", base_clean);
                            if let Ok(tr) = http.get(&tok_url).bearer_auth(&key).timeout(Duration::from_secs(10)).send().await {
                                if tr.status().is_success() {
                                    if let Ok(tv) = tr.json::<Value>().await {
                                        if let Some(mut bal) = parse_newapi_token_usage_json(&tv, entry.low_balance_usd) {
                                            if bal.source == "new-api-user-quota" {
                                                return Ok(make_relay_snapshot(
                                                    entry,
                                                    &base,
                                                    true,
                                                    t0.elapsed().as_millis() as u64,
                                                    Some(bal),
                                                ));
                                            }
                                            bal.unlimited = true;
                                            bal.low_alert = false;
                                            tok_fallback = Some(bal);
                                        }
                                    }
                                }
                            }
                            // 1b. Try /v1/dashboard/billing/balance (or balance_url advertised by subscription)
                            let rel_bal_path = sub_json
                                .get("balance_url")
                                .and_then(|x| x.as_str())
                                .map(|s| s.trim())
                                .filter(|s| s.starts_with('/'))
                                .unwrap_or("/v1/dashboard/billing/balance");
                            let bal_url = format!("{}{}", base_clean, rel_bal_path);
                            if let Ok(br) = http.get(&bal_url).bearer_auth(&key).timeout(Duration::from_secs(10)).send().await {
                                if br.status().is_success() {
                                    if let Ok(bv) = br.json::<Value>().await {
                                        if let Some(mut bal) = parse_newapi_billing_balance_json(&bv, entry.low_balance_usd) {
                                            if let Some(ref tf) = tok_fallback {
                                                if !tf.token_name.is_empty() {
                                                    bal.token_name = tf.token_name.clone();
                                                }
                                            }
                                            bal.expires_at = access_until;
                                            return Ok(make_relay_snapshot(
                                                entry,
                                                &base,
                                                true,
                                                t0.elapsed().as_millis() as u64,
                                                Some(bal),
                                            ));
                                        }
                                    }
                                }
                            }
                            if let Some(bal) = tok_fallback {
                                return Ok(make_relay_snapshot(
                                    entry,
                                    &base,
                                    true,
                                    t0.elapsed().as_millis() as u64,
                                    Some(bal),
                                ));
                            }
                            let bal = PoolBalanceStat {
                                supported: true,
                                unlimited: true,
                                remaining_usd: 0.0,
                                used_usd: 0.0,
                                total_usd: 0.0,
                                today_used_usd: 0.0,
                                unit: "USD".into(),
                                source: "new-api-billing".into(),
                                token_name: String::new(),
                                expires_at: access_until,
                                low_alert: false,
                                error: String::new(),
                            };
                            return Ok(make_relay_snapshot(
                                entry,
                                &base,
                                true,
                                t0.elapsed().as_millis() as u64,
                                Some(bal),
                            ));
                        }

                        let usage_url = format!(
                            "{}/v1/dashboard/billing/usage?start_date=2020-01-01&end_date=2099-12-31",
                            base_clean
                        );
                        let used_usd = match http.get(&usage_url).bearer_auth(&key).timeout(Duration::from_secs(12)).send().await {
                            Ok(ur) if ur.status().is_success() => {
                                if let Ok(uv) = ur.json::<Value>().await {
                                    uv.get("total_usage")
                                        .and_then(value_as_f64)
                                        .map(|cents| round_usd((cents / 100.0).max(0.0)))
                                        .unwrap_or(0.0)
                                } else {
                                    0.0
                                }
                            }
                            _ => 0.0,
                        };
                        let total_usd = round_usd(hard_limit.max(0.0));
                        let remaining_usd = round_usd((total_usd - used_usd).max(0.0));
                        let low_alert = entry.low_balance_usd > 0.0 && remaining_usd < entry.low_balance_usd;
                        let bal = PoolBalanceStat {
                            supported: true,
                            unlimited: false,
                            remaining_usd,
                            used_usd,
                            total_usd,
                            today_used_usd: 0.0,
                            unit: "USD".into(),
                            source: "new-api-billing".into(),
                            token_name: String::new(),
                            expires_at: access_until,
                            low_alert,
                            error: String::new(),
                        };
                        return Ok(make_relay_snapshot(
                            entry,
                            &base,
                            true,
                            t0.elapsed().as_millis() as u64,
                            Some(bal),
                        ));
                    }
                }
            }
            Ok(resp) => {
                last_bal_err = format!("billing HTTP {}", resp.status().as_u16());
            }
            Err(e) => {
                last_bal_err = e.to_string();
            }
        }

        // 2. Fallback: New-API native /api/usage/token endpoint
        let tok_url = format!("{}/api/usage/token", base_clean);
        match http.get(&tok_url).bearer_auth(&key).timeout(Duration::from_secs(12)).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(tv) = resp.json::<Value>().await {
                    if let Some(bal) = parse_newapi_token_usage_json(&tv, entry.low_balance_usd) {
                        return Ok(make_relay_snapshot(
                            entry,
                            &base,
                            true,
                            t0.elapsed().as_millis() as u64,
                            Some(bal),
                        ));
                    }
                }
            }
            Ok(resp) => {
                if last_bal_err.is_empty() {
                    last_bal_err = format!("token usage HTTP {}", resp.status().as_u16());
                }
            }
            Err(e) => {
                if last_bal_err.is_empty() {
                    last_bal_err = e.to_string();
                }
            }
        }
    } else if last_bal_err.is_empty() {
        last_bal_err = "未配置 API Key 或系统访问令牌".into();
    }

    // 3. Fallback connectivity probe via /v1/models (upstream may have disabled billing endpoints)
    let models_url = format!("{}/v1/models", base_clean);
    let mut mreq = http.get(&models_url).timeout(Duration::from_secs(12));
    if !key.is_empty() {
        mreq = mreq.bearer_auth(&key);
    }
    let mresp = mreq.send().await?;
    if !mresp.status().is_success() {
        return Err(anyhow!("HTTP {}", mresp.status()));
    }
    Ok(make_relay_snapshot(
        entry,
        &base,
        !key.is_empty(),
        t0.elapsed().as_millis() as u64,
        Some(PoolBalanceStat {
            supported: false,
            error: last_bal_err,
            ..Default::default()
        }),
    ))
}

fn parse_sub2api_usage_json(v: &Value, low_threshold: f64) -> Result<Option<PoolBalanceStat>> {
    let root = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    let status_str = root.get("status").and_then(|x| x.as_str()).unwrap_or("").trim();
    let is_invalid = root.get("isValid").and_then(|x| x.as_bool()) == Some(false)
        || root.get("is_valid").and_then(|x| x.as_bool()) == Some(false)
        || matches!(
            status_str.to_ascii_lowercase().as_str(),
            "disabled" | "expired" | "revoked" | "invalid"
        );
    if is_invalid {
        return Err(anyhow!(
            "Sub2API Key 无效或已失效{}",
            if status_str.is_empty() {
                String::new()
            } else {
                format!(" ({})", status_str)
            }
        ));
    }

    let quota = root.get("quota").unwrap_or(&Value::Null);
    let usage_obj = root.get("usage").unwrap_or(&Value::Null);
    let today_obj = usage_obj.get("today").unwrap_or(&Value::Null);
    let total_obj = usage_obj.get("total").unwrap_or(&Value::Null);
    let daily_obj = root.get("daily").unwrap_or(&Value::Null);

    let mode = root.get("mode").and_then(|x| x.as_str()).unwrap_or("").trim();
    let mode_lower = mode.to_ascii_lowercase();
    let wallet_balance_opt = root.get("balance").and_then(value_as_f64);
    let quota_limit_opt = quota
        .get("limit")
        .and_then(value_as_f64)
        .filter(|x| *x > 0.0);
    let rem_opt = root
        .get("remaining")
        .and_then(value_as_f64)
        .or_else(|| quota.get("remaining").and_then(value_as_f64))
        .or(wallet_balance_opt);
    let used_opt = quota
        .get("used")
        .and_then(value_as_f64)
        .or_else(|| root.get("used").and_then(value_as_f64))
        .or_else(|| total_obj.get("actual_cost").and_then(value_as_f64))
        .or_else(|| total_obj.get("cost").and_then(value_as_f64))
        .or_else(|| root.get("total_actual_cost").and_then(value_as_f64))
        .or_else(|| root.get("total_cost").and_then(value_as_f64));
    let today_used_usd = round_usd(
        today_obj
            .get("actual_cost")
            .and_then(value_as_f64)
            .or_else(|| today_obj.get("cost").and_then(value_as_f64))
            .or_else(|| root.get("today_actual_cost").and_then(value_as_f64))
            .or_else(|| root.get("today_cost").and_then(value_as_f64))
            .or_else(|| daily_obj.get("used").and_then(value_as_f64))
            .or_else(|| daily_obj.get("actual_cost").and_then(value_as_f64))
            .or_else(|| daily_obj.get("cost").and_then(value_as_f64))
            .unwrap_or(0.0)
            .max(0.0),
    );
    let unlimited = mode_lower == "unlimited"
        || (mode_lower == "unrestricted" && rem_opt.is_none() && quota_limit_opt.is_none());

    if rem_opt.is_none() && quota_limit_opt.is_none() && !unlimited {
        return Ok(None);
    }

    let remaining_usd = round_usd(rem_opt.unwrap_or(0.0).max(0.0));
    let used_usd = round_usd(
        used_opt
            .unwrap_or_else(|| quota_limit_opt.map(|l| (l - remaining_usd).max(0.0)).unwrap_or(0.0))
            .max(0.0),
    );
    let total_usd = round_usd(
        quota_limit_opt
            .unwrap_or(remaining_usd + used_usd)
            .max(remaining_usd),
    );
    let unit = root
        .get("unit")
        .or_else(|| quota.get("unit"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("USD")
        .to_string();
    let token_name = root
        .get("name")
        .or_else(|| root.get("key_name"))
        .or_else(|| root.get("planName"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(mode)
        .to_string();
    let expires_at = root
        .get("expires_at")
        .or_else(|| root.get("expiresAt"))
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let low_alert = !unlimited && low_threshold > 0.0 && remaining_usd < low_threshold;
    Ok(Some(PoolBalanceStat {
        supported: true,
        unlimited,
        remaining_usd,
        used_usd,
        total_usd,
        today_used_usd,
        unit,
        source: "sub2api-usage".into(),
        token_name,
        expires_at,
        low_alert,
        error: String::new(),
    }))
}

async fn poll_sub2api_upstream(http: &Client, entry: &PoolConfigEntry) -> Result<PoolSnapshot> {
    let t0 = std::time::Instant::now();
    let base = entry.effective_relay_origin();
    let base_clean = base.trim_end_matches('/');
    let key = entry.effective_relay_key();
    let mut last_bal_err = String::new();

    if !key.is_empty() {
        let usage_url = format!("{}/v1/usage", base_clean);
        match http.get(&usage_url).bearer_auth(&key).timeout(Duration::from_secs(12)).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(bal) = parse_sub2api_usage_json(&v, entry.low_balance_usd)? {
                        return Ok(make_relay_snapshot(
                            entry,
                            &base,
                            true,
                            t0.elapsed().as_millis() as u64,
                            Some(bal),
                        ));
                    }
                }
            }
            Ok(resp) => {
                last_bal_err = format!("/v1/usage HTTP {}", resp.status().as_u16());
            }
            Err(e) => {
                last_bal_err = e.to_string();
            }
        }
    } else if last_bal_err.is_empty() {
        last_bal_err = "未配置 API Key 或系统访问令牌".into();
    }

    let models_url = format!("{}/v1/models", base_clean);
    let mut mreq = http.get(&models_url).timeout(Duration::from_secs(12));
    if !key.is_empty() {
        mreq = mreq.bearer_auth(&key);
    }
    let mresp = mreq.send().await?;
    if !mresp.status().is_success() {
        return Err(anyhow!("HTTP {}", mresp.status()));
    }
    Ok(make_relay_snapshot(
        entry,
        &base,
        !key.is_empty(),
        t0.elapsed().as_millis() as u64,
        Some(PoolBalanceStat {
            supported: false,
            error: last_bal_err,
            ..Default::default()
        }),
    ))
}

fn sanitize_tone(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ok" | "green" | "success" => "ok".into(),
        "warn" | "warning" | "yellow" | "orange" => "warn".into(),
        "danger" | "error" | "red" => "danger".into(),
        "info" | "blue" => "info".into(),
        "purple" | "violet" => "purple".into(),
        _ => String::new(),
    }
}

pub fn extract_json_dot_path<'a>(root: &'a Value, path: &str) -> Option<Value> {
    let clean = path.trim().trim_start_matches("$.").trim_start_matches('.');
    if clean.is_empty() {
        return None;
    }
    let mut cur = root;
    let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
    for (idx, seg) in parts.iter().enumerate() {
        if *seg == "length" && idx + 1 == parts.len() {
            if let Some(arr) = cur.as_array() {
                return Some(Value::from(arr.len() as u64));
            }
            if let Some(obj) = cur.as_object() {
                return Some(Value::from(obj.len() as u64));
            }
            if let Some(s) = cur.as_str() {
                return Some(Value::from(s.chars().count() as u64));
            }
        }
        if let Ok(arr_idx) = seg.parse::<usize>() {
            cur = cur.get(arr_idx)?;
        } else {
            cur = cur.get(*seg)?;
        }
    }
    Some(cur.clone())
}

fn value_as_f64(v: &Value) -> Option<f64> {
    if let Some(f) = v.as_f64() {
        return Some(f);
    }
    if let Some(i) = v.as_i64() {
        return Some(i as f64);
    }
    if let Some(u) = v.as_u64() {
        return Some(u as f64);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<f64>().ok();
    }
    None
}

fn format_custom_value(val: Option<&Value>, rule: &CustomMetricRule) -> String {
    let Some(v) = val else {
        return "—".into();
    };
    let rendered = if let Some(mut num) = value_as_f64(v) {
        if let Some(sc) = rule.scale {
            if sc.is_finite() && sc != 0.0 {
                num *= sc;
            }
        }
        let dec = rule.decimals.unwrap_or_else(|| {
            if (num - num.round()).abs() < 1e-6 && num.abs() < 1e12 {
                0
            } else {
                2
            }
        });
        let dec_clamped = (dec as usize).min(6);
        if dec_clamped == 0 {
            format_grouped_i64(num.round() as i64)
        } else {
            format!("{:.*}", dec_clamped, num)
        }
    } else if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.is_empty() { "—".into() } else { t.chars().take(48).collect() }
    } else if let Some(b) = v.as_bool() {
        if b { "OK".into() } else { "NO".into() }
    } else {
        "—".into()
    };
    format!("{}{}{}", rule.prefix, rendered, rule.suffix)
}

fn format_grouped_i64(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn parse_declarative_v2_display(v: &Value) -> Option<PoolDisplaySpec> {
    let has_v2 = v.get("schema").and_then(|x| x.as_str()).map_or(false, |s| s.eq_ignore_ascii_case("aigate-pool-v2"))
        || v.get("metrics").and_then(|x| x.as_array()).map_or(false, |a| !a.is_empty())
        || v.get("display").and_then(|x| x.as_object()).is_some();
    if !has_v2 {
        return None;
    }
    let root = v.get("display").filter(|x| x.is_object()).unwrap_or(v);
    let status_obj = root.get("status").or_else(|| v.get("status"));
    let badge = status_obj
        .and_then(|s| s.get("badge").or_else(|| s.get("text")))
        .and_then(|x| x.as_str())
        .or_else(|| root.get("badge").and_then(|x| x.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    let badge_tone = sanitize_tone(
        status_obj
            .and_then(|s| s.get("level").or_else(|| s.get("tone")))
            .and_then(|x| x.as_str())
            .or_else(|| root.get("badgeTone").and_then(|x| x.as_str()))
            .unwrap_or("ok"),
    );

    let progress = root.get("progress").and_then(|p| p.as_object()).map(|po| {
        let segs: Vec<PoolDisplaySegment> = po
            .get("segments")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .take(8)
                    .filter_map(|item| {
                        let val = value_as_f64(item.get("value")?)?.max(0.0);
                        Some(PoolDisplaySegment {
                            label: str_at(item, "label", ""),
                            value: val,
                            tone: sanitize_tone(item.get("tone").and_then(|x| x.as_str()).unwrap_or("ok")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let sum_vals: f64 = segs.iter().map(|s| s.value).sum();
        let total = po
            .get("total")
            .and_then(value_as_f64)
            .filter(|t| *t > 0.0)
            .unwrap_or(sum_vals);
        PoolDisplayProgress {
            label: po.get("label").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            total,
            summary: po.get("summary").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            segments: segs,
        }
    });

    let metrics: Vec<PoolDisplayMetric> = root
        .get("metrics")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .take(12)
                .map(|m| PoolDisplayMetric {
                    label: str_at(m, "label", ""),
                    value: m
                        .get("value")
                        .map(|val| match val {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            Value::Bool(b) => if *b { "OK".into() } else { "NO".into() },
                            _ => "—".into(),
                        })
                        .unwrap_or_else(|| "—".into()),
                    sub: str_at(m, "sub", ""),
                    tone: sanitize_tone(m.get("tone").and_then(|x| x.as_str()).unwrap_or("")),
                })
                .collect()
        })
        .unwrap_or_default();

    let rows: Vec<PoolDisplayRow> = root
        .get("rows")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .take(16)
                .map(|r| PoolDisplayRow {
                    title: str_at(r, "title", ""),
                    left_sub: str_at(r, "leftSub", r.get("left_sub").and_then(|x| x.as_str()).unwrap_or("")),
                    right: str_at(r, "right", ""),
                    tone: sanitize_tone(r.get("tone").and_then(|x| x.as_str()).unwrap_or("")),
                })
                .collect()
        })
        .unwrap_or_default();

    let footer = root.get("footer").or_else(|| v.get("footer"));
    let footer_left = footer
        .and_then(|f| f.get("left"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let footer_right = footer
        .and_then(|f| f.get("right"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    Some(PoolDisplaySpec {
        badge,
        badge_tone,
        progress,
        metrics,
        rows,
        footer_left,
        footer_right,
    })
}

async fn poll_custom_json_pool(http: &Client, entry: &PoolConfigEntry) -> Result<PoolSnapshot> {
    let mapping = entry.custom_mapping.clone().unwrap_or_default();
    let mut req = http.get(&entry.origin).timeout(Duration::from_secs(12));
    if !entry.auth_key.trim().is_empty() {
        let hdr = mapping.auth_header.trim();
        if hdr.is_empty() || hdr.eq_ignore_ascii_case("authorization") {
            req = req.bearer_auth(entry.auth_key.trim());
        } else {
            req = req.header(hdr, entry.auth_key.trim());
        }
    }
    for (hk, hv) in &mapping.extra_headers {
        let k = hk.trim();
        let val = hv.trim();
        if !k.is_empty() && !val.is_empty() {
            req = req.header(k, val);
        }
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await?;

    if !mapping.healthy_path.trim().is_empty() {
        let h_val = extract_json_dot_path(&v, &mapping.healthy_path);
        let is_ok = match h_val {
            Some(Value::Bool(b)) => b,
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) > 0.0,
            Some(Value::String(s)) => {
                let low = s.trim().to_ascii_lowercase();
                !low.is_empty() && !matches!(low.as_str(), "false" | "0" | "offline" | "down" | "error" | "failed")
            }
            Some(Value::Null) | None => false,
            _ => true,
        };
        if !is_ok {
            return Err(anyhow!("健康检查字段 `{}` 未就绪", mapping.healthy_path.trim()));
        }
    }

    let avail_slots = if !mapping.available_slots_path.trim().is_empty() {
        extract_json_dot_path(&v, &mapping.available_slots_path)
            .and_then(|x| value_as_f64(&x))
            .map(|f| f.max(0.0).round() as u64)
            .unwrap_or(0)
    } else {
        0
    };

    let progress = if !mapping.progress_segments.is_empty() {
        let segs: Vec<PoolDisplaySegment> = mapping
            .progress_segments
            .iter()
            .take(8)
            .map(|sr| {
                let val = extract_json_dot_path(&v, &sr.path)
                    .and_then(|x| value_as_f64(&x))
                    .unwrap_or(0.0)
                    .max(0.0);
                PoolDisplaySegment {
                    label: sr.label.trim().to_string(),
                    value: val,
                    tone: sanitize_tone(&sr.tone),
                }
            })
            .collect();
        let sum_vals: f64 = segs.iter().map(|s| s.value).sum();
        let total = if !mapping.progress_total_path.trim().is_empty() {
            extract_json_dot_path(&v, &mapping.progress_total_path)
                .and_then(|x| value_as_f64(&x))
                .filter(|t| *t > 0.0)
                .unwrap_or(sum_vals)
        } else {
            sum_vals
        };
        Some(PoolDisplayProgress {
            label: mapping.progress_label.trim().to_string(),
            total,
            summary: String::new(),
            segments: segs,
        })
    } else {
        None
    };

    let mut metrics: Vec<PoolDisplayMetric> = mapping
        .metrics
        .iter()
        .take(12)
        .filter(|mr| !mr.label.trim().is_empty())
        .map(|mr| {
            let val = extract_json_dot_path(&v, &mr.path);
            let sub = if !mr.sub_path.trim().is_empty() {
                let sv = extract_json_dot_path(&v, &mr.sub_path);
                let sub_txt = match sv {
                    Some(Value::String(s)) => s,
                    Some(Value::Number(n)) => n.to_string(),
                    Some(Value::Bool(b)) => if b { "OK".into() } else { "NO".into() },
                    _ => String::new(),
                };
                if mr.sub_text.trim().is_empty() {
                    sub_txt
                } else {
                    format!("{} {}", mr.sub_text.trim(), sub_txt).trim().to_string()
                }
            } else {
                mr.sub_text.trim().to_string()
            };
            PoolDisplayMetric {
                label: mr.label.trim().to_string(),
                value: format_custom_value(val.as_ref(), mr),
                sub,
                tone: sanitize_tone(&mr.tone),
            }
        })
        .collect();

    if metrics.is_empty() {
        metrics.push(PoolDisplayMetric {
            label: "Status".into(),
            value: "Online".into(),
            sub: "HTTP 200".into(),
            tone: "ok".into(),
        });
    }

    let mut rows = Vec::new();
    if !mapping.rows_path.trim().is_empty() {
        if let Some(Value::Array(arr)) = extract_json_dot_path(&v, &mapping.rows_path) {
            for item in arr.iter().take(16) {
                let title = if !mapping.row_title_path.trim().is_empty() {
                    extract_json_dot_path(item, &mapping.row_title_path)
                        .map(|x| match x {
                            Value::String(s) => s,
                            Value::Number(n) => n.to_string(),
                            _ => String::new(),
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let right = if !mapping.row_right_path.trim().is_empty() {
                    extract_json_dot_path(item, &mapping.row_right_path)
                        .map(|x| match x {
                            Value::String(s) => s,
                            Value::Number(n) => n.to_string(),
                            _ => String::new(),
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                if !title.is_empty() || !right.is_empty() {
                    rows.push(PoolDisplayRow {
                        title,
                        left_sub: String::new(),
                        right,
                        tone: String::new(),
                    });
                }
            }
        }
    }

    let badge = if !mapping.badge_path.trim().is_empty() {
        extract_json_dot_path(&v, &mapping.badge_path)
            .map(|x| match x {
                Value::String(s) => s,
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default()
    } else {
        mapping.badge_text.trim().to_string()
    };

    let now_ms = now_unix_ms();
    let sync_cst = format_cst_time(now_ms);
    Ok(PoolSnapshot {
        id: entry.id.clone(),
        name: entry.name.clone(),
        site: entry.site.clone(),
        provider: entry.provider.clone(),
        origin_display: mask_origin_display(&entry.origin, &entry.origin_display),
        enabled: true,
        builtin: entry.builtin,
        has_auth_key: !entry.auth_key.is_empty(),
        has_relay_key: !entry.relay_key.is_empty(),
        api_user_id: entry.api_user_id.clone(),
        priority: entry.priority,
        max_inflight: entry.max_inflight,
        allowed_models: entry.allowed_models.clone(),
        model_map: entry.model_map.clone(),
        low_balance_usd: entry.low_balance_usd,
        connected: true,
        probe_ms: 0,
        last_sync_cst: sync_cst,
        last_sync_ms: now_ms,
        last_error: String::new(),
        accounts: PoolAccountsStat::default(),
        concurrency: PoolConcurrencyStat {
            slot_limit: if avail_slots > 0 { avail_slots } else { 0 },
            available_slots: avail_slots,
            account_concurrency: 1,
            ..Default::default()
        },
        traffic24h: PoolTraffic24hStat {
            valid_success_pct: 100.0,
            ..Default::default()
        },
        sub_pools: Vec::new(),
        display: Some(PoolDisplaySpec {
            badge,
            badge_tone: "ok".into(),
            progress,
            metrics,
            rows,
            footer_left: mapping.footer_left.trim().to_string(),
            footer_right: String::new(),
        }),
        balance: None,
    })
}

fn fmt_u64_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub(crate) fn build_account_pool_display(
    accounts: &PoolAccountsStat,
    concurrency: &PoolConcurrencyStat,
    traffic24h: &PoolTraffic24hStat,
    sub_pools: &[SubPoolStat],
) -> Option<PoolDisplaySpec> {
    if accounts.total == 0 && accounts.active == 0 && accounts.limited == 0 {
        return None;
    }
    let abn = accounts.abnormal.saturating_add(accounts.disabled);
    let denom = accounts
        .total
        .max(accounts.active.saturating_add(accounts.limited).saturating_add(abn))
        .max(1);
    let act_pct = (accounts.active as f64 / denom as f64) * 100.0;
    let lim_pct = (accounts.limited as f64 / denom as f64) * 100.0;

    let (badge, badge_tone) = if lim_pct >= 50.0 {
        (format!("限流偏高 {:.1}%", lim_pct), "warn".to_string())
    } else {
        (format!("健康 {:.1}%", act_pct), "ok".to_string())
    };

    let mut segments = Vec::new();
    if accounts.active > 0 {
        segments.push(PoolDisplaySegment {
            label: "正常".into(),
            value: accounts.active as f64,
            tone: "ok".into(),
        });
    }
    if accounts.limited > 0 {
        segments.push(PoolDisplaySegment {
            label: "限流".into(),
            value: accounts.limited as f64,
            tone: "warn".into(),
        });
    }
    if abn > 0 {
        segments.push(PoolDisplaySegment {
            label: "异常".into(),
            value: abn as f64,
            tone: "danger".into(),
        });
    }

    let quota_sub = if accounts.unlimited_count > 0 || accounts.unknown_count > 0 {
        format!(
            "无限 {} / 未知 {}",
            fmt_u64_commas(accounts.unlimited_count),
            fmt_u64_commas(accounts.unknown_count)
        )
    } else {
        let avg = if accounts.active > 0 {
            accounts.remaining_quota as f64 / accounts.active as f64
        } else {
            0.0
        };
        format!("均余 {:.1}", avg)
    };

    let metrics = vec![
        PoolDisplayMetric {
            label: "限流冷却".into(),
            value: fmt_u64_commas(accounts.limited),
            sub: format!(
                "异常 {} / 禁用 {}",
                fmt_u64_commas(accounts.abnormal),
                fmt_u64_commas(accounts.disabled)
            ),
            tone: if accounts.limited > 0 { "warn".into() } else { String::new() },
        },
        PoolDisplayMetric {
            label: "剩余总量".into(),
            value: fmt_u64_commas(accounts.remaining_quota),
            sub: quota_sub,
            tone: "purple".into(),
        },
        PoolDisplayMetric {
            label: "实时槽位".into(),
            value: format!(
                "{}/{}",
                fmt_u64_commas(concurrency.inflight),
                fmt_u64_commas(concurrency.slot_limit)
            ),
            sub: format!("24h {} 次", fmt_u64_commas(traffic24h.total)),
            tone: if concurrency.inflight > 0 { "info".into() } else { String::new() },
        },
    ];

    let mut rows = Vec::new();
    let tr_right = if traffic24h.total > 0 {
        format!(
            "成功率 {:.2}% | 均耗 {:.1}s",
            traffic24h.valid_success_pct, traffic24h.avg_duration_sec
        )
    } else {
        "暂无 24h 调用".into()
    };
    rows.push(PoolDisplayRow {
        title: "24h 调度概览".into(),
        left_sub: format!(
            "单号上限 {} ({}x)",
            fmt_u64_commas(concurrency.account_slot_limit),
            concurrency.account_concurrency.max(1)
        ),
        right: tr_right,
        tone: if traffic24h.total > 0 && traffic24h.valid_success_pct < 95.0 {
            "warn".into()
        } else {
            "ok".into()
        },
    });
    for sp in sub_pools {
        rows.push(PoolDisplayRow {
            title: format!("子池 {}", sp.pool_id),
            left_sub: format!("{} 号", fmt_u64_commas(sp.total)),
            right: format!(
                "正常 {} / 限流 {} / 余量 {}",
                fmt_u64_commas(sp.active),
                fmt_u64_commas(sp.limited),
                fmt_u64_commas(sp.remaining_quota)
            ),
            tone: String::new(),
        });
    }

    Some(PoolDisplaySpec {
        badge,
        badge_tone,
        progress: Some(PoolDisplayProgress {
            label: format!("可用 {} /", fmt_u64_commas(accounts.active)),
            total: accounts.total as f64,
            summary: format!("可用 {:.1}%", act_pct),
            segments,
        }),
        metrics,
        rows,
        footer_left: String::new(),
        footer_right: String::new(),
    })
}

async fn poll_standard_json_pool(http: &Client, entry: &PoolConfigEntry) -> Result<PoolSnapshot> {
    let mut req = http.get(&entry.origin).timeout(Duration::from_secs(12));
    if !entry.auth_key.is_empty() {
        req = req.bearer_auth(&entry.auth_key).header("X-Admin-Key", &entry.auth_key);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await?;
    let acc = v.get("accounts").unwrap_or(&Value::Null);
    let conc = v.get("concurrency").unwrap_or(&Value::Null);
    let tr = v.get("traffic_24h").or_else(|| v.get("traffic24h")).unwrap_or(&Value::Null);

    let succ = u64_at(tr, "success");
    let fail = u64_at(tr, "failed");
    let rej = u64_at(tr, "rejected");
    let tot = u64_at(tr, "total").max(succ + fail + rej);
    let valid = succ + fail;
    let valid_pct = if valid > 0 { ((succ as f64 / valid as f64) * 10000.0).round() / 100.0 } else { 100.0 };
    let avg_ms = u64_at(tr, "avg_duration_ms");

    let mut sub_pools = Vec::new();
    if let Some(arr) = v.get("sub_pools").and_then(|x| x.as_array()) {
        for sp in arr.iter().take(16) {
            sub_pools.push(SubPoolStat {
                pool_id: str_at(sp, "pool_id", "default"),
                total: u64_at(sp, "total"),
                active: u64_at(sp, "active"),
                limited: u64_at(sp, "limited"),
                abnormal: u64_at(sp, "abnormal"),
                disabled: u64_at(sp, "disabled"),
                remaining_quota: u64_at(sp, "remaining_quota"),
            });
        }
    }

    let dispatch = v.get("dispatch").unwrap_or(&Value::Null);
    if dispatch.get("healthy").and_then(|x| x.as_bool()) == Some(false) {
        return Err(anyhow!("上游声明当前不可调度 (dispatch.healthy=false)"));
    }

    let inflight = u64_at(conc, "inflight");
    let slot_limit = u64_at(conc, "slot_limit").max(u64_at(dispatch, "slot_limit"));
    let avail = dispatch
        .get("available_slots")
        .or_else(|| conc.get("available_slots"))
        .and_then(|x| x.as_u64())
        .unwrap_or_else(|| slot_limit.saturating_sub(inflight));
    let accounts_stat = PoolAccountsStat {
        total: u64_at(acc, "total"),
        active: u64_at(acc, "active"),
        limited: u64_at(acc, "limited"),
        abnormal: u64_at(acc, "abnormal"),
        disabled: u64_at(acc, "disabled"),
        remaining_quota: u64_at(acc, "remaining_quota"),
        unlimited_count: u64_at(acc, "unlimited_count"),
        unknown_count: u64_at(acc, "unknown_count"),
        last_checked_at: str_at(acc, "last_checked_at", ""),
    };
    let conc_stat = PoolConcurrencyStat {
        inflight,
        slot_limit: if slot_limit == 0 && avail > 0 { avail } else { slot_limit },
        available_slots: avail,
        local_inflight: inflight,
        local_slot_limit: slot_limit,
        account_inflight: u64_at(conc, "account_inflight").max(inflight),
        account_slot_limit: u64_at(conc, "account_slot_limit"),
        account_concurrency: 1,
    };
    let tr_stat = PoolTraffic24hStat {
        total: tot,
        success: succ,
        failed: fail,
        rejected: rej,
        valid_success_pct: valid_pct,
        avg_duration_sec: ((avg_ms as f64) / 100.0).round() / 10.0,
    };
    let display = parse_declarative_v2_display(&v)
        .or_else(|| build_account_pool_display(&accounts_stat, &conc_stat, &tr_stat, &sub_pools));

    let now_ms = now_unix_ms();
    Ok(PoolSnapshot {
        id: entry.id.clone(),
        name: entry.name.clone(),
        site: entry.site.clone(),
        provider: entry.provider.clone(),
        origin_display: mask_origin_display(&entry.origin, &entry.origin_display),
        enabled: true,
        builtin: entry.builtin,
        has_auth_key: !entry.auth_key.is_empty(),
        has_relay_key: !entry.relay_key.is_empty(),
        api_user_id: entry.api_user_id.clone(),
        priority: entry.priority,
        max_inflight: entry.max_inflight,
        allowed_models: entry.allowed_models.clone(),
        model_map: entry.model_map.clone(),
        low_balance_usd: 0.0,
        connected: true,
        probe_ms: 0,
        last_sync_cst: format_cst_time(now_ms),
        last_sync_ms: now_ms,
        last_error: String::new(),
        accounts: accounts_stat,
        concurrency: conc_stat,
        traffic24h: tr_stat,
        sub_pools,
        display,
        balance: None,
    })
}

async fn poll_gpt2api_pool(http: &Client, entry: &PoolConfigEntry, prev: Option<&PoolSnapshot>) -> Result<PoolSnapshot> {
    let base = entry.origin.trim_end_matches('/');
    let rt_url = format!("{}/api/runtime-status", base);
    let ov_url = format!("{}/api/accounts/overview?limit=1", base);

    let build_req = |u: &str| {
        let mut r = http.get(u).timeout(Duration::from_secs(12));
        if !entry.auth_key.is_empty() {
            r = r
                .bearer_auth(&entry.auth_key)
                .header("X-Admin-Key", &entry.auth_key)
                .header("x-api-key", &entry.auth_key);
        }
        r
    };

    let (rt_res, ov_res) = tokio::join!(build_req(&rt_url).send(), build_req(&ov_url).send());
    let rt_data: Option<Value> = match rt_res {
        Ok(r) if r.status().is_success() => r.json().await.ok(),
        _ => None,
    };
    let ov_data: Option<Value> = match ov_res {
        Ok(r) if r.status().is_success() => r.json().await.ok(),
        _ => None,
    };

    if rt_data.is_none() && ov_data.is_none() {
        return Err(anyhow!("节点未响应"));
    }

    let mut accounts = prev.map(|p| p.accounts.clone()).unwrap_or_default();
    let mut sub_pools = prev.map(|p| p.sub_pools.clone()).unwrap_or_default();
    if let Some(ov) = &ov_data {
        let sum = ov.get("summary").unwrap_or(ov);
        accounts = PoolAccountsStat {
            total: u64_at(sum, "total_accounts"),
            active: u64_at(sum, "active_accounts"),
            limited: u64_at(sum, "limited_accounts"),
            abnormal: u64_at(sum, "abnormal_accounts"),
            disabled: u64_at(sum, "disabled_accounts"),
            remaining_quota: u64_at(sum, "total_quota"),
            unlimited_count: u64_at(sum, "unlimited_quota_count"),
            unknown_count: u64_at(sum, "unknown_quota_count"),
            last_checked_at: str_at(sum, "last_remote_checked_at", ""),
        };
        if let Some(arr) = sum.get("pools").and_then(|x| x.as_array()) {
            sub_pools = arr
                .iter()
                .take(16)
                .map(|sp| SubPoolStat {
                    pool_id: str_at(sp, "pool_id", "default"),
                    total: u64_at(sp, "total_accounts"),
                    active: u64_at(sp, "active_accounts"),
                    limited: u64_at(sp, "limited_accounts"),
                    abnormal: u64_at(sp, "abnormal_accounts"),
                    disabled: u64_at(sp, "disabled_accounts"),
                    remaining_quota: u64_at(sp, "total_quota"),
                })
                .collect();
        }
    }

    let mut concurrency = prev.map(|p| p.concurrency.clone()).unwrap_or_default();
    let mut traffic24h = prev.map(|p| p.traffic24h.clone()).unwrap_or_else(|| PoolTraffic24hStat {
        valid_success_pct: 100.0,
        ..Default::default()
    });
    if let Some(rt) = &rt_data {
        let img = rt.get("image").unwrap_or(&Value::Null);
        let inflight = u64_at(img, "inflight");
        let slot_limit = u64_at(img, "slot_limit");
        let avail = img
            .get("available_slots")
            .and_then(|x| x.as_u64())
            .unwrap_or_else(|| slot_limit.saturating_sub(inflight));
        concurrency = PoolConcurrencyStat {
            inflight,
            slot_limit,
            available_slots: avail,
            local_inflight: img.get("local_inflight").and_then(|x| x.as_u64()).unwrap_or(inflight),
            local_slot_limit: img.get("local_slot_limit").and_then(|x| x.as_u64()).unwrap_or(slot_limit),
            account_inflight: img.get("account_inflight").and_then(|x| x.as_u64()).unwrap_or(inflight),
            account_slot_limit: u64_at(img, "account_slot_limit"),
            account_concurrency: u64_at(img, "account_concurrency").max(1),
        };
        let l24 = rt.get("last_24h").unwrap_or(&Value::Null);
        let succ = u64_at(l24, "success");
        let fail = u64_at(l24, "failed");
        let rej = u64_at(l24, "rejected") + u64_at(l24, "text_responses");
        let tot = u64_at(l24, "total").max(succ + fail + rej);
        let valid = succ + fail;
        let valid_pct = if valid > 0 { ((succ as f64 / valid as f64) * 10000.0).round() / 100.0 } else { 100.0 };
        let avg_ms = u64_at(l24, "average_duration_ms");
        traffic24h = PoolTraffic24hStat {
            total: tot,
            success: succ,
            failed: fail,
            rejected: rej,
            valid_success_pct: valid_pct,
            avg_duration_sec: ((avg_ms as f64) / 100.0).round() / 10.0,
        };
    }

    let display = build_account_pool_display(&accounts, &concurrency, &traffic24h, &sub_pools);
    let now_ms = now_unix_ms();
    Ok(PoolSnapshot {
        id: entry.id.clone(),
        name: entry.name.clone(),
        site: entry.site.clone(),
        provider: entry.provider.clone(),
        origin_display: mask_origin_display(&entry.origin, &entry.origin_display),
        enabled: true,
        builtin: entry.builtin,
        has_auth_key: !entry.auth_key.is_empty(),
        has_relay_key: !entry.relay_key.is_empty(),
        api_user_id: entry.api_user_id.clone(),
        priority: entry.priority,
        max_inflight: entry.max_inflight,
        allowed_models: entry.allowed_models.clone(),
        model_map: entry.model_map.clone(),
        low_balance_usd: 0.0,
        connected: true,
        probe_ms: 0,
        last_sync_cst: format_cst_time(now_ms),
        last_sync_ms: now_ms,
        last_error: String::new(),
        accounts,
        concurrency,
        traffic24h,
        sub_pools,
        display,
        balance: None,
    })
}

pub fn summarize_pools(pools: &[PoolSnapshot]) -> Value {
    let mut total_pools = 0usize;
    let mut enabled_pools = 0u64;
    let mut online_pools = 0u64;
    let mut custom_pools = 0usize;
    let mut online_custom_pools = 0u64;
    let mut relay_upstreams = 0usize;
    let mut enabled_relay_upstreams = 0u64;
    let mut online_relay_upstreams = 0u64;
    let mut balance_nodes = 0u64;
    let mut total_balance_usd = 0.0f64;
    let mut low_balance_nodes = 0u64;
    let mut total_accounts = 0u64;
    let mut active_accounts = 0u64;
    let mut limited_accounts = 0u64;
    let mut abnormal_accounts = 0u64;
    let mut disabled_accounts = 0u64;
    let mut remaining_quota = 0u64;
    let mut unlimited_count = 0u64;
    let mut unknown_count = 0u64;
    let mut inflight = 0u64;
    let mut slot_limit = 0u64;
    let mut available_slots = 0u64;
    let mut account_inflight = 0u64;
    let mut account_slot_limit = 0u64;
    let mut total_24h = 0u64;
    let mut success_24h = 0u64;
    let mut failed_24h = 0u64;
    let mut rejected_24h = 0u64;
    let mut dur_weighted_ms = 0.0f64;

    for p in pools {
        if let Some(ref bal) = p.balance {
            if p.enabled && p.connected && bal.supported {
                balance_nodes += 1;
                if !bal.unlimited {
                    total_balance_usd += bal.remaining_usd.max(0.0);
                }
                if bal.low_alert {
                    low_balance_nodes += 1;
                }
            }
        }
        if matches!(p.provider.as_str(), "relay-only" | "new-api" | "sub2api") {
            relay_upstreams += 1;
            if p.enabled {
                enabled_relay_upstreams += 1;
                if p.connected {
                    online_relay_upstreams += 1;
                }
            }
            continue;
        }
        total_pools += 1;
        if p.display.is_some() || p.provider == "custom-json" {
            custom_pools += 1;
        }
        if !p.enabled {
            continue;
        }
        enabled_pools += 1;
        if !p.connected {
            continue;
        }
        online_pools += 1;
        if p.display.is_some() || p.provider == "custom-json" {
            online_custom_pools += 1;
        }
        total_accounts += p.accounts.total;
        active_accounts += p.accounts.active;
        limited_accounts += p.accounts.limited;
        abnormal_accounts += p.accounts.abnormal;
        disabled_accounts += p.accounts.disabled;
        remaining_quota += p.accounts.remaining_quota;
        unlimited_count += p.accounts.unlimited_count;
        unknown_count += p.accounts.unknown_count;
        inflight += p.concurrency.inflight;
        slot_limit += p.concurrency.slot_limit;
        available_slots += p.concurrency.available_slots;
        account_inflight += p.concurrency.account_inflight;
        account_slot_limit += p.concurrency.account_slot_limit;
        total_24h += p.traffic24h.total;
        success_24h += p.traffic24h.success;
        failed_24h += p.traffic24h.failed;
        rejected_24h += p.traffic24h.rejected;
        if p.traffic24h.avg_duration_sec > 0.0 && p.traffic24h.success > 0 {
            dur_weighted_ms += p.traffic24h.avg_duration_sec * 1000.0 * (p.traffic24h.success as f64);
        }
    }

    let valid_24h = success_24h + failed_24h;
    let valid_pct = if valid_24h > 0 {
        ((success_24h as f64 / valid_24h as f64) * 10000.0).round() / 100.0
    } else {
        100.0
    };
    let avg_dur_sec = if success_24h > 0 {
        ((dur_weighted_ms / (success_24h as f64) / 100.0).round()) / 10.0
    } else {
        0.0
    };
    let healthy_pct = if total_accounts > 0 {
        ((active_accounts as f64 / total_accounts as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };

    json!({
        "totalPools": total_pools,
        "enabledPools": enabled_pools,
        "onlinePools": online_pools,
        "customPools": custom_pools,
        "onlineCustomPools": online_custom_pools,
        "relayUpstreams": relay_upstreams,
        "enabledRelayUpstreams": enabled_relay_upstreams,
        "onlineRelayUpstreams": online_relay_upstreams,
        "balanceNodes": balance_nodes,
        "totalBalanceUsd": round_usd(total_balance_usd),
        "lowBalanceNodes": low_balance_nodes,
        "totalAccounts": total_accounts,
        "activeAccounts": active_accounts,
        "limitedAccounts": limited_accounts,
        "abnormalAccounts": abnormal_accounts,
        "disabledAccounts": disabled_accounts,
        "healthyPct": healthy_pct,
        "remainingQuota": remaining_quota,
        "unlimitedCount": unlimited_count,
        "unknownCount": unknown_count,
        "inflight": inflight,
        "slotLimit": slot_limit,
        "availableSlots": available_slots,
        "accountInflight": account_inflight,
        "accountSlotLimit": account_slot_limit,
        "total24h": total_24h,
        "success24h": success_24h,
        "failed24h": failed_24h,
        "rejected24h": rejected_24h,
        "validSuccessPct24h": valid_pct,
        "avgDurationSec24h": avg_dur_sec,
    })
}

pub fn standard_pool_schema_example() -> Value {
    json!({
        "schema": "aigate-pool-v2",
        "name": "Custom Declarative Pool Example",
        "status": { "level": "ok", "badge": "Healthy 95%" },
        "dispatch": { "healthy": true, "available_slots": 482, "slot_limit": 500 },
        "progress": {
            "label": "Node Distribution",
            "total": 1000,
            "segments": [
                { "label": "Active", "value": 950, "tone": "ok" },
                { "label": "Cooling", "value": 38, "tone": "warn" },
                { "label": "Abnormal", "value": 12, "tone": "danger" }
            ]
        },
        "metrics": [
            { "label": "Active Nodes", "value": "950", "sub": "Ready", "tone": "ok" },
            { "label": "Remaining Balance", "value": "$128.50", "sub": "Today -$12.30", "tone": "purple" },
            { "label": "Free Slots", "value": "482 / 500", "sub": "18 in-flight", "tone": "info" },
            { "label": "24h Success", "value": "99.4%", "sub": "12,500 calls", "tone": "ok" }
        ],
        "rows": [
            { "title": "Cluster A", "leftSub": "600 nodes", "right": "580 active / 20 cooling" }
        ],
        "footer": { "left": "aigate-pool-v2 (v1 accounts/concurrency also supported)" }
    })
}

const POOL_MAPPING_PRESETS_JSON: &str = include_str!("../../examples/pools/pool-mapping-presets.json");

pub fn pool_mapping_presets_json() -> Value {
    serde_json::from_str(POOL_MAPPING_PRESETS_JSON).unwrap_or_else(|_| json!([]))
}

pub async fn fetch_upstream_model_list(
    http: &Client,
    origin: &str,
    api_keys: &[String],
) -> std::result::Result<Vec<String>, String> {
    let base = origin.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("上游地址不能为空".into());
    }
    let mut keys_to_try: Vec<&str> = Vec::new();
    for k in api_keys {
        let t = k.trim();
        if !t.is_empty() && !keys_to_try.contains(&t) {
            keys_to_try.push(t);
        }
    }
    if keys_to_try.is_empty() {
        keys_to_try.push("");
    }

    let extract_ids = |v: &Value| -> Vec<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<String> = Vec::new();
        let mut push_raw = |raw: &str| {
            let trimmed = raw.trim();
            let clean = trimmed.strip_prefix("models/").unwrap_or(trimmed).trim();
            if !clean.is_empty() && seen.insert(clean.to_ascii_lowercase()) {
                out.push(clean.to_string());
            }
        };
        if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|s| s.as_str()) {
                    push_raw(id);
                } else if let Some(s) = item.as_str() {
                    push_raw(s);
                }
            }
        }
        if let Some(arr) = v.get("models").and_then(|x| x.as_array()) {
            for item in arr {
                let raw = item
                    .get("id")
                    .or_else(|| item.get("name"))
                    .and_then(|s| s.as_str())
                    .or_else(|| item.as_str())
                    .unwrap_or("");
                push_raw(raw);
            }
        }
        out.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
        out
    };

    let mut last_err = String::new();
    let mut v1_not_found = false;
    let v1_url = format!("{}/v1/models", base);
    for key in &keys_to_try {
        let mut req = http.get(&v1_url).timeout(Duration::from_secs(8));
        if !key.is_empty() {
            req = req.bearer_auth(*key);
        }
        match req.send().await {
            Ok(resp) => {
                let st = resp.status();
                if st.is_success() {
                    match resp.json::<Value>().await {
                        Ok(v) => {
                            let list = extract_ids(&v);
                            if !list.is_empty() {
                                return Ok(list);
                            }
                            last_err = "上游 /v1/models 返回空列表".into();
                        }
                        Err(e) => {
                            last_err = format!("解析 /v1/models 响应失败: {}", e);
                        }
                    }
                    break;
                } else if st.as_u16() == 404 {
                    v1_not_found = true;
                    last_err = "HTTP 404 (/v1/models)".into();
                    break;
                } else if st.as_u16() == 401 || st.as_u16() == 403 {
                    last_err = format!("HTTP {} 鉴权失败，请检查业务 API Key", st.as_u16());
                    continue;
                } else {
                    last_err = format!("上游返回 HTTP {}", st.as_u16());
                    break;
                }
            }
            Err(e) => {
                last_err = format!("连接上游失败: {}", e);
                break;
            }
        }
    }

    if v1_not_found {
        let v1b_url = format!("{}/v1beta/models", base);
        for key in &keys_to_try {
            let mut req = http.get(&v1b_url).timeout(Duration::from_secs(8));
            if !key.is_empty() {
                req = req.header("x-goog-api-key", *key).bearer_auth(*key);
            }
            match req.send().await {
                Ok(resp) => {
                    let st = resp.status();
                    if st.is_success() {
                        match resp.json::<Value>().await {
                            Ok(v) => {
                                let list = extract_ids(&v);
                                if !list.is_empty() {
                                    return Ok(list);
                                }
                                last_err = "上游 /v1beta/models 返回空列表".into();
                            }
                            Err(e) => {
                                last_err = format!("解析 /v1beta/models 响应失败: {}", e);
                            }
                        }
                        break;
                    } else if st.as_u16() == 401 || st.as_u16() == 403 {
                        last_err = format!("HTTP {} 鉴权失败，请检查业务 API Key", st.as_u16());
                        continue;
                    } else {
                        last_err = format!("上游返回 HTTP {}", st.as_u16());
                        break;
                    }
                }
                Err(e) => {
                    last_err = format!("连接上游失败: {}", e);
                    break;
                }
            }
        }
    }

    Err(if last_err.is_empty() {
        "未能拉取到模型列表".into()
    } else {
        last_err
    })
}

pub async fn probe_upstream_supported_models(
    http: &Client,
    origin: &str,
    api_keys: &[String],
    try_gemini_v1beta: bool,
) -> Option<HashSet<String>> {
    let base = origin.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let mut keys_to_try: Vec<&str> = Vec::new();
    for k in api_keys {
        let t = k.trim();
        if !t.is_empty() && !keys_to_try.contains(&t) {
            keys_to_try.push(t);
        }
    }
    if keys_to_try.is_empty() {
        keys_to_try.push("");
    }

    let parse_models_json = |v: &Value| -> HashSet<String> {
        let mut out = HashSet::new();
        if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|s| s.as_str()) {
                    let clean = id.trim().strip_prefix("models/").unwrap_or(id.trim()).to_ascii_lowercase();
                    if !clean.is_empty() {
                        out.insert(clean);
                    }
                }
            }
        }
        if let Some(arr) = v.get("models").and_then(|x| x.as_array()) {
            for item in arr {
                let raw = item
                    .get("id")
                    .or_else(|| item.get("name"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                let clean = raw.trim().strip_prefix("models/").unwrap_or(raw.trim()).to_ascii_lowercase();
                if !clean.is_empty() {
                    out.insert(clean);
                }
            }
        }
        out
    };

    let v1_url = format!("{}/v1/models", base);
    let mut v1_not_found = false;
    for key in &keys_to_try {
        let mut r1 = http.get(&v1_url).timeout(Duration::from_secs(4));
        if !key.is_empty() {
            r1 = r1.bearer_auth(key);
        }
        if let Ok(resp) = r1.send().await {
            let st = resp.status();
            if st.is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    let set = parse_models_json(&v);
                    if !set.is_empty() {
                        return Some(set);
                    }
                }
                break;
            } else if st.as_u16() == 404 {
                v1_not_found = true;
                break;
            } else if st.as_u16() == 401 || st.as_u16() == 403 {
                continue;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    if try_gemini_v1beta && v1_not_found {
        let v1b_url = format!("{}/v1beta/models", base);
        for key in &keys_to_try {
            let mut r2 = http.get(&v1b_url).timeout(Duration::from_secs(4));
            if !key.is_empty() {
                r2 = r2.header("x-goog-api-key", *key).bearer_auth(*key);
            }
            if let Ok(resp) = r2.send().await {
                let st = resp.status();
                if st.is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        let set = parse_models_json(&v);
                        if !set.is_empty() {
                            return Some(set);
                        }
                    }
                    break;
                } else if st.as_u16() == 401 || st.as_u16() == 403 {
                    continue;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }
    None
}

pub fn spawn_background_pollers(ops: Arc<OpsState>) {
    let ops_sync = ops.clone();
    tokio::spawn(async move {
        ops_sync.refresh_upstream_models().await;
        let mut tick_idx = 0u64;
        let mut prev_backfilling = true;
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            let backfilling = ops_sync.any_site_backfill_pending();
            let poll_sites = backfilling || (tick_idx % 2 == 0);
            let full_history = tick_idx % 20 == 0;
            let refresh_pools = tick_idx % 3 == 0;
            // Probe upstream `/v1/models` once at startup, on route/pool edits, and every 30 minutes
            // in steady state so upstream request logs are not flooded with `/v1/models` checks.
            let refresh_models = tick_idx > 0 && tick_idx % 600 == 0;
            tick_idx = tick_idx.wrapping_add(1);
            if poll_sites {
                ops_sync.poll_native_sites(full_history).await;
            }
            if refresh_pools {
                ops_sync.refresh_all_pools().await;
                ops_sync.expire_stale_fallback_leases();
            }
            if refresh_models {
                ops_sync.refresh_upstream_models().await;
            }
            let now_backfilling = ops_sync.any_site_backfill_pending();
            let just_finished_bf = prev_backfilling && !now_backfilling;
            prev_backfilling = now_backfilling;
            if (full_history && tick_idx > 1) || just_finished_bf {
                let ops_snap = ops_sync.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    ops_snap.save_runtime_snapshots();
                })
                .await;
            }
        }
    });

    let ops_patrol = ops;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            ops_patrol.patrol_alerts().await;
        }
    });
}

fn u64_at(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f.max(0.0) as u64)))
        .unwrap_or(0)
}

fn str_at(v: &Value, key: &str, def: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or(def)
        .to_string()
}

pub fn merge_snapshots_map(entries: &[PoolConfigEntry], map: &HashMap<String, PoolSnapshot>) -> Vec<PoolSnapshot> {
    entries
        .iter()
        .map(|e| map.get(&e.id).cloned().unwrap_or_else(|| PoolSnapshot::empty_from_cfg(e)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub2api_wallet_mode_parses_balance_today_and_total_usage() {
        let payload = json!({
            "isValid": true,
            "status": "active",
            "mode": "unrestricted",
            "balance": 216.07,
            "unit": "USD",
            "usage": {
                "today": { "actual_cost": 103.175, "requests": 1420 },
                "total": { "actual_cost": 386.925, "requests": 5320 }
            }
        });
        let bal = parse_sub2api_usage_json(&payload, 50.0).unwrap().unwrap();
        assert!(bal.supported);
        assert!(!bal.unlimited);
        assert_eq!(bal.remaining_usd, 216.07);
        assert_eq!(bal.today_used_usd, 103.18);
        assert_eq!(bal.used_usd, 386.93);
        assert_eq!(bal.total_usd, 603.0);
        assert!(!bal.low_alert);
    }

    #[test]
    fn sub2api_quota_mode_parses_limit_used_and_today() {
        let payload = json!({
            "mode": "quota_limited",
            "isValid": true,
            "status": "active",
            "remaining": 7.5,
            "quota": { "limit": 50.0, "used": 42.5, "remaining": 7.5, "unit": "USD" },
            "usage": {
                "today": { "cost": 4.25 }
            }
        });
        let bal = parse_sub2api_usage_json(&payload, 10.0).unwrap().unwrap();
        assert!(bal.supported);
        assert!(!bal.unlimited);
        assert_eq!(bal.remaining_usd, 7.5);
        assert_eq!(bal.used_usd, 42.5);
        assert_eq!(bal.total_usd, 50.0);
        assert_eq!(bal.today_used_usd, 4.25);
        assert!(bal.low_alert);
    }

    #[test]
    fn newapi_user_self_parses_personal_account_balance() {
        let payload = json!({
            "success": true,
            "data": {
                "id": 42,
                "username": "alice",
                "group": "vip",
                "quota": 16_250_000,
                "used_quota": 8_750_000,
                "request_count": 320
            }
        });
        let bal = parse_newapi_user_self_json(&payload, 50.0).unwrap();
        assert!(bal.supported);
        assert!(!bal.unlimited);
        assert_eq!(bal.remaining_usd, 32.5);
        assert_eq!(bal.used_usd, 17.5);
        assert_eq!(bal.total_usd, 50.0);
        assert_eq!(bal.source, "new-api-user-self");
        assert_eq!(bal.token_name, "alice");
        assert!(bal.low_alert);
    }

    #[test]
    fn newapi_token_usage_resolves_user_quota_for_unlimited_key() {
        let payload = json!({
            "code": true,
            "message": "ok",
            "data": {
                "object": "token_usage",
                "name": "demo-grok-image",
                "total_available": 0,
                "total_used": 21_855_000,
                "total_granted": 21_855_000,
                "unlimited_quota": true,
                "user_quota": {
                    "total_available": 5_017_216_200i64,
                    "total_used": 32_283_800i64
                }
            }
        });
        let bal = parse_newapi_token_usage_json(&payload, 100.0).unwrap();
        assert!(bal.supported);
        assert!(!bal.unlimited);
        assert_eq!(bal.remaining_usd, 10034.43);
        assert_eq!(bal.used_usd, 64.57);
        assert_eq!(bal.total_usd, 10099.0);
        assert_eq!(bal.source, "new-api-user-quota");
        assert_eq!(bal.token_name, "demo-grok-image");
        assert!(!bal.low_alert);
    }

    #[test]
    fn account_pool_synthesizes_unified_declarative_display() {
        let acc = PoolAccountsStat {
            total: 1000,
            active: 850,
            limited: 120,
            abnormal: 20,
            disabled: 10,
            remaining_quota: 42000,
            unlimited_count: 0,
            unknown_count: 0,
            last_checked_at: String::new(),
        };
        let conc = PoolConcurrencyStat {
            inflight: 12,
            slot_limit: 200,
            available_slots: 188,
            account_slot_limit: 850,
            account_concurrency: 1,
            ..Default::default()
        };
        let tr = PoolTraffic24hStat {
            total: 5200,
            success: 5150,
            failed: 50,
            rejected: 0,
            valid_success_pct: 99.04,
            avg_duration_sec: 28.4,
        };
        let disp = build_account_pool_display(&acc, &conc, &tr, &[]).expect("must build display");
        assert_eq!(disp.badge_tone, "ok");
        assert_eq!(disp.metrics.len(), 3);
        assert!(disp.progress.is_some());
        assert_eq!(disp.progress.unwrap().segments.len(), 3);
        assert_eq!(disp.rows.len(), 1);
    }

    #[test]
    fn newapi_billing_balance_resolves_account_remaining_usd() {
        let payload = json!({
            "account": { "remaining": 3002, "used": 48.5 },
            "available_balance": 3002,
            "currency": "USD",
            "key": { "unlimited": true, "used": 0 }
        });
        let bal = parse_newapi_billing_balance_json(&payload, 100.0).unwrap();
        assert!(bal.supported);
        assert!(!bal.unlimited);
        assert_eq!(bal.remaining_usd, 3002.0);
        assert_eq!(bal.used_usd, 48.5);
        assert_eq!(bal.total_usd, 3050.5);
        assert_eq!(bal.source, "new-api-billing-balance");
        assert!(!bal.low_alert);
    }
}
