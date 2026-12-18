pub mod feishu;
pub mod newapi;
pub mod poller;
pub mod ui;
pub mod updater;

use crate::config::{apply_controls_patch, verify_secret_constant_time, AppConfig, SERVICE_NAME, SERVICE_VERSION};
use crate::ops::feishu::{cst_midnight_ms, decrypt_feishu_payload, format_cst_time, now_unix_ms, FeishuNotifier};
use crate::ops::newapi::NewApiLogPoller;
use crate::ops::poller::{
    load_initial_pools, mask_origin_display, merge_snapshots_map, poll_single_pool, pool_mapping_presets_json,
    save_pools_to_disk, standard_pool_schema_example, summarize_pools, validate_pool_origin_url, PoolConfigEntry,
    PoolSnapshot,
};
use crate::ops::ui::{
    default_logo_png, default_logo_svg, render_dashboard_html, render_login_html, render_status_disabled_html,
};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dashmap::DashMap;
use hmac::{Hmac, Mac};
use parking_lot::{Mutex, RwLock};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;
const OPS_SESSION_COOKIE_NAME: &str = "aigate_ops_session";
const OPS_SESSION_TTL_SEC: i64 = 30 * 86_400;

pub const MINUTE_RING_SIZE: usize = 1440;
pub const BUILD_ID: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_GITHUB_REPO: &str = "yukkcat/aigate";

static PROCESS_INSTANCE_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Unique per-process boot identifier exposed in `/healthz` so SO_REUSEPORT overlap
/// verification can distinguish the newly spawned container from the draining one even
/// during same-version restarts.
pub fn instance_id() -> &'static str {
    PROCESS_INSTANCE_ID.get_or_init(|| {
        let suffix = Uuid::new_v4().simple().to_string();
        format!("p{}-{}", std::process::id(), &suffix[..8])
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawCounter {
    pub total: u64,
    pub ok2xx: u64,
    pub s400: u64,
    pub s451: u64,
    pub s429: u64,
    pub s5xx: u64,
    pub ok_dur_sum_ms: u64,
    pub ok_dur_count: u64,
    pub max_lat_ms: u64,
}

impl RawCounter {
    pub fn record(&mut self, status: u16, dur_ms: u64) {
        self.total += 1;
        if (200..300).contains(&status) {
            self.ok2xx += 1;
            self.ok_dur_sum_ms += dur_ms;
            self.ok_dur_count += 1;
            if dur_ms > self.max_lat_ms {
                self.max_lat_ms = dur_ms;
            }
        } else if status == 451 {
            self.s451 += 1;
        } else if status == 429 {
            self.s429 += 1;
        } else if status >= 500 || status == 0 {
            self.s5xx += 1;
        } else if status >= 400 {
            self.s400 += 1;
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.total += other.total;
        self.ok2xx += other.ok2xx;
        self.s400 += other.s400;
        self.s451 += other.s451;
        self.s429 += other.s429;
        self.s5xx += other.s5xx;
        self.ok_dur_sum_ms += other.ok_dur_sum_ms;
        self.ok_dur_count += other.ok_dur_count;
        if other.max_lat_ms > self.max_lat_ms {
            self.max_lat_ms = other.max_lat_ms;
        }
    }

    pub fn finalize(&self, window_sec: u64) -> Value {
        let valid_total = self.ok2xx + self.s429 + self.s5xx;
        let valid_pct = if valid_total > 0 {
            ((self.ok2xx as f64 / valid_total as f64) * 10000.0).round() / 100.0
        } else {
            100.0
        };
        let avg_ms = if self.ok_dur_count > 0 {
            self.ok_dur_sum_ms / self.ok_dur_count
        } else {
            0
        };
        let max_ms = self.max_lat_ms.max(avg_ms);
        let rpm = if window_sec > 0 {
            (((self.total as f64) * 60.0 / (window_sec as f64)) * 10.0).round() / 10.0
        } else {
            0.0
        };
        json!({
            "total": self.total,
            "rpm": rpm,
            "ok2xx": self.ok2xx,
            "s400": self.s400,
            "s451": self.s451,
            "s429": self.s429,
            "s5xx": self.s5xx,
            "errCount": self.s429 + self.s5xx,
            "validTotal": valid_total,
            "validSuccessPct": valid_pct,
            "avgLatencyMs": avg_ms,
            "avgLatencySec": ((avg_ms as f64) / 100.0).round() / 10.0,
            "maxLatencyMs": max_ms,
            "maxLatencySec": ((max_ms as f64) / 100.0).round() / 10.0,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MinuteBucket {
    pub min_id: i64,
    pub start_ms: i64,
    pub by_route: HashMap<String, RawCounter>,
    pub by_route_model: HashMap<String, HashMap<String, RawCounter>>,
    pub fb_triggered: u64,
    pub fb_rescued: u64,
    pub fb_failed: u64,
    pub fb_cap_skipped: u64,
    pub fb_dur_sum_ms: u64,
    pub fb_dur_cnt: u64,
    pub primary_direct_ok: u64,
    pub primary_dur_sum_ms: u64,
    pub url_repaired: u64,
    pub size_shrink: u64,
}

impl MinuteBucket {
    fn reset(&mut self, min_id: i64) {
        self.min_id = min_id;
        self.start_ms = min_id * 60_000;
        self.by_route.clear();
        self.by_route_model.clear();
        self.fb_triggered = 0;
        self.fb_rescued = 0;
        self.fb_failed = 0;
        self.fb_cap_skipped = 0;
        self.fb_dur_sum_ms = 0;
        self.fb_dur_cnt = 0;
        self.primary_direct_ok = 0;
        self.primary_dur_sum_ms = 0;
        self.url_repaired = 0;
        self.size_shrink = 0;
    }
}

#[derive(Default, Serialize, Deserialize)]
struct SiteTelemetry {
    ring: Vec<MinuteBucket>,
    #[serde(skip)]
    inflight_by_route: HashMap<String, u64>,
    #[serde(default)]
    peak_by_route: HashMap<String, u64>,
    #[serde(skip)]
    inflight_by_route_model: HashMap<String, HashMap<String, u64>>,
    #[serde(skip)]
    inflight_by_group: HashMap<String, u64>,
    #[serde(default)]
    peak_by_group: HashMap<String, u64>,
    #[serde(skip)]
    inflight_by_group_model: HashMap<String, HashMap<String, u64>>,
    #[serde(default)]
    seen_gateway_groups: HashSet<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UpstreamMinuteBucket {
    total: u64,
    ok: u64,
    s400: u64,
    s429: u64,
    s451: u64,
    s5xx: u64,
    timeout: u64,
    fb_out: u64,
    fb_rescued: u64,
    fb_rescue_fail: u64,
    dur_sum_ms: u64,
    dur_cnt: u64,
    max_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UpstreamNodeStats {
    #[serde(default)]
    minutes: std::collections::BTreeMap<i64, UpstreamMinuteBucket>,
    #[serde(default)]
    last_error: String,
    #[serde(default)]
    last_error_ms: i64,
    #[serde(skip)]
    inflight: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ChannelMinuteBucket {
    total: u64,
    ok: u64,
    s400: u64,
    s429: u64,
    s451: u64,
    s5xx: u64,
    primary_total: u64,
    primary_ok: u64,
    primary_400: u64,
    primary_451: u64,
    fb_triggered: u64,
    fb_rescued: u64,
    fb_failed: u64,
    dur_sum_ms: u64,
    dur_cnt: u64,
    max_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ChannelRouteStats {
    #[serde(default)]
    minutes: std::collections::BTreeMap<i64, ChannelMinuteBucket>,
    #[serde(default)]
    last_error: String,
    #[serde(default)]
    last_error_ms: i64,
    #[serde(skip)]
    inflight: u64,
}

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

#[derive(Default, Serialize, Deserialize)]
struct PersistedOpsSnapshot {
    sites: HashMap<String, SiteTelemetry>,
    #[serde(default)]
    events: Vec<OpsEvent>,
    #[serde(default)]
    upstream_stats: HashMap<String, UpstreamNodeStats>,
    #[serde(default)]
    channel_stats: HashMap<String, ChannelRouteStats>,
}

impl SiteTelemetry {
    fn new() -> Self {
        Self {
            ring: (0..MINUTE_RING_SIZE).map(|_| MinuteBucket::default()).collect(),
            inflight_by_route: HashMap::new(),
            peak_by_route: HashMap::new(),
            inflight_by_route_model: HashMap::new(),
            inflight_by_group: HashMap::new(),
            peak_by_group: HashMap::new(),
            inflight_by_group_model: HashMap::new(),
            seen_gateway_groups: HashSet::new(),
        }
    }

    fn slot_mut(&mut self, min_id: i64) -> &mut MinuteBucket {
        let idx = (min_id.rem_euclid(MINUTE_RING_SIZE as i64)) as usize;
        let b = &mut self.ring[idx];
        if b.min_id != min_id {
            b.reset(min_id);
        }
        b
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpsEvent {
    pub time: String,
    pub kind: String,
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

#[derive(Debug, Clone)]
struct FallbackLease {
    site: String,
    group: String,
    #[allow(dead_code)]
    model: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteCatalogItem {
    pub id: String,
    pub label: String,
    pub path: String,
    pub upstream: String,
    pub family: String,
    #[serde(rename = "inDrawGroup")]
    pub in_draw_group: bool,
    #[serde(rename = "isGen")]
    pub is_gen: bool,
    pub weight: i32,
    pub desc: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct NativeMinutePoint {
    pub(crate) total: u64,
    pub(crate) ok: u64,
    pub(crate) s400: u64,
    pub(crate) s451: u64,
    pub(crate) err: u64,
    pub(crate) lat_sum_ms: u64,
    pub(crate) lat_cnt: u64,
    pub(crate) max_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct NativeSiteState {
    pub(crate) connected: bool,
    pub(crate) last_error: String,
    pub(crate) peak_active: u64,
    pub(crate) groups: Vec<Value>,
    pub(crate) discovered_groups: Vec<crate::ops::newapi::DiscoveredSiteGroup>,
    pub(crate) minute_map: HashMap<i64, HashMap<String, (RouteCatalogItem, NativeMinutePoint)>>,
}

#[derive(Debug, Clone)]
struct IncidentRecord {
    started_at_ms: i64,
    last_alert_ms: i64,
    active: bool,
}

#[derive(Debug, Clone)]
struct RecentGroupError {
    ts_ms: i64,
    site: String,
    group: String,
    model: String,
    summary: String,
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
            if let (Some(ts), Some(te)) = (lower_head.find("<title>"), text.to_ascii_lowercase().find("</title>")) {
                let start = ts + 7;
                if te > start && te <= text.len() {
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
        if let Some(idx) = extracted.to_ascii_lowercase().find(marker) {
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

#[derive(Debug, Clone)]
pub struct ResolvedFallbackCandidate {
    pub origin: String,
    pub api_key: String,
    pub label: String,
    pub self_pool_semantics: bool,
    pub model_map: HashMap<String, String>,
    pub pool_id: Option<String>,
}

pub struct OpsState {
    pub cfg: Arc<AppConfig>,
    pub http: Client,
    pub feishu: FeishuNotifier,
    newapi_poller: NewApiLogPoller,
    sites: Mutex<HashMap<String, SiteTelemetry>>,
    native_sites: RwLock<HashMap<String, NativeSiteState>>,
    incidents: Mutex<HashMap<String, IncidentRecord>>,
    fault_hits: Mutex<HashMap<String, VecDeque<i64>>>,
    patrol_streaks: Mutex<HashMap<String, u32>>,
    recent_group_errors: Mutex<VecDeque<RecentGroupError>>,
    leases: Mutex<HashMap<String, FallbackLease>>,
    events: Mutex<VecDeque<OpsEvent>>,
    shrinks: Mutex<VecDeque<ShrinkRecord>>,
    pools_cfg: RwLock<Vec<PoolConfigEntry>>,
    pool_snaps: RwLock<HashMap<String, PoolSnapshot>>,
    upstream_models: RwLock<HashMap<String, HashSet<String>>>,
    upstream_stats: Mutex<HashMap<String, UpstreamNodeStats>>,
    channel_stats: Mutex<HashMap<String, ChannelRouteStats>>,
    low_balance_alerts: Mutex<HashMap<String, i64>>,
    pool_rr_cursor: AtomicUsize,
    seen_groups: DashMap<String, String>,
    seen_models: DashMap<String, AtomicU64>,
    seen_group_models: DashMap<String, DashMap<String, AtomicU64>>,
    attributed_group_peaks: DashMap<(String, String), u64>,
    snapshot_cache: DashMap<(String, usize), (i64, Value)>,
    stats_http_cache: DashMap<(String, usize, bool), (i64, Bytes)>,
    update_check_cache: Mutex<Option<(i64, Value)>>,
    self_updater: Arc<updater::SelfUpdaterState>,
    catalog: Vec<RouteCatalogItem>,
    logo_bytes: Vec<u8>,
}

impl OpsState {
    pub fn new(cfg: Arc<AppConfig>, http: Client) -> Arc<Self> {
        let mut site_map = HashMap::new();
        for sk in ["all", "dedicated", "api"] {
            site_map.insert(sk.to_string(), SiteTelemetry::new());
        }
        let mut events_deque = VecDeque::new();
        let mut upstream_stats_map: HashMap<String, UpstreamNodeStats> = HashMap::new();
        let mut channel_stats_map: HashMap<String, ChannelRouteStats> = HashMap::new();
        let snap_path = cfg.data_dir.join("ops-telemetry-snapshot.json");
        if snap_path.exists() {
            if let Ok(raw) = fs::read_to_string(&snap_path) {
                if let Ok(persisted) = serde_json::from_str::<PersistedOpsSnapshot>(&raw) {
                    let cur_min = now_unix_ms().div_euclid(60_000);
                    let min_allowed = cur_min - (MINUTE_RING_SIZE as i64) + 1;
                    for (sk, mut st) in persisted.sites {
                        if st.ring.len() == MINUTE_RING_SIZE {
                            for b in &mut st.ring {
                                if b.min_id < min_allowed {
                                    b.reset(0);
                                }
                            }
                            site_map.insert(sk, st);
                        }
                    }
                    for ev in persisted.events.into_iter().take(60) {
                        events_deque.push_back(ev);
                    }
                    for (k, mut us) in persisted.upstream_stats {
                        us.minutes.retain(|m, _| *m >= min_allowed);
                        us.inflight = 0;
                        if !us.minutes.is_empty() || !us.last_error.is_empty() {
                            upstream_stats_map.insert(k, us);
                        }
                    }
                    for (k, mut cs) in persisted.channel_stats {
                        cs.minutes.retain(|m, _| *m >= min_allowed);
                        cs.inflight = 0;
                        if !cs.minutes.is_empty() || !cs.last_error.is_empty() {
                            channel_stats_map.insert(k, cs);
                        }
                    }
                }
            }
        }
        let feishu = FeishuNotifier::new(cfg.feishu.clone(), cfg.brand_title.clone(), http.clone());
        let initial_pools = load_initial_pools(&cfg);
        let logo_bytes = cfg
            .brand_logo_path
            .as_ref()
            .and_then(|p| fs::read(p).ok())
            .unwrap_or_else(|| default_logo_png().to_vec());

        let mut shrinks = VecDeque::new();
        for p in [
            cfg.data_dir.join("ops-shrink-records-v43.json"),
            cfg.data_dir.join("ops-shrink-records.json"),
        ] {
            if p.exists() {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(list) = serde_json::from_str::<Vec<ShrinkRecord>>(&raw) {
                        for item in list.into_iter().take(80) {
                            shrinks.push_back(item);
                        }
                        break;
                    }
                }
            }
        }

        let newapi_poller = NewApiLogPoller::new();
        let initial_monitor_sites = cfg.active_monitor_sites();
        let mut native_map = newapi_poller.load_snapshot(&cfg.data_dir, &initial_monitor_sites);
        native_map.entry("dedicated".to_string()).or_default();
        native_map.entry("api".to_string()).or_default();
        let initial_catalog = build_route_catalog_from_cfg(&cfg);

        let state = Arc::new(Self {
            cfg,
            http,
            feishu,
            newapi_poller,
            sites: Mutex::new(site_map),
            native_sites: RwLock::new(native_map),
            incidents: Mutex::new(HashMap::new()),
            fault_hits: Mutex::new(HashMap::new()),
            patrol_streaks: Mutex::new(HashMap::new()),
            recent_group_errors: Mutex::new(VecDeque::new()),
            leases: Mutex::new(HashMap::new()),
            events: Mutex::new(events_deque),
            shrinks: Mutex::new(shrinks),
            pools_cfg: RwLock::new(initial_pools),
            pool_snaps: RwLock::new(HashMap::new()),
            upstream_models: RwLock::new(HashMap::new()),
            upstream_stats: Mutex::new(upstream_stats_map),
            channel_stats: Mutex::new(channel_stats_map),
            low_balance_alerts: Mutex::new(HashMap::new()),
            pool_rr_cursor: AtomicUsize::new(0),
            seen_groups: DashMap::new(),
            seen_models: DashMap::new(),
            seen_group_models: DashMap::new(),
            attributed_group_peaks: DashMap::new(),
            snapshot_cache: DashMap::new(),
            stats_http_cache: DashMap::new(),
            update_check_cache: Mutex::new(None),
            self_updater: Arc::new(updater::SelfUpdaterState::new()),
            catalog: initial_catalog,
            logo_bytes,
        });
        poller::spawn_background_pollers(state.clone());
        updater::spawn_old_container_sweeper();
        state
    }

    pub fn normalize_site(site: &str) -> &'static str {
        match site.trim().to_ascii_lowercase().as_str() {
            "api" => "api",
            "dedicated" => "dedicated",
            _ => "all",
        }
    }

    pub fn resolve_site_id(&self, site_raw: &str) -> String {
        let s = site_raw.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("all") {
            return "all".into();
        }
        if s.eq_ignore_ascii_case("dedicated") {
            return "dedicated".into();
        }
        if s.eq_ignore_ascii_case("api") {
            return "api".into();
        }
        for ms in self.cfg.active_monitor_sites() {
            if ms.id.eq_ignore_ascii_case(s) {
                return ms.id;
            }
        }
        "all".into()
    }

    pub fn begin_request(self: &Arc<Self>, site: &str, route_id: &str) -> RequestTracker {
        self.begin_request_with_group(site, route_id, None)
    }

    pub fn begin_request_with_group(
        self: &Arc<Self>,
        site: &str,
        route_id: &str,
        native_group_name: Option<&str>,
    ) -> RequestTracker {
        let sk = Self::normalize_site(site);
        let group_id = native_group_name
            .map(|g| g.trim())
            .filter(|g| !g.is_empty())
            .map(|g| build_dynamic_native_group_def(g, "").id);
        {
            let mut guard = self.sites.lock();
            for key in ["all", sk] {
                if let Some(st) = guard.get_mut(key) {
                    let cur = st.inflight_by_route.entry(route_id.to_string()).or_insert(0);
                    *cur += 1;
                    let pk = st.peak_by_route.entry(route_id.to_string()).or_insert(0);
                    if *cur > *pk {
                        *pk = *cur;
                    }
                    if let Some(ref gid) = group_id {
                        st.seen_gateway_groups.insert(gid.clone());
                        let g_cur = st.inflight_by_group.entry(gid.clone()).or_insert(0);
                        *g_cur += 1;
                        let g_pk = st.peak_by_group.entry(gid.clone()).or_insert(0);
                        if *g_cur > *g_pk {
                            *g_pk = *g_cur;
                        }
                    }
                }
                if sk == "all" {
                    break;
                }
            }
        }
        RequestTracker {
            ops: self.clone(),
            site: sk.to_string(),
            route_id: route_id.to_string(),
            group_id,
            model: String::new(),
            started_ms: now_unix_ms(),
            finished: false,
        }
    }

    pub fn tag_request_model(&self, site: &str, route_id: &str, group_id: Option<&str>, model: &str) {
        if model.is_empty() {
            return;
        }
        let sk = Self::normalize_site(site);
        let mut guard = self.sites.lock();
        for key in ["all", sk] {
            if let Some(st) = guard.get_mut(key) {
                let m_map = st.inflight_by_route_model.entry(route_id.to_string()).or_default();
                if m_map.len() < 64 || m_map.contains_key(model) {
                    *m_map.entry(model.to_string()).or_insert(0) += 1;
                }
                if let Some(gid) = group_id {
                    let gm_map = st.inflight_by_group_model.entry(gid.to_string()).or_default();
                    if gm_map.len() < 64 || gm_map.contains_key(model) {
                        *gm_map.entry(model.to_string()).or_insert(0) += 1;
                    }
                }
            }
            if sk == "all" {
                break;
            }
        }
    }

    fn finish_request(&self, site: &str, route_id: &str, group_id: Option<&str>, model: &str, status: u16, dur_ms: u64) {
        let sk = Self::normalize_site(site);
        let min_id = now_unix_ms().div_euclid(60_000);
        let mut guard = self.sites.lock();
        for key in ["all", sk] {
            if let Some(st) = guard.get_mut(key) {
                if let Some(c) = st.inflight_by_route.get_mut(route_id) {
                    *c = c.saturating_sub(1);
                }
                if !model.is_empty() {
                    if let Some(mm) = st.inflight_by_route_model.get_mut(route_id) {
                        if let Some(mc) = mm.get_mut(model) {
                            *mc = mc.saturating_sub(1);
                        }
                    }
                }
                if let Some(gid) = group_id {
                    if let Some(gc) = st.inflight_by_group.get_mut(gid) {
                        *gc = gc.saturating_sub(1);
                    }
                    if !model.is_empty() {
                        if let Some(gmm) = st.inflight_by_group_model.get_mut(gid) {
                            if let Some(gmc) = gmm.get_mut(model) {
                                *gmc = gmc.saturating_sub(1);
                            }
                        }
                    }
                }
                let bucket = st.slot_mut(min_id);
                bucket.by_route.entry(route_id.to_string()).or_default().record(status, dur_ms);
                if !model.is_empty() {
                    let rm = bucket.by_route_model.entry(route_id.to_string()).or_default();
                    if rm.len() < 64 || rm.contains_key(model) {
                        rm.entry(model.to_string()).or_default().record(status, dur_ms);
                    }
                }
            }
            if sk == "all" {
                break;
            }
        }
    }

    pub fn record_primary_ok(&self, site: &str, dur_ms: u64, url_repaired: u64) {
        let sk = Self::normalize_site(site);
        let min_id = now_unix_ms().div_euclid(60_000);
        let mut guard = self.sites.lock();
        for key in ["all", sk] {
            if let Some(st) = guard.get_mut(key) {
                let b = st.slot_mut(min_id);
                b.primary_direct_ok += 1;
                b.primary_dur_sum_ms += dur_ms;
                b.url_repaired += url_repaired;
            }
            if sk == "all" {
                break;
            }
        }
    }

    pub fn record_size_shrink(
        &self,
        site: &str,
        route: &str,
        model: &str,
        expected_tier: &str,
        expected_min: u64,
        actual_dims: &str,
        upstream_label: &str,
        intercepted: bool,
    ) {
        let now = now_unix_ms();
        let sk = Self::normalize_site(site);
        let min_id = now.div_euclid(60_000);
        {
            let mut guard = self.sites.lock();
            for key in ["all", sk] {
                if let Some(st) = guard.get_mut(key) {
                    st.slot_mut(min_id).size_shrink += 1;
                }
                if sk == "all" {
                    break;
                }
            }
        }
        let rec = ShrinkRecord {
            time: format_cst_time(now),
            ts_ms: now,
            site: if sk == "all" { "api".into() } else { sk.into() },
            route: route.into(),
            model: model.into(),
            expected_tier: expected_tier.into(),
            expected_min,
            actual_dims: actual_dims.into(),
            upstream: self.cfg.scrubber.scrub(upstream_label, None),
            intercepted,
        };
        let mut shrinks = self.shrinks.lock();
        shrinks.push_front(rec);
        while shrinks.len() > 80 {
            shrinks.pop_back();
        }
        let vec_copy: Vec<ShrinkRecord> = shrinks.iter().cloned().collect();
        drop(shrinks);
        if let Ok(s) = serde_json::to_string(&vec_copy) {
            let _ = fs::write(self.cfg.data_dir.join("ops-shrink-records.json"), s);
        }
    }

    pub fn try_acquire_fallback_lease(self: &Arc<Self>, site: &str, group: &str, model: &str) -> Result<FallbackLeaseGuard, (usize, usize)> {
        let limit = self.cfg.controls.read().fallback_concurrency_limit;
        let now = now_unix_ms();
        let mut leases = self.leases.lock();
        leases.retain(|_, v| v.expires_at_ms > now);
        let active = leases.len();
        if limit > 0 && active >= limit {
            drop(leases);
            self.record_fallback_cap_skipped(site, group, model, active, limit);
            return Err((active, limit));
        }
        let lease_id = format!("fb_{}", Uuid::new_v4().simple());
        leases.insert(
            lease_id.clone(),
            FallbackLease {
                site: Self::normalize_site(site).to_string(),
                group: group.to_string(),
                model: model.to_string(),
                expires_at_ms: now + 330_000,
            },
        );
        Ok(FallbackLeaseGuard {
            ops: self.clone(),
            lease_id,
        })
    }

    pub fn acquire_fallback_slot_http(&self, payload: &Value) -> Value {
        let site = payload.get("site").and_then(|v| v.as_str()).unwrap_or("all");
        let group = payload.get("group").and_then(|v| v.as_str()).unwrap_or("api_banana");
        let model = payload.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let limit = self.cfg.controls.read().fallback_concurrency_limit;
        let now = now_unix_ms();
        let mut leases = self.leases.lock();
        leases.retain(|_, v| v.expires_at_ms > now);
        let active = leases.len();
        if limit > 0 && active >= limit {
            drop(leases);
            self.record_fallback_cap_skipped(site, group, model, active, limit);
            return json!({ "ok": true, "allowed": false, "active": active, "limit": limit });
        }
        let lease_id = format!("fb_{}", Uuid::new_v4().simple());
        leases.insert(
            lease_id.clone(),
            FallbackLease {
                site: Self::normalize_site(site).to_string(),
                group: group.to_string(),
                model: model.to_string(),
                expires_at_ms: now + 330_000,
            },
        );
        json!({ "ok": true, "allowed": true, "leaseId": lease_id, "active": active + 1, "limit": limit })
    }

    pub fn release_fallback_slot_id(&self, lease_id: &str) -> usize {
        let mut leases = self.leases.lock();
        leases.remove(lease_id);
        leases.len()
    }

    pub fn expire_stale_fallback_leases(&self) {
        let now = now_unix_ms();
        self.leases.lock().retain(|_, v| v.expires_at_ms > now);
    }

    fn resolve_site_label(&self, site_key: &str) -> String {
        let sk = site_key.trim();
        if sk.is_empty() || sk.eq_ignore_ascii_case("all") {
            return "共享".into();
        }
        if let Some(found) = self
            .cfg
            .active_monitor_sites()
            .into_iter()
            .find(|s| s.id.eq_ignore_ascii_case(sk))
        {
            if !found.name.trim().is_empty() {
                return found.name.trim().to_string();
            }
        }
        sk.to_string()
    }

    fn friendly_group_display(&self, site: &str, group: &str) -> String {
        let resolved_owned = self.cfg.reverse_resolve_group_alias(group);
        let resolved = resolved_owned.as_str();
        if let Some((pfx, rest)) = resolved.split_once(':') {
            return format!("{}/{}", self.resolve_site_label(pfx), rest.trim());
        }
        let sk = site.trim();
        if !sk.is_empty() && !sk.eq_ignore_ascii_case("all") {
            return format!("{}/{}", self.resolve_site_label(sk), resolved);
        }
        resolved.to_string()
    }

    pub fn record_fallback_cap_skipped(&self, site: &str, group: &str, model: &str, active: usize, limit: usize) {
        let sk = Self::normalize_site(site);
        let min_id = now_unix_ms().div_euclid(60_000);
        {
            let mut guard = self.sites.lock();
            for key in ["all", sk] {
                if let Some(st) = guard.get_mut(key) {
                    st.slot_mut(min_id).fb_cap_skipped += 1;
                }
                if sk == "all" {
                    break;
                }
            }
        }
        let g_disp = self.friendly_group_display(sk, group);
        self.push_event(
            "fallback_cap_skipped",
            &format!("兜底并发达上限跳过 ({}/{}) | {} | 模型 {}", active, limit, g_disp, model),
        );
    }

    pub fn record_fallback_end(
        &self,
        site: &str,
        group: &str,
        model: &str,
        reason: &str,
        rescued: bool,
        safety_451: bool,
        dur_ms: u64,
    ) {
        self.record_fallback_end_with_detail(site, group, model, reason, "", rescued, safety_451, dur_ms);
    }

    pub fn record_fallback_end_with_detail(
        &self,
        site: &str,
        group: &str,
        model: &str,
        reason: &str,
        fb_outcome: &str,
        rescued: bool,
        safety_451: bool,
        dur_ms: u64,
    ) {
        let sk = Self::normalize_site(site);
        let min_id = now_unix_ms().div_euclid(60_000);
        {
            let mut guard = self.sites.lock();
            for key in ["all", sk] {
                if let Some(st) = guard.get_mut(key) {
                    let b = st.slot_mut(min_id);
                    b.fb_triggered += 1;
                    if rescued {
                        b.fb_rescued += 1;
                        b.fb_dur_sum_ms += dur_ms;
                        b.fb_dur_cnt += 1;
                    } else if !safety_451 {
                        b.fb_failed += 1;
                    }
                }
                if sk == "all" {
                    break;
                }
            }
        }
        let g_disp = self.friendly_group_display(sk, group);
        let bare_grp = group.split_once(':').map(|(_, g)| g.trim()).unwrap_or(group.trim());
        if !reason.trim().is_empty() && reason != "像素缩水拦截" && reason != "size_downgrade" {
            self.record_recent_group_error_at(now_unix_ms(), sk, bare_grp, model, 0, reason);
        }
        if rescued {
            self.push_event(
                "fallback_rescued",
                &format!(
                    "兜底成功救回 `{}` ({}) | {} | {:.1}s",
                    model,
                    g_disp,
                    reason,
                    (dur_ms as f64) / 1000.0
                ),
            );
        } else if safety_451 {
            let pri_note = if reason.trim().is_empty() {
                "主渠道触发兜底".to_string()
            } else {
                format!("主渠道 {}", reason.trim())
            };
            self.push_event(
                "fallback_safety",
                &format!(
                    "兜底触发内容拦截 `{}` ({}) | {} -> 备池 HTTP 451 | {:.1}s",
                    model,
                    g_disp,
                    pri_note,
                    (dur_ms as f64) / 1000.0
                ),
            );
        } else {
            let fb_note = if fb_outcome.trim().is_empty() {
                reason.to_string()
            } else {
                format!("主渠道 {} -> 备池 {}", reason, fb_outcome.trim())
            };
            self.push_event(
                "fallback_failed",
                &format!("兜底未能救回 `{}` ({}) | {} | {:.1}s", model, g_disp, fb_note, (dur_ms as f64) / 1000.0),
            );
        }
    }

    pub fn record_recent_group_error_at(
        &self,
        ts_ms: i64,
        site: &str,
        group: &str,
        model: &str,
        status: u16,
        raw_msg: &str,
    ) {
        if status == 400 || status == 451 {
            return;
        }
        let clean_grp = group.trim();
        if clean_grp.is_empty() {
            return;
        }
        let summary = format_upstream_error_reason(status, raw_msg, &self.cfg.scrubber, None);
        if summary.is_empty() {
            return;
        }
        let now_ms = now_unix_ms();
        let cutoff = now_ms - 10 * 60_000;
        if ts_ms < cutoff {
            return;
        }
        let mut g = self.recent_group_errors.lock();
        while g.front().map_or(false, |e| e.ts_ms < cutoff) || g.len() >= 512 {
            g.pop_front();
        }
        g.push_back(RecentGroupError {
            ts_ms,
            site: Self::normalize_site(site).to_string(),
            group: clean_grp.to_string(),
            model: model.trim().to_string(),
            summary,
        });
    }

    pub fn top_recent_group_errors(
        &self,
        site: &str,
        group_keys: &[&str],
        window_ms: i64,
        limit: usize,
    ) -> Vec<String> {
        let sk = Self::normalize_site(site);
        let cutoff = now_unix_ms() - window_ms;
        let match_keys: Vec<String> = group_keys
            .iter()
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty())
            .collect();
        if match_keys.is_empty() {
            return Vec::new();
        }
        let mut counts: HashMap<String, (usize, HashMap<String, usize>)> = HashMap::new();
        {
            let g = self.recent_group_errors.lock();
            for item in g.iter() {
                if item.ts_ms < cutoff {
                    continue;
                }
                if sk != "all" && item.site != sk {
                    continue;
                }
                let ig_low = item.group.to_ascii_lowercase();
                let ig_id = build_dynamic_native_group_def(&item.group, "").id.to_ascii_lowercase();
                if !match_keys.iter().any(|mk| mk == &ig_low || mk == &ig_id) {
                    continue;
                }
                let entry = counts.entry(item.summary.clone()).or_insert_with(|| (0, HashMap::new()));
                entry.0 += 1;
                if !item.model.is_empty() {
                    *entry.1.entry(item.model.clone()).or_insert(0) += 1;
                }
            }
        }
        let mut ranked: Vec<(String, usize, Option<String>)> = counts
            .into_iter()
            .map(|(msg, (cnt, m_map))| {
                let top_m = m_map
                    .into_iter()
                    .max_by_key(|(_, c)| *c)
                    .map(|(m, _)| m);
                (msg, cnt, top_m)
            })
            .collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked
            .into_iter()
            .take(limit)
            .enumerate()
            .map(|(i, (msg, cnt, top_m))| match top_m {
                Some(m) => format!("{}. `[x{}]` `{}`（模型 `{}`）", i + 1, cnt, msg, m),
                None => format!("{}. `[x{}]` `{}`", i + 1, cnt, msg),
            })
            .collect()
    }

    pub fn push_event(&self, kind: &str, summary: &str) {
        let mut evs = self.events.lock();
        evs.push_front(OpsEvent {
            time: format_cst_time(now_unix_ms()),
            kind: kind.to_string(),
            summary: self.cfg.scrubber.scrub(summary, None),
        });
        while evs.len() > 60 {
            evs.pop_back();
        }
        drop(evs);
        self.snapshot_cache.clear();
        self.stats_http_cache.clear();
    }

    pub async fn refresh_all_pools(&self) {
        let entries = self.pools_cfg.read().clone();
        let prev_map = self.pool_snaps.read().clone();
        let mut next_map = HashMap::with_capacity(entries.len());
        let mut alerts_to_send: Vec<(String, String, f64, f64, String)> = Vec::new();
        let now_ms = now_unix_ms();
        let alert_policy = self.cfg.controls.read().alert_policy.normalized();
        let lb_cooldown_ms = (alert_policy.low_balance_cooldown_min as i64).saturating_mul(60_000);

        for entry in &entries {
            let snap = poll_single_pool(&self.http, entry, prev_map.get(&entry.id)).await;
            let is_balance_provider = matches!(entry.provider.as_str(), "new-api" | "sub2api");
            if is_balance_provider && snap.enabled && snap.connected {
                if let Some(ref bal) = snap.balance {
                    if bal.supported && !bal.unlimited && entry.low_balance_usd > 0.0 {
                        let mut guard = self.low_balance_alerts.lock();
                        if bal.low_alert {
                            let last = guard.get(&entry.id).copied().unwrap_or(0);
                            if now_ms.saturating_sub(last) >= lb_cooldown_ms {
                                guard.insert(entry.id.clone(), now_ms);
                                alerts_to_send.push((
                                    entry.name.clone(),
                                    snap.origin_display.clone(),
                                    bal.remaining_usd,
                                    entry.low_balance_usd,
                                    bal.unit.clone(),
                                ));
                            }
                        } else {
                            guard.remove(&entry.id);
                        }
                    }
                }
            }
            next_map.insert(entry.id.clone(), snap);
        }
        *self.pool_snaps.write() = next_map;

        for (name, origin_disp, rem, thr, unit) in alerts_to_send {
            let unit_sym = if unit.eq_ignore_ascii_case("USD") || unit.is_empty() {
                "$"
            } else {
                ""
            };
            self.push_event(
                "low_balance",
                &format!(
                    "上游低余额预警: {} ({}) 当前剩余 {}{:.2} < 阈值 {}{:.2}",
                    name, origin_disp, unit_sym, rem, unit_sym, thr
                ),
            );
            let can_feishu = {
                let ctrl = self.cfg.controls.read();
                ctrl.alerts_enabled
                    && ctrl.alert_policy.notify_low_balance
                    && now_ms >= ctrl.alerts_muted_until_ms
                    && self.feishu.is_configured()
            };
            if can_feishu {
                let kpis = [
                    ("上游节点", name.clone()),
                    ("当前余额", format!("{}{:.2} {}", unit_sym, rem, unit)),
                    ("预警阈值", format!("{}{:.2} {}", unit_sym, thr, unit)),
                    ("节点地址", origin_disp),
                ];
                let sections = [(
                    "建议动作",
                    vec![
                        "请尽快为该上游中转账户充值，或调整故障转移链优先级以避免业务切备失败。".to_string(),
                    ],
                )];
                let card = self.feishu.build_digest_card(
                    "orange",
                    &format!("上游低余额预警 | {}", name),
                    "余额不足",
                    "orange",
                    &kpis,
                    &sections,
                    &format!(
                        "巡检时间：{} CST（同节点 {} 分钟内免重复推送）",
                        format_cst_time(now_ms),
                        alert_policy.low_balance_cooldown_min
                    ),
                    &self.dashboard_url(),
                );
                let _ = self.feishu.send_card(card).await;
            }
        }
    }

    pub async fn refresh_upstream_models(&self) {
        let mut targets: HashMap<String, (String, Vec<String>, bool)> = HashMap::new();
        let def_fb_key = self.cfg.pick_fallback_key(None).unwrap_or_default();
        let entries = self.pools_cfg.read().clone();

        for r in self.cfg.active_routes() {
            let chain = self.effective_fallback_chain(&r);
            if chain.is_empty() {
                continue;
            }
            let is_gem = matches!(r.kind, crate::config::RouteKind::GeminiDual);
            let mut step_keys_by_origin: HashMap<String, String> = HashMap::new();
            for st in &chain {
                let so = st.origin.trim().trim_end_matches('/');
                if !so.is_empty() && !st.api_key.trim().is_empty() {
                    step_keys_by_origin.insert(so.to_ascii_lowercase(), st.api_key.trim().to_string());
                }
            }
            for (orig, _) in self.route_fallback_targets(&r) {
                let clean = orig.trim().trim_end_matches('/').to_string();
                if clean.is_empty() {
                    continue;
                }
                let mut candidate_keys: Vec<String> = Vec::new();
                if let Some(sk) = step_keys_by_origin.get(&clean.to_ascii_lowercase()) {
                    candidate_keys.push(sk.clone());
                }
                if let Some(p) = entries
                    .iter()
                    .find(|p| p.enabled && p.effective_relay_origin().eq_ignore_ascii_case(&clean))
                {
                    if !p.relay_key.trim().is_empty() && !candidate_keys.contains(&p.relay_key.trim().to_string()) {
                        candidate_keys.push(p.relay_key.trim().to_string());
                    }
                    if !p.auth_key.trim().is_empty() && !candidate_keys.contains(&p.auth_key.trim().to_string()) {
                        candidate_keys.push(p.auth_key.trim().to_string());
                    }
                    if !p.is_relay_upstream() && candidate_keys.is_empty() && !def_fb_key.trim().is_empty() {
                        candidate_keys.push(def_fb_key.trim().to_string());
                    }
                } else if candidate_keys.is_empty() && !def_fb_key.trim().is_empty() {
                    candidate_keys.push(def_fb_key.trim().to_string());
                }
                targets
                    .entry(clean.to_ascii_lowercase())
                    .and_modify(|e| {
                        for ck in &candidate_keys {
                            if !e.1.contains(ck) {
                                e.1.push(ck.clone());
                            }
                        }
                        e.2 |= is_gem;
                    })
                    .or_insert((clean, candidate_keys, is_gem));
            }
        }

        let mut discovered: Vec<(String, HashSet<String>)> = Vec::new();
        for (orig_low, (orig_url, auth_keys, is_gem)) in targets {
            if let Some(models) = poller::probe_upstream_supported_models(&self.http, &orig_url, &auth_keys, is_gem).await {
                if !models.is_empty() {
                    discovered.push((orig_low, models));
                }
            }
        }
        if !discovered.is_empty() {
            let mut guard = self.upstream_models.write();
            for (k, set) in discovered {
                guard.insert(k, set);
            }
        }
    }

    pub fn origin_supports_model(&self, origin: &str, model_name: &str, is_gemini_dual: bool) -> bool {
        self.origin_supports_model_with_map(origin, model_name, is_gemini_dual, None)
    }

    pub fn origin_supports_model_with_map(
        &self,
        origin: &str,
        model_name: &str,
        is_gemini_dual: bool,
        extra_map: Option<&HashMap<String, String>>,
    ) -> bool {
        let orig_low = origin.trim().trim_end_matches('/').to_ascii_lowercase();
        if orig_low.is_empty() {
            return false;
        }
        let norm_m = crate::config::normalize_policy_model_key(model_name).to_ascii_lowercase();
        if norm_m.is_empty() {
            return true;
        }
        let guard = self.upstream_models.read();
        let Some(set) = guard.get(&orig_low) else {
            return true;
        };
        if set.is_empty() || set.contains(&norm_m) {
            return true;
        }
        let raw_low = model_name.trim().to_ascii_lowercase();
        if set.contains(&raw_low) {
            return true;
        }
        if let Some(em) = extra_map {
            for (k, v) in em {
                let kl = k.trim().to_ascii_lowercase();
                if (kl == raw_low || kl == norm_m) && set.contains(&v.trim().to_ascii_lowercase()) {
                    return true;
                }
            }
        }
        if let Some(m3) = self.cfg.oai_primary_model_map.get(&norm_m).or_else(|| self.cfg.oai_primary_model_map.get(&raw_low)) {
            if set.contains(&m3.to_ascii_lowercase()) {
                return true;
            }
        }
        if is_gemini_dual {
            let typo_norm = crate::relay::banana::normalize_banana_model_typo(model_name).to_ascii_lowercase();
            if set.contains(&typo_norm) {
                return true;
            }
            for lookup_k in [&norm_m, &typo_norm] {
                if let Some(m1) = self.cfg.self_pool_model_map.get(lookup_k) {
                    if set.contains(&m1.to_ascii_lowercase()) {
                        return true;
                    }
                }
                if let Some(m2) = self.cfg.gemini_primary_model_map.get(lookup_k) {
                    if set.contains(&m2.to_ascii_lowercase()) {
                        return true;
                    }
                }
                if let Some(m3) = self.cfg.oai_primary_model_map.get(lookup_k) {
                    if set.contains(&m3.to_ascii_lowercase()) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Returns the configured backup chain for `rc` regardless of whether `rc.enable_fallback` is
    /// currently paused, so UI topology display and shrink-redraw can inspect/use configured targets.
    pub fn configured_fallback_chain(&self, rc: &crate::config::RouteConfig) -> Vec<crate::config::FallbackChainStep> {
        let mut steps: Vec<crate::config::FallbackChainStep> = Vec::new();
        let is_gem = matches!(rc.kind, crate::config::RouteKind::GeminiDual);

        if rc.enable_reverse_fallback {
            let rev_orig = if !rc.fallback_origin.trim().is_empty() {
                rc.fallback_origin.trim().trim_end_matches('/').to_string()
            } else {
                self.cfg.active_gemini_primary_origin()
            };
            if !rev_orig.is_empty() {
                steps.push(crate::config::FallbackChainStep {
                    origin: rev_orig.clone(),
                    label: mask_origin_display(&rev_orig, "主渠道回退"),
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                });
            }
        }

        if !rc.fallback_chain.is_empty() {
            for st in &rc.fallback_chain {
                if st.enabled && !st.is_empty_target() {
                    steps.push(st.clone());
                }
            }
            return steps;
        }

        if rc.is_self_pool && !rc.enable_reverse_fallback && rc.fallback_pools.is_empty() {
            return steps;
        }

        if !rc.enable_reverse_fallback && !rc.is_self_pool {
            let has_fb_orig = !rc.fallback_origin.trim().is_empty() || !self.cfg.active_fallback_origin().is_empty();
            let has_key_if_gem = !is_gem || self.cfg.pick_fallback_key(None).is_some() || !rc.fallback_origin.trim().is_empty();
            if (rc.enable_fallback || !rc.fallback_origin.trim().is_empty()) && has_fb_orig && has_key_if_gem {
                let orig = if !rc.fallback_origin.trim().is_empty() {
                    rc.fallback_origin.trim().trim_end_matches('/').to_string()
                } else {
                    self.cfg.active_fallback_origin()
                };
                if !orig.is_empty() {
                    let entries = self.pools_cfg.read();
                    let lbl = entries
                        .iter()
                        .find(|p| p.enabled && p.effective_relay_origin().eq_ignore_ascii_case(&orig))
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| mask_origin_display(&orig, ""));
                    steps.push(crate::config::FallbackChainStep {
                        origin: orig,
                        label: lbl,
                        self_pool_semantics: true,
                        enabled: true,
                        ..Default::default()
                    });
                }
            }
        }

        if !rc.fallback_pools.is_empty() {
            let entries = self.pools_cfg.read();
            let allow_all = rc
                .fallback_pools
                .iter()
                .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("auto"));
            let mut by_priority: BTreeMap<i32, Vec<String>> = BTreeMap::new();
            for e in entries.iter() {
                if !e.enabled {
                    continue;
                }
                let matched = allow_all
                    || rc
                        .fallback_pools
                        .iter()
                        .any(|pid| pid.trim() == e.id || pid.trim().eq_ignore_ascii_case(&e.name));
                if matched {
                    by_priority.entry(e.priority).or_default().push(e.id.clone());
                }
            }
            for (_, pids) in by_priority {
                if !pids.is_empty() {
                    steps.push(crate::config::FallbackChainStep {
                        pools: pids,
                        self_pool_semantics: true,
                        enabled: true,
                        ..Default::default()
                    });
                }
            }
        }

        steps
    }

    /// Returns the active ordered failover chain for `rc` (empty if error failover is paused).
    pub fn effective_fallback_chain(&self, rc: &crate::config::RouteConfig) -> Vec<crate::config::FallbackChainStep> {
        if !rc.enable_fallback && !rc.enable_reverse_fallback {
            return Vec::new();
        }
        self.configured_fallback_chain(rc)
    }

    pub fn is_commercial_relay_origin(&self, origin: &str) -> bool {
        let clean = origin.trim().trim_end_matches('/');
        if clean.is_empty() {
            return false;
        }
        self.pools_cfg
            .read()
            .iter()
            .any(|p| p.enabled && p.is_relay_upstream() && p.effective_relay_origin().eq_ignore_ascii_case(clean))
    }

    pub fn resolve_step_candidate(
        &self,
        step: &crate::config::FallbackChainStep,
        exclude_origins: &[String],
        model_name: &str,
        is_gemini_dual: bool,
        prev_key: Option<&str>,
    ) -> Option<ResolvedFallbackCandidate> {
        if !step.enabled || step.is_empty_target() {
            return None;
        }
        if !model_name.trim().is_empty() && !step.matches_model(model_name, &self.cfg, is_gemini_dual) {
            return None;
        }
        if !step.pools.is_empty() {
            let extra_mm = if step.model_map.is_empty() { None } else { Some(&step.model_map) };
            let (pid, orig, key) = self.select_best_pool_for_model_with_map(
                &step.pools,
                exclude_origins,
                model_name,
                is_gemini_dual,
                extra_mm,
            )?;
            let (pool_lbl, mut merged_map) = {
                let entries = self.pools_cfg.read();
                entries
                    .iter()
                    .find(|e| e.id == pid)
                    .map(|e| (e.name.clone(), e.model_map.clone()))
                    .unwrap_or_else(|| (pid.clone(), HashMap::new()))
            };
            for (k, v) in &step.model_map {
                merged_map.insert(k.clone(), v.clone());
            }
            let lbl = if step.label.trim().is_empty() { pool_lbl } else { step.label.trim().to_string() };
            return Some(ResolvedFallbackCandidate {
                origin: orig,
                api_key: key,
                label: lbl,
                self_pool_semantics: step.self_pool_semantics,
                model_map: merged_map,
                pool_id: Some(pid),
            });
        }

        let orig = step.origin.trim().trim_end_matches('/').to_string();
        if orig.is_empty() || exclude_origins.iter().any(|ex| ex.eq_ignore_ascii_case(&orig)) {
            return None;
        }
        let matched_pool = {
            let entries = self.pools_cfg.read();
            entries
                .iter()
                .find(|e| e.enabled && e.effective_relay_origin().eq_ignore_ascii_case(&orig))
                .cloned()
        };
        let mut merged_map = matched_pool
            .as_ref()
            .map(|p| p.model_map.clone())
            .unwrap_or_default();
        for (k, v) in &step.model_map {
            merged_map.insert(k.clone(), v.clone());
        }
        let map_opt = if merged_map.is_empty() { None } else { Some(&merged_map) };
        let explicit_pool_allow = matched_pool
            .as_ref()
            .map_or(false, |p| p.has_explicit_model_allowlist() && p.allows_model(model_name, &self.cfg, is_gemini_dual));
        if !model_name.trim().is_empty()
            && !explicit_pool_allow
            && !self.origin_supports_model_with_map(&orig, model_name, is_gemini_dual, map_opt)
        {
            return None;
        }
        let key = if !step.api_key.trim().is_empty() {
            step.api_key.trim().to_string()
        } else if let Some(pk) = matched_pool
            .as_ref()
            .map(|p| p.effective_relay_key())
            .filter(|k| !k.is_empty())
        {
            pk
        } else if step.self_pool_semantics {
            self.cfg.pick_fallback_key(prev_key).unwrap_or_default()
        } else {
            String::new()
        };
        let lbl = if !step.label.trim().is_empty() {
            step.label.trim().to_string()
        } else if let Some(ref p) = matched_pool {
            p.name.clone()
        } else {
            mask_origin_display(&orig, "")
        };
        Some(ResolvedFallbackCandidate {
            origin: orig,
            api_key: key,
            label: lbl,
            self_pool_semantics: step.self_pool_semantics,
            model_map: merged_map,
            pool_id: matched_pool.map(|p| p.id),
        })
    }

    pub fn route_fallback_targets(&self, rc: &crate::config::RouteConfig) -> Vec<(String, String)> {
        let chain = self.effective_fallback_chain(rc);
        if chain.is_empty() {
            return Vec::new();
        }
        let entries = self.pools_cfg.read();
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let primary_low = rc.primary_origin.trim().trim_end_matches('/').to_ascii_lowercase();

        let mut push_target = |orig: String, lbl: String| {
            let clean = orig.trim().trim_end_matches('/').to_string();
            let low = clean.to_ascii_lowercase();
            if clean.is_empty() || low == primary_low || !seen.insert(low) {
                return;
            }
            out.push((clean, lbl));
        };

        for step in &chain {
            if !step.pools.is_empty() {
                let allow_all = step
                    .pools
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("auto"));
                let mut matched: Vec<&PoolConfigEntry> = entries
                    .iter()
                    .filter(|e| {
                        e.enabled
                            && (allow_all
                                || step
                                    .pools
                                    .iter()
                                    .any(|pid| pid.trim() == e.id || pid.trim().eq_ignore_ascii_case(&e.name)))
                    })
                    .collect();
                matched.sort_by_key(|e| e.priority);
                for e in matched {
                    let ro = e.effective_relay_origin();
                    if !ro.is_empty() {
                        let lbl = if step.label.trim().is_empty() { e.name.clone() } else { step.label.trim().to_string() };
                        push_target(ro, lbl);
                    }
                }
            } else if !step.origin.trim().is_empty() {
                let orig = step.origin.trim().trim_end_matches('/').to_string();
                let lbl = if !step.label.trim().is_empty() {
                    step.label.trim().to_string()
                } else {
                    entries
                        .iter()
                        .find(|p| p.enabled && p.effective_relay_origin().eq_ignore_ascii_case(&orig))
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| mask_origin_display(&orig, ""))
                };
                push_target(orig, lbl);
            }
        }

        out
    }

    pub fn route_matches_model_protocol(&self, rc: &crate::config::RouteConfig, model_name: &str) -> bool {
        let m = model_name.trim().to_ascii_lowercase();
        if m.is_empty() {
            return true;
        }
        let rule = self.cfg.resolve_route_rule(rc);
        let rule_proto = rule.protocol.trim().to_ascii_lowercase();
        if matches!(
            rule_proto.as_str(),
            "openai_standard"
                | "openai-standard"
                | "gemini_standard"
                | "gemini-standard"
                | "openai_video"
                | "openai-video"
                | "gemini_video"
                | "gemini-video"
        ) {
            return true;
        }
        if rc.model_map.keys().any(|k| k.trim().eq_ignore_ascii_case(&m))
            || rule.compat.model_map.keys().any(|k| k.trim().eq_ignore_ascii_case(&m))
        {
            return true;
        }
        match rc.kind {
            crate::config::RouteKind::GeminiDual => {
                m.contains("banana")
                    || m.contains("imagen")
                    || m.contains("gemini")
                    || self.cfg.gemini_primary_model_map.contains_key(&m)
                    || self.cfg.self_pool_model_map.contains_key(&m)
            }
            crate::config::RouteKind::OpenAi => {
                self.cfg.oai_primary_model_map.contains_key(&m)
                    || !(m.contains("banana") || m.contains("imagen") || (m.contains("gemini") && m.contains("image")))
            }
        }
    }

    pub fn route_supports_model_fallback(&self, rc: &crate::config::RouteConfig, model_name: &str) -> (bool, String) {
        let chain = self.effective_fallback_chain(rc);
        self.route_supports_model_in_chain(rc, &chain, model_name)
    }

    pub fn route_supports_model_in_chain(
        &self,
        rc: &crate::config::RouteConfig,
        chain: &[crate::config::FallbackChainStep],
        model_name: &str,
    ) -> (bool, String) {
        if chain.is_empty() {
            return (false, "未绑定备用渠道".into());
        }
        let is_gem = matches!(rc.kind, crate::config::RouteKind::GeminiDual);
        let primary_low = rc.primary_origin.trim().trim_end_matches('/').to_ascii_lowercase();
        let entries = self.pools_cfg.read();

        for step in chain {
            if !step.matches_model(model_name, &self.cfg, is_gem) {
                continue;
            }
            if !step.pools.is_empty() {
                let allow_all = step
                    .pools
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("auto"));
                for e in entries.iter() {
                    if !e.enabled {
                        continue;
                    }
                    let matched = allow_all
                        || step
                            .pools
                            .iter()
                            .any(|pid| pid.trim() == e.id || pid.trim().eq_ignore_ascii_case(&e.name));
                    if !matched {
                        continue;
                    }
                    let ro = e.effective_relay_origin();
                    if ro.is_empty() || ro.eq_ignore_ascii_case(&primary_low) {
                        continue;
                    }
                    if !e.allows_model(model_name, &self.cfg, is_gem) {
                        continue;
                    }
                    let mut merged_map = e.model_map.clone();
                    for (k, v) in &step.model_map {
                        merged_map.insert(k.clone(), v.clone());
                    }
                    let map_opt = if merged_map.is_empty() { None } else { Some(&merged_map) };
                    if e.has_explicit_model_allowlist()
                        || self.origin_supports_model_with_map(&ro, model_name, is_gem, map_opt)
                    {
                        let lbl = if step.label.trim().is_empty() { e.name.clone() } else { step.label.trim().to_string() };
                        return (true, lbl);
                    }
                }
            } else if !step.origin.trim().is_empty() {
                let orig = step.origin.trim().trim_end_matches('/');
                if orig.eq_ignore_ascii_case(&primary_low) {
                    continue;
                }
                let map_opt = if step.model_map.is_empty() { None } else { Some(&step.model_map) };
                if self.origin_supports_model_with_map(orig, model_name, is_gem, map_opt) {
                    let lbl = if !step.label.trim().is_empty() {
                        step.label.trim().to_string()
                    } else {
                        mask_origin_display(orig, "")
                    };
                    return (true, lbl);
                }
            }
        }
        (false, "备用渠道无此模型".into())
    }

    pub fn check_group_model_fallback_capability(
        &self,
        site: &str,
        group_name: &str,
        model_name: &str,
        active_routes: &[crate::config::RouteConfig],
    ) -> (bool, String) {
        let pol_key = crate::config::make_policy_group_key(site, group_name);
        let leg = self.cfg.resolve_group_alias(site, group_name);
        let mut saw_bound_route_for_proto = false;

        // Pass 1: check routes explicitly bound to this group/channel first (works for image, video, and text alike)
        let mut matched_explicit = false;
        for r in active_routes {
            if r.internal_alias {
                continue;
            }
            let r_fg = r.fallback_group.trim();
            let r_lbl = r.label.trim();
            let r_id = r.id.trim();
            let explicit_hit = (!r_fg.is_empty()
                && (r_fg.eq_ignore_ascii_case(group_name)
                    || r_fg.eq_ignore_ascii_case(&pol_key)
                    || leg.as_deref().map_or(false, |l| r_fg.eq_ignore_ascii_case(l))))
                || (!r_lbl.is_empty() && r_lbl.eq_ignore_ascii_case(group_name))
                || (!r_id.is_empty() && r_id.eq_ignore_ascii_case(group_name));
            if !explicit_hit {
                continue;
            }
            let targets = self.route_fallback_targets(r);
            if targets.is_empty() {
                continue;
            }
            matched_explicit = true;
            saw_bound_route_for_proto = true;
            let (ok, lbl) = self.route_supports_model_fallback(r, model_name);
            if ok {
                return (true, lbl);
            }
        }
        if matched_explicit {
            return (false, "备用渠道无此模型".into());
        }

        // Pass 2: for dynamic `/@group/` sub-groups sharing general routes, check protocol-compatible failover routes
        for r in active_routes {
            if r.internal_alias {
                continue;
            }
            if !self.route_matches_model_protocol(r, model_name) {
                continue;
            }
            let targets = self.route_fallback_targets(r);
            if targets.is_empty() {
                continue;
            }
            saw_bound_route_for_proto = true;
            let (ok, lbl) = self.route_supports_model_fallback(r, model_name);
            if ok {
                return (true, lbl);
            }
        }

        if saw_bound_route_for_proto {
            (false, "备用渠道无此模型".into())
        } else {
            (false, "未绑定备用渠道".into())
        }
    }

    pub fn note_seen_policy_entities(&self, group_key: &str, model_name: &str, is_explicit_group_tag: bool) {
        let gk = group_key.trim();
        let valid_gk = !gk.is_empty() && !matches!(gk, "other" | "media_cdn" | "async_poll");
        if valid_gk && is_explicit_group_tag {
            if !self.seen_groups.contains_key(gk) && self.seen_groups.len() < 128 {
                self.seen_groups.insert(gk.to_string(), gk.to_string());
            }
        }
        let mn = model_name.trim();
        if !mn.is_empty() && mn != "gemini-files" {
            if valid_gk {
                let record_bucket = |bucket_key: &str| {
                    let b_low = bucket_key.trim().to_ascii_lowercase();
                    if b_low.is_empty() {
                        return;
                    }
                    if !self.seen_group_models.contains_key(&b_low) && self.seen_group_models.len() >= 160 {
                        return;
                    }
                    let sub = self.seen_group_models.entry(b_low).or_default();
                    if let Some(cnt_ref) = sub.get(mn) {
                        cnt_ref.fetch_add(1, Ordering::Relaxed);
                    } else if sub.len() < 80 {
                        sub.entry(mn.to_string())
                            .or_insert_with(|| AtomicU64::new(0))
                            .fetch_add(1, Ordering::Relaxed);
                    };
                };
                record_bucket(gk);
                if let Some((_, bare)) = gk.split_once(':') {
                    record_bucket(bare);
                }
            }
            if let Some(cnt_ref) = self.seen_models.get(mn) {
                cnt_ref.fetch_add(1, Ordering::Relaxed);
            } else if self.seen_models.len() < 160 {
                self.seen_models
                    .entry(mn.to_string())
                    .or_insert_with(|| AtomicU64::new(0))
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn get_controls_payload(&self) -> Value {
        let ctrl = self.cfg.controls.read().clone();
        let now = now_unix_ms();
        json!({
            "fallbackEnabled": ctrl.fallback_enabled,
            "fallbackGroups": ctrl.fallback_groups,
            "fallbackModels": ctrl.fallback_models,
            "groupModels": ctrl.group_models,
            "preferSelfPoolSites": ctrl.prefer_self_pool_sites,
            "guestModeEnabled": ctrl.guest_mode_enabled,
            "videoRehostEnabled": ctrl.video_rehost_enabled,
            "sizeDetectGroups": ctrl.size_detect_groups,
            "sizeInterceptGroups": ctrl.size_intercept_groups,
            "sizeInterceptModels": ctrl.size_intercept_models,
            "fallbackConcurrencyLimit": ctrl.fallback_concurrency_limit,
            "maxImageBatchN": if ctrl.max_image_batch_n == 0 {
                crate::config::DEFAULT_MAX_IMAGE_BATCH_N
            } else {
                ctrl.max_image_batch_n.clamp(1, 20)
            },
            "upstreamTimeoutSec": self.cfg.active_upstream_timeout_sec(),
            "hopTimeoutSec": self.cfg.active_hop_timeout_sec(),
            "imageBatchFanout": ctrl.image_batch_fanout,
            "sizeDetectEnabled": ctrl.size_detect_enabled,
            "sizeInterceptEnabled": ctrl.size_intercept_enabled,
            "alertsEnabled": ctrl.alerts_enabled,
            "alertsMuted": ctrl.alerts_muted_until_ms > now,
            "alertsMutedUntilMs": ctrl.alerts_muted_until_ms,
            "alertPolicy": ctrl.alert_policy.normalized(),
            "trustedCdnDomains": ctrl.trusted_cdn_domains,
        })
    }

    pub fn build_settings_payload(&self) -> Value {
        let ctrl = self.cfg.controls.read().clone();
        let web_ov = self.cfg.load_web_overrides();
        let active_routes = self.cfg.active_routes();

        let mut internal_route_keys: Vec<String> = vec![
            "other".into(),
            "default".into(),
            "oai_default".into(),
            "media_cdn".into(),
            "async_poll".into(),
        ];
        for r in &active_routes {
            if !r.id.trim().is_empty() {
                internal_route_keys.push(r.id.trim().to_ascii_lowercase());
            }
            let pfx = r.prefix.trim().trim_start_matches('/').to_ascii_lowercase();
            if !pfx.is_empty() {
                internal_route_keys.push(pfx);
            }
        }

        let norm_group_token = |s: &str| -> String {
            s.trim()
                .replace('（', "(")
                .replace('）', ")")
                .replace(' ', "")
                .to_ascii_lowercase()
        };

        let is_internal_or_legacy = |x: &str| -> bool {
            internal_route_keys.iter().any(|rk| rk == x)
                || matches!(
                    x,
                    "ded_banana"
                        | "ded_ent_banana"
                        | "ded_ent_pro"
                        | "ded_b64_pro"
                        | "ded_b64_flash"
                        | "ded_special"
                        | "api_banana"
                        | "api_draw"
                        | "default"
                        | "auto"
                )
        };

        let configured_sites = self.cfg.active_monitor_sites();
        let mut site_name_map: HashMap<String, String> = HashMap::new();
        for ms in &configured_sites {
            if !ms.name.trim().is_empty() {
                site_name_map.insert(ms.id.clone(), ms.name.trim().to_string());
            }
        }

        // Read-only lookup index built from connected New-API sites ONLY for enriching
        // real failover-capable gateway routes/groups with 24h models and volume.
        // Unrouted monitoring-only groups (e.g. direct text or direct video groups) are NEVER added as failover cards.
        let mut native_site_group_map: HashMap<(String, String), (String, String, Vec<(String, u64)>, u64)> = HashMap::new();
        let mut native_norm_to_sites: HashMap<String, Vec<String>> = HashMap::new();
        let mut native_models: BTreeMap<String, u64> = BTreeMap::new();
        let mut connected_sites: HashSet<String> = HashSet::new();
        let mut hidden_site_groups: HashSet<(String, String)> = HashSet::new();
        for ms in &configured_sites {
            for hg in &ms.hidden_groups {
                let nt = norm_group_token(hg);
                if !nt.is_empty() {
                    hidden_site_groups.insert((ms.id.clone(), nt));
                }
            }
        }
        {
            let ns = self.native_sites.read();
            let mut site_order: Vec<String> = configured_sites.iter().map(|s| s.id.clone()).collect();
            for k in ["dedicated", "api"] {
                if !site_order.iter().any(|x| x == k) {
                    site_order.push(k.to_string());
                }
            }
            for sk in &site_order {
                let Some(st) = ns.get(sk.as_str()) else { continue };
                if !st.connected {
                    continue;
                }
                connected_sites.insert(sk.clone());
                for dg in &st.discovered_groups {
                    if !dg.visible {
                        let nt = norm_group_token(&dg.name);
                        if !nt.is_empty() {
                            hidden_site_groups.insert((sk.clone(), nt));
                        }
                    }
                }
                for g in &st.groups {
                    let g_name = g.get("group").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let g_fam = g.get("family").and_then(|v| v.as_str()).unwrap_or("custom");
                    if g_name.is_empty()
                        || g_name.eq_ignore_ascii_case("default")
                        || g_name.eq_ignore_ascii_case("auto")
                    {
                        continue;
                    }
                    let g_tot_24h = g
                        .pointer("/windows/24h/total")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let mut grp_models: Vec<(String, u64)> = Vec::new();
                    if let Some(m_arr) = g.get("models").and_then(|v| v.as_array()) {
                        for m_obj in m_arr {
                            let m_name = m_obj.get("model").and_then(|v| v.as_str()).unwrap_or("").trim();
                            let m_tot = m_obj
                                .pointer("/windows/24h/total")
                                .or_else(|| m_obj.get("total"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            if !m_name.is_empty() {
                                *native_models.entry(crate::config::normalize_policy_model_key(m_name)).or_insert(0) += m_tot;
                                grp_models.push((m_name.to_string(), m_tot));
                            }
                        }
                    }
                    let norm_tok = norm_group_token(g_name);
                    native_site_group_map.insert(
                        (sk.clone(), norm_tok.clone()),
                        (g_name.to_string(), g_fam.to_string(), grp_models, g_tot_24h),
                    );
                    let site_list = native_norm_to_sites.entry(norm_tok).or_default();
                    if !site_list.iter().any(|x| x == sk) {
                        site_list.push(sk.clone());
                    }
                }
            }
        }

        let gather_models_for_entity = |site_id: &str, grp_label: &str, extra_key: Option<&str>| -> (Vec<(String, u64)>, u64, String) {
            let mut merged: BTreeMap<String, u64> = BTreeMap::new();
            let mut total_24h = 0u64;
            let mut fam = "custom".to_string();
            let norm_tok = norm_group_token(grp_label);

            if site_id != "custom" && !site_id.is_empty() {
                if let Some((_, gf, ms, t24)) = native_site_group_map.get(&(site_id.to_string(), norm_tok.clone())) {
                    fam = gf.clone();
                    total_24h = *t24;
                    for (m, c) in ms {
                        *merged.entry(m.clone()).or_insert(0) += *c;
                    }
                }
            } else if let Some(sites_for_norm) = native_norm_to_sites.get(&norm_tok) {
                for sk in sites_for_norm {
                    if let Some((_, gf, ms, t24)) = native_site_group_map.get(&(sk.clone(), norm_tok.clone())) {
                        if fam == "custom" {
                            fam = gf.clone();
                        }
                        total_24h += *t24;
                        for (m, c) in ms {
                            *merged.entry(m.clone()).or_insert(0) += *c;
                        }
                    }
                }
            }

            // Also merge live models observed directly by the gateway on this channel/group
            let pol_key = crate::config::make_policy_group_key(site_id, grp_label);
            let mut lookup_keys = vec![pol_key.to_ascii_lowercase(), grp_label.trim().to_ascii_lowercase()];
            if let Some(ek) = extra_key {
                let ekl = ek.trim().to_ascii_lowercase();
                if !ekl.is_empty() && !lookup_keys.contains(&ekl) {
                    lookup_keys.push(ekl);
                }
            }
            for lk in lookup_keys {
                if let Some(sub) = self.seen_group_models.get(&lk) {
                    for entry in sub.iter() {
                        let c = entry.value().load(Ordering::Relaxed);
                        let e = merged.entry(entry.key().clone()).or_insert(0);
                        if c > *e {
                            *e = c;
                        }
                    }
                }
            }

            let list: Vec<(String, u64)> = merged.into_iter().collect();
            (list, total_24h, fam)
        };

        let build_group_model_entries = |pol_key: &str,
                                         site_id: &str,
                                         g_name: &str,
                                         leg_alias: Option<&str>,
                                         raw_models: &[(String, u64)]|
         -> (Vec<Value>, String) {
            let mut merged_counts: BTreeMap<String, u64> = BTreeMap::new();
            for (raw_m, cnt) in raw_models {
                let clean_m = crate::config::normalize_policy_model_key(raw_m);
                if clean_m.is_empty() {
                    continue;
                }
                *merged_counts.entry(clean_m).or_insert(0) += *cnt;
            }
            // Only backfill saved per-group model keys when no real traffic has been observed yet,
            // preventing stale legacy/redirected keys from polluting active groups.
            if merged_counts.is_empty() {
                for (outer_k, inner_map) in &ctrl.group_models {
                    if outer_k.eq_ignore_ascii_case(pol_key)
                        || outer_k.eq_ignore_ascii_case(g_name)
                        || leg_alias.map_or(false, |la| outer_k.eq_ignore_ascii_case(la))
                    {
                        for saved_m in inner_map.keys() {
                            let clean_m = crate::config::normalize_policy_model_key(saved_m);
                            if !clean_m.is_empty() {
                                merged_counts.entry(clean_m).or_insert(0);
                            }
                        }
                    }
                }
            }

            let mut ordered: Vec<(String, u64)> = merged_counts.into_iter().collect();
            ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            let mut target_lbl = String::new();
            let mut entries_json = Vec::with_capacity(ordered.len());
            for (m_key, calls) in ordered {
                let (supported, note) = self.check_group_model_fallback_capability(site_id, g_name, &m_key, &active_routes);
                if supported && target_lbl.is_empty() && !note.is_empty() {
                    target_lbl = note.clone();
                }
                let fb_on = supported && ctrl.effective_group_model_fallback(pol_key, leg_alias, &m_key);
                entries_json.push(json!({
                    "key": m_key,
                    "calls": calls,
                    "supported": supported,
                    "supportNote": note,
                    "fallbackEnabled": fb_on,
                }));
            }
            entries_json.sort_by(|a, b| {
                let sa = a.get("supported").and_then(|v| v.as_bool()).unwrap_or(false);
                let sb = b.get("supported").and_then(|v| v.as_bool()).unwrap_or(false);
                let ca = a.get("calls").and_then(|v| v.as_u64()).unwrap_or(0);
                let cb = b.get("calls").and_then(|v| v.as_u64()).unwrap_or(0);
                sb.cmp(&sa).then_with(|| cb.cmp(&ca))
            });
            (entries_json, target_lbl)
        };

        let mut group_items: Vec<Value> = Vec::new();
        let mut key_to_idx: HashMap<String, usize> = HashMap::new();
        let mut site_label_seen: HashSet<String> = HashSet::new();
        let default_hint_prefix = active_routes
            .iter()
            .find(|r| !r.internal_alias && !self.route_fallback_targets(r).is_empty())
            .or_else(|| active_routes.first())
            .map(|r| r.prefix.clone())
            .unwrap_or_else(|| "/openai".to_string());

        let mut upsert_group = |items: &mut Vec<Value>,
                                site: &str,
                                label: &str,
                                source: &str,
                                tag_hint: &str,
                                family: &str,
                                raw_models: Vec<(String, u64)>,
                                total_24h: u64,
                                fb_target_hint: &str,
                                default_fb: bool,
                                upgrade_source: bool| {
            let lbl_clean = label.trim();
            if lbl_clean.is_empty() {
                return;
            }
            let pol_key = crate::config::make_policy_group_key(site, lbl_clean);
            if pol_key.is_empty() {
                return;
            }
            let leg_alias_owned = self.cfg.resolve_group_alias(site, lbl_clean);
            let leg_alias = leg_alias_owned.as_deref();
            let k_low = pol_key.to_ascii_lowercase();
            let (models_json, mut fb_target_lbl) =
                build_group_model_entries(&pol_key, site, lbl_clean, leg_alias, &raw_models);
            if fb_target_lbl.is_empty() && !fb_target_hint.trim().is_empty() {
                fb_target_lbl = fb_target_hint.trim().to_string();
            }
            let active_model_names: Vec<String> = models_json
                .iter()
                .filter_map(|m| m.get("key").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect();

            if let Some(&existing_idx) = key_to_idx.get(&k_low) {
                if let Some(obj) = items.get_mut(existing_idx).and_then(|v| v.as_object_mut()) {
                    if upgrade_source {
                        obj.insert("source".into(), Value::String(source.to_string()));
                        if !site.is_empty() && site != "custom" {
                            obj.insert("site".into(), Value::String(site.to_string()));
                        }
                    }
                    if !raw_models.is_empty() {
                        obj.insert("models".into(), Value::Array(models_json));
                        obj.insert("activeModels".into(), json!(active_model_names));
                    }
                    if total_24h > 0 {
                        obj.insert("total24h".into(), json!(total_24h));
                    }
                    if !fb_target_lbl.is_empty() && (upgrade_source || !raw_models.is_empty()) {
                        obj.insert("fallbackTargetLabel".into(), Value::String(fb_target_lbl));
                    }
                }
                return;
            }
            let sl_token = format!("{}:{}", site, norm_group_token(lbl_clean));
            if site_label_seen.contains(&sl_token) {
                return;
            }
            site_label_seen.insert(sl_token);
            key_to_idx.insert(k_low, items.len());

            let fb_on = if ctrl.fallback_enabled {
                ctrl.effective_group_fallback(&pol_key, leg_alias, default_fb)
            } else {
                // Read stored group switch independent of master fallback_enabled so UI reflects saved per-group state
                let mut tmp = ctrl.clone();
                tmp.fallback_enabled = true;
                tmp.effective_group_fallback(&pol_key, leg_alias, default_fb)
            };
            let det_on = ctrl.effective_size_detect(&pol_key, leg_alias);
            let int_on = ctrl.effective_size_intercept(&pol_key, leg_alias, "");

            items.push(json!({
                "key": pol_key,
                "label": lbl_clean,
                "site": site,
                "source": source,
                "family": family,
                "total24h": total_24h,
                "fallbackTargetLabel": fb_target_lbl,
                "tagHint": if tag_hint.is_empty() { format!("/@{}{}", lbl_clean, default_hint_prefix) } else { tag_hint.to_string() },
                "activeModels": active_model_names,
                "models": models_json,
                "fallbackEnabled": fb_on,
                "sizeDetectEnabled": det_on,
                "sizeInterceptEnabled": int_on,
            }));
        };

        // 1. Primary source of truth: every configured gateway channel with backup pool(s) / backup origin
        let mut first_fb_target_lbl = String::new();
        for r in &active_routes {
            if r.internal_alias {
                continue;
            }
            let targets = self.route_fallback_targets(r);
            if targets.is_empty() {
                continue;
            }
            let target_lbl = targets
                .iter()
                .map(|(_, l)| l.as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            if first_fb_target_lbl.is_empty() {
                first_fb_target_lbl = target_lbl.clone();
            }

            let raw_fg = r.fallback_group.trim();
            if !raw_fg.is_empty() {
                let canon = crate::relay::canonicalize_group_tag(raw_fg, &self.cfg);
                if let Some((sp, lp)) = canon.split_once(':') {
                    let s_clean = sp.trim();
                    let l_clean = lp.trim();
                    let (ms, t24, fam) = gather_models_for_entity(s_clean, l_clean, Some(&r.id));
                    upsert_group(&mut group_items, s_clean, l_clean, "渠道关联", &r.prefix, &fam, ms, t24, &target_lbl, true, true);
                } else {
                    let norm_tok = norm_group_token(&canon);
                    if let Some(matched_sites) = native_norm_to_sites.get(&norm_tok) {
                        for sk in matched_sites {
                            let exact_lbl = native_site_group_map
                                .get(&(sk.clone(), norm_tok.clone()))
                                .map(|(orig, _, _, _)| orig.clone())
                                .unwrap_or_else(|| canon.clone());
                            let (ms, t24, fam) = gather_models_for_entity(sk, &exact_lbl, Some(&r.id));
                            upsert_group(&mut group_items, sk, &exact_lbl, "渠道关联", &r.prefix, &fam, ms, t24, &target_lbl, true, true);
                        }
                    } else {
                        let (ms, t24, fam) = gather_models_for_entity("custom", &canon, Some(&r.id));
                        upsert_group(&mut group_items, "custom", &canon, "渠道管理", &r.prefix, &fam, ms, t24, &target_lbl, true, true);
                    }
                }
            } else {
                let ch_lbl = if !r.label.trim().is_empty() {
                    r.label.trim()
                } else {
                    r.id.trim()
                };
                if !ch_lbl.is_empty() {
                    let (ms, t24, fam) = gather_models_for_entity("custom", ch_lbl, Some(&r.id));
                    upsert_group(&mut group_items, "custom", ch_lbl, "渠道管理", &r.prefix, &fam, ms, t24, &target_lbl, true, true);
                }
            }
        }

        let has_any_failover_route = !first_fb_target_lbl.is_empty();

        // 2. Live gateway `/@<group>/` or `X-Fb-Group` sub-groups actually routed through AIGate
        if has_any_failover_route {
            for entry in self.seen_groups.iter() {
                let gk = entry.key().trim();
                let (s_part, l_part) = if let Some((sp, lp)) = gk.split_once(':') {
                    (sp.trim(), lp.trim())
                } else {
                    ("custom", gk)
                };
                let k_low = gk.to_ascii_lowercase();
                let bare_low = l_part.to_ascii_lowercase();
                if l_part.is_empty() || is_internal_or_legacy(&k_low) || is_internal_or_legacy(&bare_low) {
                    continue;
                }
                if s_part != "custom" && hidden_site_groups.contains(&(s_part.to_string(), norm_group_token(l_part))) {
                    continue;
                }
                let (ms, t24, fam) = gather_models_for_entity(s_part, l_part, None);
                let hint = format!("/@{}{}", l_part, default_hint_prefix);
                upsert_group(&mut group_items, s_part, l_part, "实时分组流量", &hint, &fam, ms, t24, &first_fb_target_lbl, true, false);
            }

            // 3. Preserve explicitly saved site-scoped `/@<group>/` policies across restarts
            //    (only if their observed models, when known, actually have a supported backup route).
            let mut saved_keys: Vec<String> = Vec::new();
            for k in ctrl
                .fallback_groups
                .keys()
                .chain(ctrl.size_intercept_groups.keys())
                .chain(ctrl.group_models.keys())
            {
                if !saved_keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
                    saved_keys.push(k.clone());
                }
            }
            for sk_full in saved_keys {
                let Some((sp, lp)) = sk_full.split_once(':') else { continue };
                let s_part = sp.trim();
                let l_part = lp.trim();
                if s_part.is_empty() || l_part.is_empty() {
                    continue;
                }
                let k_low = sk_full.to_ascii_lowercase();
                let bare_low = l_part.to_ascii_lowercase();
                if is_internal_or_legacy(&k_low) || is_internal_or_legacy(&bare_low) {
                    continue;
                }
                let norm_tok = norm_group_token(l_part);
                if hidden_site_groups.contains(&(s_part.to_string(), norm_tok.clone())) {
                    continue;
                }
                let (ms, t24, fam) = gather_models_for_entity(s_part, l_part, None);
                if connected_sites.contains(s_part)
                    && t24 == 0
                    && !native_site_group_map.contains_key(&(s_part.to_string(), norm_tok))
                {
                    continue;
                }
                if !ms.is_empty() {
                    let any_supported = ms.iter().any(|(m, _)| {
                        self.check_group_model_fallback_capability(s_part, l_part, m, &active_routes).0
                    });
                    if !any_supported {
                        continue;
                    }
                }
                let hint = format!("/@{}{}", l_part, default_hint_prefix);
                upsert_group(&mut group_items, s_part, l_part, "已保存策略", &hint, &fam, ms, t24, &first_fb_target_lbl, true, false);
            }
        }

        // Attach human-friendly siteLabel and sort cleanly by site order -> descending 24h calls -> label
        let mut site_rank_map: HashMap<String, usize> = HashMap::new();
        for (idx, ms) in configured_sites.iter().enumerate() {
            site_rank_map.insert(ms.id.clone(), idx);
        }
        for item in &mut group_items {
            if let Some(obj) = item.as_object_mut() {
                let s_id = obj.get("site").and_then(|v| v.as_str()).unwrap_or("custom").to_string();
                let s_lbl = site_name_map
                    .get(&s_id)
                    .cloned()
                    .unwrap_or_else(|| if s_id == "custom" { "网关渠道".into() } else { s_id });
                obj.insert("siteLabel".into(), Value::String(s_lbl));
            }
        }
        group_items.sort_by(|a, b| {
            let sa = a.get("site").and_then(|v| v.as_str()).unwrap_or("custom");
            let sb = b.get("site").and_then(|v| v.as_str()).unwrap_or("custom");
            let ra = if sa == "custom" { usize::MAX } else { *site_rank_map.get(sa).unwrap_or(&(usize::MAX - 1)) };
            let rb = if sb == "custom" { usize::MAX } else { *site_rank_map.get(sb).unwrap_or(&(usize::MAX - 1)) };
            let ta = a.get("total24h").and_then(|v| v.as_u64()).unwrap_or(0);
            let tb = b.get("total24h").and_then(|v| v.as_u64()).unwrap_or(0);
            let la = a.get("label").and_then(|v| v.as_str()).unwrap_or("");
            let lb = b.get("label").and_then(|v| v.as_str()).unwrap_or("");
            ra.cmp(&rb).then_with(|| tb.cmp(&ta)).then_with(|| la.cmp(lb))
        });

        // Keep lightweight discoveredModels summary for API compatibility
        let legacy_buckets = ["banana1", "banana2", "banana21", "banana3", "pro", "other"];
        let mut model_items: Vec<Value> = Vec::new();
        let mut seen_models_ci: Vec<String> = Vec::new();
        let mut push_model = |key: &str, label: &str, source: &str, calls: u64| {
            let k = crate::config::normalize_policy_model_key(key);
            if k.is_empty() {
                return;
            }
            let k_low = k.to_ascii_lowercase();
            if legacy_buckets.contains(&k_low.as_str()) || seen_models_ci.iter().any(|x| x == &k_low) {
                return;
            }
            seen_models_ci.push(k_low);
            let fb_on = ctrl.effective_model_fallback(&k, "");
            model_items.push(json!({
                "key": k,
                "label": label,
                "source": source,
                "calls": calls,
                "fallbackEnabled": fb_on,
            }));
        };

        let mut merged_live_models = native_models;
        for entry in self.seen_models.iter() {
            let cnt = entry.value().load(Ordering::Relaxed);
            let clean_k = crate::config::normalize_policy_model_key(entry.key());
            let e = merged_live_models.entry(clean_k).or_insert(0);
            if cnt > *e {
                *e = cnt;
            }
        }
        let mut live_vec: Vec<(String, u64)> = merged_live_models.into_iter().collect();
        live_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (mn, cnt) in live_vec.into_iter().take(80) {
            push_model(&mn, &mn, "自动识别", cnt);
        }
        for cm in &web_ov.custom_models {
            push_model(cm, cm, "手动添加", 0);
        }
        for saved_mk in ctrl.fallback_models.keys() {
            push_model(saved_mk, saved_mk, "已保存策略", 0);
        }

        let rules_json: Vec<Value> = self
            .cfg
            .list_available_rule_defs()
            .into_iter()
            .filter_map(|r| serde_json::to_value(r).ok())
            .collect();

        let pools_json: Vec<Value> = self
            .pools_cfg
            .read()
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "site": p.site,
                    "provider": p.provider,
                    "origin": p.origin,
                    "relayOrigin": p.relay_origin,
                    "originDisplay": p.origin_display,
                    "hasAuthKey": !p.auth_key.trim().is_empty(),
                    "hasRelayKey": !p.relay_key.trim().is_empty(),
                    "apiUserId": p.api_user_id,
                    "priority": p.priority,
                    "allowedModels": p.allowed_models,
                    "modelMap": p.model_map,
                    "customMapping": p.custom_mapping,
                    "lowBalanceUsd": p.low_balance_usd,
                    "enabled": p.enabled,
                    "builtin": p.builtin,
                })
            })
            .collect();

        let visible_routes: Vec<crate::config::RouteConfig> = active_routes
            .iter()
            .filter(|r| !r.internal_alias)
            .map(|r| {
                let mut cloned = r.clone();
                for st in &mut cloned.fallback_chain {
                    st.has_api_key = !st.api_key.trim().is_empty();
                    st.api_key.clear();
                }
                cloned
            })
            .collect();

        let monitor_sites_json: Vec<Value> = {
            let ns = self.native_sites.read();
            configured_sites
                .iter()
                .map(|ms| {
                    let st_opt = ns.get(&ms.id);
                    let conn = st_opt.map_or(false, |s| s.connected);
                    let last_err = st_opt.map(|s| s.last_error.clone()).unwrap_or_default();
                    let disc_groups = st_opt.map(|s| s.discovered_groups.clone()).unwrap_or_default();
                    json!({
                        "id": ms.id,
                        "name": ms.name,
                        "provider": ms.effective_provider(),
                        "origin": ms.origin,
                        "userId": if ms.user_id.trim().is_empty() { "1" } else { ms.user_id.trim() },
                        "hasAccessToken": !ms.access_token.trim().is_empty(),
                        "enabled": ms.enabled,
                        "connected": conn,
                        "lastError": last_err,
                        "enabledGroups": ms.enabled_groups,
                        "hiddenGroups": ms.hidden_groups,
                        "discoveredSiteGroups": disc_groups,
                    })
                })
                .collect()
        };

        let (ded_orig, ded_tok, ded_uid) = self.cfg.active_dedicated_newapi_auth();
        let (api_orig, api_tok, api_uid) = self.cfg.active_api_newapi_auth();
        let wh = self.feishu.webhook_url();

        let active_r2 = self.cfg.active_r2();
        let active_pub_img = self.cfg.active_public_image_origin();
        let active_pub_media = self.cfg.active_public_media_origin();
        let effective_storage_mode = if active_r2.is_image_configured() || active_r2.is_media_configured() {
            "r2"
        } else {
            "local"
        };
        let saved_storage = web_ov.storage.as_ref();
        let storage_mode_pref = saved_storage
            .map(|s| s.mode.trim().to_ascii_lowercase())
            .filter(|m| m == "local" || m == "r2")
            .unwrap_or_else(|| effective_storage_mode.to_string());
        let active_guard = self.cfg.active_content_guard();
        let gcfg = &active_guard.config;

        json!({
            "ok": true,
            "controls": self.get_controls_payload(),
            "discoveredGroups": group_items,
            "discoveredModels": model_items,
            "routes": visible_routes,
            "availableRules": rules_json,
            "poolMappingPresets": pool_mapping_presets_json(),
            "pools": pools_json,
            "monitorSites": monitor_sites_json,
            "storage": {
                "mode": storage_mode_pref,
                "effectiveMode": effective_storage_mode,
                "endpoint": active_r2.endpoint,
                "region": if active_r2.region.trim().is_empty() { "auto".to_string() } else { active_r2.region },
                "accessKeyId": active_r2.access_key_id,
                "hasSecretAccessKey": !active_r2.secret_access_key.trim().is_empty(),
                "mediaBucket": active_r2.media_bucket,
                "imageBucket": active_r2.image_bucket,
                "publicImageOrigin": active_pub_img,
                "publicMediaOrigin": active_pub_media,
                "localMediaTtlHours": self.cfg.local_media_ttl_hours(),
                "maxVideoIngestMb": (self.cfg.max_video_ingest_bytes() / (1024 * 1024)).max(16),
                "localStorageDir": self.cfg.local_storage_dir.display().to_string(),
            },
            "contentGuard": {
                "enabled": gcfg.enabled,
                "scopeImage": gcfg.scope_image,
                "scopeVideo": gcfg.scope_video,
                "scopeText": gcfg.scope_text,
                "blockedKeywords": gcfg.blocked_keywords,
                "blockedRegexes": gcfg.blocked_regexes,
                "aiEnabled": gcfg.ai_enabled,
                "aiMode": if gcfg.ai_mode.trim().eq_ignore_ascii_case("moderation") { "moderation" } else { "chat" },
                "aiBaseUrl": gcfg.ai_base_url,
                "hasAiApiKey": !gcfg.ai_api_key.trim().is_empty(),
                "aiModel": gcfg.ai_model,
                "aiPrompt": gcfg.ai_prompt,
                "defaultAiPrompt": crate::moderation::DEFAULT_AI_GUARD_PROMPT,
                "aiTimeoutMs": gcfg.ai_timeout_ms,
                "failOpen": gcfg.fail_open,
                "safetyResponseStatus": gcfg.effective_safety_status_u16(),
                "safetyResponseMessage": gcfg.effective_safety_message(),
                "defaultSafetyResponseMessage": crate::config::DEFAULT_SAFETY_RESPONSE_MESSAGE,
            },
            "sources": {
                "monitorSites": monitor_sites_json,
                "dedicatedOrigin": ded_orig,
                "dedicatedUserId": ded_uid,
                "hasDedicatedToken": !ded_tok.trim().is_empty(),
                "apiOrigin": api_orig,
                "apiUserId": api_uid,
                "hasApiToken": !api_tok.trim().is_empty(),
                "hasFeishuWebhook": !wh.trim().is_empty(),
                "feishuConfigured": self.feishu.is_configured(),
                "backfillImageUsage": self.cfg.active_backfill_image_usage(),
                "storageMode": effective_storage_mode,
                "localMediaTtlHours": self.cfg.local_media_ttl_hours(),
            }
        })
    }

    pub async fn apply_settings_post(self: &Arc<Self>, body: &Value) -> Result<(Value, Option<String>), String> {
        let section = body.get("section").and_then(|v| v.as_str()).unwrap_or("policies");
        let mut refreshed_cookie: Option<String> = None;

        match section {
            "policies" => {
                if let Some(ctrl_patch) = body.get("controls") {
                    self.update_controls(ctrl_patch);
                } else {
                    self.update_controls(body);
                }
                let add_grp = body
                    .get("addCustomGroup")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let add_mdl = body
                    .get("addCustomModel")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !add_grp.is_empty() || !add_mdl.is_empty() {
                    let mut ov = self.cfg.load_web_overrides();
                    if !add_grp.is_empty() && !ov.custom_groups.iter().any(|x| x.eq_ignore_ascii_case(&add_grp)) {
                        ov.custom_groups.push(add_grp.clone());
                        self.note_seen_policy_entities(&add_grp, "", true);
                    }
                    if !add_mdl.is_empty() && !ov.custom_models.iter().any(|x| x.eq_ignore_ascii_case(&add_mdl)) {
                        ov.custom_models.push(add_mdl.clone());
                        self.note_seen_policy_entities("", &add_mdl, false);
                    }
                    self.cfg.save_web_overrides(&ov).map_err(|e| e.to_string())?;
                } else if body.get("fastPatch").and_then(|v| v.as_bool()) == Some(true) {
                    return Ok((
                        json!({
                            "ok": true,
                            "fastPatch": true,
                            "controls": self.get_controls_payload(),
                        }),
                        None,
                    ));
                }
            }
            "route_toggle" => {
                let prefix = body
                    .get("prefix")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('/')
                    .to_string();
                if prefix.is_empty() {
                    return Err("缺少路由 prefix".into());
                }
                let mut ov = self.cfg.load_web_overrides();
                let mut routes = ov.routes.clone().unwrap_or_else(|| self.cfg.active_routes());
                let Some(target) = routes.iter_mut().find(|r| r.prefix == prefix) else {
                    return Err(format!("未找到路由 `{}`", prefix));
                };
                if let Some(fb) = body.get("enable_fallback").or_else(|| body.get("enableFallback")).and_then(|v| v.as_bool()) {
                    target.enable_fallback = fb;
                }
                if let Some(si) = body.get("size_intercept_enabled").or_else(|| body.get("sizeInterceptEnabled")).and_then(|v| v.as_bool()) {
                    target.size_intercept_enabled = si;
                    if si {
                        let mut ctrl = self.cfg.controls.write();
                        ctrl.size_detect_enabled = true;
                    }
                }
                let lbl = if target.label.trim().is_empty() { target.prefix.clone() } else { target.label.clone() };
                let next_fb = target.enable_fallback;
                let next_si = target.size_intercept_enabled;
                ov.routes = Some(routes);
                self.cfg.save_web_overrides(&ov).map_err(|e| format!("保存路由开关失败: {}", e))?;
                self.cfg.apply_web_overrides_live(&ov);
                self.invalidate_snapshot_caches();
                self.push_event(
                    "ops_control",
                    &format!(
                        "[路由网关] 已更新 {}（报错兜底: {} / 缩水重绘: {}）",
                        lbl,
                        if next_fb { "开" } else { "关" },
                        if next_si { "开" } else { "关" }
                    ),
                );
                let visible_routes: Vec<crate::config::RouteConfig> = self
                    .cfg
                    .active_routes()
                    .into_iter()
                    .filter(|r| !r.internal_alias)
                    .map(|mut r| {
                        for st in &mut r.fallback_chain {
                            st.has_api_key = !st.api_key.trim().is_empty();
                            st.api_key.clear();
                        }
                        r
                    })
                    .collect();
                return Ok((
                    json!({
                        "ok": true,
                        "fastPatch": true,
                        "routes": visible_routes,
                    }),
                    None,
                ));
            }
            "routes" => {
                let arr = body
                    .get("routes")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| "routes 列表格式无效".to_string())?;
                if arr.is_empty() {
                    return Err("至少需保留一条网关路由".into());
                }
                let existing_all = self.cfg.active_routes();
                let mut parsed_routes: Vec<crate::config::RouteConfig> = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    let mut rc: crate::config::RouteConfig =
                        serde_json::from_value(item.clone()).map_err(|e| format!("第 {} 条路由格式错误: {}", idx + 1, e))?;
                    let pfx = rc.prefix.trim().trim_end_matches('/').to_string();
                    if !pfx.starts_with('/') || pfx.len() < 2 {
                        return Err(format!("路由前缀 `{}` 无效，必须以 `/` 开头", rc.prefix));
                    }
                    rc.prefix = pfx;
                    if rc.id.trim().is_empty() {
                        rc.id = rc
                            .prefix
                            .trim_start_matches('/')
                            .replace(['/', '-'], "_");
                    }
                    if !rc.primary_origin.trim().is_empty() {
                        rc.primary_origin = validate_pool_origin_url(&rc.primary_origin).map_err(|e| format!("路由 `{}` 主上游地址无效: {}", rc.prefix, e))?;
                    }
                    if !rc.fallback_origin.trim().is_empty() {
                        rc.fallback_origin = validate_pool_origin_url(&rc.fallback_origin).map_err(|e| format!("路由 `{}` 备上游地址无效: {}", rc.prefix, e))?;
                    }
                    let prev_rc = existing_all.iter().find(|old| old.id == rc.id || old.prefix == rc.prefix);
                    for st in &mut rc.fallback_chain {
                        st.pools.retain(|p| !p.trim().is_empty());
                        st.models.retain(|m| !m.trim().is_empty());
                        st.origin = st.origin.trim().to_string();
                        if !st.origin.is_empty() {
                            st.origin = validate_pool_origin_url(&st.origin)
                                .map_err(|e| format!("路由 `{}` 转移链节点地址无效: {}", rc.prefix, e))?;
                        }
                        st.api_key = st.api_key.trim().to_string();
                        if st.api_key.is_empty() && st.has_api_key && !st.origin.is_empty() {
                            if let Some(prev) = prev_rc {
                                if let Some(prev_st) = prev.fallback_chain.iter().find(|ps| ps.origin.eq_ignore_ascii_case(&st.origin) && !ps.api_key.trim().is_empty()) {
                                    st.api_key = prev_st.api_key.clone();
                                }
                            }
                        }
                        st.has_api_key = !st.api_key.is_empty();
                    }
                    rc.fallback_chain.retain(|st| !st.is_empty_target());
                    parsed_routes.push(rc);
                }
                // Preserve internal_alias compatibility routes & sync upstream/failover topology from their visible sibling route
                let visible_snapshot = parsed_routes.clone();
                for old_rc in existing_all {
                    if old_rc.internal_alias && !parsed_routes.iter().any(|nr| nr.prefix == old_rc.prefix) {
                        let mut kept = old_rc.clone();
                        let sibling = visible_snapshot
                            .iter()
                            .find(|r| {
                                !r.internal_alias
                                    && !r.primary_origin.is_empty()
                                    && r.kind == kept.kind
                                    && r.is_self_pool == kept.is_self_pool
                                    && r.dual_protocol
                            })
                            .or_else(|| {
                                visible_snapshot.iter().find(|r| {
                                    !r.internal_alias
                                        && !r.primary_origin.is_empty()
                                        && r.kind == kept.kind
                                        && r.is_self_pool == kept.is_self_pool
                                })
                            });
                        if let Some(sib) = sibling {
                            kept.primary_origin = sib.primary_origin.clone();
                            kept.fallback_chain = sib.fallback_chain.clone();
                            kept.enable_fallback = sib.enable_fallback;
                        }
                        parsed_routes.push(kept);
                    }
                }
                // Sort longest prefix first so `/openai-ext` always matches before `/openai`
                parsed_routes.sort_by(|a, b| b.prefix.len().cmp(&a.prefix.len()));
                let mut ov = self.cfg.load_web_overrides();
                ov.routes = Some(parsed_routes);
                self.cfg.save_web_overrides(&ov).map_err(|e| format!("保存路由配置失败: {}", e))?;
                self.cfg.apply_web_overrides_live(&ov);
                self.invalidate_snapshot_caches();
                self.push_event("ops_control", "[配置中心] 已在线更新网关路由表并完成内存热生效");
            }
            "sources" => {
                let mut ov = self.cfg.load_web_overrides();

                // Dynamic multi-site CRUD (`siteAction`: "add" | "update" | "delete") with custom user-defined site name
                if let Some(site_act) = body.get("siteAction").and_then(|v| v.as_str()) {
                    let mut sites = ov.monitor_sites.clone().unwrap_or_else(|| self.cfg.active_monitor_sites());
                    match site_act {
                        "add" => {
                            let name = body.get("siteName").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            if name.is_empty() {
                                return Err("请输入站点名称（如：生产主站、海外站）".into());
                            }
                            let provider = body
                                .get("siteProvider")
                                .and_then(|v| v.as_str())
                                .map(crate::config::normalize_site_provider)
                                .unwrap_or("new-api")
                                .to_string();
                            let raw_orig = body.get("siteOrigin").and_then(|v| v.as_str()).unwrap_or("").trim();
                            let origin = validate_pool_origin_url(raw_orig).map_err(|e| format!("站点地址无效: {}", e))?;
                            let uid = body.get("siteUserId").and_then(|v| v.as_str()).unwrap_or("1").trim();
                            let tok = body.get("siteAccessToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let new_id = if !sites.iter().any(|s| s.id == "dedicated") {
                                "dedicated".to_string()
                            } else if !sites.iter().any(|s| s.id == "api") {
                                "api".to_string()
                            } else {
                                format!("site_{}", &Uuid::new_v4().simple().to_string()[..8])
                            };
                            sites.push(crate::config::MonitorSiteEntry {
                                id: new_id,
                                name,
                                provider,
                                origin,
                                user_id: if uid.is_empty() { "1".into() } else { uid.to_string() },
                                access_token: tok,
                                ops_key: String::new(),
                                enabled: true,
                                enabled_groups: Vec::new(),
                                hidden_groups: Vec::new(),
                            });
                        }
                        "update" => {
                            let sid = body.get("siteId").and_then(|v| v.as_str()).unwrap_or("").trim();
                            let entry = sites.iter_mut().find(|s| s.id == sid).ok_or_else(|| "未找到该监控站点".to_string())?;
                            let prev_provider = entry.effective_provider().to_string();
                            if let Some(p) = body.get("siteProvider").and_then(|v| v.as_str()) {
                                entry.provider = crate::config::normalize_site_provider(p).to_string();
                            }
                            if let Some(n) = body.get("siteName").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                                entry.name = n.to_string();
                            }
                            if let Some(o) = body.get("siteOrigin").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                                entry.origin = validate_pool_origin_url(o).map_err(|e| format!("站点地址无效: {}", e))?;
                            }
                            if let Some(u) = body.get("siteUserId").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                                entry.user_id = u.to_string();
                            }
                            if body.get("clearSiteToken").and_then(|v| v.as_bool()) == Some(true) {
                                entry.access_token.clear();
                            } else if let Some(t) = body.get("siteAccessToken").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                                entry.access_token = t.to_string();
                            }
                            if entry.effective_provider() != prev_provider {
                                self.newapi_poller.reset_site(sid);
                                self.native_sites.write().remove(sid);
                            }
                        }
                        "toggle_group" => {
                            let sid = body.get("siteId").and_then(|v| v.as_str()).unwrap_or("").trim();
                            let gname = body.get("groupName").and_then(|v| v.as_str()).unwrap_or("").trim();
                            let visible = body.get("visible").and_then(|v| v.as_bool()).unwrap_or(true);
                            if gname.is_empty() {
                                return Err("分组名称不能为空".into());
                            }
                            let entry = sites.iter_mut().find(|s| s.id == sid).ok_or_else(|| "未找到该监控站点".to_string())?;
                            entry.set_group_visible(gname, visible);
                            let cloned_entry = entry.clone();
                            ov.monitor_sites = Some(sites);
                            self.cfg.save_web_overrides(&ov).map_err(|e| format!("保存分组显示配置失败: {}", e))?;
                            self.cfg.apply_web_overrides_live(&ov);
                            let (gw_inf, gw_pk) = self.gateway_site_inflight_and_peak(sid);
                            if let Some(rebuilt) = self.newapi_poller.rebuild_site_state(&cloned_entry, gw_inf, gw_pk) {
                                self.native_sites.write().insert(sid.to_string(), rebuilt);
                            }
                            self.invalidate_snapshot_caches();
                            return Ok((self.build_settings_payload(), None));
                        }
                        "delete" => {
                            let sid = body.get("siteId").and_then(|v| v.as_str()).unwrap_or("").trim();
                            sites.retain(|s| s.id != sid);
                            self.newapi_poller.reset_site(sid);
                            self.native_sites.write().remove(sid);
                        }
                        _ => return Err("未知的站点操作类型".into()),
                    }
                    ov.monitor_sites = Some(sites);
                }

                if let Some(orig) = body.get("dedicatedOrigin").and_then(|v| v.as_str()) {
                    let t = orig.trim();
                    if t.is_empty() {
                        ov.dedicated_site_origin = Some(String::new());
                    } else {
                        ov.dedicated_site_origin = Some(validate_pool_origin_url(t).map_err(|e| format!("主站 New-API 地址无效: {}", e))?);
                    }
                }
                if let Some(uid) = body.get("dedicatedUserId").and_then(|v| v.as_str()) {
                    if !uid.trim().is_empty() {
                        ov.dedicated_site_user_id = Some(uid.trim().to_string());
                    }
                }
                if body.get("clearDedicatedToken").and_then(|v| v.as_bool()) == Some(true) {
                    ov.dedicated_site_access_token = Some(String::new());
                } else if let Some(tok) = body.get("dedicatedAccessToken").and_then(|v| v.as_str()) {
                    if !tok.trim().is_empty() {
                        ov.dedicated_site_access_token = Some(tok.trim().to_string());
                    }
                }

                if let Some(orig) = body.get("apiOrigin").and_then(|v| v.as_str()) {
                    let t = orig.trim();
                    if t.is_empty() {
                        ov.api_site_origin = Some(String::new());
                    } else {
                        ov.api_site_origin = Some(validate_pool_origin_url(t).map_err(|e| format!("站点二 New-API 地址无效: {}", e))?);
                    }
                }
                if let Some(uid) = body.get("apiUserId").and_then(|v| v.as_str()) {
                    if !uid.trim().is_empty() {
                        ov.api_site_user_id = Some(uid.trim().to_string());
                    }
                }
                if body.get("clearApiToken").and_then(|v| v.as_bool()) == Some(true) {
                    ov.api_site_access_token = Some(String::new());
                } else if let Some(tok) = body.get("apiAccessToken").and_then(|v| v.as_str()) {
                    if !tok.trim().is_empty() {
                        ov.api_site_access_token = Some(tok.trim().to_string());
                    }
                }

                if body.get("clearFeishuWebhook").and_then(|v| v.as_bool()) == Some(true) {
                    ov.feishu_webhook_url = Some(String::new());
                    self.feishu.set_webhook_url(String::new());
                } else if let Some(wh) = body.get("feishuWebhookUrl").and_then(|v| v.as_str()) {
                    let t = wh.trim();
                    if !t.is_empty() {
                        let clean = validate_pool_origin_url(t).map_err(|e| format!("飞书 Webhook 地址无效: {}", e))?;
                        ov.feishu_webhook_url = Some(clean.clone());
                        self.feishu.set_webhook_url(clean);
                    }
                }

                if let Some(bf) = body.get("backfillImageUsage").and_then(|v| v.as_bool()) {
                    ov.backfill_image_usage = Some(bf);
                }
                if let Some(al) = body.get("alertsEnabled").and_then(|v| v.as_bool()) {
                    self.update_controls(&json!({ "alertsEnabled": al }));
                }
                if let Some(ap) = body.get("alertPolicy") {
                    self.update_controls(&json!({ "alertPolicy": ap }));
                }
                if let Some(cdns) = body.get("trustedCdnDomains") {
                    self.update_controls(&json!({ "trustedCdnDomains": cdns }));
                }
                if let Some(vr) = body.get("videoRehostEnabled").and_then(|v| v.as_bool()) {
                    self.update_controls(&json!({ "videoRehostEnabled": vr }));
                }
                if let Some(new_pwd) = body.get("newOpsPassword").and_then(|v| v.as_str()) {
                    let p = new_pwd.trim();
                    if !p.is_empty() {
                        if p.len() < 6 {
                            return Err("新登录密码长度至少需要 6 位".into());
                        }
                        ov.ops_password = Some(p.to_string());
                    }
                }

                self.cfg.save_web_overrides(&ov).map_err(|e| format!("保存连接配置失败: {}", e))?;
                self.cfg.apply_web_overrides_live(&ov);
                if ov.ops_password.is_some() {
                    refreshed_cookie = Some(self.build_session_set_cookie());
                }
                self.push_event("ops_control", "[配置中心] 已更新监控源与通知设置并立即同步");
                let ops_bg = self.clone();
                tokio::spawn(async move {
                    ops_bg.poll_native_sites(true).await;
                });
            }
            "storage" => {
                let mut ov = self.cfg.load_web_overrides();
                let mut next = ov.storage.clone().unwrap_or_default();
                let cur_r2 = self.cfg.active_r2();
                if next.secret_access_key.trim().is_empty() {
                    next.secret_access_key = cur_r2.secret_access_key.clone();
                }

                if let Some(m) = body.get("mode").and_then(|v| v.as_str()) {
                    let clean_m = m.trim().to_ascii_lowercase();
                    next.mode = if clean_m == "local" || clean_m == "r2" { clean_m } else { String::new() };
                }
                if let Some(ep) = body.get("endpoint").and_then(|v| v.as_str()) {
                    let t = ep.trim();
                    if t.is_empty() {
                        next.endpoint.clear();
                    } else {
                        next.endpoint = validate_pool_origin_url(t).map_err(|e| format!("存储 Endpoint 无效: {}", e))?;
                    }
                }
                if let Some(reg) = body.get("region").and_then(|v| v.as_str()) {
                    next.region = reg.trim().to_string();
                }
                if let Some(ak) = body.get("accessKeyId").and_then(|v| v.as_str()) {
                    next.access_key_id = ak.trim().to_string();
                }
                if body.get("clearSecretAccessKey").and_then(|v| v.as_bool()) == Some(true) {
                    next.secret_access_key.clear();
                } else if let Some(sk) = body.get("secretAccessKey").and_then(|v| v.as_str()) {
                    let t = sk.trim();
                    if !t.is_empty() {
                        next.secret_access_key = t.to_string();
                    }
                }
                if let Some(mb) = body.get("mediaBucket").and_then(|v| v.as_str()) {
                    next.media_bucket = mb.trim().to_string();
                }
                if let Some(ib) = body.get("imageBucket").and_then(|v| v.as_str()) {
                    next.image_bucket = ib.trim().to_string();
                }
                if let Some(po) = body.get("publicImageOrigin").and_then(|v| v.as_str()) {
                    let t = po.trim();
                    if t.is_empty() {
                        next.public_image_origin.clear();
                    } else {
                        next.public_image_origin = validate_pool_origin_url(t).map_err(|e| format!("成品图公开域名无效: {}", e))?;
                    }
                }
                if let Some(pm) = body.get("publicMediaOrigin").and_then(|v| v.as_str()) {
                    let t = pm.trim();
                    if t.is_empty() {
                        next.public_media_origin.clear();
                    } else {
                        next.public_media_origin = validate_pool_origin_url(t).map_err(|e| format!("网关公开访问域名无效: {}", e))?;
                    }
                }
                if let Some(ttl) = body.get("localMediaTtlHours").and_then(|v| v.as_u64()) {
                    next.local_media_ttl_hours = Some(ttl.min(8760));
                }
                if let Some(max_mb) = body.get("maxVideoIngestMb").and_then(|v| v.as_u64()) {
                    next.max_video_ingest_mb = Some(max_mb.clamp(16, 1024));
                }

                if next.mode == "r2" {
                    let (eff_r2, _, _, _, _) = crate::config::resolve_effective_storage(
                        &self.cfg.r2,
                        &self.cfg.public_image_origin,
                        &self.cfg.public_media_origin,
                        self.cfg.local_media_ttl_hours(),
                        self.cfg.max_video_ingest_bytes() / (1024 * 1024),
                        Some(&next),
                    );
                    if !eff_r2.is_image_configured() && !eff_r2.is_media_configured() {
                        return Err("S3 / R2 模式需要填写 Endpoint、Access Key、Secret Key 与至少一个存储桶名称".into());
                    }
                }

                ov.storage = Some(next);
                self.cfg.save_web_overrides(&ov).map_err(|e| format!("保存存储配置失败: {}", e))?;
                self.cfg.apply_web_overrides_live(&ov);
                self.push_event("ops_control", "[配置中心] 已在线更新媒体存储配置并热生效");
            }
            "guard" => {
                let mut ov = self.cfg.load_web_overrides();
                let mut next = ov
                    .content_guard
                    .clone()
                    .unwrap_or_else(|| self.cfg.active_content_guard().config.clone());

                if let Some(v) = body.get("enabled").and_then(|v| v.as_bool()) {
                    next.enabled = v;
                }
                if let Some(v) = body.get("scopeImage").and_then(|v| v.as_bool()) {
                    next.scope_image = v;
                }
                if let Some(v) = body.get("scopeVideo").and_then(|v| v.as_bool()) {
                    next.scope_video = v;
                }
                if let Some(v) = body.get("scopeText").and_then(|v| v.as_bool()) {
                    next.scope_text = v;
                }
                if let Some(kws) = body.get("blockedKeywords") {
                    next.blocked_keywords = parse_guard_line_list(kws);
                }
                if let Some(regs) = body.get("blockedRegexes") {
                    let parsed = parse_guard_line_list(regs);
                    for pat in &parsed {
                        if let Err(e) = regex::Regex::new(pat) {
                            return Err(format!("正则规则语法错误 `{}`: {}", pat, e));
                        }
                    }
                    next.blocked_regexes = parsed;
                }
                if let Some(v) = body.get("aiEnabled").and_then(|v| v.as_bool()) {
                    next.ai_enabled = v;
                }
                if let Some(m) = body.get("aiMode").and_then(|v| v.as_str()) {
                    next.ai_mode = if m.trim().eq_ignore_ascii_case("moderation") {
                        "moderation".to_string()
                    } else {
                        "chat".to_string()
                    };
                }
                if let Some(u) = body.get("aiBaseUrl").and_then(|v| v.as_str()) {
                    let t = u.trim();
                    if t.is_empty() {
                        next.ai_base_url.clear();
                    } else {
                        next.ai_base_url = validate_pool_origin_url(t).map_err(|e| format!("AI 审查接口地址无效: {}", e))?;
                    }
                }
                if body.get("clearAiApiKey").and_then(|v| v.as_bool()) == Some(true) {
                    next.ai_api_key.clear();
                } else if let Some(k) = body.get("aiApiKey").and_then(|v| v.as_str()) {
                    let t = k.trim();
                    if !t.is_empty() {
                        next.ai_api_key = t.to_string();
                    }
                }
                if let Some(m) = body.get("aiModel").and_then(|v| v.as_str()) {
                    next.ai_model = m.trim().to_string();
                }
                if let Some(p) = body.get("aiPrompt").and_then(|v| v.as_str()) {
                    next.ai_prompt = p.trim().to_string();
                }
                if let Some(ms) = body.get("aiTimeoutMs").and_then(|v| v.as_u64()) {
                    next.ai_timeout_ms = ms.clamp(500, 30_000);
                }
                if let Some(v) = body.get("failOpen").and_then(|v| v.as_bool()) {
                    next.fail_open = v;
                }
                if let Some(raw_st) = body.get("safetyResponseStatus") {
                    let parsed_st = raw_st
                        .as_u64()
                        .or_else(|| raw_st.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
                    match parsed_st {
                        Some(code) if (400..=499).contains(&code) => {
                            next.safety_response_status = code as u16;
                        }
                        _ => return Err("安全拦截返回状态码必须在 400 到 499 之间".into()),
                    }
                }
                if let Some(msg) = body.get("safetyResponseMessage").and_then(|v| v.as_str()) {
                    let trimmed = msg.trim();
                    if trimmed.chars().count() > 500 {
                        return Err("安全拦截返回提示语最长 500 字符".into());
                    }
                    next.safety_response_message = if trimmed.is_empty() {
                        crate::config::DEFAULT_SAFETY_RESPONSE_MESSAGE.to_string()
                    } else {
                        trimmed.to_string()
                    };
                }

                ov.content_guard = Some(next);
                self.cfg.save_web_overrides(&ov).map_err(|e| format!("保存内容拦截配置失败: {}", e))?;
                self.cfg.apply_web_overrides_live(&ov);
                self.push_event("ops_control", "[配置中心] 已在线更新内容安全拦截与响应策略并热生效");
            }
            _ => return Err("未知的设置分区".into()),
        }

        self.invalidate_snapshot_caches();
        Ok((self.build_settings_payload(), refreshed_cookie))
    }

    pub fn update_controls(&self, patch: &Value) -> Value {
        {
            let mut ctrl = self.cfg.controls.write();
            apply_controls_patch(&mut ctrl, patch);
        }
        self.invalidate_snapshot_caches();
        self.cfg.persist_controls();
        let payload = self.get_controls_payload();
        self.push_event("ops_control", "[监控台] 运行时兜底与告警策略已更新");
        payload
    }

    pub fn build_account_pools_payload(&self, site_key: &str) -> Value {
        let sk = Self::normalize_site(site_key);
        let entries = self.pools_cfg.read().clone();
        let snaps_map = self.pool_snaps.read().clone();
        let all_pools = merge_snapshots_map(&entries, &snaps_map);
        let site_pools: Vec<PoolSnapshot> = if sk == "all" {
            all_pools.clone()
        } else {
            all_pools
                .iter()
                .filter(|p| p.site == sk || p.site == "shared")
                .cloned()
                .collect()
        };
        json!({
            "globalSummary": summarize_pools(&all_pools),
            "siteSummary": summarize_pools(&site_pools),
            "pools": all_pools,
        })
    }

    pub fn get_pools_payload(&self, site_key: &str) -> Value {
        let base = self.build_account_pools_payload(site_key);
        json!({
            "ok": true,
            "schemaVersion": "aigate-pool-v2",
            "schemaExample": standard_pool_schema_example(),
            "mappingPresets": pool_mapping_presets_json(),
            "globalSummary": base["globalSummary"],
            "siteSummary": base["siteSummary"],
            "pools": base["pools"],
        })
    }

    async fn probe_pool_bounded(self: &Arc<Self>, entry: PoolConfigEntry) {
        let ops_bg = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let snap = poll_single_pool(&ops_bg.http, &entry, None).await;
            ops_bg.pool_snaps.write().insert(entry.id.clone(), snap);
            ops_bg.invalidate_snapshot_caches();
            let _ = tx.send(());
        });
        // Bounded 900ms wait: local/fast upstreams return live balance immediately,
        // while slow overseas upstreams never block the save button and finish probing in background.
        let _ = tokio::time::timeout(std::time::Duration::from_millis(900), rx).await;
    }

    pub async fn update_pools_config(self: &Arc<Self>, payload: &Value) -> Result<Value, String> {
        let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("").trim();
        match action {
            "refresh" => {
                self.refresh_all_pools().await;
                Ok(self.get_pools_payload("all"))
            }
            "preview" => {
                let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                let existing = if !id.is_empty() {
                    self.pools_cfg.read().iter().find(|p| p.id == id).cloned()
                } else {
                    None
                };
                let raw_origin = payload.get("origin").and_then(|v| v.as_str()).unwrap_or("").trim();
                let origin = if !raw_origin.is_empty() {
                    validate_pool_origin_url(raw_origin).map_err(|e| e.to_string())?
                } else if let Some(ref ex) = existing {
                    ex.origin.clone()
                } else {
                    return Err("请先填写状态接口地址".into());
                };
                let raw_key = payload.get("authKey").and_then(|v| v.as_str()).unwrap_or("").trim();
                let auth_key = if !raw_key.is_empty() {
                    raw_key.to_string()
                } else if let Some(ref ex) = existing {
                    ex.auth_key.clone()
                } else {
                    String::new()
                };
                let provider = match payload.get("provider").and_then(|v| v.as_str()) {
                    Some("relay-only") => "relay-only".to_string(),
                    Some("new-api") => "new-api".to_string(),
                    Some("sub2api") => "sub2api".to_string(),
                    Some("standard-json") => "standard-json".to_string(),
                    Some("custom-json") => "custom-json".to_string(),
                    Some("gpt2api-go") => "gpt2api-go".to_string(),
                    _ => "pool".to_string(),
                };
                let custom_mapping: Option<poller::PoolCustomMapping> = payload
                    .get("customMapping")
                    .filter(|v| !v.is_null())
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                let probe_entry = PoolConfigEntry {
                    id: "preview_tmp".into(),
                    name: payload.get("name").and_then(|v| v.as_str()).unwrap_or("试采预览").trim().to_string(),
                    site: "shared".into(),
                    provider,
                    origin: origin.clone(),
                    relay_origin: String::new(),
                    relay_key: String::new(),
                    origin_display: mask_origin_display(&origin, ""),
                    auth_key,
                    api_user_id: payload.get("apiUserId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
                    priority: 100,
                    allowed_models: Vec::new(),
                    model_map: HashMap::new(),
                    custom_mapping,
                    low_balance_usd: 0.0,
                    enabled: true,
                    builtin: false,
                };
                Ok(poller::preview_pool_probe(&self.http, &probe_entry).await)
            }
            "toggle" => {
                let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                let enabled = payload.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                let target_entry = {
                    let mut list = self.pools_cfg.write();
                    let item = list.iter_mut().find(|p| p.id == id).ok_or_else(|| "未找到对应号池".to_string())?;
                    item.enabled = enabled;
                    let cloned = item.clone();
                    save_pools_to_disk(&self.cfg, &list);
                    cloned
                };
                self.invalidate_snapshot_caches();
                self.probe_pool_bounded(target_entry.clone()).await;
                self.push_event(
                    "ops_control",
                    &format!("[号池监控] {} 已{}", target_entry.name, if enabled { "启用" } else { "停用" }),
                );
                Ok(self.get_pools_payload("all"))
            }
            "add" => {
                let name = payload.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                if name.is_empty() {
                    return Err("请填写号池名称".into());
                }
                let site_raw = payload.get("site").and_then(|v| v.as_str()).unwrap_or("api");
                let site = if matches!(site_raw, "dedicated" | "api" | "shared") {
                    site_raw.to_string()
                } else {
                    "api".to_string()
                };
                let provider = match payload.get("provider").and_then(|v| v.as_str()) {
                    Some("relay-only") => "relay-only".to_string(),
                    Some("new-api") => "new-api".to_string(),
                    Some("sub2api") => "sub2api".to_string(),
                    Some("standard-json") => "standard-json".to_string(),
                    Some("custom-json") => "custom-json".to_string(),
                    Some("gpt2api-go") => "gpt2api-go".to_string(),
                    _ => "pool".to_string(),
                };
                let raw_origin = payload.get("origin").and_then(|v| v.as_str()).unwrap_or("");
                let origin = validate_pool_origin_url(raw_origin).map_err(|e| e.to_string())?;
                let origin_display = mask_origin_display(
                    &origin,
                    payload.get("originDisplay").and_then(|v| v.as_str()).unwrap_or(""),
                );
                let auth_key = payload.get("authKey").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let api_user_id = payload.get("apiUserId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let priority = payload
                    .get("priority")
                    .and_then(|v| v.as_i64())
                    .map(|n| n.clamp(1, 9999) as i32)
                    .unwrap_or(100);
                let allowed_models = parse_pool_allowed_models(payload.get("allowedModels"));
                let model_map = parse_model_map(payload.get("modelMap"));
                let custom_mapping: Option<poller::PoolCustomMapping> = payload
                    .get("customMapping")
                    .filter(|v| !v.is_null())
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                let is_bal_prov = matches!(provider.as_str(), "new-api" | "sub2api");
                let low_balance_usd = if is_bal_prov {
                    payload
                        .get("lowBalanceUsd")
                        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok())))
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                let id = format!("pool_custom_{}", Uuid::new_v4().simple());
                let entry = PoolConfigEntry {
                    id: id.clone(),
                    name: name.clone(),
                    site,
                    provider,
                    origin,
                    relay_origin: payload.get("relayOrigin").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
                    relay_key: payload.get("relayKey").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
                    origin_display,
                    auth_key,
                    api_user_id,
                    priority,
                    allowed_models,
                    model_map,
                    custom_mapping,
                    low_balance_usd,
                    enabled: true,
                    builtin: false,
                };
                {
                    let mut list = self.pools_cfg.write();
                    list.push(entry.clone());
                    save_pools_to_disk(&self.cfg, &list);
                }
                self.invalidate_snapshot_caches();
                self.probe_pool_bounded(entry).await;
                self.push_event("ops_control", &format!("[号池监控] 新增号池 {}", name));
                Ok(self.get_pools_payload("all"))
            }
            "update" => {
                let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                let updated_entry = {
                    let mut list = self.pools_cfg.write();
                    let cur = list
                        .iter_mut()
                        .find(|p| p.id == id)
                        .ok_or_else(|| "未找到对应号池".to_string())?;
                    if let Some(n) = payload.get("name").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        cur.name = n.to_string();
                    }
                    if let Some(s) = payload.get("site").and_then(|v| v.as_str()) {
                        if matches!(s, "dedicated" | "api" | "shared") {
                            cur.site = s.to_string();
                        }
                    }
                    if let Some(pr) = payload.get("provider").and_then(|v| v.as_str()) {
                        if matches!(
                            pr,
                            "pool" | "standard-json" | "gpt2api-go" | "custom-json" | "relay-only" | "new-api" | "sub2api"
                        ) {
                            cur.provider = pr.to_string();
                        }
                    }
                    if matches!(cur.provider.as_str(), "new-api" | "sub2api") {
                        if let Some(lb) = payload
                            .get("lowBalanceUsd")
                            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok())))
                            .filter(|v| v.is_finite() && *v >= 0.0)
                        {
                            cur.low_balance_usd = lb;
                        }
                    } else {
                        cur.low_balance_usd = 0.0;
                    }
                    if let Some(pri) = payload.get("priority").and_then(|v| v.as_i64()) {
                        cur.priority = pri.clamp(1, 9999) as i32;
                    }
                    if let Some(am_val) = payload.get("allowedModels") {
                        cur.allowed_models = parse_pool_allowed_models(Some(am_val));
                    }
                    if let Some(mm_val) = payload.get("modelMap") {
                        cur.model_map = parse_model_map(Some(mm_val));
                    }
                    if let Some(cm_val) = payload.get("customMapping") {
                        if cm_val.is_null() {
                            cur.custom_mapping = None;
                        } else if let Ok(parsed_cm) = serde_json::from_value::<poller::PoolCustomMapping>(cm_val.clone()) {
                            cur.custom_mapping = Some(parsed_cm);
                        }
                    }
                    if let Some(orig) = payload.get("origin").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        cur.origin = validate_pool_origin_url(orig).map_err(|e| e.to_string())?;
                    }
                    if let Some(disp) = payload.get("originDisplay").and_then(|v| v.as_str()) {
                        cur.origin_display = mask_origin_display(&cur.origin, disp);
                    }
                    if let Some(ro) = payload.get("relayOrigin").and_then(|v| v.as_str()) {
                        let t = ro.trim();
                        if t.is_empty() {
                            cur.relay_origin.clear();
                        } else {
                            cur.relay_origin = validate_pool_origin_url(t).map_err(|e| format!("兜底转发地址无效: {}", e))?;
                        }
                    }
                    if let Some(rk) = payload.get("relayKey").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        cur.relay_key = rk.to_string();
                    }
                    if let Some(ak) = payload.get("authKey").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        cur.auth_key = ak.to_string();
                    }
                    if let Some(uid) = payload.get("apiUserId").and_then(|v| v.as_str()) {
                        cur.api_user_id = uid.trim().to_string();
                    }
                    let cloned = cur.clone();
                    save_pools_to_disk(&self.cfg, &list);
                    cloned
                };
                self.invalidate_snapshot_caches();
                self.probe_pool_bounded(updated_entry.clone()).await;
                self.push_event("ops_control", &format!("[号池监控] 已更新号池配置: {}", updated_entry.name));
                Ok(self.get_pools_payload("all"))
            }
            "delete" => {
                let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                {
                    let mut list = self.pools_cfg.write();
                    let before = list.len();
                    list.retain(|p| p.id != id);
                    if list.len() == before {
                        return Err("未找到要删除的号池".into());
                    }
                    save_pools_to_disk(&self.cfg, &list);
                }
                self.pool_snaps.write().remove(id);
                self.invalidate_snapshot_caches();
                Ok(self.get_pools_payload("all"))
            }
            _ => Err("不支持的号池操作".into()),
        }
    }

    pub fn invalidate_snapshot_caches(&self) {
        self.snapshot_cache.clear();
        self.stats_http_cache.clear();
    }

    pub fn build_snapshot(&self, site_raw: &str, tail_minutes: usize) -> Value {
        let sk_owned = self.resolve_site_id(site_raw);
        let sk = sk_owned.as_str();
        let now = now_unix_ms();
        let cache_key = (sk_owned.clone(), tail_minutes);
        if let Some(cached) = self.snapshot_cache.get(&cache_key) {
            if now - cached.0 < 5_000 {
                return cached.1.clone();
            }
        }
        let configured_sites = self.cfg.active_monitor_sites();
        let cur_min = now.div_euclid(60_000);
        let today_start_ms = cst_midnight_ms(now);
        let today_start_min = today_start_ms.div_euclid(60_000);

        let win_defs: [(&str, i64, u64); 4] = [
            ("m5", cur_min - 4, 300),
            ("h1", cur_min - 59, 3600),
            ("h24", cur_min - 1439, 86400),
            ("today", today_start_min, ((now - today_start_ms).max(1000) / 1000) as u64),
        ];

        let mut leases_by_group: BTreeMap<String, usize> = BTreeMap::new();
        let total_fb_leases = {
            let mut lmap = self.leases.lock();
            lmap.retain(|_, v| v.expires_at_ms > now);
            let mut cnt = 0usize;
            for v in lmap.values() {
                if sk == "all" || v.site == sk {
                    cnt += 1;
                    *leases_by_group.entry(v.group.clone()).or_insert(0) += 1;
                }
            }
            cnt
        };

        let native_guard = self.native_sites.read();
        let ded_native = native_guard.get("dedicated").map_or(false, |n| n.connected);
        let api_native = native_guard.get("api").map_or(false, |n| n.connected);
        let selected_native = if sk == "all" {
            if configured_sites.is_empty() {
                ded_native && api_native
            } else {
                configured_sites
                    .iter()
                    .filter(|s| s.enabled)
                    .all(|s| native_guard.get(&s.id).map_or(false, |n| n.connected))
                    && configured_sites.iter().any(|s| s.enabled)
            }
        } else {
            native_guard.get(sk).map_or(false, |n| n.connected)
        };
        let any_native = if configured_sites.is_empty() {
            ded_native || api_native
        } else {
            configured_sites
                .iter()
                .filter(|s| s.enabled)
                .any(|s| native_guard.get(&s.id).map_or(false, |n| n.connected))
        };
        let use_native = selected_native;
        let use_hybrid = sk == "all" && !use_native && any_native;
        let source_mode = if use_native {
            "site_native"
        } else if use_hybrid {
            "site_hybrid"
        } else {
            "bridge"
        };

        let sites_guard = self.sites.lock();
        // Always read live in-memory gateway inflight (never stale cached log-poll active_total)
        let calc_site_active = |s_key: &str| -> u64 {
            sites_guard
                .get(s_key)
                .map(|st| {
                    st.inflight_by_route
                        .iter()
                        .filter(|(rk, _)| !matches!(rk.as_str(), "media_cdn" | "async_poll" | "other"))
                        .map(|(_, v)| *v)
                        .sum()
                })
                .unwrap_or(0)
        };
        let selected_gw_live = calc_site_active(sk);
        let ded_act = calc_site_active("dedicated");
        let api_act = calc_site_active("api");
        let mut monitor_sites_summary: Vec<Value> = Vec::new();
        let mut sum_cfg_act = 0u64;
        for ms in &configured_sites {
            if !ms.enabled {
                continue;
            }
            let act = calc_site_active(&ms.id);
            sum_cfg_act += act;
            let st_opt = native_guard.get(&ms.id);
            let native_act: u64 = st_opt
                .map(|n| {
                    n.groups
                        .iter()
                        .filter_map(|g| g.get("active").and_then(|v| v.as_u64()))
                        .sum()
                })
                .unwrap_or(0);
            let eff_act = act.max(native_act);
            sum_cfg_act = sum_cfg_act.saturating_sub(act).saturating_add(eff_act);
            let conn = st_opt.map_or(false, |n| n.connected);
            let last_err = st_opt.map(|n| n.last_error.clone()).unwrap_or_default();
            monitor_sites_summary.push(json!({
                "id": ms.id,
                "name": ms.name,
                "provider": ms.effective_provider(),
                "connected": conn,
                "hasAccessToken": !ms.access_token.trim().is_empty(),
                "lastError": last_err,
                "activeGen": eff_act,
            }));
        }
        let all_act = if use_native || use_hybrid {
            if !configured_sites.is_empty() { sum_cfg_act } else { ded_act + api_act }
        } else {
            calc_site_active("all").max(sum_cfg_act.max(ded_act + api_act))
        };

        let mut effective_catalog: Vec<RouteCatalogItem>;
        let mut by_route = BTreeMap::new();
        let mut peak_by_route = BTreeMap::new();
        let mut by_route_model: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        let mut native_win_routes: HashMap<&str, HashMap<String, RawCounter>> = HashMap::new();
        let mut native_win_models: HashMap<&str, HashMap<String, HashMap<String, RawCounter>>> = HashMap::new();
        let mut route_hourly_24h: HashMap<String, [(u64, u64); 24]> = HashMap::new();
        let mut model_hourly_24h: HashMap<String, HashMap<String, [(u64, u64); 24]>> = HashMap::new();
        for (wk, _, _) in win_defs {
            native_win_routes.insert(wk, HashMap::new());
            native_win_models.insert(wk, HashMap::new());
        }

        let target_native_keys: Vec<String> = if sk == "all" {
            if configured_sites.is_empty() {
                vec!["dedicated".into(), "api".into()]
            } else {
                configured_sites.iter().filter(|s| s.enabled).map(|s| s.id.clone()).collect()
            }
        } else {
            vec![sk.to_string()]
        };

        // Also snapshot gateway-side live inflight by group & family as live overlay when polling unmodified New-API `/api/log/`
        let mut gw_banana_inf = 0u64;
        let mut gw_gpt_inf = 0u64;
        let mut gw_draw_inf = 0u64;
        let mut gw_total_peak = 0u64;
        let gw_grp_inflight: HashMap<String, u64>;
        let gw_grp_peak: HashMap<String, u64>;
        let gw_grp_models: HashMap<String, HashMap<String, u64>>;
        let mut gw_seen_groups_set: HashSet<String>;
        let st_ring: Vec<MinuteBucket> = {
            let st_ref = sites_guard.get(sk).unwrap_or_else(|| sites_guard.get("all").unwrap());
            gw_grp_inflight = st_ref.inflight_by_group.clone();
            gw_grp_peak = st_ref.peak_by_group.clone();
            gw_grp_models = st_ref.inflight_by_group_model.clone();
            gw_seen_groups_set = st_ref.seen_gateway_groups.clone();
            for def in &self.catalog {
                if !def.is_gen {
                    continue;
                }
                let act = *st_ref.inflight_by_route.get(&def.id).unwrap_or(&0);
                let pk = (*st_ref.peak_by_route.get(&def.id).unwrap_or(&0)).max(act);
                gw_total_peak += pk;
                if def.family == "banana" {
                    gw_banana_inf += act;
                } else if def.family == "gpt_image" {
                    gw_gpt_inf += act;
                } else {
                    gw_draw_inf += act;
                }
            }
            if !(use_native || use_hybrid) {
                for def in &self.catalog {
                    let act = *st_ref.inflight_by_route.get(&def.id).unwrap_or(&0);
                    let pk = (*st_ref.peak_by_route.get(&def.id).unwrap_or(&0)).max(act);
                    by_route.insert(def.id.clone(), act);
                    peak_by_route.insert(def.id.clone(), pk);
                    if let Some(mm) = st_ref.inflight_by_route_model.get(&def.id) {
                        let mut bm = BTreeMap::new();
                        for (mn, mc) in mm {
                            if *mc > 0 {
                                bm.insert(mn.clone(), *mc);
                            }
                        }
                        if !bm.is_empty() {
                            by_route_model.insert(def.id.clone(), bm);
                        }
                    }
                }
                st_ref.ring.clone()
            } else {
                // Native/hybrid mode only needs scalar fallback/shrink counters from ring — skip cloning route/model HashMaps!
                st_ref
                    .ring
                    .iter()
                    .map(|b| MinuteBucket {
                        min_id: b.min_id,
                        start_ms: b.start_ms,
                        by_route: HashMap::new(),
                        by_route_model: HashMap::new(),
                        fb_triggered: b.fb_triggered,
                        fb_rescued: b.fb_rescued,
                        fb_failed: b.fb_failed,
                        fb_cap_skipped: b.fb_cap_skipped,
                        fb_dur_sum_ms: b.fb_dur_sum_ms,
                        fb_dur_cnt: b.fb_dur_cnt,
                        primary_direct_ok: b.primary_direct_ok,
                        primary_dur_sum_ms: b.primary_dur_sum_ms,
                        url_repaired: b.url_repaired,
                        size_shrink: b.size_shrink,
                    })
                    .collect()
            }
        };
        // Release global telemetry lock immediately so 500+ concurrent relay requests never contend with /ops/stats
        drop(sites_guard);

        if use_native || use_hybrid {
            let mut cat_map: HashMap<String, RouteCatalogItem> = HashMap::new();
            let mut site_names_by_gid: HashMap<String, Vec<String>> = HashMap::new();
            for nk in &target_native_keys {
                let Some(ns) = native_guard.get(nk.as_str()) else { continue };
                if !ns.connected {
                    continue;
                }
                let s_lbl = configured_sites
                    .iter()
                    .find(|s| &s.id == nk)
                    .map(|s| s.name.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| nk.clone());
                for g in &ns.groups {
                    let g_name = g.get("group").and_then(|v| v.as_str()).unwrap_or("");
                    let g_fam = g.get("family").and_then(|v| v.as_str()).unwrap_or("");
                    let def = build_dynamic_native_group_def(g_name, g_fam);
                    cat_map.entry(def.id.clone()).or_insert_with(|| def.clone());
                    let s_vec = site_names_by_gid.entry(def.id.clone()).or_default();
                    if !s_vec.contains(&s_lbl) {
                        s_vec.push(s_lbl.clone());
                    }
                    *by_route.entry(def.id.clone()).or_insert(0) += g.get("active").and_then(|v| v.as_u64()).unwrap_or(0);
                    *peak_by_route.entry(def.id.clone()).or_insert(0) += g.get("peak_active").and_then(|v| v.as_u64()).unwrap_or(0);
                    for (wk, nk_win) in [("m5", "5m"), ("h1", "1h"), ("h24", "24h"), ("today", "today")] {
                        if let Some(w_val) = g.pointer(&format!("/windows/{}", nk_win)) {
                            let dst = native_win_routes.get_mut(wk).unwrap().entry(def.id.clone()).or_default();
                            merge_json_raw_stat(dst, w_val);
                        }
                    }
                    merge_json_hourly24h(
                        route_hourly_24h.entry(def.id.clone()).or_insert([(0u64, 0u64); 24]),
                        g.get("hourly24h"),
                    );
                    if let Some(models) = g.get("models").and_then(|v| v.as_array()) {
                        let g_mh = model_hourly_24h.entry(def.id.clone()).or_default();
                        for m in models {
                            let m_name = m.get("model").and_then(|v| v.as_str()).unwrap_or("").trim();
                            if m_name.is_empty() {
                                continue;
                            }
                            let m_act = m.get("active").and_then(|v| v.as_u64()).unwrap_or(0);
                            if m_act > 0 {
                                *by_route_model
                                    .entry(def.id.clone())
                                    .or_default()
                                    .entry(m_name.to_string())
                                    .or_insert(0) += m_act;
                            }
                            for (wk, nk_win) in [("m5", "5m"), ("h1", "1h"), ("h24", "24h"), ("today", "today")] {
                                if let Some(mw_val) = m.pointer(&format!("/windows/{}", nk_win)) {
                                    let dst = native_win_models
                                        .get_mut(wk)
                                        .unwrap()
                                        .entry(def.id.clone())
                                        .or_default()
                                        .entry(m_name.to_string())
                                        .or_default();
                                    merge_json_raw_stat(dst, mw_val);
                                }
                            }
                            merge_json_hourly24h(
                                g_mh.entry(m_name.to_string()).or_insert([(0u64, 0u64); 24]),
                                m.get("hourly24h"),
                            );
                        }
                    }
                }
            }
            for (gid, def) in &mut cat_map {
                if let Some(s_list) = site_names_by_gid.get(gid) {
                    if !s_list.is_empty() {
                        def.upstream = s_list.join(" + ");
                    }
                }
                if let Some(&g_act) = gw_grp_inflight.get(gid) {
                    let cur_entry = by_route.entry(gid.clone()).or_insert(0);
                    if *cur_entry < g_act {
                        *cur_entry = g_act;
                    }
                }
                if let Some(&g_pk) = gw_grp_peak.get(gid) {
                    let g_act = gw_grp_inflight.get(gid).copied().unwrap_or(0);
                    let pk_entry = peak_by_route.entry(gid.clone()).or_insert(0);
                    if *pk_entry < g_pk.max(g_act) {
                        *pk_entry = g_pk.max(g_act);
                    }
                }
                if let Some(gm_map) = gw_grp_models.get(gid) {
                    for (mn, &mc) in gm_map {
                        if mc > 0 {
                            let dst_m = by_route_model
                                .entry(gid.clone())
                                .or_default()
                                .entry(mn.clone())
                                .or_insert(0);
                            if *dst_m < mc {
                                *dst_m = mc;
                            }
                        }
                    }
                }
            }

            // Auto-attribute gateway live concurrency from unmapped route labels to matching New-API groups
            // so routes without explicit `/@group` or `fallback_group` still report real per-group & per-model concurrency.
            let active_routes_for_attr = self.cfg.active_routes();
            let mut unmapped_gid_meta: HashMap<String, (String, String)> = HashMap::new();
            for r in &active_routes_for_attr {
                if r.internal_alias {
                    continue;
                }
                let r_fg = r.fallback_group.trim();
                if !r_fg.is_empty() {
                    let fg_canon = crate::relay::canonicalize_group_tag(r_fg, &self.cfg);
                    let fg_gid = build_dynamic_native_group_def(&fg_canon, "").id;
                    if cat_map.contains_key(&fg_gid) {
                        gw_seen_groups_set.insert(fg_gid);
                    }
                }
                let def_lbl = r
                    .label
                    .split(" - ")
                    .next()
                    .unwrap_or(&r.label)
                    .trim()
                    .trim_end_matches(" 分组");
                if !def_lbl.is_empty() {
                    let def_item = build_dynamic_native_group_def(def_lbl, "");
                    let lbl_low = r.label.to_ascii_lowercase();
                    let pfx_low = r.prefix.to_ascii_lowercase();
                    let fam = if r.dual_protocol || r.kind == crate::config::RouteKind::GeminiDual {
                        "banana"
                    } else if def_item.family != "custom" {
                        def_item.family.as_str()
                    } else if lbl_low.contains("gpt-image") || lbl_low.contains("gpt_image") || pfx_low.contains("oai") {
                        "gpt_image"
                    } else {
                        "custom"
                    };
                    unmapped_gid_meta.insert(def_item.id, (lbl_low, fam.to_string()));
                }
            }

            // Build model -> candidate New-API groups index (preserving canonical New-API model names & traffic weights)
            let mut model_candidates: HashMap<String, Vec<(String, String, u64, u64, u64, u64)>> = HashMap::new();
            let mut family_best_gid: HashMap<String, (String, u64)> = HashMap::new();
            for (cat_gid, def) in &cat_map {
                let h24_tot = native_win_routes
                    .get("h24")
                    .and_then(|m| m.get(cat_gid))
                    .map(|c| c.total)
                    .unwrap_or(0);
                if matches!(def.family.as_str(), "banana" | "gpt_image" | "video") {
                    let ent = family_best_gid
                        .entry(def.family.clone())
                        .or_insert_with(|| (cat_gid.clone(), 0));
                    if h24_tot > ent.1 {
                        *ent = (cat_gid.clone(), h24_tot);
                    }
                }
                let mut seen_m_in_grp: HashMap<String, String> = HashMap::new();
                for wk in ["h24", "today", "h1", "m5"] {
                    if let Some(mm) = native_win_models.get(wk).and_then(|m| m.get(cat_gid)) {
                        for m_name in mm.keys() {
                            seen_m_in_grp
                                .entry(m_name.to_ascii_lowercase())
                                .or_insert_with(|| m_name.clone());
                        }
                    }
                }
                for (m_low, m_orig) in seen_m_in_grp {
                    let m5_t = native_win_models
                        .get("m5")
                        .and_then(|m| m.get(cat_gid))
                        .and_then(|mm| mm.get(&m_orig))
                        .map(|c| c.total)
                        .unwrap_or(0);
                    let h1_t = native_win_models
                        .get("h1")
                        .and_then(|m| m.get(cat_gid))
                        .and_then(|mm| mm.get(&m_orig))
                        .map(|c| c.total)
                        .unwrap_or(0);
                    let h24_t = native_win_models
                        .get("h24")
                        .and_then(|m| m.get(cat_gid))
                        .and_then(|mm| mm.get(&m_orig))
                        .map(|c| c.total)
                        .unwrap_or(0);
                    let td_t = native_win_models
                        .get("today")
                        .and_then(|m| m.get(cat_gid))
                        .and_then(|mm| mm.get(&m_orig))
                        .map(|c| c.total)
                        .unwrap_or(0);
                    model_candidates
                        .entry(m_low)
                        .or_default()
                        .push((cat_gid.clone(), m_orig, m5_t, h1_t, h24_t, td_t));
                }
            }

            let pick_best_cat_gid = |model_name: &str, route_lbl_low: &str, route_fam: &str| -> Option<(String, String)> {
                let r_is_ent = route_lbl_low.contains("企业") || route_lbl_low.contains("ent");
                let r_is_b64 = route_lbl_low.contains("base64") || route_lbl_low.contains("b64");
                let m_low = model_name.trim().to_ascii_lowercase();
                if !m_low.is_empty() {
                    if let Some(cands) = model_candidates.get(&m_low) {
                        if let Some((best_gid, best_orig, _, _, _, _)) = cands.iter().max_by_key(|(cgid, _, m5, h1, h24, td)| {
                            let g_def = cat_map.get(cgid);
                            let g_lbl_low = g_def.map(|d| d.label.to_ascii_lowercase()).unwrap_or_default();
                            let g_fam = g_def.map(|d| d.family.as_str()).unwrap_or("");
                            let g_is_ent = g_lbl_low.contains("企业") || g_lbl_low.contains("ent");
                            let g_is_b64 = g_lbl_low.contains("base64") || g_lbl_low.contains("b64");
                            let mut affinity: u8 = 0;
                            if r_is_ent && g_is_ent {
                                affinity += 4;
                            } else if !r_is_ent && !g_is_ent {
                                affinity += 2;
                            }
                            if r_is_b64 && g_is_b64 {
                                affinity += 4;
                            } else if !r_is_b64 && !g_is_b64 {
                                affinity += 2;
                            }
                            if !route_fam.is_empty() && route_fam != "custom" && g_fam == route_fam {
                                affinity += 1;
                            }
                            (affinity, *m5 > 0, *m5, *h1, *h24, *td)
                        }) {
                            return Some((best_gid.clone(), best_orig.clone()));
                        }
                    }
                }
                if !route_lbl_low.is_empty() {
                    let tokens: Vec<&str> = route_lbl_low
                        .split(|c: char| !c.is_alphanumeric() && !('\u{4e00}'..='\u{9fff}').contains(&c))
                        .filter(|tok| tok.chars().count() >= 2 && !matches!(*tok, "gpt" | "image" | "dual" | "url" | "api" | "self"))
                        .collect();
                    if !tokens.is_empty() {
                        if let Some((best_gid, _)) = cat_map
                            .iter()
                            .filter(|(_, def)| {
                                let gl = def.label.to_ascii_lowercase();
                                tokens.iter().any(|tok| gl.contains(tok))
                            })
                            .max_by_key(|(cgid, def)| {
                                let gl = def.label.to_ascii_lowercase();
                                let hits = tokens.iter().filter(|tok| gl.contains(**tok)).count();
                                let h24_t = native_win_routes
                                    .get("h24")
                                    .and_then(|m| m.get(*cgid))
                                    .map(|c| c.total)
                                    .unwrap_or(0);
                                (hits, h24_t)
                            })
                        {
                            return Some((best_gid.clone(), model_name.to_string()));
                        }
                    }
                }
                if matches!(route_fam, "banana" | "gpt_image" | "video") {
                    if let Some((best_gid, _)) = family_best_gid.get(route_fam) {
                        return Some((best_gid.clone(), model_name.to_string()));
                    }
                }
                None
            };

            let mut unmapped_gids: HashSet<String> = HashSet::new();
            for k in gw_grp_inflight
                .keys()
                .chain(gw_grp_peak.keys())
                .chain(gw_grp_models.keys())
            {
                if !cat_map.contains_key(k) {
                    unmapped_gids.insert(k.clone());
                }
            }
            let mut auto_by_route: HashMap<String, u64> = HashMap::new();
            let mut auto_peak_by_route: HashMap<String, u64> = HashMap::new();
            let mut auto_by_route_model: HashMap<String, HashMap<String, u64>> = HashMap::new();
            for ugid in &unmapped_gids {
                let (route_lbl_low, route_fam) = unmapped_gid_meta
                    .get(ugid)
                    .map(|(l, f)| (l.as_str(), f.as_str()))
                    .unwrap_or(("", ""));
                let g_act = gw_grp_inflight.get(ugid).copied().unwrap_or(0);
                let g_pk = gw_grp_peak.get(ugid).copied().unwrap_or(0);
                let mut attributed_act_sum = 0u64;
                let mut target_hits: HashMap<String, u64> = HashMap::new();
                if let Some(gm_map) = gw_grp_models.get(ugid) {
                    for (mn, &mc) in gm_map {
                        if let Some((target_gid, canon_model)) = pick_best_cat_gid(mn, route_lbl_low, route_fam) {
                            gw_seen_groups_set.insert(target_gid.clone());
                            *target_hits.entry(target_gid.clone()).or_insert(0) += mc.max(1);
                            if mc > 0 {
                                *auto_by_route_model
                                    .entry(target_gid.clone())
                                    .or_default()
                                    .entry(canon_model)
                                    .or_insert(0) += mc;
                                *auto_by_route.entry(target_gid).or_insert(0) += mc;
                                attributed_act_sum += mc;
                            }
                        }
                    }
                }
                let rem_act = g_act.saturating_sub(attributed_act_sum);
                if rem_act > 0 || g_pk > 0 {
                    let primary_target = target_hits
                        .iter()
                        .max_by_key(|(_, v)| **v)
                        .map(|(k, _)| k.clone())
                        .or_else(|| pick_best_cat_gid("", route_lbl_low, route_fam).map(|(k, _)| k));
                    if let Some(primary_gid) = primary_target {
                        gw_seen_groups_set.insert(primary_gid.clone());
                        if rem_act > 0 {
                            *auto_by_route.entry(primary_gid.clone()).or_insert(0) += rem_act;
                        }
                        if g_pk > 0 {
                            let pk_e = auto_peak_by_route.entry(primary_gid).or_insert(0);
                            if *pk_e < g_pk {
                                *pk_e = g_pk;
                            }
                        }
                    }
                }
            }
            for (cat_gid, a_act) in auto_by_route {
                if a_act > 0 {
                    *by_route.entry(cat_gid).or_insert(0) += a_act;
                }
            }
            for (cat_gid, mm) in auto_by_route_model {
                let dst = by_route_model.entry(cat_gid).or_default();
                for (mn, mc) in mm {
                    if mc > 0 {
                        *dst.entry(mn).or_insert(0) += mc;
                    }
                }
            }
            for cat_gid in cat_map.keys() {
                let cur_act = by_route.get(cat_gid).copied().unwrap_or(0);
                let a_pk = auto_peak_by_route.get(cat_gid).copied().unwrap_or(0);
                let cand_pk = cur_act.max(a_pk);
                if cand_pk > 0 {
                    let pk_key = (sk.to_string(), cat_gid.clone());
                    let eff_pk = {
                        let mut stored = self.attributed_group_peaks.entry(pk_key).or_insert(0);
                        if cand_pk > *stored {
                            *stored = cand_pk;
                        }
                        *stored
                    };
                    let pk_entry = peak_by_route.entry(cat_gid.clone()).or_insert(0);
                    if *pk_entry < eff_pk {
                        *pk_entry = eff_pk;
                    }
                } else if let Some(stored) = self.attributed_group_peaks.get(&(sk.to_string(), cat_gid.clone())) {
                    let eff_pk = *stored;
                    if eff_pk > 0 {
                        let pk_entry = peak_by_route.entry(cat_gid.clone()).or_insert(0);
                        if *pk_entry < eff_pk {
                            *pk_entry = eff_pk;
                        }
                    }
                }
            }
            let h24_totals: HashMap<String, u64> = native_win_routes
                .get("h24")
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.total)).collect())
                .unwrap_or_default();
            effective_catalog = cat_map.into_values().collect();
            effective_catalog.sort_by(|a, b| {
                h24_totals
                    .get(&b.id)
                    .unwrap_or(&0)
                    .cmp(h24_totals.get(&a.id).unwrap_or(&0))
                    .then_with(|| a.label.cmp(&b.label))
            });
        } else {
            effective_catalog = self.catalog.clone();
        }

        let mut active_banana = 0u64;
        let mut active_gpt = 0u64;
        let mut active_video = 0u64;
        let mut active_draw = 0u64;
        let mut active_gen = 0u64;
        let mut peak_concurrency = 0u64;
        for nk in &target_native_keys {
            if let Some(ns) = native_guard.get(nk.as_str()) {
                if ns.connected {
                    peak_concurrency = peak_concurrency.max(ns.peak_active);
                }
            }
        }

        for def in &effective_catalog {
            let act = *by_route.get(&def.id).unwrap_or(&0);
            let pk = (*peak_by_route.get(&def.id).unwrap_or(&0)).max(act);
            if def.is_gen {
                active_gen += act;
                peak_concurrency += pk;
                if def.family == "banana" {
                    active_banana += act;
                } else if def.family == "gpt_image" {
                    active_gpt += act;
                } else if def.family == "video" {
                    active_video += act;
                } else {
                    active_draw += act;
                }
            }
        }
        // Keep real-time gateway inflight consistent between site tab badges and KPI card
        let gw_inf_sum = (gw_banana_inf + gw_gpt_inf + gw_draw_inf).max(selected_gw_live);
        if (use_native || use_hybrid) && active_gen < gw_inf_sum {
            active_gen = gw_inf_sum;
            active_banana = active_banana.max(gw_banana_inf);
            active_gpt = active_gpt.max(gw_gpt_inf);
            active_draw = active_draw.max(gw_draw_inf);
        }
        if peak_concurrency < gw_total_peak {
            peak_concurrency = gw_total_peak;
        }

        let ctrl_snap = self.cfg.controls.read().clone();
        let mut windows_out = serde_json::Map::new();

        for (wk, min_from, w_sec) in win_defs {
            let mut gen_acc = RawCounter::default();
            let mut banana_acc = RawCounter::default();
            let mut gpt_acc = RawCounter::default();
            let mut video_acc = RawCounter::default();
            let mut draw_acc = RawCounter::default();
            let mut route_map: HashMap<String, RawCounter> = HashMap::new();
            let mut route_models: HashMap<String, HashMap<String, RawCounter>> = HashMap::new();

            let mut fb_trig = 0u64;
            let mut fb_resc = 0u64;
            let mut fb_fail = 0u64;
            let mut fb_skip = 0u64;
            let mut pri_ok = 0u64;
            let mut pri_dur = 0u64;
            let mut url_rep = 0u64;
            let mut shrinks_cnt = 0u64;

            for b in &st_ring {
                if b.min_id < min_from || b.min_id > cur_min {
                    continue;
                }
                fb_trig += b.fb_triggered;
                fb_resc += b.fb_rescued;
                fb_fail += b.fb_failed;
                fb_skip += b.fb_cap_skipped;
                pri_ok += b.primary_direct_ok;
                pri_dur += b.primary_dur_sum_ms;
                url_rep += b.url_repaired;
                shrinks_cnt += b.size_shrink;

                if !(use_native || use_hybrid) {
                    let h_idx_24 = if wk == "h24" {
                        Some(((b.min_id - min_from) / 60).clamp(0, 23) as usize)
                    } else {
                        None
                    };
                    for (rid, rc) in &b.by_route {
                        route_map.entry(rid.clone()).or_default().merge(rc);
                        if let Some(hi) = h_idx_24 {
                            let hb = route_hourly_24h.entry(rid.clone()).or_insert([(0u64, 0u64); 24]);
                            hb[hi].0 += rc.ok2xx;
                            hb[hi].1 += rc.s429 + rc.s5xx;
                        }
                    }
                    for (rid, mm) in &b.by_route_model {
                        let dst_mm = route_models.entry(rid.clone()).or_default();
                        let mut dst_mh = if h_idx_24.is_some() {
                            Some(model_hourly_24h.entry(rid.clone()).or_default())
                        } else {
                            None
                        };
                        for (m_name, mc) in mm {
                            dst_mm.entry(m_name.clone()).or_default().merge(mc);
                            if let (Some(hi), Some(mh_map)) = (h_idx_24, dst_mh.as_deref_mut()) {
                                let hb = mh_map.entry(m_name.clone()).or_insert([(0u64, 0u64); 24]);
                                hb[hi].0 += mc.ok2xx;
                                hb[hi].1 += mc.s429 + mc.s5xx;
                            }
                        }
                    }
                }
            }

            if use_native || use_hybrid {
                if let Some(nr) = native_win_routes.remove(wk) {
                    route_map = nr;
                }
                if let Some(nm) = native_win_models.remove(wk) {
                    route_models = nm;
                }
            }

            let mut routes_json = serde_json::Map::new();
            for def in &effective_catalog {
                let rc = route_map.get(&def.id).cloned().unwrap_or_default();
                if def.is_gen {
                    gen_acc.merge(&rc);
                    if def.family == "banana" {
                        banana_acc.merge(&rc);
                    } else if def.family == "gpt_image" {
                        gpt_acc.merge(&rc);
                    } else if def.family == "video" {
                        video_acc.merge(&rc);
                    } else {
                        draw_acc.merge(&rc);
                    }
                }
                let mut models_arr: Vec<(u64, String, Value)> = Vec::new();
                if let Some(mm) = route_models.get(&def.id) {
                    for (m_name, mc) in mm {
                        if mc.total > 0 || use_native {
                            let mut mv = mc.finalize(w_sec);
                            mv["model"] = Value::String(m_name.clone());
                            models_arr.push((mc.total, m_name.clone(), mv));
                        }
                    }
                }
                models_arr.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let models_json: Vec<Value> = models_arr.into_iter().map(|(_, _, v)| v).collect();

                let mut r_obj = rc.finalize(w_sec);
                r_obj["models"] = Value::Array(models_json);
                r_obj["upstreams"] = Value::Array(Vec::new());
                routes_json.insert(def.id.clone(), r_obj);
            }

            let pri_avg_ms = if pri_ok > 0 {
                pri_dur / pri_ok
            } else {
                routes_json
                    .get("grp_banana")
                    .and_then(|v| v.get("avgLatencyMs"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
            };
            let eff_pri_ok = if pri_ok > 0 {
                pri_ok
            } else {
                routes_json
                    .get("grp_banana")
                    .and_then(|v| v.get("ok2xx"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
            };
            windows_out.insert(
                wk.to_string(),
                json!({
                    "gen": gen_acc.finalize(w_sec),
                    "families": {
                        "banana": banana_acc.finalize(w_sec),
                        "gptImage": gpt_acc.finalize(w_sec),
                        "video": video_acc.finalize(w_sec),
                        "drawGroup": draw_acc.finalize(w_sec),
                    },
                    "routes": routes_json,
                    "primaryDirectOk": eff_pri_ok,
                    "primaryAvgLatencyMs": pri_avg_ms,
                    "urlRepaired": url_rep,
                    "sizeShrink": shrinks_cnt,
                    "fbTriggered": fb_trig,
                    "fbRescued": fb_resc,
                    "fbFailed": fb_fail,
                    "fbCapSkipped": fb_skip,
                    "fbModels": ctrl_snap.fallback_models,
                    "fbGroups": ctrl_snap.fallback_groups,
                }),
            );
        }

        // Build pre-aggregated 24-hour availability percentages for gen, each group, and every single model
        let mut gen_hourly_24h = [(0u64, 0u64); 24];
        let mut uptime_routes_json = serde_json::Map::new();
        let mut uptime_models_json = serde_json::Map::new();
        for def in &effective_catalog {
            let r_hb = route_hourly_24h.get(&def.id).copied().unwrap_or([(0u64, 0u64); 24]);
            if def.is_gen {
                for h in 0..24 {
                    gen_hourly_24h[h].0 += r_hb[h].0;
                    gen_hourly_24h[h].1 += r_hb[h].1;
                }
            }
            uptime_routes_json.insert(def.id.clone(), finalize_hourly_uptime(&r_hb));
            if let Some(m_map) = model_hourly_24h.get(&def.id) {
                let mut m_out = serde_json::Map::new();
                for (m_name, m_hb) in m_map {
                    m_out.insert(m_name.clone(), finalize_hourly_uptime(m_hb));
                }
                uptime_models_json.insert(def.id.clone(), Value::Object(m_out));
            }
        }
        let uptime_24h_json = json!({
            "startMin": cur_min - 1439,
            "gen": finalize_hourly_uptime(&gen_hourly_24h),
            "routes": Value::Object(uptime_routes_json),
            "models": Value::Object(uptime_models_json),
        });

        // Build 24h columnar series (rate == -1.0 when 0 valid calls so UI renders gray idle bar)
        let len = if tail_minutes > 0 {
            tail_minutes.min(MINUTE_RING_SIZE)
        } else {
            MINUTE_RING_SIZE
        };
        let start_min = cur_min - (len as i64) + 1;
        let mut col_total = vec![0u64; len];
        let mut col_ok = vec![0u64; len];
        let mut col_rescued = vec![0u64; len];
        let mut col_s400 = vec![0u64; len];
        let mut col_s451 = vec![0u64; len];
        let mut col_err = vec![0u64; len];
        let mut col_rate = vec![-1.0f64; len];
        let mut col_lat_gen = vec![0.0f64; len];
        let mut col_lat_pri = vec![0.0f64; len];
        let mut col_lat_fb = vec![0.0f64; len];
        let mut col_lat_bn_b64 = vec![0.0f64; len];
        let mut col_lat_bn_url = vec![0.0f64; len];
        let mut col_lat_gpt_all = vec![0.0f64; len];
        let col_lat_gpt_pool = vec![0.0f64; len];
        let mut col_lat_gpt_self = vec![0.0f64; len];
        let mut col_lat_gpt_codex = vec![0.0f64; len];
        let mut col_lat_gpt_guan = vec![0.0f64; len];
        let mut col_lat_gpt_ad = vec![0.0f64; len];
        let mut col_lat_video = vec![0.0f64; len];
        let mut col_lat_other = vec![0.0f64; len];
        let mut col_lat_max = vec![0.0f64; len];

        struct GroupSeriesCols {
            label: String,
            total: Vec<u64>,
            ok: Vec<u64>,
            err: Vec<u64>,
            rate: Vec<f64>,
            lat: Vec<f64>,
            max_lat: Vec<f64>,
        }
        let mut grp_series_map: HashMap<String, GroupSeriesCols> = HashMap::new();
        for def in effective_catalog.iter().filter(|d| d.is_gen).take(28) {
            grp_series_map.insert(
                def.id.clone(),
                GroupSeriesCols {
                    label: def.label.clone(),
                    total: vec![0u64; len],
                    ok: vec![0u64; len],
                    err: vec![0u64; len],
                    rate: vec![-1.0f64; len],
                    lat: vec![0.0f64; len],
                    max_lat: vec![0.0f64; len],
                },
            );
        }

        for i in 0..len {
            let m_id = start_min + (i as i64);
            let idx = (m_id.rem_euclid(MINUTE_RING_SIZE as i64)) as usize;
            let b = &st_ring[idx];
            if b.min_id == m_id {
                col_rescued[i] = b.fb_rescued;
                if b.fb_dur_cnt > 0 {
                    col_lat_fb[i] = ((b.fb_dur_sum_ms as f64 / b.fb_dur_cnt as f64) / 100.0).round() / 10.0;
                }
            }

            if use_native || use_hybrid {
                let mut tot = 0u64;
                let mut ok = 0u64;
                let mut s400 = 0u64;
                let mut s451 = 0u64;
                let mut err = 0u64;
                let mut lat_sum = 0u64;
                let mut lat_cnt = 0u64;
                let mut max_ms = 0u64;
                let mut bn_sum = (0u64, 0u64);
                let mut gpt_sum = (0u64, 0u64);
                let mut vid_sum = (0u64, 0u64);
                let mut oth_sum = (0u64, 0u64);
                let mut per_grp_min: HashMap<String, NativeMinutePoint> = HashMap::new();

                for nk in &target_native_keys {
                    let Some(ns) = native_guard.get(nk.as_str()) else { continue };
                    if !ns.connected {
                        continue;
                    }
                    if let Some(by_grp) = ns.minute_map.get(&m_id) {
                        for (def, pt) in by_grp.values() {
                            tot += pt.total;
                            ok += pt.ok;
                            s400 += pt.s400;
                            s451 += pt.s451;
                            err += pt.err;
                            lat_sum += pt.lat_sum_ms;
                            lat_cnt += pt.lat_cnt;
                            max_ms = max_ms.max(pt.max_ms);

                            if grp_series_map.contains_key(&def.id) {
                                let acc_pt = per_grp_min.entry(def.id.clone()).or_default();
                                acc_pt.total += pt.total;
                                acc_pt.ok += pt.ok;
                                acc_pt.err += pt.err;
                                acc_pt.lat_sum_ms += pt.lat_sum_ms;
                                acc_pt.lat_cnt += pt.lat_cnt;
                                acc_pt.max_ms = acc_pt.max_ms.max(pt.max_ms);
                            }

                            match def.family.as_str() {
                                "banana" => {
                                    bn_sum.0 += pt.lat_sum_ms;
                                    bn_sum.1 += pt.lat_cnt;
                                }
                                "gpt_image" => {
                                    gpt_sum.0 += pt.lat_sum_ms;
                                    gpt_sum.1 += pt.lat_cnt;
                                }
                                "video" => {
                                    vid_sum.0 += pt.lat_sum_ms;
                                    vid_sum.1 += pt.lat_cnt;
                                }
                                _ => {
                                    oth_sum.0 += pt.lat_sum_ms;
                                    oth_sum.1 += pt.lat_cnt;
                                }
                            }
                        }
                    }
                }
                let pair_sec = |(s, c): (u64, u64)| -> f64 {
                    if c > 0 { (((s as f64) / (c as f64)) / 100.0).round() / 10.0 } else { 0.0 }
                };
                for (gid, gpt) in per_grp_min {
                    if let Some(gcol) = grp_series_map.get_mut(&gid) {
                        gcol.total[i] = gpt.total;
                        gcol.ok[i] = gpt.ok;
                        gcol.err[i] = gpt.err;
                        let g_valid = gpt.ok + gpt.err;
                        if g_valid > 0 {
                            gcol.rate[i] = ((gpt.ok as f64 / g_valid as f64) * 1000.0).round() / 10.0;
                        }
                        gcol.lat[i] = pair_sec((gpt.lat_sum_ms, gpt.lat_cnt));
                        gcol.max_lat[i] = ((gpt.max_ms as f64) / 100.0).round() / 10.0;
                    }
                }
                col_total[i] = tot;
                col_ok[i] = ok;
                col_s400[i] = s400;
                col_s451[i] = s451;
                col_err[i] = err;
                let valid = ok + err;
                if valid > 0 {
                    col_rate[i] = ((ok as f64 / valid as f64) * 1000.0).round() / 10.0;
                }
                col_lat_gen[i] = pair_sec((lat_sum, lat_cnt));
                col_lat_bn_b64[i] = pair_sec(bn_sum);
                col_lat_pri[i] = col_lat_bn_b64[i];
                col_lat_gpt_all[i] = pair_sec(gpt_sum);
                col_lat_video[i] = pair_sec(vid_sum);
                col_lat_other[i] = pair_sec(oth_sum);
                col_lat_max[i] = ((max_ms as f64) / 100.0).round() / 10.0;
                continue;
            }

            if b.min_id != m_id {
                continue;
            }
            let mut gen_c = RawCounter::default();
            let mut bn_b64_c = RawCounter::default();
            let mut bn_url_c = RawCounter::default();
            let mut gpt_all_c = RawCounter::default();
            let mut other_c = RawCounter::default();

            for def in &self.catalog {
                if !def.is_gen {
                    continue;
                }
                if let Some(rc) = b.by_route.get(&def.id) {
                    gen_c.merge(rc);
                    if let Some(gcol) = grp_series_map.get_mut(&def.id) {
                        gcol.total[i] = rc.total;
                        gcol.ok[i] = rc.ok2xx;
                        let r_err = rc.s429 + rc.s5xx;
                        gcol.err[i] = r_err;
                        let r_valid = rc.ok2xx + r_err;
                        if r_valid > 0 {
                            gcol.rate[i] = ((rc.ok2xx as f64 / r_valid as f64) * 1000.0).round() / 10.0;
                        }
                        gcol.lat[i] = avg_sec(rc);
                        gcol.max_lat[i] = ((rc.max_lat_ms as f64) / 100.0).round() / 10.0;
                    }
                    match def.id.as_str() {
                        "banana_b64" | "banana_as" => bn_b64_c.merge(rc),
                        "banana_url" => bn_url_c.merge(rc),
                        "oai_self" => {
                            gpt_all_c.merge(rc);
                            col_lat_gpt_self[i] = avg_sec(rc);
                        }
                        "oai_codex" => {
                            gpt_all_c.merge(rc);
                            col_lat_gpt_codex[i] = avg_sec(rc);
                        }
                        "oai_guan" => {
                            gpt_all_c.merge(rc);
                            col_lat_gpt_guan[i] = avg_sec(rc);
                        }
                        "oai_ad" => {
                            gpt_all_c.merge(rc);
                            col_lat_gpt_ad[i] = avg_sec(rc);
                        }
                        _ => other_c.merge(rc),
                    }
                }
            }

            col_total[i] = gen_c.total;
            col_ok[i] = gen_c.ok2xx;
            col_s400[i] = gen_c.s400;
            col_s451[i] = gen_c.s451;
            let errs = gen_c.s429 + gen_c.s5xx;
            col_err[i] = errs;
            let valid = gen_c.ok2xx + errs;
            if valid > 0 {
                col_rate[i] = ((gen_c.ok2xx as f64 / valid as f64) * 1000.0).round() / 10.0;
            }
            col_lat_gen[i] = avg_sec(&gen_c);
            col_lat_bn_b64[i] = avg_sec(&bn_b64_c);
            col_lat_pri[i] = col_lat_bn_b64[i];
            col_lat_bn_url[i] = avg_sec(&bn_url_c);
            col_lat_gpt_all[i] = avg_sec(&gpt_all_c);
            col_lat_other[i] = avg_sec(&other_c);
            col_lat_max[i] = ((gen_c.max_lat_ms as f64) / 100.0).round() / 10.0;
        }
        drop(native_guard);

        let mut by_group_series_json = serde_json::Map::new();
        for (gid, gcol) in grp_series_map {
            by_group_series_json.insert(
                gid,
                json!({
                    "label": gcol.label,
                    "total": gcol.total,
                    "ok": gcol.ok,
                    "err": gcol.err,
                    "rate": gcol.rate,
                    "lat": gcol.lat,
                    "maxLat": gcol.max_lat,
                }),
            );
        }

        let account_pools = self.build_account_pools_payload(sk);
        let site_pool_sum = &account_pools["siteSummary"];
        let online_pools = site_pool_sum.get("onlinePools").and_then(|v| v.as_u64()).unwrap_or(0);
        let recent_events: Vec<OpsEvent> = self.events.lock().iter().take(60).cloned().collect();
        let filtered_shrinks: Vec<ShrinkRecord> = self
            .shrinks
            .lock()
            .iter()
            .filter(|r| sk == "all" || r.site == sk)
            .take(80)
            .cloned()
            .collect();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);

        let mut site_badges_map = serde_json::Map::new();
        site_badges_map.insert("all".into(), json!({ "activeGen": all_act }));
        site_badges_map.insert("dedicated".into(), json!({ "activeGen": ded_act }));
        site_badges_map.insert("api".into(), json!({ "activeGen": api_act }));
        for ms_val in &monitor_sites_summary {
            if let (Some(sid), Some(ag)) = (ms_val.get("id").and_then(|v| v.as_str()), ms_val.get("activeGen")) {
                site_badges_map.insert(sid.to_string(), json!({ "activeGen": ag }));
            }
        }
        site_badges_map.insert(sk.to_string(), json!({ "activeGen": active_gen }));

        let series_24h_json = json!({
            "startMin": start_min,
            "len": len,
            "total": col_total,
            "ok": col_ok,
            "rescued": col_rescued,
            "s400": col_s400,
            "s451": col_s451,
            "err": col_err,
            "rate": col_rate,
            "latGen": col_lat_gen,
            "latPri": col_lat_pri,
            "latFb": col_lat_fb,
            "latBananaB64": col_lat_bn_b64,
            "latBananaUrl": col_lat_bn_url,
            "latGptAll": col_lat_gpt_all,
            "latGptPool": col_lat_gpt_pool,
            "latGptSelf": col_lat_gpt_self,
            "latGptCodex": col_lat_gpt_codex,
            "latGptGuan": col_lat_gpt_guan,
            "latGptAd": col_lat_gpt_ad,
            "latVideo": col_lat_video,
            "latOther": col_lat_other,
            "latMax": col_lat_max,
            "byGroup": Value::Object(by_group_series_json),
        });

        let mut gw_seen_groups: Vec<String> = gw_seen_groups_set.into_iter().collect();
        gw_seen_groups.sort();

        let snap_out = json!({
            "ok": true,
            "site": sk,
            "sourceMode": source_mode,
            "nativeStatus": { "dedicated": ded_native, "api": api_native },
            "monitorSites": monitor_sites_summary,
            "service": SERVICE_NAME,
            "version": SERVICE_VERSION,
            "buildId": BUILD_ID,
            "runtime": "rust-tokio",
            "serverTimeCst": format_cst_time(now),
            "routeCatalog": effective_catalog,
            "siteBadges": Value::Object(site_badges_map),
            "controls": self.get_controls_payload(),
            "accountPools": account_pools,
            "upstreamTelemetry": self.build_upstream_telemetry_json(),
            "concurrency": {
                "onlineWorkers": threads,
                "configuredWorkers": threads,
                "activeGen": active_gen,
                "peakConcurrency": peak_concurrency.max(active_gen),
                "activeBananaAll": active_banana,
                "activeGptImageAll": active_gpt,
                "activeVideoAll": active_video,
                "activeDrawGroupAll": active_draw,
                "activeFallbacks": total_fb_leases,
                "activeFallbackLeases": total_fb_leases,
                "activeFallbacksByGroup": leases_by_group,
                "fallbackConcurrencyLimit": ctrl_snap.fallback_concurrency_limit,
                "gptPool": {
                    "connected": online_pools > 0,
                    "onlinePools": online_pools,
                    "enabledPools": site_pool_sum["enabledPools"],
                    "inflight": site_pool_sum["inflight"],
                    "slotLimit": site_pool_sum["slotLimit"],
                    "availableSlots": site_pool_sum["availableSlots"],
                    "activeAccounts": site_pool_sum["activeAccounts"],
                    "totalAccounts": site_pool_sum["totalAccounts"],
                    "limitedAccounts": site_pool_sum["limitedAccounts"],
                    "remainingQuota": site_pool_sum["remainingQuota"],
                },
                "byRoute": by_route,
                "peakByRoute": peak_by_route,
                "byRouteModel": by_route_model,
                "gatewayGroups": gw_seen_groups,
            },
            "windows": windows_out,
            "uptime24h": uptime_24h_json,
            "series24h": series_24h_json,
            "feishu": self.feishu.status_json(),
            "recentEvents": recent_events,
            "shrinkRecords": filtered_shrinks,
        });
        self.snapshot_cache.insert(cache_key, (now, snap_out.clone()));
        snap_out
    }

    pub fn dashboard_url(&self) -> String {
        if self.cfg.ops_token.is_empty() {
            format!("{}/ops/dashboard", self.cfg.public_dashboard_base)
        } else {
            format!("{}/ops/dashboard?token={}", self.cfg.public_dashboard_base, self.cfg.ops_token)
        }
    }

    pub async fn send_manual_digest(&self, site: &str) -> Value {
        let snap = self.build_snapshot(site, 60);
        let h1 = &snap["windows"]["h1"]["gen"];
        let today = &snap["windows"]["today"];
        let total_today = today["gen"]["total"].as_u64().unwrap_or(0);
        let rate_h1 = h1["validSuccessPct"].as_f64().unwrap_or(100.0);
        let avg_sec_h1 = h1["avgLatencySec"].as_f64().unwrap_or(0.0);
        let rescued_today = today["fbRescued"].as_u64().unwrap_or(0);
        let act_gen = snap["concurrency"]["activeGen"].as_u64().unwrap_or(0);

        let dash_url = if self.cfg.ops_token.is_empty() {
            format!("{}/ops/dashboard", self.cfg.public_dashboard_base)
        } else {
            format!("{}/ops/dashboard?token={}", self.cfg.public_dashboard_base, self.cfg.ops_token)
        };

        let kpis = vec![
            ("今日累计请求", format!("{}", total_today)),
            ("近1h有效成功率", format!("{:.1}%", rate_h1)),
            ("实时并发 / 均耗", format!("{} / {:.1}s", act_gen, avg_sec_h1)),
            ("今日兜底救回", format!("{}", rescued_today)),
        ];
        let sections = vec![(
            "运行状态摘要",
            vec![format!(
                "服务引擎: `{} v{}` (Rust Tokio) | 统计时间: {}",
                SERVICE_NAME,
                SERVICE_VERSION,
                format_cst_time(now_unix_ms())
            )],
        )];

        let card = self.feishu.build_digest_card(
            if rate_h1 >= 95.0 { "turquoise" } else { "orange" },
            &format!("{} 实时巡检简报", self.cfg.brand_title),
            "Rust Live",
            "turquoise",
            &kpis,
            &sections,
            "400/451 客户端参数与安全拦截不计入故障率",
            &dash_url,
        );
        self.feishu.send_card(card).await
    }

    fn sign_ops_session(&self, exp_sec: i64) -> String {
        let key_material = format!("{}:{}", self.cfg.active_ops_secret(), self.cfg.internal_ops_key);
        let mut mac = HmacSha256::new_from_slice(key_material.as_bytes()).expect("HMAC accepts any key size");
        mac.update(format!("ops_sess:{}", exp_sec).as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    pub fn build_session_set_cookie(&self) -> String {
        let exp_sec = (now_unix_ms().div_euclid(1000)) + OPS_SESSION_TTL_SEC;
        let sig = self.sign_ops_session(exp_sec);
        format!(
            "{}={}.{}; Path=/ops; Max-Age={}; HttpOnly; SameSite=Strict",
            OPS_SESSION_COOKIE_NAME, exp_sec, sig, OPS_SESSION_TTL_SEC
        )
    }

    pub fn build_logout_set_cookie() -> String {
        format!("{}=; Path=/ops; Max-Age=0; HttpOnly; SameSite=Strict", OPS_SESSION_COOKIE_NAME)
    }

    pub fn verify_session_cookie(&self, headers: &HeaderMap) -> bool {
        let now_sec = now_unix_ms().div_euclid(1000);
        for val in headers.get_all(header::COOKIE) {
            let Ok(cookie_str) = val.to_str() else { continue };
            for part in cookie_str.split(';') {
                let kv = part.trim();
                let Some(raw_val) = kv.strip_prefix(&format!("{}=", OPS_SESSION_COOKIE_NAME)) else {
                    continue;
                };
                let Some((exp_str, sig_hex)) = raw_val.split_once('.') else {
                    continue;
                };
                let Ok(exp_sec) = exp_str.parse::<i64>() else {
                    continue;
                };
                if exp_sec <= now_sec {
                    continue;
                }
                let expected_sig = self.sign_ops_session(exp_sec);
                if verify_secret_constant_time(sig_hex, &expected_sig) {
                    return true;
                }
            }
        }
        false
    }

    pub fn is_guest_mode_enabled(&self) -> bool {
        self.cfg.controls.read().guest_mode_enabled
    }

    pub fn sanitize_snapshot_for_guest(snap: Value) -> Value {
        fn strip_stat_block(v: &Value, include_model: bool) -> Value {
            let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0);
            let valid_total = v.get("validTotal").and_then(|x| x.as_u64()).unwrap_or(0);
            let s400 = v.get("s400").and_then(|x| x.as_u64()).unwrap_or(0);
            let s451 = v.get("s451").and_then(|x| x.as_u64()).unwrap_or(0);
            let mut m = serde_json::Map::new();
            if include_model {
                if let Some(mn) = v.get("model").and_then(|x| x.as_str()) {
                    m.insert("model".into(), Value::String(mn.to_string()));
                }
            }
            m.insert("hasTraffic".into(), Value::Bool(total > 0));
            m.insert("hasValid".into(), Value::Bool(valid_total > 0));
            m.insert("onlyClientFiltered".into(), Value::Bool(total > 0 && valid_total == 0 && (s400 + s451) > 0));
            if let Some(pct) = v.get("validSuccessPct") {
                m.insert("validSuccessPct".into(), pct.clone());
            } else {
                m.insert("validSuccessPct".into(), json!(100.0));
            }
            m.insert(
                "avgLatencySec".into(),
                v.get("avgLatencySec").cloned().unwrap_or_else(|| json!(0.0)),
            );
            m.insert(
                "maxLatencySec".into(),
                v.get("maxLatencySec").cloned().unwrap_or_else(|| json!(0.0)),
            );
            Value::Object(m)
        }

        let monitor_sites: Vec<Value> = snap
            .get("monitorSites")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|s| {
                        json!({
                            "id": s.get("id").and_then(|x| x.as_str()).unwrap_or(""),
                            "name": s.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                            "provider": s.get("provider").and_then(|x| x.as_str()).unwrap_or("new-api"),
                            "connected": s.get("connected").and_then(|x| x.as_bool()).unwrap_or(false),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let route_catalog: Vec<Value> = snap
            .get("routeCatalog")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|r| {
                        json!({
                            "id": r.get("id").and_then(|x| x.as_str()).unwrap_or(""),
                            "label": r.get("label").and_then(|x| x.as_str()).unwrap_or(""),
                            "family": r.get("family").and_then(|x| x.as_str()).unwrap_or(""),
                            "isGen": r.get("isGen").and_then(|x| x.as_bool()).unwrap_or(true),
                            "weight": r.get("weight").and_then(|x| x.as_i64()).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut windows_clean = serde_json::Map::new();
        if let Some(w_obj) = snap.get("windows").and_then(|v| v.as_object()) {
            for (wk, wv) in w_obj {
                let gen_clean = wv
                    .get("gen")
                    .map(|g| strip_stat_block(g, false))
                    .unwrap_or_else(|| json!({ "hasTraffic": false, "hasValid": false, "validSuccessPct": 100.0, "avgLatencySec": 0.0, "maxLatencySec": 0.0 }));
                let mut routes_clean = serde_json::Map::new();
                if let Some(r_obj) = wv.get("routes").and_then(|v| v.as_object()) {
                    for (rid, rv) in r_obj {
                        let mut rc = strip_stat_block(rv, false);
                        let models_clean: Vec<Value> = rv
                            .get("models")
                            .and_then(|v| v.as_array())
                            .map(|marr| marr.iter().map(|mr| strip_stat_block(mr, true)).collect())
                            .unwrap_or_default();
                        if let Some(ro) = rc.as_object_mut() {
                            ro.insert("models".into(), Value::Array(models_clean));
                        }
                        routes_clean.insert(rid.clone(), rc);
                    }
                }
                windows_clean.insert(
                    wk.clone(),
                    json!({
                        "gen": gen_clean,
                        "routes": Value::Object(routes_clean),
                    }),
                );
            }
        }

        let mut by_grp_clean = serde_json::Map::new();
        if let Some(bg) = snap.pointer("/series24h/byGroup").and_then(|v| v.as_object()) {
            for (gid, gv) in bg {
                by_grp_clean.insert(
                    gid.clone(),
                    json!({
                        "label": gv.get("label").and_then(|x| x.as_str()).unwrap_or(gid),
                        "rate": gv.get("rate").cloned().unwrap_or_else(|| json!([])),
                        "lat": gv.get("lat").cloned().unwrap_or_else(|| json!([])),
                        "maxLat": gv.get("maxLat").cloned().unwrap_or_else(|| json!([])),
                    }),
                );
            }
        }
        let series_clean = json!({
            "startMin": snap.pointer("/series24h/startMin").cloned().unwrap_or_else(|| json!(0)),
            "len": snap.pointer("/series24h/len").cloned().unwrap_or_else(|| json!(0)),
            "rate": snap.pointer("/series24h/rate").cloned().unwrap_or_else(|| json!([])),
            "latGen": snap.pointer("/series24h/latGen").cloned().unwrap_or_else(|| json!([])),
            "latMax": snap.pointer("/series24h/latMax").cloned().unwrap_or_else(|| json!([])),
            "byGroup": Value::Object(by_grp_clean),
        });

        json!({
            "ok": true,
            "guestMode": true,
            "site": snap.get("site").cloned().unwrap_or_else(|| json!("all")),
            "service": snap.get("service").cloned().unwrap_or_else(|| json!(SERVICE_NAME)),
            "version": snap.get("version").cloned().unwrap_or_else(|| json!(SERVICE_VERSION)),
            "buildId": snap.get("buildId").cloned().unwrap_or_else(|| json!(BUILD_ID)),
            "serverTimeCst": snap.get("serverTimeCst").cloned().unwrap_or_else(|| json!("--")),
            "monitorSites": monitor_sites,
            "routeCatalog": route_catalog,
            "siteBadges": {},
            "controls": { "guestModeEnabled": true },
            "accountPools": { "pools": [], "globalSummary": {}, "siteSummary": {} },
            "concurrency": {},
            "windows": Value::Object(windows_clean),
            "uptime24h": snap
                .get("uptime24h")
                .cloned()
                .unwrap_or_else(|| json!({ "startMin": 0, "gen": [], "routes": {}, "models": {} })),
            "series24h": series_clean,
            "recentEvents": [],
            "shrinkRecords": [],
        })
    }

    pub fn verify_ops_password(&self, candidate: &str) -> bool {
        let expected = self.cfg.active_ops_secret();
        let trimmed_exp = expected.trim();
        if trimmed_exp.is_empty() {
            return true;
        }
        verify_secret_constant_time(candidate.trim(), trimmed_exp)
    }

    pub fn check_ops_auth(&self, headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
        let expected_raw = self.cfg.active_ops_secret();
        let expected = expected_raw.trim();
        if expected.is_empty() {
            return Some(String::new());
        }
        if self.verify_session_cookie(headers) {
            return Some(String::new());
        }
        if let Some(qt) = query_token {
            if verify_secret_constant_time(qt.trim(), expected) {
                return Some(String::new());
            }
        }
        if let Some(ht) = headers.get("x-ops-token").and_then(|v| v.to_str().ok()) {
            if verify_secret_constant_time(ht.trim(), expected) {
                return Some(String::new());
            }
        }
        if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
            if let Some(bearer) = auth.trim().strip_prefix("Bearer ").or_else(|| auth.trim().strip_prefix("bearer ")) {
                if verify_secret_constant_time(bearer.trim(), expected) {
                    return Some(String::new());
                }
            }
        }
        None
    }

    /// Selects the healthiest enabled account pool among `pool_ids` (matching pool `id` or `name`, or `"*"` / `"auto"` for all enabled pools),
    /// prioritizing online pools with the highest `available_slots` and `active` accounts while skipping saturated (`available_slots == 0` when `slot_limit > 0`)
    /// or excluded origins. Returns `(pool_id, origin, auth_key)`.
    pub fn select_best_pool(&self, pool_ids: &[String], exclude_origins: &[String]) -> Option<(String, String, String)> {
        self.select_best_pool_for_model(pool_ids, exclude_origins, "", false)
    }

    pub fn pool_auth_key_by_id(&self, pool_id: &str) -> Option<String> {
        let id = pool_id.trim();
        if id.is_empty() {
            return None;
        }
        let entries = self.pools_cfg.read();
        entries
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(id))
            .map(|p| p.effective_relay_key())
            .filter(|k| !k.is_empty())
    }

    pub fn select_best_pool_for_model(
        &self,
        pool_ids: &[String],
        exclude_origins: &[String],
        model_name: &str,
        is_gemini_dual: bool,
    ) -> Option<(String, String, String)> {
        self.select_best_pool_for_model_with_map(pool_ids, exclude_origins, model_name, is_gemini_dual, None)
    }

    pub fn select_best_pool_for_model_with_map(
        &self,
        pool_ids: &[String],
        exclude_origins: &[String],
        model_name: &str,
        is_gemini_dual: bool,
        extra_model_map: Option<&HashMap<String, String>>,
    ) -> Option<(String, String, String)> {
        if pool_ids.is_empty() {
            return None;
        }
        let allow_all = pool_ids
            .iter()
            .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("auto"));
        let entries = self.pools_cfg.read();
        let snaps = self.pool_snaps.read();

        let candidates: Vec<&PoolConfigEntry> = entries
            .iter()
            .filter(|e| {
                if !e.enabled {
                    return false;
                }
                let eff_orig = e.effective_relay_origin();
                if eff_orig.is_empty() || exclude_origins.iter().any(|ex| ex.eq_ignore_ascii_case(&eff_orig)) {
                    return false;
                }
                if !model_name.trim().is_empty() {
                    if !e.allows_model(model_name, &self.cfg, is_gemini_dual) {
                        return false;
                    }
                    let mut merged_map = e.model_map.clone();
                    if let Some(em) = extra_model_map {
                        for (k, v) in em {
                            merged_map.insert(k.clone(), v.clone());
                        }
                    }
                    if !e.has_explicit_model_allowlist()
                        && !self.origin_supports_model_with_map(
                            &eff_orig,
                            model_name,
                            is_gemini_dual,
                            if merged_map.is_empty() { None } else { Some(&merged_map) },
                        )
                    {
                        return false;
                    }
                }
                allow_all
                    || pool_ids
                        .iter()
                        .any(|pid| pid.trim() == e.id || pid.trim().eq_ignore_ascii_case(&e.name))
            })
            .collect();

        if candidates.is_empty() {
            return None;
        }

        let rr = self.pool_rr_cursor.fetch_add(1, Ordering::Relaxed);
        let mut best_online: Option<((std::cmp::Reverse<i32>, u64, u64, usize), &PoolConfigEntry)> = None;
        let mut unpolled: Vec<&PoolConfigEntry> = Vec::new();
        let mut degraded_relays: Vec<&PoolConfigEntry> = Vec::new();

        for (idx, entry) in candidates.iter().enumerate() {
            if let Some(sn) = snaps.get(&entry.id) {
                if !sn.connected {
                    if entry.is_relay_upstream() || sn.accounts.total == 0 {
                        degraded_relays.push(entry);
                    }
                    continue;
                }
                if sn.concurrency.slot_limit > 0 && sn.concurrency.available_slots == 0 {
                    continue;
                }
                if sn.accounts.total > 0 && sn.accounts.active == 0 {
                    continue;
                }
                let avail = if sn.concurrency.slot_limit > 0 {
                    sn.concurrency.available_slots
                } else {
                    1
                };
                let tie_order = candidates.len() - ((idx + candidates.len() - (rr % candidates.len())) % candidates.len());
                let score = (std::cmp::Reverse(entry.priority), avail, sn.accounts.active, tie_order);
                if best_online.map_or(true, |(cur_s, _)| score > cur_s) {
                    best_online = Some((score, entry));
                }
            } else {
                unpolled.push(entry);
            }
        }

        if let Some((_, chosen)) = best_online {
            return Some((chosen.id.clone(), chosen.effective_relay_origin(), chosen.effective_relay_key()));
        }
        if !unpolled.is_empty() {
            unpolled.sort_by_key(|e| e.priority);
            let best_pri = unpolled[0].priority;
            let top_tier: Vec<&PoolConfigEntry> = unpolled.into_iter().filter(|e| e.priority == best_pri).collect();
            let chosen = top_tier[rr % top_tier.len()];
            return Some((chosen.id.clone(), chosen.effective_relay_origin(), chosen.effective_relay_key()));
        }
        if !degraded_relays.is_empty() {
            degraded_relays.sort_by_key(|e| e.priority);
            let best_pri = degraded_relays[0].priority;
            let top_tier: Vec<&PoolConfigEntry> =
                degraded_relays.into_iter().filter(|e| e.priority == best_pri).collect();
            let chosen = top_tier[rr % top_tier.len()];
            return Some((chosen.id.clone(), chosen.effective_relay_origin(), chosen.effective_relay_key()));
        }
        None
    }

    pub fn check_internal_key(&self, headers: &HeaderMap) -> bool {
        let brand_ops = self.cfg.header_ops_key();
        let provided = headers
            .get(brand_ops.as_str())
            .or_else(|| headers.get("x-aigate-ops-key"))
            .or_else(|| headers.get("x-gate2api-ops-key"))
            .or_else(|| headers.get("x-ops-metrics-key"))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim();
        verify_secret_constant_time(provided, &self.cfg.internal_ops_key)
    }

    pub fn reload_runtime_env(&self) -> Result<Value, String> {
        let gen = self
            .cfg
            .reload_from_env_file(None)
            .map_err(|e| format!("Hot reload failed: {}", e))?;
        let toml_pools = self.cfg.active_toml_pools();
        if !toml_pools.is_empty() {
            let mut p_guard = self.pools_cfg.write();
            for tp in toml_pools {
                if let Some(existing) = p_guard.iter_mut().find(|x| x.id == tp.id) {
                    *existing = tp;
                } else {
                    p_guard.push(tp);
                }
            }
        }
        let route_count = self.cfg.active_routes().len();
        self.push_event(
            "ops_control",
            &format!("[监控台] 已热重载环境变量与路由配置 (gen={}, routes={})", gen, route_count),
        );
        Ok(json!({
            "ok": true,
            "generation": gen,
            "routeCount": route_count,
            "backfillImageUsage": self.cfg.active_backfill_image_usage(),
        }))
    }

    pub fn save_runtime_snapshots(&self) {
        self.newapi_poller.save_snapshot(&self.cfg.data_dir);
        let persisted = {
            let sg = self.sites.lock();
            let evs: Vec<OpsEvent> = self.events.lock().iter().take(60).cloned().collect();
            let mut sites_copy = HashMap::with_capacity(sg.len());
            for (k, st) in sg.iter() {
                sites_copy.insert(
                    k.clone(),
                    SiteTelemetry {
                        ring: st.ring.clone(),
                        inflight_by_route: HashMap::new(),
                        peak_by_route: st.peak_by_route.clone(),
                        inflight_by_route_model: HashMap::new(),
                        inflight_by_group: HashMap::new(),
                        peak_by_group: st.peak_by_group.clone(),
                        inflight_by_group_model: HashMap::new(),
                        seen_gateway_groups: st.seen_gateway_groups.clone(),
                    },
                );
            }
            let cur_min = now_unix_ms().div_euclid(60_000);
            let min_allowed = cur_min - (MINUTE_RING_SIZE as i64) + 1;
            let mut up_copy = HashMap::new();
            {
                let mut ug = self.upstream_stats.lock();
                for (k, st) in ug.iter_mut() {
                    st.minutes.retain(|m, _| *m >= min_allowed);
                    if !st.minutes.is_empty() || !st.last_error.is_empty() {
                        up_copy.insert(
                            k.clone(),
                            UpstreamNodeStats {
                                minutes: st.minutes.clone(),
                                last_error: st.last_error.clone(),
                                last_error_ms: st.last_error_ms,
                                inflight: 0,
                            },
                        );
                    }
                }
            }
            let mut ch_copy = HashMap::new();
            {
                let mut cg = self.channel_stats.lock();
                for (k, st) in cg.iter_mut() {
                    st.minutes.retain(|m, _| *m >= min_allowed);
                    if !st.minutes.is_empty() || !st.last_error.is_empty() {
                        ch_copy.insert(
                            k.clone(),
                            ChannelRouteStats {
                                minutes: st.minutes.clone(),
                                last_error: st.last_error.clone(),
                                last_error_ms: st.last_error_ms,
                                inflight: 0,
                            },
                        );
                    }
                }
            }
            PersistedOpsSnapshot {
                sites: sites_copy,
                events: evs,
                upstream_stats: up_copy,
                channel_stats: ch_copy,
            }
        };
        if let Ok(json_str) = serde_json::to_string(&persisted) {
            let path = self.cfg.data_dir.join("ops-telemetry-snapshot.json");
            let tmp = self.cfg.data_dir.join(format!("ops-telemetry-snapshot.{}.tmp", std::process::id()));
            if fs::write(&tmp, json_str).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }

    fn gateway_site_inflight_and_peak(&self, sk: &str) -> (u64, u64) {
        let sg = self.sites.lock();
        if let Some(st) = sg.get(sk) {
            let inf: u64 = st
                .inflight_by_route
                .iter()
                .filter(|(rk, _)| !matches!(rk.as_str(), "media_cdn" | "async_poll" | "other"))
                .map(|(_, v)| *v)
                .sum();
            let pk: u64 = st.peak_by_route.values().copied().sum::<u64>().max(inf);
            (inf, pk)
        } else {
            (0, 0)
        }
    }

    pub fn any_site_backfill_pending(&self) -> bool {
        let targets = self.cfg.active_monitor_sites();
        self.newapi_poller.any_backfill_pending(&targets)
    }

    pub async fn poll_native_sites(&self, full_history: bool) {
        let targets = self.cfg.active_monitor_sites();
        let mut poll_tasks = Vec::new();

        for site_cfg in targets {
            let sk = site_cfg.id.as_str();
            if !site_cfg.enabled || site_cfg.origin.trim().is_empty() {
                let mut guard = self.native_sites.write();
                if let Some(st) = guard.get_mut(sk) {
                    if st.connected {
                        st.connected = false;
                        self.invalidate_snapshot_caches();
                    }
                }
                continue;
            }

            if site_cfg.access_token.trim().is_empty() {
                let changed = {
                    let mut guard = self.native_sites.write();
                    let entry = guard.entry(sk.to_string()).or_default();
                    let was_conn = entry.connected;
                    entry.connected = false;
                    entry.last_error = "未配置系统访问令牌".into();
                    entry.groups.clear();
                    entry.minute_map.clear();
                    was_conn
                };
                if changed {
                    self.invalidate_snapshot_caches();
                }
                continue;
            }

            let (gw_inflight, gw_peak) = self.gateway_site_inflight_and_peak(sk);
            poll_tasks.push((site_cfg, gw_inflight, gw_peak));
        }

        let results = futures_util::future::join_all(poll_tasks.iter().map(|(site_cfg, gw_inflight, gw_peak)| {
            self.newapi_poller
                .poll_site(&self.http, site_cfg, full_history, *gw_inflight, *gw_peak)
        }))
        .await;

        for ((site_cfg, _, _), res) in poll_tasks.into_iter().zip(results) {
            let sk = site_cfg.id.as_str();
            match res {
                Ok(next_state) => {
                    let was_online = {
                        let mut guard = self.native_sites.write();
                        let entry = guard.entry(sk.to_string()).or_default();
                        let prev = entry.connected;
                        *entry = next_state;
                        prev
                    };
                    self.invalidate_snapshot_caches();
                    if !was_online {
                        self.push_event("ops_control", &format!("{} 原版 New-API 分组日志监控已接入", site_cfg.name));
                    }
                }
                Err(err_msg) => {
                    let is_auth_err = err_msg.contains("401") || err_msg.contains("403") || err_msg.contains("令牌");
                    {
                        let mut guard = self.native_sites.write();
                        let entry = guard.entry(sk.to_string()).or_default();
                        entry.last_error = err_msg;
                        if is_auth_err {
                            entry.connected = false;
                        }
                    }
                    self.invalidate_snapshot_caches();
                }
            }
        }
        for recent in self.newapi_poller.drain_recent_errors() {
            self.record_recent_group_error_at(
                recent.ts_ms,
                &recent.site_id,
                &recent.group,
                &recent.model,
                recent.status,
                &recent.raw_content,
            );
        }
        for fault in self.newapi_poller.drain_detected_ops_faults() {
            let scope = if fault.channel_id > 0 {
                format!("{} (渠道 #{})", fault.group, fault.channel_id)
            } else {
                fault.group.clone()
            };
            self.notify_upstream_ops_fault_async(
                &fault.site_id,
                &scope,
                &fault.model,
                fault.status,
                fault.fault,
                &fault.snippet,
            )
            .await;
        }
    }

    pub fn spawn_upstream_ops_fault_alert(
        self: &Arc<Self>,
        site: &str,
        scope_label: &str,
        model: &str,
        status: u16,
        fault: crate::config::UpstreamOpsFault,
        raw_snippet: &str,
    ) {
        let ops = self.clone();
        let site_s = site.to_string();
        let scope_s = scope_label.to_string();
        let model_s = model.to_string();
        let snippet_s = raw_snippet.chars().take(280).collect::<String>();
        tokio::spawn(async move {
            ops.notify_upstream_ops_fault_async(&site_s, &scope_s, &model_s, status, fault, &snippet_s)
                .await;
        });
    }

    pub async fn notify_upstream_ops_fault_async(
        &self,
        site: &str,
        scope_label: &str,
        model: &str,
        status: u16,
        fault: crate::config::UpstreamOpsFault,
        raw_snippet: &str,
    ) {
        let now_ms = now_unix_ms();
        let ctrl = self.cfg.controls.read().clone();
        let policy = ctrl.alert_policy.normalized();
        let clean_model = if model.trim().is_empty() { "unknown" } else { model.trim() };
        let clean_scope = if scope_label.trim().is_empty() { "未命名渠道" } else { scope_label.trim() };
        // Aggregate per (site, scope, fault.code) so multiple models on one channel don't fan out separate alerts
        let inc_key = format!("upfault:{}:{}:{}", site, clean_scope, fault.code);

        // Require configured burst hits within a 5-minute window before raising an incident
        let hit_count = {
            let mut hits_map = self.fault_hits.lock();
            if hits_map.len() > 256 {
                hits_map.retain(|_, q| q.back().map_or(false, |&ts| now_ms - ts <= 5 * 60_000));
            }
            let q = hits_map.entry(inc_key.clone()).or_default();
            while let Some(&front) = q.front() {
                if now_ms - front > 5 * 60_000 {
                    q.pop_front();
                } else {
                    break;
                }
            }
            q.push_back(now_ms);
            q.len()
        };
        if hit_count < policy.fault_hit_threshold as usize {
            return;
        }

        let cooldown_ms = (policy.fault_cooldown_min as i64).saturating_mul(60_000);
        let should_send = {
            let mut g = self.incidents.lock();
            if g.get(&inc_key).map_or(false, |r| now_ms - r.last_alert_ms < cooldown_ms) {
                false
            } else {
                let started = g.get(&inc_key).map_or(now_ms, |r| r.started_at_ms);
                g.insert(inc_key, IncidentRecord { started_at_ms: started, last_alert_ms: now_ms, active: true });
                true
            }
        };
        if !should_send {
            return;
        }

        let site_label = self.resolve_site_label(site);
        let summary_excerpt: String = raw_snippet
            .replace('\n', " ")
            .replace('\r', " ")
            .trim()
            .chars()
            .take(220)
            .collect();
        self.push_event(
            "route_error",
            &format!(
                "[上游账务/渠道告警] {} / {} (`{}`) | {} (HTTP {}, 5分命中 {} 次)",
                site_label, clean_scope, clean_model, fault.label, status, hit_count
            ),
        );

        if !ctrl.alerts_enabled
            || !policy.notify_upstream_fault
            || now_ms < ctrl.alerts_muted_until_ms
            || !self.feishu.is_configured()
        {
            return;
        }

        let kpis = [
            ("站点 / 路由", format!("{} / {}", site_label, clean_scope)),
            ("最近影响模型", clean_model.to_string()),
            ("故障分类", fault.label.to_string()),
            ("状态码 / 5分命中", format!("HTTP {} / {} 次", status, hit_count)),
        ];
        let sections = [(
            "原始报错摘要与处理建议（对外已自动收敛脱敏为 503）",
            vec![
                format!("摘要：`{}`", summary_excerpt),
                format!("建议：{}", fault.advice),
            ],
        )];
        let card = self.feishu.build_digest_card(
            "red",
            &format!("上游异常预警 | {} / {}", site_label, clean_scope),
            fault.label,
            "red",
            &kpis,
            &sections,
            &format!(
                "告警时间：{} CST（同渠道同原因 {} 分钟内免重复推送）",
                format_cst_time(now_ms),
                policy.fault_cooldown_min
            ),
            &self.dashboard_url(),
        );
        let _ = self.feishu.send_card(card).await;
    }

    pub async fn patrol_alerts(&self) {
        if !self.feishu.is_configured() {
            return;
        }
        let now_ms = now_unix_ms();
        let policy = {
            let ctrl = self.cfg.controls.read();
            if !ctrl.alerts_enabled || ctrl.alerts_muted_until_ms > now_ms {
                return;
            }
            ctrl.alert_policy.normalized()
        };

        // Prune inactive cooldown tombstones older than 24 hours to bound memory
        self.incidents
            .lock()
            .retain(|_, rec| rec.active || (now_ms - rec.last_alert_ms < 86_400_000));

        // 1. Account pool patrol (with consecutive failure streak debounce; skips passive commercial balance relays)
        let pool_cooldown_ms = (policy.pool_cooldown_min as i64).saturating_mul(60_000);
        let entries = self.pools_cfg.read().clone();
        let snaps = self.pool_snaps.read().clone();
        for cfg in &entries {
            if !cfg.enabled || cfg.is_relay_upstream() {
                continue;
            }
            let Some(snap) = snaps.get(&cfg.id) else { continue };
            let inc_key = format!("pool:{}", cfg.id);
            let is_offline = !snap.connected && !snap.last_error.is_empty();
            let is_depleted = snap.connected
                && snap.accounts.total >= 100
                && snap.accounts.active < 50
                && snap.accounts.remaining_quota < 500;
            let site_label = self.resolve_site_label(&cfg.site);

            if is_offline || is_depleted {
                let streak = {
                    let mut st = self.patrol_streaks.lock();
                    let c = st.entry(inc_key.clone()).or_insert(0);
                    *c = c.saturating_add(1);
                    *c
                };
                if streak < policy.pool_fail_streak || !policy.notify_pool_health {
                    continue;
                }
                let should_send = {
                    let g = self.incidents.lock();
                    g.get(&inc_key).map_or(true, |r| now_ms - r.last_alert_ms >= pool_cooldown_ms)
                };
                if should_send {
                    let reason = if is_offline { "节点连接离线" } else { "可用账号与余量告急" };
                    let kpis = [
                        ("连接状态", if snap.connected { "在线".into() } else { "离线".into() }),
                        ("正常 / 总号", format!("{} / {}", snap.accounts.active, snap.accounts.total)),
                        ("限流 / 异常", format!("{} / {}", snap.accounts.limited, snap.accounts.abnormal + snap.accounts.disabled)),
                        ("余量 / 槽位", format!("{} / {}:{}", snap.accounts.remaining_quota, snap.concurrency.inflight, snap.concurrency.slot_limit)),
                    ];
                    let detail = if is_offline {
                        format!(
                            "探测端点 `{}` 连续 {} 次连接异常（{}），请检查节点服务状态",
                            snap.origin_display, streak, snap.last_error
                        )
                    } else {
                        format!("端点 `{}` 当前可用账号 **{}**，剩余余量 **{}** 次", snap.origin_display, snap.accounts.active, snap.accounts.remaining_quota)
                    };
                    let sections = [("异常诊断详情", vec![detail])];
                    let card = self.feishu.build_digest_card(
                        "red",
                        &format!("节点告警 | {} / {}", site_label, cfg.name),
                        reason,
                        "red",
                        &kpis,
                        &sections,
                        &format!(
                            "告警时间：{} CST（同节点 {} 分钟内免重复推送）",
                            format_cst_time(now_ms),
                            policy.pool_cooldown_min
                        ),
                        &self.dashboard_url(),
                    );
                    let _ = self.feishu.send_card(card).await;
                    self.push_event("route_error", &format!("[号池告警] {} / {} {}", site_label, cfg.name, reason));
                    let mut g = self.incidents.lock();
                    let started = g
                        .get(&inc_key)
                        .filter(|r| r.active)
                        .map_or(now_ms, |r| r.started_at_ms);
                    g.insert(
                        inc_key,
                        IncidentRecord {
                            started_at_ms: started,
                            last_alert_ms: now_ms,
                            active: true,
                        },
                    );
                }
            } else if snap.connected {
                self.patrol_streaks.lock().remove(&inc_key);
                let recovered_prev = {
                    let mut g = self.incidents.lock();
                    if let Some(rec) = g.get_mut(&inc_key) {
                        if rec.active {
                            rec.active = false;
                            Some(rec.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(prev) = recovered_prev {
                    self.push_event("feishu_recovery", &format!("[号池恢复] {} / {} 已恢复正常", site_label, cfg.name));
                    if policy.notify_pool_health && policy.notify_recovery {
                        let dur_min = ((now_ms - prev.started_at_ms) / 60_000).max(1);
                        let kpis = [
                            ("持续时长", format!("约 {} 分钟", dur_min)),
                            ("正常可用", format!("{} 个", snap.accounts.active)),
                            ("剩余总余量", format!("{} 次", snap.accounts.remaining_quota)),
                            ("实时槽位", format!("{} / {}", snap.concurrency.inflight, snap.concurrency.slot_limit)),
                        ];
                        let card = self.feishu.build_digest_card(
                            "green",
                            &format!("节点已恢复 | {} / {}", site_label, cfg.name),
                            "恢复正常",
                            "green",
                            &kpis,
                            &[],
                            &format!("恢复时间：{} CST", format_cst_time(now_ms)),
                            &self.dashboard_url(),
                        );
                        let _ = self.feishu.send_card(card).await;
                    }
                }
            }
        }

        // 2. Site group 5-minute success-rate patrol across all active configured sites
        let group_cooldown_ms = (policy.group_cooldown_min as i64).saturating_mul(60_000);
        for ms in self.cfg.active_monitor_sites() {
            if !ms.enabled {
                continue;
            }
            let sk = ms.id.as_str();
            let site_label = if ms.name.trim().is_empty() { sk } else { ms.name.trim() };
            let snap = self.build_snapshot(sk, 5);
            let Some(catalog) = snap.get("routeCatalog").and_then(|v| v.as_array()) else { continue };
            for def in catalog {
                let rid = def.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let label = def.get("label").and_then(|v| v.as_str()).unwrap_or(rid);
                let Some(rs) = snap.pointer(&format!("/windows/m5/routes/{}", rid)) else { continue };
                let valid_total = rs.get("validTotal").and_then(|v| v.as_u64()).unwrap_or(0);
                let valid_pct = rs.get("validSuccessPct").and_then(|v| v.as_f64()).unwrap_or(100.0);
                let err_cnt = rs.get("errCount").and_then(|v| v.as_u64()).unwrap_or(0);
                let total = rs.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                let ok2xx = rs.get("ok2xx").and_then(|v| v.as_u64()).unwrap_or(0);
                let s400 = rs.get("s400").and_then(|v| v.as_u64()).unwrap_or(0);
                let s451 = rs.get("s451").and_then(|v| v.as_u64()).unwrap_or(0);
                let s429 = rs.get("s429").and_then(|v| v.as_u64()).unwrap_or(0);
                let s5xx = rs.get("s5xx").and_then(|v| v.as_u64()).unwrap_or(0);
                let avg_sec_v = rs.get("avgLatencySec").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let max_sec_v = rs.get("maxLatencySec").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let act = snap.pointer(&format!("/concurrency/byRoute/{}", rid)).and_then(|v| v.as_u64()).unwrap_or(0);

                let inc_key = format!("{}:{}", sk, rid);
                let unhealthy = valid_total >= policy.group_min_samples && valid_pct < policy.group_fail_rate_pct;
                if unhealthy {
                    let streak = {
                        let mut st = self.patrol_streaks.lock();
                        let c = st.entry(inc_key.clone()).or_insert(0);
                        *c = c.saturating_add(1);
                        *c
                    };
                    if streak < policy.group_consecutive_checks || !policy.notify_group_health {
                        continue;
                    }
                    let should_send = {
                        let g = self.incidents.lock();
                        g.get(&inc_key).map_or(true, |r| now_ms - r.last_alert_ms >= group_cooldown_ms)
                    };
                    if should_send {
                        let tpl = if valid_pct < 60.0 { "red" } else { "orange" };
                        let kpis = [
                            ("实时并发", format!("{} 在途", act)),
                            ("近5分实收成功率", format!("{:.1}%", valid_pct)),
                            ("总单 / 有效报错", format!("{} / {}", total, err_cnt)),
                            ("均耗 / 峰值", format!("{:.1}s / {:.1}s", avg_sec_v, max_sec_v)),
                        ];
                        let mut sections = vec![(
                            "近 5 分钟状态码分布",
                            vec![format!(
                                "2xx 成功 **{}** | 400 参数 **{}** | 451 违规 **{}** | 429 限流 **{}** | 5xx 报错 **{}**",
                                ok2xx, s400, s451, s429, s5xx
                            )],
                        )];
                        let top_errs = self.top_recent_group_errors(sk, &[rid, label], 5 * 60_000, 3);
                        let top_cause_brief = top_errs.first().cloned().unwrap_or_default();
                        if !top_errs.is_empty() {
                            sections.push(("近 5 分钟主要上游报错原因（Top 3）", top_errs));
                        }
                        let card = self.feishu.build_digest_card(
                            tpl,
                            &format!("分组告警 | {} / {}", site_label, label),
                            &format!("实收成功率 {:.1}%", valid_pct),
                            tpl,
                            &kpis,
                            &sections,
                            &format!(
                                "告警时间：{} CST | 同分组 {} 分钟内免重复推送（400/451 不计入失败）",
                                format_cst_time(now_ms),
                                policy.group_cooldown_min
                            ),
                            &self.dashboard_url(),
                        );
                        let _ = self.feishu.send_card(card).await;
                        let ev_msg = if top_cause_brief.is_empty() {
                            format!("[飞书告警] {} / {} 近5分实收成功率 {:.1}%", site_label, label, valid_pct)
                        } else {
                            format!("[飞书告警] {} / {} 近5分实收成功率 {:.1}% | {}", site_label, label, valid_pct, top_cause_brief)
                        };
                        self.push_event("route_error", &ev_msg);
                        let mut g = self.incidents.lock();
                        let started = g
                            .get(&inc_key)
                            .filter(|r| r.active)
                            .map_or(now_ms, |r| r.started_at_ms);
                        g.insert(
                            inc_key,
                            IncidentRecord {
                                started_at_ms: started,
                                last_alert_ms: now_ms,
                                active: true,
                            },
                        );
                    }
                } else {
                    self.patrol_streaks.lock().remove(&inc_key);
                    let recovered_prev = {
                        let mut g = self.incidents.lock();
                        if let Some(rec) = g.get_mut(&inc_key) {
                            if rec.active
                                && ((valid_total >= 4 && valid_pct >= 93.0)
                                    || (err_cnt == 0 && now_ms - rec.last_alert_ms >= 3 * 60_000))
                            {
                                rec.active = false;
                                Some(rec.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(prev) = recovered_prev {
                        {
                            self.push_event("feishu_recovery", &format!("[已恢复] {} / {} 恢复平稳", site_label, label));
                            if policy.notify_group_health && policy.notify_recovery {
                                let dur_min = ((now_ms - prev.started_at_ms) / 60_000).max(1);
                                let kpis = [
                                    ("持续时长", format!("约 {} 分钟", dur_min)),
                                    ("当前成功率", format!("{:.1}%", valid_pct)),
                                    ("近5分成功", format!("{} 单", ok2xx)),
                                    ("当前均耗", if avg_sec_v > 0.0 { format!("{:.1}s", avg_sec_v) } else { "-".into() }),
                                ];
                                let card = self.feishu.build_digest_card(
                                    "green",
                                    &format!("分组已恢复 | {} / {}", site_label, label),
                                    "恢复正常",
                                    "green",
                                    &kpis,
                                    &[],
                                    &format!("恢复时间：{} CST", format_cst_time(now_ms)),
                                    &self.dashboard_url(),
                                );
                                let _ = self.feishu.send_card(card).await;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn parse_model_map(val: Option<&Value>) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    match val {
        Some(Value::Object(obj)) => {
            for (k, v) in obj {
                let kk = k.trim();
                let vv = v.as_str().unwrap_or("").trim();
                if !kk.is_empty() && !vv.is_empty() {
                    out.insert(kk.to_string(), vv.to_string());
                }
            }
        }
        Some(Value::String(s)) => {
            for line in s.split(|c| c == '\n' || c == ',' || c == ';' || c == '，' || c == '；') {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let pair = trimmed
                    .split_once("->")
                    .or_else(|| trimmed.split_once('='))
                    .or_else(|| trimmed.split_once(':'));
                if let Some((k, v)) = pair {
                    let kk = k.trim();
                    let vv = v.trim();
                    if !kk.is_empty() && !vv.is_empty() {
                        out.insert(kk.to_string(), vv.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn parse_pool_allowed_models(val: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_one = |raw: &str| {
        let s = raw.trim();
        if !s.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
            out.push(s.to_string());
        }
    };
    match val {
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_one(s);
                }
            }
        }
        Some(Value::String(s)) => {
            for part in s.split(|c| c == ',' || c == ';' || c == '\n' || c == '，' || c == '；') {
                push_one(part);
            }
        }
        _ => {}
    }
    out
}

fn merge_json_raw_stat(dst: &mut RawCounter, src: &Value) {
    let u = |k: &str| src.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let tot = u("total");
    let ok = u("ok2xx");
    dst.total += tot;
    dst.ok2xx += ok;
    dst.s400 += u("s400");
    dst.s451 += u("s451");
    dst.s429 += u("s429");
    dst.s5xx += u("s5xx");
    if src.get("lat_sum_ms").is_some() || src.get("okDurSumMs").is_some() {
        dst.ok_dur_sum_ms += src.get("lat_sum_ms").or_else(|| src.get("okDurSumMs")).and_then(|v| v.as_u64()).unwrap_or(0);
        dst.ok_dur_count += src.get("lat_count").or_else(|| src.get("okDurCount")).and_then(|v| v.as_u64()).unwrap_or(ok);
    } else if let Some(avg_ms) = src.get("avgLatencyMs").and_then(|v| v.as_u64()) {
        if avg_ms > 0 && ok > 0 {
            dst.ok_dur_sum_ms += avg_ms * ok;
            dst.ok_dur_count += ok;
        }
    }
    let mx = u("max_lat_ms").max(u("maxLatencyMs"));
    if mx > dst.max_lat_ms {
        dst.max_lat_ms = mx;
    }
}

fn merge_json_hourly24h(dst: &mut [(u64, u64); 24], val: Option<&Value>) {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return;
    };
    for (i, item) in arr.iter().take(24).enumerate() {
        if let Some(pair) = item.as_array() {
            if pair.len() >= 2 {
                dst[i].0 += pair[0].as_u64().unwrap_or(0);
                dst[i].1 += pair[1].as_u64().unwrap_or(0);
            }
        }
    }
}

fn finalize_hourly_uptime(buckets: &[(u64, u64); 24]) -> Value {
    let vals: Vec<Value> = buckets
        .iter()
        .map(|&(ok, err)| {
            let valid = ok + err;
            if valid == 0 {
                json!(-1)
            } else {
                let pct = ((ok as f64 / valid as f64) * 1000.0).round() / 10.0;
                json!(pct)
            }
        })
        .collect();
    Value::Array(vals)
}

pub(crate) fn build_dynamic_native_group_def(group_name: &str, explicit_family: &str) -> RouteCatalogItem {
    let g = group_name.trim();
    let low = g.to_lowercase();
    let has_vid = ["视频", "video", "sora", "veo", "kling", "可灵", "vidu", "seedance", "hailuo", "海螺", "runway", "luma", "pika", "pixverse"]
        .iter()
        .any(|kw| low.contains(kw));
    let fam = if matches!(explicit_family, "banana" | "gpt_image" | "video" | "other_image") {
        explicit_family
    } else if has_vid {
        "video"
    } else if low.contains("gemini") || low.contains("imagen") {
        "banana"
    } else if low.contains("gpt-image") || low.contains("gpt_image") {
        "gpt_image"
    } else {
        "custom"
    };

    let digest = Sha256::digest(g.as_bytes());
    let id = format!("grp_{}", &hex::encode(digest)[..16]);

    RouteCatalogItem {
        id,
        label: g.to_string(),
        path: g.to_string(),
        upstream: String::new(),
        family: fam.to_string(),
        in_draw_group: low.contains("画图") || low.contains("生图") || low.contains("绘图") || low.contains("draw"),
        is_gen: true,
        weight: 50,
        desc: g.to_string(),
    }
}

fn avg_sec(rc: &RawCounter) -> f64 {
    if rc.ok_dur_count > 0 {
        (((rc.ok_dur_sum_ms as f64) / (rc.ok_dur_count as f64)) / 100.0).round() / 10.0
    } else {
        0.0
    }
}

pub struct RequestTracker {
    ops: Arc<OpsState>,
    site: String,
    route_id: String,
    group_id: Option<String>,
    model: String,
    started_ms: i64,
    finished: bool,
}

impl RequestTracker {
    pub fn set_model(&mut self, model: &str) {
        if self.model.is_empty() && !model.is_empty() {
            self.model = model.to_string();
            self.ops
                .tag_request_model(&self.site, &self.route_id, self.group_id.as_deref(), model);
        }
    }

    pub fn complete(mut self, status: u16) {
        self.finished = true;
        let dur = (now_unix_ms() - self.started_ms).max(0) as u64;
        self.ops.finish_request(
            &self.site,
            &self.route_id,
            self.group_id.as_deref(),
            &self.model,
            status,
            dur,
        );
    }
}

impl Drop for RequestTracker {
    fn drop(&mut self) {
        if !self.finished {
            let dur = (now_unix_ms() - self.started_ms).max(0) as u64;
            // Cancelled / dropped downstream connection (499) — release inflight without polluting 5xx error rate
            self.ops.finish_request(
                &self.site,
                &self.route_id,
                self.group_id.as_deref(),
                &self.model,
                499,
                dur,
            );
        }
    }
}

pub struct FallbackLeaseGuard {
    ops: Arc<OpsState>,
    pub lease_id: String,
}

impl Drop for FallbackLeaseGuard {
    fn drop(&mut self) {
        self.ops.release_fallback_slot_id(&self.lease_id);
    }
}

pub struct UpstreamAttemptGuard {
    ops: Arc<OpsState>,
    origin_key: String,
    route_prefix: String,
    is_fallback: bool,
    started_ms: i64,
    finished: bool,
}

impl UpstreamAttemptGuard {
    pub fn finish(mut self, status: u16, is_timeout: bool, err_summary: &str) {
        self.finished = true;
        let dur_ms = (now_unix_ms() - self.started_ms).max(0) as u64;
        self.ops.finish_upstream_attempt(
            &self.origin_key,
            &self.route_prefix,
            self.is_fallback,
            status,
            is_timeout,
            dur_ms,
            err_summary,
        );
    }
}

impl Drop for UpstreamAttemptGuard {
    fn drop(&mut self) {
        if !self.finished && !self.origin_key.is_empty() {
            let mut guard = self.ops.upstream_stats.lock();
            if let Some(st) = guard.get_mut(&self.origin_key) {
                st.inflight = st.inflight.saturating_sub(1);
            }
        }
    }
}

pub struct ChannelAttemptGuard {
    ops: Arc<OpsState>,
    route_prefix: String,
    started_ms: i64,
    finished: bool,
}

impl ChannelAttemptGuard {
    pub fn finish(mut self, status: u16, err_summary: &str) {
        self.finished = true;
        let dur_ms = (now_unix_ms() - self.started_ms).max(0) as u64;
        self.ops
            .finish_channel_attempt(&self.route_prefix, status, dur_ms, err_summary);
    }
}

impl Drop for ChannelAttemptGuard {
    fn drop(&mut self) {
        if !self.finished && !self.route_prefix.is_empty() {
            let mut guard = self.ops.channel_stats.lock();
            if let Some(st) = guard.get_mut(&self.route_prefix) {
                st.inflight = st.inflight.saturating_sub(1);
            }
        }
    }
}

impl OpsState {
    pub fn begin_upstream_attempt(
        self: &Arc<Self>,
        origin: &str,
        route_prefix: &str,
        is_fallback: bool,
    ) -> UpstreamAttemptGuard {
        let origin_key = normalize_origin_key(origin);
        if !origin_key.is_empty() {
            let mut guard = self.upstream_stats.lock();
            let entry = guard.entry(origin_key.clone()).or_default();
            entry.inflight = entry.inflight.saturating_add(1);
        }
        UpstreamAttemptGuard {
            ops: self.clone(),
            origin_key,
            route_prefix: route_prefix.trim().to_string(),
            is_fallback,
            started_ms: now_unix_ms(),
            finished: false,
        }
    }

    fn finish_upstream_attempt(
        &self,
        origin_key: &str,
        route_prefix: &str,
        is_fallback: bool,
        status: u16,
        is_timeout: bool,
        dur_ms: u64,
        err_summary: &str,
    ) {
        let now_ms = now_unix_ms();
        let min_id = now_ms.div_euclid(60_000);
        let min_allowed = min_id - (MINUTE_RING_SIZE as i64) + 1;
        let is_ok = (200..300).contains(&status);
        let is_451 = status == 451;
        let is_429 = status == 429;
        let is_400 = (400..500).contains(&status) && !is_429 && !is_451 && status != 499;
        let is_5xx = !is_ok && !is_400 && !is_429 && !is_451 && status != 499;

        if !origin_key.is_empty() {
            let mut guard = self.upstream_stats.lock();
            let st = guard.entry(origin_key.to_string()).or_default();
            st.inflight = st.inflight.saturating_sub(1);
            if status != 499 {
                let b = st.minutes.entry(min_id).or_default();
                b.total += 1;
                if is_ok {
                    b.ok += 1;
                    b.dur_sum_ms = b.dur_sum_ms.saturating_add(dur_ms);
                    b.dur_cnt += 1;
                    if dur_ms > b.max_ms {
                        b.max_ms = dur_ms;
                    }
                    if is_fallback {
                        b.fb_rescued += 1;
                    }
                } else {
                    if is_451 {
                        b.s451 += 1;
                    } else if is_429 {
                        b.s429 += 1;
                    } else if is_400 {
                        b.s400 += 1;
                    } else if is_5xx {
                        b.s5xx += 1;
                    }
                    if is_timeout {
                        b.timeout += 1;
                    }
                    if is_fallback && !is_451 {
                        b.fb_rescue_fail += 1;
                    }
                    if !is_451 && !is_400 {
                        let cleaned = if err_summary.trim().is_empty() {
                            if is_timeout {
                                "连接超时".to_string()
                            } else {
                                format!("HTTP {}", status)
                            }
                        } else {
                            self.cfg.scrubber.scrub(err_summary.trim(), None)
                        };
                        st.last_error = cleaned;
                        st.last_error_ms = now_ms;
                    }
                }
                if st.minutes.len() > MINUTE_RING_SIZE + 32 {
                    st.minutes.retain(|m, _| *m >= min_allowed);
                }
            }
        }

        if !is_fallback && !route_prefix.is_empty() && status != 499 {
            let mut cg = self.channel_stats.lock();
            let cst = cg.entry(route_prefix.to_string()).or_default();
            let cb = cst.minutes.entry(min_id).or_default();
            cb.primary_total += 1;
            if is_ok {
                cb.primary_ok += 1;
            } else if is_451 {
                cb.primary_451 += 1;
            } else if is_400 {
                cb.primary_400 += 1;
            }
            if cst.minutes.len() > MINUTE_RING_SIZE + 32 {
                cst.minutes.retain(|m, _| *m >= min_allowed);
            }
        }
    }

    pub fn record_upstream_failover_out(&self, origin: &str) {
        let origin_key = normalize_origin_key(origin);
        if origin_key.is_empty() {
            return;
        }
        let min_id = now_unix_ms().div_euclid(60_000);
        let mut guard = self.upstream_stats.lock();
        let st = guard.entry(origin_key).or_default();
        st.minutes.entry(min_id).or_default().fb_out += 1;
    }

    pub fn begin_channel_attempt(self: &Arc<Self>, route_prefix: &str) -> ChannelAttemptGuard {
        let pfx = route_prefix.trim().to_string();
        if !pfx.is_empty() {
            let mut cg = self.channel_stats.lock();
            let st = cg.entry(pfx.clone()).or_default();
            st.inflight = st.inflight.saturating_add(1);
        }
        ChannelAttemptGuard {
            ops: self.clone(),
            route_prefix: pfx,
            started_ms: now_unix_ms(),
            finished: false,
        }
    }

    fn finish_channel_attempt(&self, route_prefix: &str, status: u16, dur_ms: u64, err_summary: &str) {
        if route_prefix.is_empty() {
            return;
        }
        let now_ms = now_unix_ms();
        let min_id = now_ms.div_euclid(60_000);
        let min_allowed = min_id - (MINUTE_RING_SIZE as i64) + 1;
        let mut cg = self.channel_stats.lock();
        let st = cg.entry(route_prefix.to_string()).or_default();
        st.inflight = st.inflight.saturating_sub(1);
        if status == 499 {
            return;
        }
        let b = st.minutes.entry(min_id).or_default();
        b.total += 1;
        if (200..300).contains(&status) {
            b.ok += 1;
            b.dur_sum_ms = b.dur_sum_ms.saturating_add(dur_ms);
            b.dur_cnt += 1;
            if dur_ms > b.max_ms {
                b.max_ms = dur_ms;
            }
        } else if status == 451 {
            b.s451 += 1;
        } else if status == 429 {
            b.s429 += 1;
        } else if (400..500).contains(&status) {
            b.s400 += 1;
        } else {
            b.s5xx += 1;
        }
        if status == 429 || status >= 500 {
            let cleaned = if err_summary.trim().is_empty() {
                format!("HTTP {}", status)
            } else {
                self.cfg.scrubber.scrub(err_summary.trim(), None)
            };
            st.last_error = cleaned;
            st.last_error_ms = now_ms;
        }
        if st.minutes.len() > MINUTE_RING_SIZE + 32 {
            st.minutes.retain(|m, _| *m >= min_allowed);
        }
    }

    pub fn record_channel_fallback_outcome(&self, route_prefix: &str, rescued: bool, safety_451: bool) {
        if route_prefix.trim().is_empty() {
            return;
        }
        let min_id = now_unix_ms().div_euclid(60_000);
        let mut cg = self.channel_stats.lock();
        let st = cg.entry(route_prefix.trim().to_string()).or_default();
        let b = st.minutes.entry(min_id).or_default();
        b.fb_triggered += 1;
        if rescued {
            b.fb_rescued += 1;
        } else if !safety_451 {
            b.fb_failed += 1;
        }
    }

    pub fn build_upstream_telemetry_json(&self) -> Value {
        let now_ms = now_unix_ms();
        let cur_min = now_ms.div_euclid(60_000);
        let pools_cfg = self.pools_cfg.read().clone();
        let pool_snaps = self.pool_snaps.read().clone();
        let routes: Vec<crate::config::RouteConfig> = self
            .cfg
            .active_routes()
            .into_iter()
            .filter(|r| !r.internal_alias)
            .collect();
        let up_stats = self.upstream_stats.lock().clone();
        let ch_stats = self.channel_stats.lock().clone();

        // Map normalized origin -> linked route labels & roles
        let mut origin_roles: HashMap<String, Vec<&'static str>> = HashMap::new();
        let mut origin_routes: HashMap<String, Vec<String>> = HashMap::new();
        let mut pool_id_roles: HashMap<String, Vec<&'static str>> = HashMap::new();
        let mut pool_id_routes: HashMap<String, Vec<String>> = HashMap::new();
        let mut discovered_origins: Vec<(String, String)> = Vec::new();
        let mut seen_disc: HashSet<String> = HashSet::new();
        let mut self_pool_origins: HashSet<String> = HashSet::new();

        let is_local_or_private_origin = |raw: &str| -> bool {
            if let Ok(u) = reqwest::Url::parse(raw.trim()) {
                if let Some(host) = u.host_str() {
                    let h = host.to_ascii_lowercase();
                    return h == "localhost"
                        || h == "127.0.0.1"
                        || h == "::1"
                        || h == "0.0.0.0"
                        || h.starts_with("127.")
                        || h.starts_with("10.")
                        || h.starts_with("192.168.")
                        || h.ends_with(".local")
                        || h.ends_with(".internal");
                }
            }
            false
        };

        let add_role = |map: &mut HashMap<String, Vec<&'static str>>, k: &str, role: &'static str| {
            let v = map.entry(k.to_string()).or_default();
            if !v.contains(&role) {
                v.push(role);
            }
        };
        let add_route_lbl = |map: &mut HashMap<String, Vec<String>>, k: &str, lbl: &str| {
            let v = map.entry(k.to_string()).or_default();
            if !lbl.is_empty() && !v.iter().any(|x| x == lbl) {
                v.push(lbl.to_string());
            }
        };

        for r in &routes {
            let r_lbl = if r.label.trim().is_empty() {
                r.prefix.clone()
            } else {
                r.label.trim().to_string()
            };
            let pk = normalize_origin_key(&r.primary_origin);
            if !pk.is_empty() {
                add_role(&mut origin_roles, &pk, "primary");
                add_route_lbl(&mut origin_routes, &pk, &r_lbl);
                if r.is_self_pool || is_local_or_private_origin(&r.primary_origin) {
                    self_pool_origins.insert(pk.clone());
                }
                if seen_disc.insert(pk.clone()) {
                    discovered_origins.push((pk, r.primary_origin.trim().trim_end_matches('/').to_string()));
                }
            }
            for pid in &r.primary_pools {
                add_role(&mut pool_id_roles, pid, "primary");
                add_route_lbl(&mut pool_id_routes, pid, &r_lbl);
            }
            for st in &self.configured_fallback_chain(r) {
                for pid in &st.pools {
                    add_role(&mut pool_id_roles, pid, "backup");
                    add_route_lbl(&mut pool_id_routes, pid, &r_lbl);
                }
                let sk = normalize_origin_key(&st.origin);
                if !sk.is_empty() {
                    add_role(&mut origin_roles, &sk, "backup");
                    add_route_lbl(&mut origin_routes, &sk, &r_lbl);
                    if is_local_or_private_origin(&st.origin) {
                        self_pool_origins.insert(sk.clone());
                    }
                    if seen_disc.insert(sk.clone()) {
                        discovered_origins.push((sk, st.origin.trim().trim_end_matches('/').to_string()));
                    }
                }
            }
        }

        let configured_origin_keys: HashSet<String> = pools_cfg
            .iter()
            .map(|p| normalize_origin_key(&p.effective_relay_origin()))
            .filter(|k| !k.is_empty())
            .collect();

        let agg_up = |st_opt: Option<&UpstreamNodeStats>, mins: i64| -> UpstreamMinuteBucket {
            let mut acc = UpstreamMinuteBucket::default();
            if let Some(st) = st_opt {
                let start = cur_min - mins + 1;
                for (_, b) in st.minutes.range(start..=cur_min) {
                    acc.total += b.total;
                    acc.ok += b.ok;
                    acc.s400 += b.s400;
                    acc.s429 += b.s429;
                    acc.s451 += b.s451;
                    acc.s5xx += b.s5xx;
                    acc.timeout += b.timeout;
                    acc.fb_out += b.fb_out;
                    acc.fb_rescued += b.fb_rescued;
                    acc.fb_rescue_fail += b.fb_rescue_fail;
                    acc.dur_sum_ms += b.dur_sum_ms;
                    acc.dur_cnt += b.dur_cnt;
                    if b.max_ms > acc.max_ms {
                        acc.max_ms = b.max_ms;
                    }
                }
            }
            acc
        };

        let agg_ch = |st_opt: Option<&ChannelRouteStats>, mins: i64| -> ChannelMinuteBucket {
            let mut acc = ChannelMinuteBucket::default();
            if let Some(st) = st_opt {
                let start = cur_min - mins + 1;
                for (_, b) in st.minutes.range(start..=cur_min) {
                    acc.total += b.total;
                    acc.ok += b.ok;
                    acc.s400 += b.s400;
                    acc.s429 += b.s429;
                    acc.s451 += b.s451;
                    acc.s5xx += b.s5xx;
                    acc.primary_total += b.primary_total;
                    acc.primary_ok += b.primary_ok;
                    acc.primary_400 += b.primary_400;
                    acc.primary_451 += b.primary_451;
                    acc.fb_triggered += b.fb_triggered;
                    acc.fb_rescued += b.fb_rescued;
                    acc.fb_failed += b.fb_failed;
                    acc.dur_sum_ms += b.dur_sum_ms;
                    acc.dur_cnt += b.dur_cnt;
                    if b.max_ms > acc.max_ms {
                        acc.max_ms = b.max_ms;
                    }
                }
            }
            acc
        };

        let round1 = |v: f64| (v * 10.0).round() / 10.0;
        let round2 = |v: f64| (v * 100.0).round() / 100.0;

        let build_window = |mins: i64| -> Value {
            let mut nodes_out: Vec<Value> = Vec::new();
            let mut sum_total_nodes = 0u64;
            let mut sum_online_nodes = 0u64;
            let mut sum_alert_nodes = 0u64;
            let mut sum_calls = 0u64;
            let mut sum_ok = 0u64;
            let mut sum_429 = 0u64;
            let mut sum_5xx = 0u64;
            let mut sum_timeout = 0u64;
            let mut sum_inflight = 0u64;
            let mut sum_balance_nodes = 0u64;
            let mut sum_balance_usd = 0.0f64;
            let mut sum_low_balance_nodes = 0u64;
            let mut counted_origins: HashSet<String> = HashSet::new();

            // 1. Configured Upstreams & Pools
            for entry in &pools_cfg {
                let eff_orig = entry.effective_relay_origin();
                let okey = normalize_origin_key(&eff_orig);
                let snap = pool_snaps
                    .get(&entry.id)
                    .cloned()
                    .unwrap_or_else(|| PoolSnapshot::empty_from_cfg(entry));
                let st_opt = up_stats.get(&okey);
                let b = agg_up(st_opt, mins);
                let inflight = st_opt.map(|s| s.inflight).unwrap_or(0);
                let valid_tot = b.ok + b.s429 + b.s5xx;
                let valid_pct = if valid_tot > 0 {
                    round2((b.ok as f64 / valid_tot as f64) * 100.0)
                } else {
                    100.0
                };
                let avg_sec = if b.dur_cnt > 0 {
                    round1((b.dur_sum_ms as f64 / b.dur_cnt as f64) / 1000.0)
                } else {
                    0.0
                };
                let max_sec = round1((b.max_ms as f64) / 1000.0);

                let mut roles: Vec<&'static str> = pool_id_roles.get(&entry.id).cloned().unwrap_or_default();
                if let Some(oroles) = origin_roles.get(&okey) {
                    for rl in oroles {
                        if !roles.contains(rl) {
                            roles.push(*rl);
                        }
                    }
                }
                if roles.is_empty() {
                    roles.push("backup");
                }
                let mut linked: Vec<String> = pool_id_routes.get(&entry.id).cloned().unwrap_or_default();
                if let Some(oroutes) = origin_routes.get(&okey) {
                    for rn in oroutes {
                        if !linked.iter().any(|x| x == rn) {
                            linked.push(rn.clone());
                        }
                    }
                }

                let bal_low = snap.balance.as_ref().map(|bl| bl.low_alert).unwrap_or(false);
                let is_alert = entry.enabled && (!snap.connected || bal_low || (valid_tot >= 5 && valid_pct < 90.0));
                if entry.enabled {
                    sum_total_nodes += 1;
                    if snap.connected {
                        sum_online_nodes += 1;
                    }
                    if is_alert {
                        sum_alert_nodes += 1;
                    }
                    if let Some(ref bl) = snap.balance {
                        if snap.connected && bl.supported {
                            sum_balance_nodes += 1;
                            if !bl.unlimited {
                                sum_balance_usd += bl.remaining_usd.max(0.0);
                            }
                            if bl.low_alert {
                                sum_low_balance_nodes += 1;
                            }
                        }
                    }
                }
                if !okey.is_empty() && counted_origins.insert(okey.clone()) {
                    sum_calls += b.total;
                    sum_ok += b.ok;
                    sum_429 += b.s429;
                    sum_5xx += b.s5xx;
                    sum_timeout += b.timeout;
                    sum_inflight += inflight;
                }

                let recent_err = st_opt
                    .filter(|s| now_ms.saturating_sub(s.last_error_ms) <= mins * 60_000)
                    .map(|s| s.last_error.clone())
                    .unwrap_or_default();

                nodes_out.push(json!({
                    "key": entry.id,
                    "poolId": entry.id,
                    "name": entry.name,
                    "originDisplay": snap.origin_display,
                    "originUrl": eff_orig,
                    "provider": entry.provider,
                    "probed": true,
                    "roles": roles,
                    "priority": entry.priority,
                    "site": entry.site,
                    "enabled": entry.enabled,
                    "connected": snap.connected,
                    "probeMs": snap.probe_ms,
                    "lastError": snap.last_error,
                    "recentErr": recent_err,
                    "linkedRoutes": linked,
                    "allowedModels": entry.allowed_models,
                    "lowBalanceUsd": entry.low_balance_usd,
                    "balance": snap.balance,
                    "accounts": snap.accounts,
                    "concurrency": snap.concurrency,
                    "inflight": inflight,
                    "total": b.total,
                    "ok": b.ok,
                    "s400": b.s400,
                    "s429": b.s429,
                    "s451": b.s451,
                    "s5xx": b.s5xx,
                    "timeout": b.timeout,
                    "validTotal": valid_tot,
                    "validSuccessPct": valid_pct,
                    "avgSec": avg_sec,
                    "maxSec": max_sec,
                    "fbOut": b.fb_out,
                    "fbRescued": b.fb_rescued,
                    "fbRescueFail": b.fb_rescue_fail,
                    "isAlert": is_alert,
                }));
            }

            // 2. Auto-discovered route origins not backed by a PoolConfigEntry
            for (okey, raw_url) in &discovered_origins {
                if configured_origin_keys.contains(okey) {
                    continue;
                }
                let st_opt = up_stats.get(okey);
                let b = agg_up(st_opt, mins);
                let inflight = st_opt.map(|s| s.inflight).unwrap_or(0);
                let valid_tot = b.ok + b.s429 + b.s5xx;
                let valid_pct = if valid_tot > 0 {
                    round2((b.ok as f64 / valid_tot as f64) * 100.0)
                } else {
                    100.0
                };
                let avg_sec = if b.dur_cnt > 0 {
                    round1((b.dur_sum_ms as f64 / b.dur_cnt as f64) / 1000.0)
                } else {
                    0.0
                };
                let max_sec = round1((b.max_ms as f64) / 1000.0);
                let roles = origin_roles.get(okey).cloned().unwrap_or_else(|| vec!["primary"]);
                let linked = origin_routes.get(okey).cloned().unwrap_or_default();
                let disp = poller::mask_origin_display(raw_url, "");
                let friendly_name = if linked.len() == 1 {
                    linked[0].clone()
                } else {
                    disp.clone()
                };
                let degraded = valid_tot >= 3 && b.ok == 0;
                let is_alert = degraded || (valid_tot >= 5 && valid_pct < 90.0);

                sum_total_nodes += 1;
                if !degraded {
                    sum_online_nodes += 1;
                }
                if is_alert {
                    sum_alert_nodes += 1;
                }
                if counted_origins.insert(okey.clone()) {
                    sum_calls += b.total;
                    sum_ok += b.ok;
                    sum_429 += b.s429;
                    sum_5xx += b.s5xx;
                    sum_timeout += b.timeout;
                    sum_inflight += inflight;
                }

                let recent_err = st_opt
                    .filter(|s| now_ms.saturating_sub(s.last_error_ms) <= mins * 60_000)
                    .map(|s| s.last_error.clone())
                    .unwrap_or_default();

                nodes_out.push(json!({
                    "key": format!("origin:{}", okey),
                    "poolId": "",
                    "name": friendly_name,
                    "originDisplay": disp,
                    "originUrl": raw_url,
                    "provider": "route-origin",
                    "isSelfPool": self_pool_origins.contains(okey),
                    "probed": false,
                    "roles": roles,
                    "priority": 0,
                    "site": "shared",
                    "enabled": true,
                    "connected": !degraded,
                    "probeMs": 0,
                    "lastError": "",
                    "recentErr": recent_err,
                    "linkedRoutes": linked,
                    "allowedModels": [],
                    "lowBalanceUsd": 0.0,
                    "balance": Value::Null,
                    "accounts": Value::Null,
                    "concurrency": Value::Null,
                    "inflight": inflight,
                    "total": b.total,
                    "ok": b.ok,
                    "s400": b.s400,
                    "s429": b.s429,
                    "s451": b.s451,
                    "s5xx": b.s5xx,
                    "timeout": b.timeout,
                    "validTotal": valid_tot,
                    "validSuccessPct": valid_pct,
                    "avgSec": avg_sec,
                    "maxSec": max_sec,
                    "fbOut": b.fb_out,
                    "fbRescued": b.fb_rescued,
                    "fbRescueFail": b.fb_rescue_fail,
                    "isAlert": is_alert,
                }));
            }

            // Sort nodes: enabled first, then live calls desc, then configured balance/pool nodes first, then name
            nodes_out.sort_by(|a, b| {
                let ae = a.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                let be = b.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                let at = a.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                let bt = b.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                let ap = a.get("probed").and_then(|v| v.as_bool()).unwrap_or(false);
                let bp = b.get("probed").and_then(|v| v.as_bool()).unwrap_or(false);
                let an = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let bn = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
                be.cmp(&ae)
                    .then_with(|| bt.cmp(&at))
                    .then_with(|| bp.cmp(&ap))
                    .then_with(|| an.cmp(bn))
            });

            // 3. Gateway Channels table
            let mut channels_out: Vec<Value> = Vec::with_capacity(routes.len());
            for (idx, r) in routes.iter().enumerate() {
                let st_opt = ch_stats.get(&r.prefix);
                let cb = agg_ch(st_opt, mins);
                let inflight = st_opt.map(|s| s.inflight).unwrap_or(0);
                let delivered_valid = cb.ok + cb.s429 + cb.s5xx;
                let delivered_pct = if delivered_valid > 0 {
                    round2((cb.ok as f64 / delivered_valid as f64) * 100.0)
                } else {
                    100.0
                };
                let pri_valid = cb.primary_total.saturating_sub(cb.primary_400 + cb.primary_451);
                let pri_pct = if pri_valid > 0 {
                    round2((cb.primary_ok as f64 / pri_valid as f64) * 100.0)
                } else {
                    100.0
                };
                let avg_sec = if cb.dur_cnt > 0 {
                    round1((cb.dur_sum_ms as f64 / cb.dur_cnt as f64) / 1000.0)
                } else {
                    0.0
                };
                let max_sec = round1((cb.max_ms as f64) / 1000.0);
                let chain = self.configured_fallback_chain(r);
                let has_chain = !chain.is_empty();
                let has_failover = has_chain && (r.enable_fallback || r.enable_reverse_fallback);
                let mut chain_health: Vec<Value> = Vec::new();
                for (si, step) in chain.iter().enumerate() {
                    let mut step_labels = Vec::new();
                    let mut step_online = false;
                    let mut step_low = false;
                    if !step.pools.is_empty() {
                        for pid in &step.pools {
                            if let Some(pe) = pools_cfg.iter().find(|x| &x.id == pid) {
                                step_labels.push(pe.name.clone());
                                if let Some(sn) = pool_snaps.get(pid) {
                                    if pe.enabled && sn.connected {
                                        step_online = true;
                                    }
                                    if sn.balance.as_ref().map(|bl| bl.low_alert).unwrap_or(false) {
                                        step_low = true;
                                    }
                                }
                            } else {
                                step_labels.push(pid.clone());
                            }
                        }
                    } else if !step.origin.trim().is_empty() {
                        step_labels.push(if !step.label.trim().is_empty() {
                            step.label.trim().to_string()
                        } else {
                            poller::mask_origin_display(&step.origin, "")
                        });
                        step_online = true;
                    }
                    chain_health.push(json!({
                        "tier": si + 1,
                        "label": step_labels.join(" + "),
                        "connected": step_online,
                        "lowAlert": step_low,
                    }));
                }
                let recent_err = st_opt
                    .filter(|s| now_ms.saturating_sub(s.last_error_ms) <= mins * 60_000)
                    .map(|s| s.last_error.clone())
                    .unwrap_or_default();

                channels_out.push(json!({
                    "index": idx,
                    "id": r.id,
                    "label": if r.label.trim().is_empty() { r.prefix.clone() } else { r.label.clone() },
                    "prefix": r.prefix,
                    "kind": match r.kind {
                        crate::config::RouteKind::GeminiDual => "gemini_dual",
                        crate::config::RouteKind::OpenAi => "openai",
                    },
                    "rule": r.rule,
                    "primaryOriginDisplay": poller::mask_origin_display(&r.primary_origin, ""),
                    "hasChain": has_chain,
                    "hasFailover": has_failover,
                    "enableFallback": r.enable_fallback,
                    "sizeInterceptEnabled": r.size_intercept_enabled,
                    "chainHealth": chain_health,
                    "inflight": inflight,
                    "total": cb.total,
                    "ok": cb.ok,
                    "s400": cb.s400,
                    "s429": cb.s429,
                    "s451": cb.s451,
                    "s5xx": cb.s5xx,
                    "deliveredValidTotal": delivered_valid,
                    "deliveredValidPct": delivered_pct,
                    "primaryValidTotal": pri_valid,
                    "primaryValidPct": pri_pct,
                    "fbTriggered": cb.fb_triggered,
                    "fbRescued": cb.fb_rescued,
                    "fbFailed": cb.fb_failed,
                    "avgSec": avg_sec,
                    "maxSec": max_sec,
                    "recentErr": recent_err,
                }));
            }

            let sum_valid_tot = sum_ok + sum_429 + sum_5xx;
            let direct_valid_pct = if sum_valid_tot > 0 {
                round2((sum_ok as f64 / sum_valid_tot as f64) * 100.0)
            } else {
                100.0
            };

            json!({
                "summary": {
                    "totalNodes": sum_total_nodes,
                    "onlineNodes": sum_online_nodes,
                    "alertNodes": sum_alert_nodes,
                    "totalCalls": sum_calls,
                    "validTotal": sum_valid_tot,
                    "directValidPct": direct_valid_pct,
                    "s429": sum_429,
                    "s5xx": sum_5xx,
                    "timeout": sum_timeout,
                    "inflight": sum_inflight,
                    "balanceNodes": sum_balance_nodes,
                    "totalBalanceUsd": round2(sum_balance_usd),
                    "lowBalanceNodes": sum_low_balance_nodes,
                },
                "nodes": nodes_out,
                "channels": channels_out,
            })
        };

        json!({
            "windows": {
                "m5": build_window(5),
                "h1": build_window(60),
                "h24": build_window(1440),
            }
        })
    }
}

fn build_route_catalog_from_cfg(cfg: &AppConfig) -> Vec<RouteCatalogItem> {
    let mut items: Vec<RouteCatalogItem> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut weight = 10i32;

    for r in cfg.active_routes() {
        if r.internal_alias && r.dual_protocol {
            continue;
        }
        if r.dual_protocol {
            if r.is_self_pool {
                if seen_ids.insert("banana_as".into()) {
                    items.push(RouteCatalogItem {
                        id: "banana_as".into(),
                        label: if r.label.is_empty() { "自建双协议分组".into() } else { r.label.clone() },
                        path: r.prefix.clone(),
                        upstream: "自建号池".into(),
                        family: "banana".into(),
                        in_draw_group: false,
                        is_gen: true,
                        weight,
                        desc: "自建号池直连与兜底救援路由".into(),
                    });
                    weight += 10;
                }
            } else {
                if seen_ids.insert("banana_b64".into()) {
                    items.push(RouteCatalogItem {
                        id: "banana_b64".into(),
                        label: if r.label.is_empty() { "Gemini 双协议分组".into() } else { r.label.clone() },
                        path: r.prefix.clone(),
                        upstream: "主线路 (支持兜底)".into(),
                        family: "banana".into(),
                        in_draw_group: false,
                        is_gen: true,
                        weight,
                        desc: "Gemini 原生接口与双协议按需外链".into(),
                    });
                    weight += 10;
                }
                if seen_ids.insert("banana_url".into()) {
                    items.push(RouteCatalogItem {
                        id: "banana_url".into(),
                        label: "画图外链双协议分组".into(),
                        path: r.prefix.clone(),
                        upstream: "主线路 (外链)".into(),
                        family: "banana".into(),
                        in_draw_group: true,
                        is_gen: true,
                        weight,
                        desc: "画图与双协议 OpenAI 外链交付".into(),
                    });
                    weight += 10;
                }
            }
            continue;
        }
        if r.internal_alias {
            continue;
        }
        let mid = if !r.metric_route_id.trim().is_empty() {
            r.metric_route_id.trim().to_string()
        } else {
            r.id.trim().to_string()
        };
        if mid.is_empty() || !seen_ids.insert(mid.clone()) {
            continue;
        }
        let fam = match r.kind {
            crate::config::RouteKind::GeminiDual => "banana",
            crate::config::RouteKind::OpenAi => {
                if !r.family.trim().is_empty() {
                    r.family.trim()
                } else {
                    "gpt_image"
                }
            }
        };
        let in_draw = r.in_draw_group || r.label.contains("画图");
        items.push(RouteCatalogItem {
            id: mid.clone(),
            label: if r.label.trim().is_empty() { mid } else { r.label.clone() },
            path: r.prefix.clone(),
            upstream: if r.enable_fallback || !r.fallback_pools.is_empty() { "主备调度".into() } else { "直连上游".into() },
            family: fam.into(),
            in_draw_group: in_draw,
            is_gen: true,
            weight,
            desc: format!("路由前缀 {}", r.prefix),
        });
        weight += 10;
    }

    items.extend([
        RouteCatalogItem { id: "async_submit".into(), label: "异步任务提交".into(), path: "/async-image/submit".into(), upstream: "网关任务队列".into(), family: "system".into(), in_draw_group: false, is_gen: false, weight: 900, desc: "异步生图任务入队".into() },
        RouteCatalogItem { id: "async_poll".into(), label: "异步状态轮询".into(), path: "/async-image/tasks".into(), upstream: "网关任务存储".into(), family: "system".into(), in_draw_group: false, is_gen: false, weight: 910, desc: "异步任务状态查询".into() },
        RouteCatalogItem { id: "media_cdn".into(), label: "成品图片读取".into(), path: "/f".into(), upstream: "媒体存储加速".into(), family: "system".into(), in_draw_group: false, is_gen: false, weight: 920, desc: "临时媒体与成品图片加速读取".into() },
        RouteCatalogItem { id: "relay".into(), label: "多模态文件中转".into(), path: "/relay".into(), upstream: "媒体桥接".into(), family: "system".into(), in_draw_group: false, is_gen: false, weight: 930, desc: "多模态本地文件 Base64 桥接".into() },
    ]);
    items
}

#[derive(Debug, Default, Deserialize)]
pub struct OpsQueryParams {
    pub token: Option<String>,
    pub site: Option<String>,
    pub tail: Option<usize>,
    pub send: Option<String>,
    pub login: Option<u8>,
    pub guest: Option<u8>,
    pub force: Option<u8>,
}

pub fn build_ops_router(ops: Arc<OpsState>) -> Router {
    Router::new()
        .route("/healthz", get(handle_ops_healthz))
        .route("/ops/healthz", get(handle_ops_healthz))
        .route("/ops/logo.png", get(handle_ops_logo))
        .route("/ops/logo.svg", get(handle_ops_logo_svg))
        .route("/ops/feishu-webhook", post(handle_feishu_webhook))
        .route("/ops/login", get(handle_ops_login_get).post(handle_ops_login_post))
        .route("/ops/logout", post(handle_ops_logout_post))
        .route("/status", get(handle_public_status))
        .route("/ops/dashboard", get(handle_ops_dashboard))
        .route("/ops/stats", get(handle_ops_stats))
        .route("/ops/check-update", get(handle_ops_check_update))
        .route("/ops/self-update", post(handle_ops_self_update_post))
        .route("/ops/self-update/status", get(handle_ops_self_update_status))
        .route("/ops/pools", get(handle_ops_pools_get).post(handle_ops_pools_post))
        .route("/ops/rules", post(handle_ops_rules_post))
        .route("/ops/settings", get(handle_ops_settings_get).post(handle_ops_settings_post))
        .route("/ops/storage/test", post(handle_ops_storage_test))
        .route("/ops/guard/test", post(handle_ops_guard_test))
        .route("/ops/config", post(handle_ops_config_post))
        .route("/ops/reload", post(handle_ops_reload_post))
        .route("/ops/notify", get(handle_ops_notify).post(handle_ops_notify))
        .route("/ops/internal/bridge-config", get(handle_internal_bridge_config))
        .route("/ops/internal/reload", post(handle_internal_reload))
        .route("/ops/internal/fb-slot/acquire", post(handle_internal_fb_acquire))
        .route("/ops/internal/fb-slot/release", post(handle_internal_fb_release))
        .route("/ops/internal/bridge-shrink", post(handle_internal_shrink))
        .layer(CompressionLayer::new().gzip(true))
        .with_state(ops)
}

async fn handle_ops_healthz() -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "service": SERVICE_NAME,
            "version": SERVICE_VERSION,
            "buildId": BUILD_ID,
            "instanceId": instance_id(),
            "runtime": "rust-tokio",
        })),
    )
}

async fn handle_ops_logo(State(ops): State<Arc<OpsState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        ops.logo_bytes.clone(),
    )
}

async fn handle_ops_logo_svg() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        default_logo_svg(),
    )
}

pub(crate) fn sanitize_github_repo_slug(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches("https://github.com/")
        .trim_start_matches("http://github.com/")
        .trim_end_matches(".git")
        .trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 2
        && parts
            .iter()
            .all(|seg| seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
    {
        format!("{}/{}", parts[0], parts[1])
    } else {
        DEFAULT_GITHUB_REPO.to_string()
    }
}

pub(crate) fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .trim();
    let mut parts = cleaned.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn extract_cargo_toml_version(toml_text: &str) -> Option<String> {
    let mut in_pkg = false;
    for line in toml_text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_pkg = t == "[package]";
            continue;
        }
        if in_pkg && t.starts_with("version") {
            if let Some((_, rhs)) = t.split_once('=') {
                let ver = rhs.trim().trim_matches('"').trim_matches('\'').trim();
                if parse_semver_tuple(ver).is_some() {
                    return Some(ver.to_string());
                }
            }
        }
    }
    None
}

fn filter_stale_local_tags(
    local_tags: &[String],
    cur_tuple: Option<(u64, u64, u64)>,
    lat_tuple: Option<(u64, u64, u64)>,
    releases: &[Value],
) -> Vec<String> {
    let anchor = match (cur_tuple, lat_tuple) {
        (Some(c), Some(l)) => Some(if l > c { l } else { c }),
        (Some(c), None) => Some(c),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    };
    let Some(anc) = anchor else {
        return local_tags.to_vec();
    };
    let rel_tuples: Vec<(u64, u64, u64)> = releases
        .iter()
        .filter_map(|r| r.get("tag").and_then(|v| v.as_str()).and_then(parse_semver_tuple))
        .collect();
    local_tags
        .iter()
        .filter(|lt| {
            let Some(t) = parse_semver_tuple(lt) else {
                return false;
            };
            if rel_tuples.contains(&t) {
                return true;
            }
            t.0 < anc.0 || (t.0 == anc.0 && t.1 <= anc.1.saturating_add(1))
        })
        .cloned()
        .collect()
}

async fn handle_ops_check_update(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let now = now_unix_ms();
    let force = q.force == Some(1);
    let repo_raw = std::env::var("GITHUB_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
    let repo = sanitize_github_repo_slug(&repo_raw);
    let ops_secret = ops.cfg.active_ops_secret();
    let cap = updater::probe_self_update_capability(&repo, &ops_secret).await;
    let local_tags = if cap.docker_socket_available {
        updater::list_local_image_tags(&cap.image_repo).await
    } else {
        Vec::new()
    };
    let job_snap = ops.self_updater.snapshot();

    if !force {
        if let Some((ts, cached)) = ops.update_check_cache.lock().as_ref() {
            if now - *ts < 60_000 {
                let mut out = cached.clone();
                let cur_t = parse_semver_tuple(BUILD_ID).or_else(|| parse_semver_tuple(SERVICE_VERSION));
                let lat_t = out
                    .get("latestVersion")
                    .and_then(|v| v.as_str())
                    .and_then(parse_semver_tuple);
                let rel_arr = out
                    .get("releases")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let clean_local = filter_stale_local_tags(&local_tags, cur_t, lat_t, &rel_arr);
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("localTags".into(), serde_json::to_value(&clean_local).unwrap_or(Value::Null));
                    obj.insert("selfUpdate".into(), serde_json::to_value(&cap).unwrap_or(Value::Null));
                    obj.insert("selfUpdateJob".into(), serde_json::to_value(&job_snap).unwrap_or(Value::Null));
                }
                return ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response();
            }
        }
    }

    let repo_url = format!("https://github.com/{}", repo);
    let releases_url = format!("{}/releases", repo_url);
    let gh_token = std::env::var("GITHUB_TOKEN").ok().filter(|s| !s.trim().is_empty());
    let ua = format!("AIGate/{}", SERVICE_VERSION);

    let mut latest_ver: Option<String> = None;
    let mut latest_tag = String::new();
    let mut release_name = String::new();
    let mut release_notes = String::new();
    let mut target_url = releases_url.clone();
    let mut source = "";
    let mut published_at = String::new();
    let mut releases_list: Vec<Value> = Vec::new();
    let mut last_err = String::new();

    // 1. Fetch recent GitHub Releases (includes release notes/changelog + history)
    let mut rb_rels = ops
        .http
        .get(format!("https://api.github.com/repos/{}/releases?per_page=6", repo))
        .timeout(std::time::Duration::from_secs(6))
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json");
    if let Some(tok) = &gh_token {
        rb_rels = rb_rels.header("Authorization", format!("Bearer {}", tok.trim()));
    }
    match rb_rels.send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(Value::Array(arr)) = resp.json::<Value>().await {
                for item in arr {
                    if item.get("draft").and_then(|x| x.as_bool()).unwrap_or(false) {
                        continue;
                    }
                    let tag = item.get("tag_name").and_then(|x| x.as_str()).unwrap_or("").trim();
                    if tag.is_empty() {
                        continue;
                    }
                    let name = item.get("name").and_then(|x| x.as_str()).unwrap_or(tag).trim();
                    let body = item.get("body").and_then(|x| x.as_str()).unwrap_or("").trim();
                    let html_url = item.get("html_url").and_then(|x| x.as_str()).unwrap_or(&releases_url);
                    let pub_at = item.get("published_at").and_then(|x| x.as_str()).unwrap_or("");
                    let prerelease = item.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false);
                    releases_list.push(json!({
                        "tag": tag,
                        "name": name,
                        "body": body,
                        "htmlUrl": html_url,
                        "publishedAt": pub_at,
                        "prerelease": prerelease,
                    }));
                    if latest_ver.is_none() && !prerelease && parse_semver_tuple(tag).is_some() {
                        latest_ver = Some(tag.trim_start_matches(['v', 'V']).to_string());
                        latest_tag = tag.to_string();
                        release_name = name.to_string();
                        release_notes = body.to_string();
                        target_url = html_url.to_string();
                        published_at = pub_at.to_string();
                        source = "release";
                    }
                }
                if latest_ver.is_none() {
                    if let Some(first) = releases_list.first() {
                        let tag = first.get("tag").and_then(|x| x.as_str()).unwrap_or("");
                        if parse_semver_tuple(tag).is_some() {
                            latest_ver = Some(tag.trim_start_matches(['v', 'V']).to_string());
                            latest_tag = tag.to_string();
                            release_name = first.get("name").and_then(|x| x.as_str()).unwrap_or(tag).to_string();
                            release_notes = first.get("body").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            target_url = first.get("htmlUrl").and_then(|x| x.as_str()).unwrap_or(&releases_url).to_string();
                            published_at = first.get("publishedAt").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            source = "release";
                        }
                    }
                }
            }
        }
        Ok(resp) => {
            last_err = format!("HTTP {}", resp.status().as_u16());
        }
        Err(e) => {
            last_err = e.to_string();
        }
    }

    // 2. Fallback to GitHub tags
    if latest_ver.is_none() {
        let mut rb_tag = ops
            .http
            .get(format!("https://api.github.com/repos/{}/tags?per_page=6", repo))
            .timeout(std::time::Duration::from_secs(6))
            .header("User-Agent", &ua)
            .header("Accept", "application/vnd.github+json");
        if let Some(tok) = &gh_token {
            rb_tag = rb_tag.header("Authorization", format!("Bearer {}", tok.trim()));
        }
        if let Ok(resp) = rb_tag.send().await {
            if resp.status().is_success() {
                if let Ok(Value::Array(arr)) = resp.json::<Value>().await {
                    for item in arr {
                        if let Some(name) = item.get("name").and_then(|x| x.as_str()) {
                            if parse_semver_tuple(name).is_some() {
                                if latest_ver.is_none() {
                                    latest_ver = Some(name.trim().trim_start_matches(['v', 'V']).to_string());
                                    latest_tag = name.trim().to_string();
                                    release_name = name.trim().to_string();
                                    target_url = format!("{}/releases/tag/{}", repo_url, name.trim());
                                    source = "tag";
                                }
                                releases_list.push(json!({
                                    "tag": name.trim(),
                                    "name": name.trim(),
                                    "body": "",
                                    "htmlUrl": format!("{}/releases/tag/{}", repo_url, name.trim()),
                                    "publishedAt": "",
                                    "prerelease": false,
                                }));
                            }
                        }
                    }
                }
            }
        }
    }

    let cur_tuple = parse_semver_tuple(BUILD_ID).or_else(|| parse_semver_tuple(SERVICE_VERSION));
    let lat_tuple_opt = latest_ver.as_deref().and_then(parse_semver_tuple);
    let clean_local_tags = filter_stale_local_tags(&local_tags, cur_tuple, lat_tuple_opt, &releases_list);
    let payload = if let Some(lat) = latest_ver {
        let lat_tuple = parse_semver_tuple(&lat);
        let has_update = match (cur_tuple, lat_tuple) {
            (Some(c), Some(l)) => l > c,
            _ => lat != BUILD_ID,
        };
        json!({
            "ok": true,
            "repo": repo,
            "repoUrl": repo_url,
            "releaseUrl": target_url,
            "currentVersion": BUILD_ID,
            "latestVersion": lat,
            "latestTag": if latest_tag.is_empty() { format!("v{}", lat) } else { latest_tag },
            "releaseName": release_name,
            "releaseNotes": release_notes,
            "releases": releases_list,
            "localTags": clean_local_tags,
            "hasUpdate": has_update,
            "source": source,
            "publishedAt": published_at,
            "checkedAtMs": now,
            "selfUpdate": cap,
            "selfUpdateJob": job_snap,
        })
    } else {
        json!({
            "ok": false,
            "repo": repo,
            "repoUrl": repo_url,
            "releaseUrl": releases_url,
            "currentVersion": BUILD_ID,
            "latestTag": "",
            "releaseName": "",
            "releaseNotes": "",
            "releases": [],
            "localTags": clean_local_tags,
            "hasUpdate": false,
            "error": if last_err.is_empty() { "No public release found".to_string() } else { last_err },
            "checkedAtMs": now,
            "selfUpdate": cap,
            "selfUpdateJob": job_snap,
        })
    };

    *ops.update_check_cache.lock() = Some((now, payload.clone()));
    ([(header::CACHE_CONTROL, "no-store")], Json(payload)).into_response()
}

async fn handle_ops_self_update_status(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let repo_raw = std::env::var("GITHUB_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
    let repo = sanitize_github_repo_slug(&repo_raw);
    let ops_secret = ops.cfg.active_ops_secret();
    let cap = updater::probe_self_update_capability(&repo, &ops_secret).await;
    let job = ops.self_updater.snapshot();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "currentVersion": BUILD_ID,
            "selfUpdate": cap,
            "job": job,
        })),
    )
        .into_response()
}

async fn handle_ops_self_update_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    if !updater::is_strong_ops_password(&ops.cfg.active_ops_secret()) {
        return (
            StatusCode::FORBIDDEN,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": "Self-update requires a strong non-default OPS_PASSWORD (at least 8 characters)"
            })),
        )
            .into_response();
    }
    let target_tag = body
        .get("tag")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("latest")
        .to_string();
    let repo_raw = std::env::var("GITHUB_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
    let repo = sanitize_github_repo_slug(&repo_raw);
    match updater::start_zero_drop_self_update(
        ops.self_updater.clone(),
        ops.cfg.clone(),
        ops.http.clone(),
        repo,
        target_tag.clone(),
    )
    .await
    {
        Ok(job) => {
            ops.push_event(
                "ops_control",
                &format!("[版本中心] 已触发 SO_REUSEPORT 一键无感更新至 {}", target_tag),
            );
            (
                StatusCode::ACCEPTED,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({ "ok": true, "job": job })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_login_post(
    State(ops): State<Arc<OpsState>>,
    Json(body): Json<Value>,
) -> Response {
    let pwd = body
        .get("password")
        .or_else(|| body.get("token"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !ops.verify_ops_password(pwd) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "访问密码不正确" })),
        )
            .into_response();
    }
    let cookie = ops.build_session_set_cookie();
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::SET_COOKIE, cookie.as_str()),
        ],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn handle_ops_logout_post() -> Response {
    let clear_cookie = OpsState::build_logout_set_cookie();
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::SET_COOKIE, clear_cookie.as_str()),
        ],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn handle_ops_login_get(State(ops): State<Arc<OpsState>>) -> Response {
    let login_html = render_login_html(&ops.cfg.brand_title);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Html(login_html),
    )
        .into_response()
}

async fn handle_public_status(State(ops): State<Arc<OpsState>>) -> Response {
    if !ops.is_guest_mode_enabled() {
        let html = render_status_disabled_html(&ops.cfg.brand_title);
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            Html(html),
        )
            .into_response();
    }
    let html = render_dashboard_html(&ops.cfg.brand_title, "", true);
    ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
}

async fn handle_ops_dashboard(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if q.login == Some(1) && ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        let login_html = render_login_html(&ops.cfg.brand_title);
        return (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Html(login_html),
        )
            .into_response();
    }
    let Some(tok) = ops.check_ops_auth(&headers, q.token.as_deref()) else {
        let login_html = render_login_html(&ops.cfg.brand_title);
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Html(login_html),
        )
            .into_response();
    };
    let html = render_dashboard_html(&ops.cfg.brand_title, &tok, false);
    if q.token.as_deref().map_or(false, |t| !t.trim().is_empty()) && !ops.verify_session_cookie(&headers) {
        let cookie = ops.build_session_set_cookie();
        return (
            StatusCode::OK,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::SET_COOKIE, cookie.as_str()),
            ],
            Html(html),
        )
            .into_response();
    }
    ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
}

async fn handle_ops_stats(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    let authed = ops.check_ops_auth(&headers, q.token.as_deref()).is_some();
    let force_guest = q.guest == Some(1);
    if force_guest && !ops.is_guest_mode_enabled() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Public status page is disabled" })),
        )
            .into_response();
    }
    if !force_guest && !authed && !ops.is_guest_mode_enabled() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }

    let is_guest = force_guest || !authed;
    let site_id = ops.resolve_site_id(q.site.as_deref().unwrap_or("all"));
    let tail = q.tail.unwrap_or(0);
    let now = now_unix_ms();
    let http_key = (site_id.clone(), tail, is_guest);

    if let Some(cached) = ops.stats_http_cache.get(&http_key) {
        if now - cached.0 < 5_000 {
            return (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                cached.1.clone(),
            )
                .into_response();
        }
    }

    let ops_bg = ops.clone();
    let site_bg = site_id.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        let snap = ops_bg.build_snapshot(&site_bg, tail);
        let out = if is_guest {
            OpsState::sanitize_snapshot_for_guest(snap)
        } else {
            snap
        };
        Bytes::from(serde_json::to_vec(&out).unwrap_or_else(|_| b"{}".to_vec()))
    })
    .await
    .unwrap_or_else(|_| Bytes::from_static(b"{}"));

    ops.stats_http_cache.insert(http_key, (now_unix_ms(), bytes.clone()));
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response()
}

async fn handle_ops_pools_get(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    let out = ops.get_pools_payload(q.site.as_deref().unwrap_or("all"));
    ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_ops_pools_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    match ops.update_pools_config(&body).await {
        Ok(out) => {
            let ops_bg = ops.clone();
            tokio::spawn(async move {
                ops_bg.refresh_upstream_models().await;
            });
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_settings_get(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    let out = ops.build_settings_payload();
    ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_ops_settings_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    let refresh_routes = body.get("section").and_then(|v| v.as_str()) == Some("routes");
    match ops.apply_settings_post(&body).await {
        Ok((out, Some(cookie))) => {
            if refresh_routes {
                let ops_bg = ops.clone();
                tokio::spawn(async move {
                    ops_bg.refresh_upstream_models().await;
                });
            }
            (
                StatusCode::OK,
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::SET_COOKIE, cookie.as_str()),
                ],
                Json(out),
            )
                .into_response()
        }
        Ok((out, None)) => {
            if refresh_routes {
                let ops_bg = ops.clone();
                tokio::spawn(async move {
                    ops_bg.refresh_upstream_models().await;
                });
            }
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

fn parse_guard_line_list(val: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let t = s.trim();
                    if !t.is_empty() && !out.iter().any(|x| x == t) {
                        out.push(t.to_string());
                    }
                }
            }
        }
        Value::String(raw) => {
            for line in raw.lines() {
                let t = line.trim();
                if !t.is_empty() && !out.iter().any(|x| x == t) {
                    out.push(t.to_string());
                }
            }
        }
        _ => {}
    }
    out
}

async fn handle_ops_storage_test(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let cur_ov = ops.cfg.load_web_overrides();
    let mut draft = cur_ov.storage.unwrap_or_default();
    let cur_r2 = ops.cfg.active_r2();
    if draft.secret_access_key.trim().is_empty() {
        draft.secret_access_key = cur_r2.secret_access_key.clone();
    }
    if let Some(m) = body.get("mode").and_then(|v| v.as_str()) {
        let cm = m.trim().to_ascii_lowercase();
        if cm == "local" || cm == "r2" {
            draft.mode = cm;
        }
    }
    if let Some(ep) = body.get("endpoint").and_then(|v| v.as_str()) {
        let t = ep.trim();
        if t.is_empty() {
            draft.endpoint.clear();
        } else {
            match validate_pool_origin_url(t) {
                Ok(clean) => draft.endpoint = clean,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({ "ok": false, "error": format!("存储 Endpoint 无效: {}", e) })),
                    )
                        .into_response();
                }
            }
        }
    }
    if let Some(reg) = body.get("region").and_then(|v| v.as_str()) {
        draft.region = reg.trim().to_string();
    }
    if let Some(ak) = body.get("accessKeyId").and_then(|v| v.as_str()) {
        draft.access_key_id = ak.trim().to_string();
    }
    if body.get("clearSecretAccessKey").and_then(|v| v.as_bool()) == Some(true) {
        draft.secret_access_key.clear();
    } else if let Some(sk) = body.get("secretAccessKey").and_then(|v| v.as_str()) {
        if !sk.trim().is_empty() {
            draft.secret_access_key = sk.trim().to_string();
        }
    }
    if let Some(mb) = body.get("mediaBucket").and_then(|v| v.as_str()) {
        draft.media_bucket = mb.trim().to_string();
    }
    if let Some(ib) = body.get("imageBucket").and_then(|v| v.as_str()) {
        draft.image_bucket = ib.trim().to_string();
    }

    let (eff_r2, _, _, _, _) = crate::config::resolve_effective_storage(
        &ops.cfg.r2,
        &ops.cfg.public_image_origin,
        &ops.cfg.public_media_origin,
        ops.cfg.local_media_ttl_hours(),
        ops.cfg.max_video_ingest_bytes() / (1024 * 1024),
        Some(&draft),
    );
    if draft.mode == "r2" && !eff_r2.is_image_configured() && !eff_r2.is_media_configured() {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": "S3 / R2 模式需要填写 Endpoint、Access Key、Secret Key 与至少一个存储桶名称"
            })),
        )
            .into_response();
    }

    let started = std::time::Instant::now();
    let storage = crate::r2::MediaStorage::new(ops.cfg.clone(), ops.http.clone());
    match storage.probe_storage_write(Some(&eff_r2)).await {
        Ok((mode, target)) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "mode": mode,
                "target": target,
                "latencyMs": started.elapsed().as_millis() as u64,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": e.to_string(),
                "latencyMs": started.elapsed().as_millis() as u64,
            })),
        )
            .into_response(),
    }
}

async fn handle_ops_guard_test(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }

    let sample_text = body.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
    if sample_text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "请输入待测试的提示词内容" })),
        )
            .into_response();
    }
    let scope = crate::moderation::GuardScope::from_str_lossy(
        body.get("scope").and_then(|v| v.as_str()).unwrap_or("image"),
    );

    let mut cfg = ops.cfg.active_content_guard().config.clone();
    if let Some(draft) = body.get("guard").and_then(|v| v.as_object()) {
        if let Some(kws) = draft.get("blockedKeywords") {
            cfg.blocked_keywords = parse_guard_line_list(kws);
        }
        if let Some(regs) = draft.get("blockedRegexes") {
            let parsed = parse_guard_line_list(regs);
            for pat in &parsed {
                if let Err(e) = regex::Regex::new(pat) {
                    return (
                        StatusCode::BAD_REQUEST,
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(json!({ "ok": false, "error": format!("正则规则语法错误 `{}`: {}", pat, e) })),
                    )
                        .into_response();
                }
            }
            cfg.blocked_regexes = parsed;
        }
        if let Some(v) = draft.get("aiEnabled").and_then(|v| v.as_bool()) {
            cfg.ai_enabled = v;
        }
        if let Some(m) = draft.get("aiMode").and_then(|v| v.as_str()) {
            cfg.ai_mode = if m.trim().eq_ignore_ascii_case("moderation") {
                "moderation".to_string()
            } else {
                "chat".to_string()
            };
        }
        if let Some(u) = draft.get("aiBaseUrl").and_then(|v| v.as_str()) {
            let t = u.trim();
            if t.is_empty() {
                cfg.ai_base_url.clear();
            } else {
                match validate_pool_origin_url(t) {
                    Ok(clean) => cfg.ai_base_url = clean,
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            [(header::CACHE_CONTROL, "no-store")],
                            Json(json!({ "ok": false, "error": format!("AI 审查接口地址无效: {}", e) })),
                        )
                            .into_response();
                    }
                }
            }
        }
        if draft.get("clearAiApiKey").and_then(|v| v.as_bool()) == Some(true) {
            cfg.ai_api_key.clear();
        } else if let Some(k) = draft.get("aiApiKey").and_then(|v| v.as_str()) {
            if !k.trim().is_empty() {
                cfg.ai_api_key = k.trim().to_string();
            }
        }
        if let Some(m) = draft.get("aiModel").and_then(|v| v.as_str()) {
            cfg.ai_model = m.trim().to_string();
        }
        if let Some(p) = draft.get("aiPrompt").and_then(|v| v.as_str()) {
            cfg.ai_prompt = p.trim().to_string();
        }
        if let Some(ms) = draft.get("aiTimeoutMs").and_then(|v| v.as_u64()) {
            cfg.ai_timeout_ms = ms.clamp(500, 30_000);
        }
        if let Some(v) = draft.get("failOpen").and_then(|v| v.as_bool()) {
            cfg.fail_open = v;
        }
    }

    let compiled = crate::config::CompiledContentGuard::compile(cfg);
    let res = crate::moderation::evaluate_content_guard(&compiled, &ops.http, sample_text, scope, true, true).await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "allowed": res.allowed,
            "stage": res.stage,
            "reason": res.reason,
            "cached": res.cached,
            "latencyMs": res.latency_ms,
        })),
    )
        .into_response()
}

async fn handle_ops_config_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(patch): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    let controls = ops.update_controls(&patch);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "ok": true, "controls": controls })),
    )
        .into_response()
}

async fn handle_ops_rules_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    Json(body): Json<Value>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": "Unauthorized ops request" })),
        )
            .into_response();
    }
    let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("save");
    let res: Result<(), String> = match action {
        "save" => {
            let Some(rule_val) = body.get("rule") else {
                return (
                    StatusCode::BAD_REQUEST,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": false, "error": "缺少 rule 参数" })),
                )
                    .into_response();
            };
            match serde_json::from_value::<crate::rules::RuleDef>(rule_val.clone()) {
                Ok(rule_def) => ops.cfg.upsert_custom_rule(rule_def).map(|_| ()).map_err(|e| e.to_string()),
                Err(e) => Err(format!("规则参数格式错误: {}", e)),
            }
        }
        "delete" => {
            let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
            ops.cfg.delete_custom_rule(id).map_err(|e| e.to_string())
        }
        _ => Err("未知的规则操作类型".into()),
    };
    match res {
        Ok(()) => {
            ops.invalidate_snapshot_caches();
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(ops.build_settings_payload()),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_reload_post(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    match ops.reload_runtime_env() {
        Ok(out) => {
            let ops_bg = ops.clone();
            tokio::spawn(async move {
                ops_bg.refresh_upstream_models().await;
            });
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_internal_reload(State(ops): State<Arc<OpsState>>, headers: HeaderMap) -> Response {
    if !ops.check_internal_key(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized" }))).into_response();
    }
    match ops.reload_runtime_env() {
        Ok(out) => {
            let ops_bg = ops.clone();
            tokio::spawn(async move {
                ops_bg.refresh_upstream_models().await;
            });
            (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_ops_notify(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Query(q): Query<OpsQueryParams>,
    body_bytes: Bytes,
) -> Response {
    if ops.check_ops_auth(&headers, q.token.as_deref()).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized ops request" }))).into_response();
    }
    let body_val: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
    let site = body_val
        .get("site")
        .and_then(|v| v.as_str())
        .or(q.site.as_deref())
        .unwrap_or("all");
    let out = ops.send_manual_digest(site).await;
    let st = if out.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (st, [(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

async fn handle_feishu_webhook(State(ops): State<Arc<OpsState>>, Json(raw_body): Json<Value>) -> Response {
    let body = if let Some(enc) = raw_body.get("encrypt").and_then(|v| v.as_str()) {
        let ek = ops.feishu.encrypt_key();
        if !ek.is_empty() {
            match decrypt_feishu_payload(enc, &ek) {
                Ok(v) => v,
                Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid encrypted payload" }))).into_response(),
            }
        } else {
            raw_body
        }
    } else {
        raw_body
    };

    if body.get("type").and_then(|v| v.as_str()) == Some("url_verification") || body.get("challenge").and_then(|v| v.as_str()).is_some() {
        return Json(json!({ "challenge": body["challenge"] })).into_response();
    }
    // Replay protection: reject Feishu v2 callback events older than 5 minutes
    if let Some(ct_str) = body.pointer("/header/create_time").and_then(|v| v.as_str()) {
        if let Ok(ct_ms) = ct_str.parse::<i64>() {
            if (now_unix_ms() - ct_ms).abs() > 5 * 60_000 {
                return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Expired event timestamp" }))).into_response();
            }
        }
    }
    if body.pointer("/header/event_type").and_then(|v| v.as_str()) == Some("im.message.receive_v1") {
        let ops_bg = ops.clone();
        tokio::spawn(async move {
            let _ = ops_bg.send_manual_digest("all").await;
        });
    }
    Json(json!({ "code": 0 })).into_response()
}

async fn handle_internal_bridge_config(State(ops): State<Arc<OpsState>>, headers: HeaderMap) -> Response {
    if !ops.check_internal_key(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized" }))).into_response();
    }
    let now = now_unix_ms();
    let fb_active = {
        let mut l = ops.leases.lock();
        l.retain(|_, v| v.expires_at_ms > now);
        l.len()
    };
    Json(json!({
        "ok": true,
        "controls": ops.get_controls_payload(),
        "fbActive": fb_active,
    }))
    .into_response()
}

async fn handle_internal_fb_acquire(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if !ops.check_internal_key(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized" }))).into_response();
    }
    Json(ops.acquire_fallback_slot_http(&payload)).into_response()
}

async fn handle_internal_fb_release(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if !ops.check_internal_key(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized" }))).into_response();
    }
    let lid = payload.get("leaseId").and_then(|v| v.as_str()).unwrap_or("");
    let active = ops.release_fallback_slot_id(lid);
    Json(json!({ "ok": true, "active": active })).into_response()
}

async fn handle_internal_shrink(
    State(ops): State<Arc<OpsState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if !ops.check_internal_key(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "Unauthorized" }))).into_response();
    }
    ops.record_size_shrink(
        payload.get("site").and_then(|v| v.as_str()).unwrap_or("api"),
        payload.get("route").and_then(|v| v.as_str()).unwrap_or("banana_b64"),
        payload.get("model").and_then(|v| v.as_str()).unwrap_or(""),
        payload.get("expectedTier").and_then(|v| v.as_str()).unwrap_or("2K"),
        payload.get("expectedMin").and_then(|v| v.as_u64()).unwrap_or(2_000_000),
        payload.get("actualDims").and_then(|v| v.as_str()).unwrap_or(""),
        payload.get("upstream").and_then(|v| v.as_str()).unwrap_or("主线路"),
        payload.get("intercepted").and_then(|v| v.as_bool()).unwrap_or(false),
    );
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_upstream_error_reason_extracts_clean_messages_and_scrubs() {
        let scrubber = crate::config::UpstreamScrubber::new(&["https://secret-up.example.com".to_string()], &[], "aigate");

        // New-API wrapped JSON with request id -> strips wrapper & request id
        let s1 = format_upstream_error_reason(
            429,
            r#"status_code=429, {"error":{"message":"Resource has been exhausted (request id: 20261213abc)","type":"upstream_error"}}"#,
            &scrubber,
            Some("https://secret-up.example.com"),
        );
        assert_eq!(s1, "HTTP 429: Resource has been exhausted");

        // HTML 502 error page -> extracts title
        let s2 = format_upstream_error_reason(
            502,
            "<html><head><title>502 Bad Gateway</title></head><body>nginx</body></html>",
            &scrubber,
            None,
        );
        assert_eq!(s2, "HTTP 502: 502 Bad Gateway");

        // Scrubs upstream domain
        let s3 = format_upstream_error_reason(
            503,
            "failed connecting to https://secret-up.example.com/v1/images",
            &scrubber,
            Some("https://secret-up.example.com"),
        );
        assert!(!s3.contains("secret-up.example.com"));
        assert!(s3.starts_with("HTTP 503:"));
    }

    #[tokio::test]
    async fn test_recent_group_errors_top3_collapses_request_ids_and_skips_400_451() {
        let cfg = AppConfig::from_env_and_args(None).unwrap();
        let ops = OpsState::new(cfg, Client::new());
        let now = now_unix_ms();

        // 400 and 451 must be ignored
        ops.record_recent_group_error_at(now, "dedicated", "香蕉分组", "image-alias-3", 400, "bad param");
        ops.record_recent_group_error_at(now, "dedicated", "香蕉分组", "image-alias-3", 451, "safety block");

        // 3x identical 429 with different request ids -> collapses into [x3]
        for rid in ["req1", "req2", "req3"] {
            ops.record_recent_group_error_at(
                now,
                "dedicated",
                "香蕉分组",
                "gemini-image-alias-3",
                429,
                &format!(r#"status_code=429, {{"error":{{"message":"Resource has been exhausted (request id: {})"}}}}"#, rid),
            );
        }
        // 1x 502 error
        ops.record_recent_group_error_at(
            now,
            "dedicated",
            "香蕉分组",
            "gemini-3.1-flash-image-preview",
            502,
            "bad gateway",
        );

        let top = ops.top_recent_group_errors("dedicated", &["grp_x", "香蕉分组"], 5 * 60_000, 3);
        assert_eq!(top.len(), 2);
        assert!(top[0].contains("[x3]"), "top error should aggregate x3, got: {}", top[0]);
        assert!(top[0].contains("HTTP 429: Resource has been exhausted"));
        assert!(top[0].contains("gemini-image-alias-3"));
        assert!(top[1].contains("[x1]"));
        assert!(top[1].contains("HTTP 502: bad gateway"));
    }

    #[test]
    fn test_parse_semver_tuple_and_cargo_version() {
        assert_eq!(parse_semver_tuple("v0.15.9"), Some((0, 15, 9)));
        assert_eq!(parse_semver_tuple("0.16.0-rc1"), Some((0, 16, 0)));
        assert!(parse_semver_tuple("v0.16.0").unwrap() > parse_semver_tuple("0.15.9").unwrap());
        assert_eq!(parse_semver_tuple("not-a-ver"), None);
        let sample_toml = "[package]\nname = \"aigate\"\nversion = \"0.16.2\"\n\n[dependencies]\naxum = \"0.7\"\n";
        assert_eq!(extract_cargo_toml_version(sample_toml).as_deref(), Some("0.16.2"));
    }

    #[tokio::test]
    async fn test_auto_attribute_unmapped_gateway_concurrency_to_native_groups() {
        let cfg = AppConfig::from_env_and_args(None).unwrap();
        let ops = OpsState::new(cfg, Client::new());

        let bn_id = build_dynamic_native_group_def("香蕉分组", "banana").id;
        let bn_ent_id = build_dynamic_native_group_def("香蕉（企业）", "banana").id;
        let gpt_id = build_dynamic_native_group_def("gpt-image", "gpt_image").id;
        let codex_id = build_dynamic_native_group_def("codex", "custom").id;

        {
            let mut ns_map = ops.native_sites.write();
            let ns = ns_map.entry("dedicated".to_string()).or_default();
            ns.connected = true;
            ns.groups = vec![
                json!({
                    "group": "香蕉分组",
                    "family": "banana",
                    "active": 0,
                    "peak_active": 12,
                    "windows": { "24h": { "total": 90000, "ok2xx": 89000 }, "5m": { "total": 500, "ok2xx": 495 } },
                    "models": [
                        { "model": "gemini-image-alias-3", "active": 0, "windows": { "24h": { "total": 60000 }, "5m": { "total": 300 } } },
                        { "model": "gemini-3-pro-image-preview", "active": 0, "windows": { "24h": { "total": 30000 }, "5m": { "total": 200 } } }
                    ]
                }),
                json!({
                    "group": "香蕉（企业）",
                    "family": "banana",
                    "active": 0,
                    "peak_active": 4,
                    "windows": { "24h": { "total": 15000, "ok2xx": 14900 }, "5m": { "total": 80, "ok2xx": 80 } },
                    "models": [
                        { "model": "gemini-image-alias-3", "active": 0, "windows": { "24h": { "total": 15000 }, "5m": { "total": 80 } } }
                    ]
                }),
                json!({
                    "group": "gpt-image",
                    "family": "gpt_image",
                    "active": 0,
                    "peak_active": 0,
                    "windows": { "24h": { "total": 50000, "ok2xx": 50000 }, "5m": { "total": 120, "ok2xx": 120 } },
                    "models": [
                        { "model": "gpt-image-2.6", "active": 0, "windows": { "24h": { "total": 50000 }, "5m": { "total": 120 } } }
                    ]
                }),
                json!({
                    "group": "codex",
                    "family": "custom",
                    "active": 0,
                    "peak_active": 0,
                    "windows": { "24h": { "total": 40000, "ok2xx": 39800 }, "5m": { "total": 90, "ok2xx": 90 } },
                    "models": [
                        { "model": "gpt-6.1-sol", "active": 0, "windows": { "24h": { "total": 40000 }, "5m": { "total": 90 } } }
                    ]
                }),
            ];
        }

        // Simulate live gateway traffic whose route labels do NOT match New-API group names directly
        let mut t1 = ops.begin_request_with_group("dedicated", "banana_b64", Some("香蕉主线双协议"));
        t1.set_model("gemini-image-alias-3");
        let mut t2 = ops.begin_request_with_group("dedicated", "banana_b64", Some("香蕉主线双协议"));
        t2.set_model("gemini-3-pro-image-preview");
        let mut t3 = ops.begin_request_with_group("dedicated", "oai_self", Some("GPT-Image 自建"));
        t3.set_model("gpt-image-2.6");

        ops.snapshot_cache.clear();
        let snap = ops.build_snapshot("dedicated", 0);

        // Clean upstream label (no `/ New-API 分组` suffix)
        let catalog = snap["routeCatalog"].as_array().unwrap();
        for item in catalog {
            let up = item["upstream"].as_str().unwrap_or("");
            assert!(!up.contains("New-API 分组"), "unexpected suffix in upstream: {}", up);
        }

        // Banana main group receives both live models (total 2); gpt-image receives 1; codex stays unrouted (0, not in gatewayGroups)
        assert_eq!(snap["concurrency"]["byRoute"][&bn_id].as_u64(), Some(2));
        assert_eq!(snap["concurrency"]["byRouteModel"][&bn_id]["gemini-image-alias-3"].as_u64(), Some(1));
        assert_eq!(snap["concurrency"]["byRouteModel"][&bn_id]["gemini-3-pro-image-preview"].as_u64(), Some(1));
        assert_eq!(snap["concurrency"]["byRoute"][&gpt_id].as_u64(), Some(1));
        assert_eq!(snap["concurrency"]["byRouteModel"][&gpt_id]["gpt-image-2.6"].as_u64(), Some(1));
        assert_eq!(snap["concurrency"]["byRoute"][&codex_id].as_u64(), Some(0));

        let gw_grps: Vec<&str> = snap["concurrency"]["gatewayGroups"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(gw_grps.contains(&bn_id.as_str()));
        assert!(gw_grps.contains(&gpt_id.as_str()));
        assert!(!gw_grps.contains(&codex_id.as_str()), "direct group codex should not be marked gateway-routed");
        let _ = bn_ent_id;

        t1.complete(200);
        t2.complete(200);
        t3.complete(200);
    }

    #[test]
    fn stale_local_tag_filter_strips_pre_reset_tags() {
        let dirty_local = vec![
            "v0.27.4".to_string(),
            "v0.27.3".to_string(),
            "v0.27.2".to_string(),
            "v0.1.1".to_string(),
            "v0.1.0".to_string(),
        ];
        let cleaned = filter_stale_local_tags(&dirty_local, Some((0, 1, 1)), None, &[]);
        assert_eq!(cleaned, vec!["v0.1.1".to_string(), "v0.1.0".to_string()]);
    }

    #[test]
    fn upstream_and_hop_timeout_sec_default_and_clamp_cleanly() {
        let mut ctrl = crate::config::RuntimeControls::default();
        assert_eq!(ctrl.upstream_timeout_sec, 600);
        assert_eq!(ctrl.hop_timeout_sec, 0);
        crate::config::apply_controls_patch(&mut ctrl, &json!({ "upstreamTimeoutSec": 900, "hopTimeoutSec": 180 }));
        assert_eq!(ctrl.upstream_timeout_sec, 900);
        assert_eq!(ctrl.hop_timeout_sec, 180);
        crate::config::apply_controls_patch(&mut ctrl, &json!({ "upstreamTimeoutSec": 5, "hopTimeoutSec": 5 }));
        assert_eq!(ctrl.upstream_timeout_sec, 30);
        assert_eq!(ctrl.hop_timeout_sec, 15);
        crate::config::apply_controls_patch(&mut ctrl, &json!({ "upstreamTimeoutSec": 9999, "hopTimeoutSec": 9999 }));
        assert_eq!(ctrl.upstream_timeout_sec, 1800);
        assert_eq!(ctrl.hop_timeout_sec, 1800);
        crate::config::apply_controls_patch(&mut ctrl, &json!({ "hopTimeoutSec": 0 }));
        assert_eq!(ctrl.hop_timeout_sec, 0);
    }
}
