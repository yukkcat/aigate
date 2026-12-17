use crate::config::MonitorSiteEntry;
use crate::ops::feishu::{cst_midnight_ms, now_unix_ms};
use crate::ops::{
    build_dynamic_native_group_def, NativeMinutePoint, NativeSiteState, RawCounter, RouteCatalogItem, MINUTE_RING_SIZE,
};
use parking_lot::Mutex;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

const MAX_SEEN_LOG_IDS: usize = 32_768;
const MAX_MODELS_PER_GROUP_MIN: usize = 64;
const BACKFILL_WINDOW_SEC: i64 = 1_800;
const EXPORT_BACKFILL_MINS: i64 = 30;
const GAP_HEAL_SLICE_MINS: i64 = 15;
const GROUP_SYNC_INTERVAL_SEC: i64 = 300;
const RATE_LIMIT_COOLDOWN_SEC: i64 = 25;
const TASK_SYNC_INTERVAL_SEC: i64 = 15;
const TASK_LOOKBACK_SEC: i64 = 3_600;
const TASK_BACKFILL_STEP_SEC: i64 = 7_200;

#[derive(Deserialize)]
struct MinimalExportLog {
    #[serde(default)]
    id: i64,
    #[serde(default, rename = "type")]
    log_type: i64,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    group: String,
    #[serde(default)]
    model_name: String,
    #[serde(default)]
    use_time: u64,
    #[serde(default)]
    content: String,
    #[serde(default)]
    other: String,
    #[serde(default)]
    success: Option<bool>,
}

struct CompactLogEntry {
    id: i64,
    min_id: i64,
    group: String,
    model_name: String,
    is_media: bool,
    dur_ms: u64,
    status_u16: u16,
}

enum ExportSliceOutcome {
    Complete(Vec<CompactLogEntry>),
    Unsupported,
    RateLimited,
    TempError,
}

fn parse_minimal_export_row(row: MinimalExportLog) -> Option<CompactLogEntry> {
    if row.log_type != 2 && row.log_type != 5 {
        return None;
    }
    if row.created_at <= 0 {
        return None;
    }
    let min_id = row.created_at.div_euclid(60);
    let other_parsed: Option<Value> = if row.other.trim().starts_with('{') {
        serde_json::from_str::<Value>(row.other.trim()).ok()
    } else {
        None
    };
    let mut grp = row.group.trim().to_string();
    if grp.is_empty() {
        if let Some(op) = &other_parsed {
            if let Some(og) = op.get("group").and_then(|v| v.as_str()) {
                grp = og.trim().to_string();
            }
        }
    }
    if grp.is_empty() {
        grp = "default".to_string();
    }
    let model_name = row.model_name.trim().to_string();
    let is_media = classify_media_log_family(&grp, &model_name).is_some();
    let dur_ms = row.use_time.saturating_mul(1000);
    let status_u16 = if row.log_type == 2 {
        200u16
    } else {
        parse_newapi_error_status_code(&row.content, other_parsed.as_ref())
    };
    Some(CompactLogEntry {
        id: row.id,
        min_id,
        group: grp,
        model_name,
        is_media,
        dur_ms,
        status_u16,
    })
}

async fn fetch_export_minute_slice(
    http: &Client,
    origin: &str,
    token: &str,
    uid: &str,
    start_min: i64,
    end_min_exclusive: i64,
) -> ExportSliceOutcome {
    let start_ts = start_min * 60;
    let end_ts = end_min_exclusive * 60 - 1;
    if end_ts < start_ts {
        return ExportSliceOutcome::Complete(Vec::new());
    }
    let url = format!(
        "{}/api/log/export?start_timestamp={}&end_timestamp={}",
        origin, start_ts, end_ts
    );
    let Ok(mut resp) = http
        .get(&url)
        .timeout(Duration::from_secs(25))
        .header("Accept", "application/x-ndjson, application/json")
        .header("Authorization", format!("Bearer {}", token))
        .header("New-Api-User", uid)
        .send()
        .await
    else {
        return ExportSliceOutcome::TempError;
    };
    let sc = resp.status().as_u16();
    if sc == 404 || sc == 405 {
        return ExportSliceOutcome::Unsupported;
    }
    if sc == 429 {
        return ExportSliceOutcome::RateLimited;
    }
    if !resp.status().is_success() {
        return ExportSliceOutcome::TempError;
    }

    let mut entries: Vec<CompactLogEntry> = Vec::new();
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut saw_trailer_ok = false;

    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                buf.extend_from_slice(&chunk);
                let mut start = 0usize;
                while let Some(rel_nl) = buf[start..].iter().position(|&b| b == b'\n') {
                    let line_end = start + rel_nl;
                    let mut line = &buf[start..line_end];
                    if line.ends_with(b"\r") {
                        line = &line[..line.len() - 1];
                    }
                    start = line_end + 1;
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(row) = serde_json::from_slice::<MinimalExportLog>(line) {
                        if row.success == Some(false) {
                            return ExportSliceOutcome::TempError;
                        }
                        if row.success == Some(true) && row.id == 0 {
                            saw_trailer_ok = true;
                            continue;
                        }
                        if let Some(entry) = parse_minimal_export_row(row) {
                            if entry.min_id >= start_min && entry.min_id < end_min_exclusive {
                                entries.push(entry);
                            }
                        }
                    }
                }
                if start > 0 {
                    buf.drain(..start);
                }
                if buf.len() > 8 * 1024 * 1024 {
                    return ExportSliceOutcome::TempError;
                }
            }
            Ok(None) => {
                let mut tail = buf.as_slice();
                if tail.ends_with(b"\r") {
                    tail = &tail[..tail.len() - 1];
                }
                if !tail.is_empty() {
                    if let Ok(row) = serde_json::from_slice::<MinimalExportLog>(tail) {
                        if row.success == Some(false) {
                            return ExportSliceOutcome::TempError;
                        }
                        if row.success == Some(true) && row.id == 0 {
                            saw_trailer_ok = true;
                        } else if let Some(entry) = parse_minimal_export_row(row) {
                            if entry.min_id >= start_min && entry.min_id < end_min_exclusive {
                                entries.push(entry);
                            }
                        }
                    }
                }
                break;
            }
            Err(_) => return ExportSliceOutcome::TempError,
        }
    }

    if saw_trailer_ok {
        ExportSliceOutcome::Complete(entries)
    } else {
        ExportSliceOutcome::TempError
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSiteGroup {
    pub name: String,
    pub visible: bool,
    pub default_visible: bool,
    pub total_24h: u64,
    #[serde(default)]
    pub is_media: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct NewApiDetectedOpsFault {
    pub site_id: String,
    pub group: String,
    pub channel_id: i64,
    pub model: String,
    pub status: u16,
    pub fault: crate::config::UpstreamOpsFault,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub(crate) struct NewApiRecentError {
    pub ts_ms: i64,
    pub site_id: String,
    pub group: String,
    pub model: String,
    pub status: u16,
    pub raw_content: String,
}

#[derive(Default, Serialize, Deserialize)]
struct SiteLogAccumulator {
    initialized: bool,
    last_query_ts: i64,
    #[serde(default)]
    backfill_end_ts: i64,
    #[serde(default)]
    backfill_done: bool,
    #[serde(default)]
    full_export_synced: bool,
    #[serde(default)]
    export_unsupported: bool,
    #[serde(default)]
    gap_healed_v2: bool,
    #[serde(default)]
    pending_gap_slices: Vec<(i64, i64)>,
    #[serde(default)]
    last_group_sync_sec: i64,
    #[serde(default)]
    api_known_groups: BTreeSet<String>,
    #[serde(default)]
    group_has_media: HashMap<String, bool>,
    #[serde(default)]
    recent_seen_ids: Vec<i64>,
    #[serde(default)]
    task_api_unsupported: bool,
    #[serde(default)]
    task_last_sync_sec: i64,
    #[serde(default)]
    task_backfill_done: bool,
    #[serde(default)]
    task_backfill_end_ts: i64,
    #[serde(default)]
    task_backfill_page: usize,
    #[serde(default)]
    recent_seen_task_ids: Vec<i64>,
    #[serde(default)]
    sub2api_group_map: BTreeMap<i64, String>,
    #[serde(default)]
    sub2api_backfill_page: usize,
    #[serde(skip)]
    cooldown_until_sec: i64,
    #[serde(skip)]
    seen_order: VecDeque<i64>,
    #[serde(skip)]
    seen_set: HashSet<i64>,
    #[serde(skip)]
    seen_task_order: VecDeque<i64>,
    #[serde(skip)]
    seen_task_set: HashSet<i64>,
    /// min_id -> group_name -> RawCounter (from /api/log and /api/log/export)
    group_minutes: HashMap<i64, HashMap<String, RawCounter>>,
    /// min_id -> group_name -> model_name -> RawCounter
    model_minutes: HashMap<i64, HashMap<String, HashMap<String, RawCounter>>>,
    /// min_id -> group_name -> RawCounter (from /api/task — isolated from /api/log/export slice replacement)
    #[serde(default)]
    task_group_minutes: HashMap<i64, HashMap<String, RawCounter>>,
    /// min_id -> group_name -> model_name -> RawCounter
    #[serde(default)]
    task_model_minutes: HashMap<i64, HashMap<String, HashMap<String, RawCounter>>>,
    /// Live in-flight async tasks per group (IN_PROGRESS / QUEUED / SUBMITTED / NOT_START)
    #[serde(skip)]
    live_task_active_by_group: HashMap<String, u64>,
}

impl SiteLogAccumulator {
    fn mark_seen(&mut self, log_id: i64) -> bool {
        if log_id <= 0 {
            return true;
        }
        if !self.seen_set.insert(log_id) {
            return false;
        }
        self.seen_order.push_back(log_id);
        while self.seen_order.len() > MAX_SEEN_LOG_IDS {
            if let Some(evicted) = self.seen_order.pop_front() {
                self.seen_set.remove(&evicted);
            }
        }
        true
    }

    fn mark_task_seen(&mut self, task_id: i64) -> bool {
        if task_id <= 0 {
            return true;
        }
        if !self.seen_task_set.insert(task_id) {
            return false;
        }
        self.seen_task_order.push_back(task_id);
        while self.seen_task_order.len() > MAX_SEEN_LOG_IDS {
            if let Some(evicted) = self.seen_task_order.pop_front() {
                self.seen_task_set.remove(&evicted);
            }
        }
        true
    }

    fn ingest_task_item(
        &mut self,
        site_id: &str,
        item: &Value,
        min_allowed: i64,
        record_recent_errs: bool,
        now_sec: i64,
    ) -> (Option<NewApiDetectedOpsFault>, Option<NewApiRecentError>) {
        let status_str = item
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        if status_str != "SUCCESS" && status_str != "FAILURE" {
            return (None, None);
        }
        let row_id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        if !self.mark_task_seen(row_id) {
            return (None, None);
        }

        let created_at = item.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let submit_time = item.get("submit_time").and_then(|v| v.as_i64()).unwrap_or(0);
        let finish_time = item.get("finish_time").and_then(|v| v.as_i64()).unwrap_or(0);
        let updated_at = item.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let bucket_ts = if created_at > 0 {
            created_at
        } else if submit_time > 0 {
            submit_time
        } else if finish_time > 0 {
            finish_time
        } else {
            updated_at
        };
        if bucket_ts <= 0 {
            return (None, None);
        }
        let min_id = bucket_ts.div_euclid(60);
        if min_id < min_allowed {
            return (None, None);
        }

        let mut grp = item
            .get("group")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if grp.is_empty() {
            grp = "default".to_string();
        }

        let platform = item
            .get("platform")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let model_name = item
            .pointer("/properties/origin_model_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.pointer("/properties/upstream_model_name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                item.pointer("/data/model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                item.pointer("/data/model_name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| (!platform.is_empty()).then_some(platform.as_str()))
            .unwrap_or("async-task")
            .to_string();

        let is_media = classify_media_log_family(&grp, &model_name).is_some()
            || classify_media_log_family(&grp, &platform).is_some()
            || !platform.is_empty();
        self.api_known_groups.insert(grp.clone());
        self.group_has_media
            .entry(grp.clone())
            .and_modify(|v| *v |= is_media)
            .or_insert(is_media);

        let start_base = if submit_time > 0 { submit_time } else { created_at };
        let dur_sec = if finish_time > 0 && start_base > 0 && finish_time >= start_base {
            (finish_time - start_base).clamp(0, 3_600) as u64
        } else {
            0u64
        };
        let dur_ms = dur_sec.saturating_mul(1000);

        let mut detected_fault = None;
        let mut recent_err = None;
        let status_u16 = if status_str == "SUCCESS" {
            200u16
        } else {
            let reason = item
                .get("fail_reason")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let st = if reason.is_empty() {
                500u16
            } else {
                parse_newapi_error_status_code(reason, None)
            };
            let chan_id = item.get("channel_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let event_ts = if finish_time > 0 { finish_time } else { bucket_ts };
            let is_local_rejection = is_newapi_local_client_or_quota_rejection(st, reason, None);
            if record_recent_errs && event_ts >= now_sec - 600 && st != 400 && st != 451 && !is_local_rejection {
                recent_err = Some(NewApiRecentError {
                    ts_ms: event_ts.saturating_mul(1000),
                    site_id: site_id.to_string(),
                    group: grp.clone(),
                    model: model_name.clone(),
                    status: st,
                    raw_content: if reason.is_empty() {
                        format!("async task failure ({})", platform)
                    } else {
                        reason.chars().take(360).collect()
                    },
                });
            }
            if record_recent_errs && chan_id > 0 && event_ts >= now_sec - 300 && !is_local_rejection {
                if let Some(fault) = crate::config::detect_upstream_ops_fault(st, reason) {
                    if !(st == 400 && fault.code == "upstream_quota_exhausted") {
                        detected_fault = Some(NewApiDetectedOpsFault {
                            site_id: site_id.to_string(),
                            group: grp.clone(),
                            channel_id: chan_id,
                            model: model_name.clone(),
                            status: st,
                            fault,
                            snippet: reason.chars().take(240).collect(),
                        });
                    }
                }
            }
            st
        };

        self.task_group_minutes
            .entry(min_id)
            .or_default()
            .entry(grp.clone())
            .or_default()
            .record(status_u16, dur_ms);

        if !model_name.is_empty() {
            let grp_models = self
                .task_model_minutes
                .entry(min_id)
                .or_default()
                .entry(grp)
                .or_default();
            if grp_models.len() < MAX_MODELS_PER_GROUP_MIN || grp_models.contains_key(&model_name) {
                grp_models
                    .entry(model_name)
                    .or_default()
                    .record(status_u16, dur_ms);
            }
        }
        (detected_fault, recent_err)
    }

    fn ingest_log_item(
        &mut self,
        site_id: &str,
        item: &Value,
        min_allowed: i64,
        advance_tail_ts: bool,
        now_sec: i64,
    ) -> (Option<NewApiDetectedOpsFault>, Option<NewApiRecentError>) {
        let log_id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let log_type = item.get("type").and_then(|v| v.as_i64()).unwrap_or(0);
        // Upstream QuantumNous/new-api: type 2 = Consume (2xx success), type 5 = Error
        if log_type != 2 && log_type != 5 {
            return (None, None);
        }
        if !self.mark_seen(log_id) {
            return (None, None);
        }
        let created_at = item.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
        if created_at <= 0 {
            return (None, None);
        }
        if advance_tail_ts && created_at > self.last_query_ts {
            self.last_query_ts = created_at;
        }
        let min_id = created_at.div_euclid(60);
        if min_id < min_allowed {
            return (None, None);
        }

        let other_parsed: Option<Value> = item
            .get("other")
            .and_then(|v| v.as_str())
            .filter(|s| s.trim().starts_with('{'))
            .and_then(|s| serde_json::from_str::<Value>(s).ok());

        let mut grp = item
            .get("group")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if grp.is_empty() {
            if let Some(op) = &other_parsed {
                if let Some(og) = op.get("group").and_then(|v| v.as_str()) {
                    grp = og.trim().to_string();
                }
            }
        }
        if grp.is_empty() {
            grp = "default".to_string();
        }

        let model_name = item
            .get("model_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let is_media = classify_media_log_family(&grp, &model_name).is_some();
        self.api_known_groups.insert(grp.clone());
        self.group_has_media
            .entry(grp.clone())
            .and_modify(|v| *v |= is_media)
            .or_insert(is_media);

        let use_time_sec = item.get("use_time").and_then(|v| v.as_u64()).unwrap_or(0);
        let dur_ms = use_time_sec.saturating_mul(1000);

        let mut detected_fault = None;
        let mut recent_err = None;
        let status_u16 = if log_type == 2 {
            200u16
        } else {
            let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let st = parse_newapi_error_status_code(content, other_parsed.as_ref());
            let chan_id = item.get("channel").and_then(|v| v.as_i64()).unwrap_or(0);
            let is_local_rejection = is_newapi_local_client_or_quota_rejection(st, content, other_parsed.as_ref());
            if advance_tail_ts && created_at >= now_sec - 600 && st != 400 && st != 451 && !is_local_rejection {
                let trimmed_c = content.trim();
                if !trimmed_c.is_empty() || st > 0 {
                    recent_err = Some(NewApiRecentError {
                        ts_ms: created_at.saturating_mul(1000),
                        site_id: site_id.to_string(),
                        group: grp.clone(),
                        model: model_name.clone(),
                        status: st,
                        raw_content: trimmed_c.chars().take(360).collect(),
                    });
                }
            }
            if advance_tail_ts && chan_id > 0 && created_at >= now_sec - 300 && !is_local_rejection {
                if let Some(fault) = crate::config::detect_upstream_ops_fault(st, content) {
                    if !(st == 400 && fault.code == "upstream_quota_exhausted") {
                        detected_fault = Some(NewApiDetectedOpsFault {
                            site_id: site_id.to_string(),
                            group: grp.clone(),
                            channel_id: chan_id,
                            model: model_name.clone(),
                            status: st,
                            fault,
                            snippet: content.chars().take(240).collect(),
                        });
                    }
                }
            }
            st
        };

        self.group_minutes
            .entry(min_id)
            .or_default()
            .entry(grp.clone())
            .or_default()
            .record(status_u16, dur_ms);

        if !model_name.is_empty() {
            let grp_models = self
                .model_minutes
                .entry(min_id)
                .or_default()
                .entry(grp)
                .or_default();
            if grp_models.len() < MAX_MODELS_PER_GROUP_MIN || grp_models.contains_key(&model_name) {
                grp_models
                    .entry(model_name)
                    .or_default()
                    .record(status_u16, dur_ms);
            }
        }
        (detected_fault, recent_err)
    }

    fn ingest_sub2api_usage_item(
        &mut self,
        item: &Value,
        min_allowed: i64,
        advance_tail_ts: bool,
    ) -> bool {
        let log_id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        if log_id > 0 && !self.mark_seen(log_id) {
            return false;
        }
        let created_at = parse_sub2api_timestamp_sec(item.get("created_at"));
        if created_at <= 0 {
            return false;
        }
        if advance_tail_ts && created_at > self.last_query_ts {
            self.last_query_ts = created_at;
        }
        let min_id = created_at.div_euclid(60);
        if min_id < min_allowed {
            return false;
        }

        let gid_opt = item
            .get("group_id")
            .and_then(|v| v.as_i64())
            .or_else(|| item.pointer("/group/id").and_then(|v| v.as_i64()))
            .filter(|&id| id > 0);
        let inline_grp = item
            .pointer("/group/name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let (Some(gid), Some(ref gname)) = (gid_opt, &inline_grp) {
            self.sub2api_group_map.insert(gid, gname.clone());
        }
        let grp = inline_grp
            .or_else(|| gid_opt.and_then(|gid| self.sub2api_group_map.get(&gid).cloned()))
            .or_else(|| {
                item.pointer("/account/platform")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "default".to_string());

        let model_name = item
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("response_model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                item.get("upstream_model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("")
            .to_string();

        let is_media = classify_media_log_family(&grp, &model_name).is_some()
            || item.get("image_count").and_then(|v| v.as_i64()).unwrap_or(0) > 0
            || item
                .get("media_type")
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
        self.api_known_groups.insert(grp.clone());
        self.group_has_media
            .entry(grp.clone())
            .and_modify(|v| *v |= is_media)
            .or_insert(is_media);

        let dur_ms = item
            .get("duration_ms")
            .and_then(|v| v.as_u64())
            .or_else(|| item.get("first_token_ms").and_then(|v| v.as_u64()))
            .unwrap_or(0);

        self.group_minutes
            .entry(min_id)
            .or_default()
            .entry(grp.clone())
            .or_default()
            .record(200, dur_ms);

        if !model_name.is_empty() {
            let grp_models = self
                .model_minutes
                .entry(min_id)
                .or_default()
                .entry(grp)
                .or_default();
            if grp_models.len() < MAX_MODELS_PER_GROUP_MIN || grp_models.contains_key(&model_name) {
                grp_models
                    .entry(model_name)
                    .or_default()
                    .record(200, dur_ms);
            }
        }
        true
    }

    fn ingest_sub2api_error_item(
        &mut self,
        site_id: &str,
        item: &Value,
        min_allowed: i64,
        record_recent_errs: bool,
        now_sec: i64,
    ) -> (bool, Option<NewApiDetectedOpsFault>, Option<NewApiRecentError>) {
        let err_id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        if err_id > 0 && !self.mark_task_seen(err_id) {
            return (false, None, None);
        }
        let created_at = parse_sub2api_timestamp_sec(item.get("created_at"));
        if created_at <= 0 {
            return (false, None, None);
        }
        let min_id = created_at.div_euclid(60);
        if min_id < min_allowed {
            return (false, None, None);
        }

        let gid_opt = item.get("group_id").and_then(|v| v.as_i64()).filter(|&id| id > 0);
        let inline_grp = item
            .get("group_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let (Some(gid), Some(ref gname)) = (gid_opt, &inline_grp) {
            self.sub2api_group_map.insert(gid, gname.clone());
        }
        let grp = inline_grp
            .or_else(|| gid_opt.and_then(|gid| self.sub2api_group_map.get(&gid).cloned()))
            .or_else(|| {
                item.get("platform")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "default".to_string());

        let model_name = item
            .get("requested_model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                item.get("upstream_model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("")
            .to_string();

        let is_media = classify_media_log_family(&grp, &model_name).is_some();
        self.api_known_groups.insert(grp.clone());
        self.group_has_media
            .entry(grp.clone())
            .and_modify(|v| *v |= is_media)
            .or_insert(is_media);

        let raw_sc = item.get("status_code").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
        let message = item.get("message").and_then(|v| v.as_str()).unwrap_or("").trim();
        let msg_sc = if message.is_empty() {
            500u16
        } else {
            parse_newapi_error_status_code(message, None)
        };
        let st = if msg_sc == 451 {
            451u16
        } else if (400..600).contains(&raw_sc) {
            raw_sc
        } else {
            msg_sc
        };

        let owner = item.get("error_owner").and_then(|v| v.as_str()).unwrap_or("").trim();
        let phase = item.get("phase").and_then(|v| v.as_str()).unwrap_or("").trim();
        let is_local_rejection = owner.eq_ignore_ascii_case("client")
            || matches!(phase.to_ascii_lowercase().as_str(), "request" | "auth")
            || is_newapi_local_client_or_quota_rejection(st, message, None);

        let counter_status = if is_local_rejection && (st == 429 || st >= 500) {
            400u16
        } else {
            st
        };

        let mut recent_err = None;
        let mut detected_fault = None;
        if record_recent_errs && created_at >= now_sec - 600 && counter_status != 400 && counter_status != 451 && !is_local_rejection {
            if !message.is_empty() || st > 0 {
                recent_err = Some(NewApiRecentError {
                    ts_ms: created_at.saturating_mul(1000),
                    site_id: site_id.to_string(),
                    group: grp.clone(),
                    model: model_name.clone(),
                    status: st,
                    raw_content: message.chars().take(360).collect(),
                });
            }
        }
        let chan_id = item
            .get("account_id")
            .and_then(|v| v.as_i64())
            .filter(|&id| id > 0)
            .or(gid_opt)
            .unwrap_or(0);
        if record_recent_errs && chan_id > 0 && created_at >= now_sec - 300 && !is_local_rejection {
            if let Some(fault) = crate::config::detect_upstream_ops_fault(st, message) {
                if !(st == 400 && fault.code == "upstream_quota_exhausted") {
                    detected_fault = Some(NewApiDetectedOpsFault {
                        site_id: site_id.to_string(),
                        group: grp.clone(),
                        channel_id: chan_id,
                        model: model_name.clone(),
                        status: st,
                        fault,
                        snippet: message.chars().take(240).collect(),
                    });
                }
            }
        }

        self.task_group_minutes
            .entry(min_id)
            .or_default()
            .entry(grp.clone())
            .or_default()
            .record(counter_status, 0);

        if !model_name.is_empty() {
            let grp_models = self
                .task_model_minutes
                .entry(min_id)
                .or_default()
                .entry(grp)
                .or_default();
            if grp_models.len() < MAX_MODELS_PER_GROUP_MIN || grp_models.contains_key(&model_name) {
                grp_models
                    .entry(model_name)
                    .or_default()
                    .record(counter_status, 0);
            }
        }

        (true, detected_fault, recent_err)
    }

    fn replace_minute_slice(&mut self, start_min: i64, end_min_exclusive: i64, entries: Vec<CompactLogEntry>) {
        for m in start_min..end_min_exclusive {
            self.group_minutes.remove(&m);
            self.model_minutes.remove(&m);
        }
        for e in entries {
            if e.id > 0 {
                let _ = self.mark_seen(e.id);
            }
            self.api_known_groups.insert(e.group.clone());
            self.group_has_media
                .entry(e.group.clone())
                .and_modify(|v| *v |= e.is_media)
                .or_insert(e.is_media);

            self.group_minutes
                .entry(e.min_id)
                .or_default()
                .entry(e.group.clone())
                .or_default()
                .record(e.status_u16, e.dur_ms);

            if !e.model_name.is_empty() {
                let grp_models = self
                    .model_minutes
                    .entry(e.min_id)
                    .or_default()
                    .entry(e.group)
                    .or_default();
                if grp_models.len() < MAX_MODELS_PER_GROUP_MIN || grp_models.contains_key(&e.model_name) {
                    grp_models
                        .entry(e.model_name)
                        .or_default()
                        .record(e.status_u16, e.dur_ms);
                }
            }
        }
    }

    fn minute_total(&self, min_id: i64) -> u64 {
        self.group_minutes
            .get(&min_id)
            .map(|gmap| gmap.values().map(|rc| rc.total).sum())
            .unwrap_or(0)
    }

    fn enqueue_gap_minute_range(&mut self, start_min: i64, end_min_excl: i64, min_allowed: i64) {
        let mut s = start_min.max(min_allowed);
        let e = end_min_excl;
        if s >= e {
            return;
        }
        while s < e {
            let chunk_end = (s + GAP_HEAL_SLICE_MINS).min(e);
            let overlaps_identical = self
                .pending_gap_slices
                .iter()
                .any(|&(ps, pe)| ps <= s && pe >= chunk_end);
            if !overlaps_identical && self.pending_gap_slices.len() < 128 {
                self.pending_gap_slices.push((s, chunk_end));
            }
            s = chunk_end;
        }
    }

    /// Scans `[min_allowed .. cur_min)` for unexpected zero-minute drop holes surrounded by active traffic
    /// (for example caused by multi-minute container restarts on high-RPM New-API sites) and queues whole-minute
    /// heal slices including 1 boundary minute on each side so partial edge minutes are also restored cleanly.
    fn detect_and_queue_historical_gaps(&mut self, min_allowed: i64, cur_min: i64) {
        if self.group_minutes.is_empty() || cur_min <= min_allowed + 2 {
            return;
        }
        let mut m = min_allowed;
        while m < cur_min {
            if self.minute_total(m) == 0 {
                let run_start = m;
                while m < cur_min && self.minute_total(m) == 0 {
                    m += 1;
                }
                let run_end_excl = m;
                let run_len = run_end_excl - run_start;
                if (1..=180).contains(&run_len) {
                    let prev_tot = if run_start > min_allowed {
                        self.minute_total(run_start - 1)
                    } else {
                        0
                    };
                    let next_tot = if run_end_excl < cur_min {
                        self.minute_total(run_end_excl)
                    } else {
                        0
                    };
                    if prev_tot >= 3 && next_tot >= 3 {
                        let heal_start = (run_start - 1).max(min_allowed);
                        let heal_end = (run_end_excl + 1).min(cur_min);
                        self.enqueue_gap_minute_range(heal_start, heal_end, min_allowed);
                    }
                }
            } else {
                m += 1;
            }
        }
    }

    fn prune(&mut self, min_allowed: i64) {
        self.group_minutes.retain(|k, _| *k >= min_allowed);
        self.model_minutes.retain(|k, _| *k >= min_allowed);
        self.task_group_minutes.retain(|k, _| *k >= min_allowed);
        self.task_model_minutes.retain(|k, _| *k >= min_allowed);
        self.pending_gap_slices.retain(|&(_, e)| e > min_allowed);
    }
}

pub struct NewApiLogPoller {
    sites: Mutex<HashMap<String, SiteLogAccumulator>>,
    pending_ops_faults: Mutex<Vec<NewApiDetectedOpsFault>>,
    pending_recent_errors: Mutex<Vec<NewApiRecentError>>,
}

impl Default for NewApiLogPoller {
    fn default() -> Self {
        Self::new()
    }
}

impl NewApiLogPoller {
    pub fn new() -> Self {
        Self {
            sites: Mutex::new(HashMap::new()),
            pending_ops_faults: Mutex::new(Vec::new()),
            pending_recent_errors: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn reset_site(&self, site_id: &str) {
        self.sites.lock().remove(site_id);
    }

    pub(crate) fn drain_detected_ops_faults(&self) -> Vec<NewApiDetectedOpsFault> {
        let mut g = self.pending_ops_faults.lock();
        std::mem::take(&mut *g)
    }

    pub(crate) fn drain_recent_errors(&self) -> Vec<NewApiRecentError> {
        let mut g = self.pending_recent_errors.lock();
        std::mem::take(&mut *g)
    }

    pub(crate) fn any_backfill_pending(&self, active_sites: &[MonitorSiteEntry]) -> bool {
        let cur_min = now_unix_ms().div_euclid(60_000);
        let guard = self.sites.lock();
        for s in active_sites {
            if !s.enabled || s.origin.trim().is_empty() || s.access_token.trim().is_empty() {
                continue;
            }
            match guard.get(&s.id) {
                Some(acc) => {
                    if !acc.backfill_done
                        || acc.pending_gap_slices.iter().any(|&(gs, _)| gs < cur_min)
                    {
                        return true;
                    }
                }
                None => return true,
            }
        }
        false
    }

    /// Polls unmodified upstream `QuantumNous/new-api` (`GET /api/log/`, `GET /api/task/`, `GET /api/group/`)
    /// or `Wei-Shaw/sub2api` (`GET /api/v1/admin/usage`, `GET /api/v1/admin/ops/errors`, `GET /api/v1/admin/groups/all`, `GET /api/v1/admin/ops/concurrency`).
    pub(crate) async fn poll_site(
        &self,
        http: &Client,
        site_cfg: &MonitorSiteEntry,
        full_history: bool,
        gateway_inflight_total: u64,
        gateway_peak_total: u64,
    ) -> Result<NativeSiteState, String> {
        if site_cfg.is_sub2api() {
            return self
                .poll_sub2api_site(http, site_cfg, full_history, gateway_inflight_total, gateway_peak_total)
                .await;
        }
        let site_key = site_cfg.id.as_str();
        let origin = site_cfg.origin.trim().trim_end_matches('/');
        let token = site_cfg.access_token.trim();
        if origin.is_empty() {
            return Err("未配置 New-API 服务地址".into());
        }
        if token.is_empty() {
            return Err("未配置系统访问令牌".into());
        }
        let uid = if site_cfg.user_id.trim().is_empty() {
            "1"
        } else {
            site_cfg.user_id.trim()
        };

        let now_ms = now_unix_ms();
        let now_sec = now_ms.div_euclid(1000);
        let cur_min = now_ms.div_euclid(60_000);
        let min_allowed = cur_min - (MINUTE_RING_SIZE as i64) + 1;
        let min_ts_24h = now_sec - 86_400;

        let (
            is_init,
            tail_start_ts,
            need_group_sync,
            backfill_end_ts,
            backfill_done,
            export_unsupported,
            mut pending_gaps,
            task_api_unsupported,
            need_task_sync,
            task_backfill_done,
            task_backfill_end_ts,
            task_backfill_page,
        ) = {
            let mut guard = self.sites.lock();
            if let Some(acc) = guard.get_mut(site_key) {
                if acc.cooldown_until_sec > now_sec {
                    if acc.initialized || !acc.group_minutes.is_empty() || !acc.task_group_minutes.is_empty() {
                        return Ok(build_native_site_state_from_acc(
                            acc,
                            site_cfg,
                            now_ms,
                            cur_min,
                            gateway_inflight_total,
                            gateway_peak_total,
                        ));
                    }
                    return Err("New-API 接口限流冷却中，稍后自动恢复拉取".into());
                }
                if !acc.full_export_synced && !acc.export_unsupported {
                    // One-time upgrade sweep: backfill every whole minute [cur_min - 1439 .. cur_min) via lossless NDJSON stream
                    acc.full_export_synced = true;
                    acc.backfill_end_ts = cur_min * 60;
                    acc.backfill_done = false;
                }
                if acc.initialized && acc.backfill_done && !acc.gap_healed_v2 && !acc.export_unsupported {
                    acc.gap_healed_v2 = true;
                    acc.detect_and_queue_historical_gaps(min_allowed, cur_min);
                }
                (
                    acc.initialized,
                    if acc.initialized {
                        (acc.last_query_ts - 15).max(min_ts_24h)
                    } else {
                        (now_sec - 300).max(min_ts_24h)
                    },
                    now_sec - acc.last_group_sync_sec >= GROUP_SYNC_INTERVAL_SEC,
                    acc.backfill_end_ts,
                    acc.backfill_done,
                    acc.export_unsupported,
                    acc.pending_gap_slices.clone(),
                    acc.task_api_unsupported,
                    !acc.task_api_unsupported
                        && (acc.task_last_sync_sec == 0 || now_sec - acc.task_last_sync_sec >= TASK_SYNC_INTERVAL_SEC),
                    acc.task_backfill_done,
                    acc.task_backfill_end_ts,
                    acc.task_backfill_page,
                )
            } else {
                (
                    false,
                    (now_sec - 300).max(min_ts_24h),
                    true,
                    0,
                    false,
                    false,
                    Vec::new(),
                    false,
                    true,
                    false,
                    0,
                    1,
                )
            }
        };

        // 1. Optional periodic group catalog discovery via standard `GET /api/group/` (with public `/api/user/groups` fallback only if `/api/group/` is forbidden)
        let mut discovered_api_groups: Vec<String> = Vec::new();
        let mut group_rate_limited = false;
        if need_group_sync {
            let mut group_endpoint_ok = false;
            let grp_url = format!("{}/api/group/", origin);
            if let Ok(resp) = http
                .get(&grp_url)
                .timeout(Duration::from_millis(3500))
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {}", token))
                .header("New-Api-User", uid)
                .send()
                .await
            {
                if resp.status().as_u16() == 429 {
                    group_rate_limited = true;
                } else if resp.status().is_success() {
                    group_endpoint_ok = true;
                    if let Ok(payload) = resp.json::<Value>().await {
                        if let Some(arr) = payload.get("data").and_then(|v| v.as_array()) {
                            for g in arr {
                                if let Some(gs) = g.as_str().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                                    discovered_api_groups.push(gs.to_string());
                                }
                            }
                        }
                    }
                }
            }
            if !group_endpoint_ok && !group_rate_limited {
                let pub_grp_url = format!("{}/api/user/groups", origin);
                if let Ok(resp) = http
                    .get(&pub_grp_url)
                    .timeout(Duration::from_millis(3000))
                    .header("Accept", "application/json")
                    .header("Authorization", format!("Bearer {}", token))
                    .header("New-Api-User", uid)
                    .send()
                    .await
                {
                    if resp.status().as_u16() == 429 {
                        group_rate_limited = true;
                    } else if resp.status().is_success() {
                        if let Ok(payload) = resp.json::<Value>().await {
                            if let Some(obj) = payload.get("data").and_then(|v| v.as_object()) {
                                for gk in obj.keys() {
                                    let clean = gk.trim();
                                    if !clean.is_empty() {
                                        discovered_api_groups.push(clean.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if group_rate_limited {
                let mut guard = self.sites.lock();
                let acc = guard.entry(site_key.to_string()).or_default();
                acc.cooldown_until_sec = now_sec + RATE_LIMIT_COOLDOWN_SEC;
                if acc.initialized || !acc.group_minutes.is_empty() {
                    acc.prune(min_allowed);
                    return Ok(build_native_site_state_from_acc(
                        acc,
                        site_cfg,
                        now_ms,
                        cur_min,
                        gateway_inflight_total,
                        gateway_peak_total,
                    ));
                }
                return Err("New-API 接口触发限流保护 (HTTP 429)，正在自动退避重试".into());
            }
        }

        // 2. Live incremental log fetch (`start_timestamp = tail_start_ts`, bounded SQL window, up to 12 pages = 1,200 logs/tick + automatic lossless gap catch-up)
        let max_tail_pages = 12usize;
        let mut fetched_any_ok = false;
        let mut hit_rate_limit = false;
        let mut last_err_msg = String::new();
        let mut tail_items: Vec<Value> = Vec::new();
        let mut tail_reached_end = false;
        let mut tail_oldest_ts = now_sec;

        for page in 1..=max_tail_pages {
            let url = format!(
                "{}/api/log/?p={}&page_size=100&start_timestamp={}",
                origin, page, tail_start_ts
            );
            let resp = match http
                .get(&url)
                .timeout(Duration::from_millis(if is_init { 4500 } else { 8000 }))
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {}", token))
                .header("New-Api-User", uid)
                .send()
                .await
            {
                Ok(r) => r,
                Err(_) => {
                    last_err_msg = "连接 New-API 服务超时或不可达".into();
                    break;
                }
            };
            let sc = resp.status();
            if !sc.is_success() {
                if sc.as_u16() == 429 {
                    hit_rate_limit = true;
                    last_err_msg = "New-API 接口触发限流保护 (HTTP 429)，正在自动退避重试".into();
                } else if sc.as_u16() == 401 {
                    last_err_msg = "系统访问令牌无效或已过期 (HTTP 401)".into();
                } else if sc.as_u16() == 403 {
                    last_err_msg = "访问令牌权限不足，请确认管理员身份并开启 log:read 权限 (HTTP 403)".into();
                } else {
                    last_err_msg = format!("New-API 日志接口返回 HTTP {}", sc.as_u16());
                }
                break;
            }
            let Ok(payload) = resp.json::<Value>().await else {
                last_err_msg = "解析 New-API 日志响应 JSON 失败".into();
                break;
            };
            if payload.get("success").and_then(|v| v.as_bool()) == Some(false) {
                let msg = payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("日志接口鉴权或查询失败");
                last_err_msg = format!("New-API 拒绝请求: {}", msg);
                break;
            }
            fetched_any_ok = true;

            let items_opt = payload
                .pointer("/data/items")
                .and_then(|v| v.as_array())
                .or_else(|| payload.get("data").and_then(|v| v.as_array()));
            let Some(items) = items_opt else {
                tail_reached_end = true;
                break;
            };
            if items.is_empty() {
                tail_reached_end = true;
                break;
            }
            let count = items.len();
            let mut oldest_id_on_page = 0i64;
            for it in items {
                let ts = it.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
                if ts > 0 && ts < tail_oldest_ts {
                    tail_oldest_ts = ts;
                }
                oldest_id_on_page = it.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            }
            tail_items.extend(items.iter().cloned());
            if count < 100 {
                tail_reached_end = true;
                break;
            }
            if is_init && oldest_id_on_page > 0 {
                let already_seen = self
                    .sites
                    .lock()
                    .get(site_key)
                    .map_or(false, |acc| acc.seen_set.contains(&oldest_id_on_page));
                if already_seen {
                    tail_reached_end = true;
                    break;
                }
            }
        }

        if !fetched_any_ok {
            if hit_rate_limit {
                let mut guard = self.sites.lock();
                let acc = guard.entry(site_key.to_string()).or_default();
                acc.cooldown_until_sec = now_sec + RATE_LIMIT_COOLDOWN_SEC;
                if acc.initialized || !acc.group_minutes.is_empty() {
                    acc.prune(min_allowed);
                    return Ok(build_native_site_state_from_acc(
                        acc,
                        site_cfg,
                        now_ms,
                        cur_min,
                        gateway_inflight_total,
                        gateway_peak_total,
                    ));
                }
            }
            return Err(if last_err_msg.is_empty() {
                "拉取 New-API 日志失败".into()
            } else {
                last_err_msg
            });
        }

        // If incremental tail pagination exhausted `max_tail_pages` before reaching `tail_start_ts` or `seen_set`
        // (e.g. > 1,200 logs occurred during a container restart or traffic spike), queue the skipped whole-minute
        // range `[tail_start_min ..= tail_oldest_min]` so zero logs are ever dropped!
        if is_init && !tail_reached_end && tail_oldest_ts >= tail_start_ts {
            let mut gap_s = tail_start_ts.div_euclid(60).max(min_allowed);
            let gap_e = tail_oldest_ts.div_euclid(60) + 1;
            while gap_s < gap_e {
                let chunk_end = (gap_s + GAP_HEAL_SLICE_MINS).min(gap_e);
                if !pending_gaps.iter().any(|&(ps, pe)| ps <= gap_s && pe >= chunk_end) && pending_gaps.len() < 128 {
                    pending_gaps.push((gap_s, chunk_end));
                }
                gap_s = chunk_end;
            }
        }

        // 3. Fast 24h backfill & pending gap self-healing:
        //    Primary path: standard upstream `GET /api/log/export` NDJSON stream (30-min whole-minute slices, 3 slices/tick -> full 24h in ~48s!)
        //    Fallback path: paginated `GET /api/log/?p=...&page_size=100` for older forks without `/api/log/export`.
        let mut next_bf_end = if !is_init {
            if !export_unsupported {
                cur_min * 60
            } else if tail_reached_end {
                tail_start_ts
            } else {
                tail_oldest_ts.min(now_sec)
            }
        } else {
            backfill_end_ts
        };
        let mut next_bf_done = if !is_init {
            next_bf_end <= min_ts_24h
        } else {
            backfill_done || next_bf_end <= min_ts_24h
        };
        let mut next_export_unsupported = export_unsupported;
        let mut export_slices: Vec<(i64, i64, Vec<CompactLogEntry>)> = Vec::new();
        let mut bf_items: Vec<Value> = Vec::new();
        let mut bf_rate_limited = hit_rate_limit;

        if !bf_rate_limited && !next_bf_done && next_bf_end > min_ts_24h && !next_export_unsupported {
            let slices_budget = if full_history { 4usize } else { 3usize };
            for _ in 0..slices_budget {
                if next_bf_done || next_bf_end <= min_ts_24h {
                    break;
                }
                let end_min_excl = next_bf_end.div_euclid(60).min(cur_min);
                if end_min_excl <= min_allowed {
                    next_bf_done = true;
                    break;
                }
                let start_min = (end_min_excl - EXPORT_BACKFILL_MINS).max(min_allowed);
                match fetch_export_minute_slice(http, origin, token, uid, start_min, end_min_excl).await {
                    ExportSliceOutcome::Complete(entries) => {
                        export_slices.push((start_min, end_min_excl, entries));
                        next_bf_end = start_min * 60;
                        if start_min <= min_allowed || next_bf_end <= min_ts_24h {
                            next_bf_done = true;
                            break;
                        }
                    }
                    ExportSliceOutcome::Unsupported => {
                        next_export_unsupported = true;
                        if !is_init {
                            next_bf_end = if tail_reached_end {
                                tail_start_ts
                            } else {
                                tail_oldest_ts.min(now_sec)
                            };
                            next_bf_done = next_bf_end <= min_ts_24h;
                        }
                        break;
                    }
                    ExportSliceOutcome::RateLimited => {
                        bf_rate_limited = true;
                        break;
                    }
                    ExportSliceOutcome::TempError => {
                        break;
                    }
                }
            }
        }

        if !bf_rate_limited && !next_bf_done && next_bf_end > min_ts_24h && next_export_unsupported {
            let mut pages_budget = if full_history { 4usize } else { 2usize };
            while pages_budget > 0 && !next_bf_done && next_bf_end > min_ts_24h {
                let win_end = next_bf_end;
                let win_start = (win_end - BACKFILL_WINDOW_SEC).max(min_ts_24h);
                let mut page = 1usize;
                let mut window_completed = false;
                let mut win_oldest_ts = win_end;

                while pages_budget > 0 {
                    pages_budget -= 1;
                    let url = format!(
                        "{}/api/log/?p={}&page_size=100&start_timestamp={}&end_timestamp={}",
                        origin, page, win_start, win_end
                    );
                    let Ok(resp) = http
                        .get(&url)
                        .timeout(Duration::from_millis(5000))
                        .header("Accept", "application/json")
                        .header("Authorization", format!("Bearer {}", token))
                        .header("New-Api-User", uid)
                        .send()
                        .await
                    else {
                        pages_budget = 0;
                        break;
                    };
                    if !resp.status().is_success() {
                        if resp.status().as_u16() == 429 {
                            bf_rate_limited = true;
                        }
                        pages_budget = 0;
                        break;
                    }
                    let Ok(payload) = resp.json::<Value>().await else {
                        pages_budget = 0;
                        break;
                    };
                    let items_opt = payload
                        .pointer("/data/items")
                        .and_then(|v| v.as_array())
                        .or_else(|| payload.get("data").and_then(|v| v.as_array()));
                    let Some(items) = items_opt else {
                        window_completed = true;
                        break;
                    };
                    if items.is_empty() {
                        window_completed = true;
                        break;
                    }
                    for it in items {
                        let ts = it.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
                        if ts > 0 && ts < win_oldest_ts {
                            win_oldest_ts = ts;
                        }
                    }
                    let cnt = items.len();
                    bf_items.extend(items.iter().cloned());
                    if cnt < 100 {
                        window_completed = true;
                        break;
                    }
                    page += 1;
                }

                if window_completed {
                    next_bf_end = win_start;
                    if next_bf_end <= min_ts_24h {
                        next_bf_done = true;
                    }
                } else {
                    next_bf_end = if win_oldest_ts < win_end {
                        win_oldest_ts
                    } else {
                        win_end - 1
                    };
                    if next_bf_end <= min_ts_24h {
                        next_bf_done = true;
                    }
                    break;
                }
            }
        }

        // 3b. Drain any queued gap-heal whole-minute slices (`s_min < cur_min`) via `/api/log/export` (or bounded pagination fallback)
        let mut remaining_gaps: Vec<(i64, i64)> = Vec::new();
        let mut gap_slices_budget = 3usize;
        for (gs_raw, ge_raw) in pending_gaps {
            let gs = gs_raw.max(min_allowed);
            if ge_raw <= gs {
                continue;
            }
            if gs >= cur_min {
                // Current minute is still in flight; keep queued until `cur_min` advances
                remaining_gaps.push((gs, ge_raw));
                continue;
            }
            let ready_end = ge_raw.min(cur_min);
            if ge_raw > cur_min {
                remaining_gaps.push((cur_min, ge_raw));
            }
            if bf_rate_limited || gap_slices_budget == 0 {
                remaining_gaps.push((gs, ready_end));
                continue;
            }
            if !next_export_unsupported {
                gap_slices_budget -= 1;
                match fetch_export_minute_slice(http, origin, token, uid, gs, ready_end).await {
                    ExportSliceOutcome::Complete(entries) => {
                        export_slices.push((gs, ready_end, entries));
                    }
                    ExportSliceOutcome::Unsupported => {
                        next_export_unsupported = true;
                        remaining_gaps.push((gs, ready_end));
                    }
                    ExportSliceOutcome::RateLimited => {
                        bf_rate_limited = true;
                        remaining_gaps.push((gs, ready_end));
                    }
                    ExportSliceOutcome::TempError => {
                        remaining_gaps.push((gs, ready_end));
                    }
                }
            } else {
                // Older fork without `/api/log/export`: fetch bounded `[gs*60 .. ready_end*60)` pages
                gap_slices_budget -= 1;
                let win_s = gs * 60;
                let win_e = ready_end * 60 - 1;
                let mut page = 1usize;
                let mut completed_gap_pages = false;
                let mut oldest_ts_seen = win_e;
                for _ in 0..8 {
                    let url = format!(
                        "{}/api/log/?p={}&page_size=100&start_timestamp={}&end_timestamp={}",
                        origin, page, win_s, win_e
                    );
                    let Ok(resp) = http
                        .get(&url)
                        .timeout(Duration::from_millis(5000))
                        .header("Accept", "application/json")
                        .header("Authorization", format!("Bearer {}", token))
                        .header("New-Api-User", uid)
                        .send()
                        .await
                    else {
                        break;
                    };
                    if !resp.status().is_success() {
                        if resp.status().as_u16() == 429 {
                            bf_rate_limited = true;
                        }
                        break;
                    }
                    let Ok(payload) = resp.json::<Value>().await else {
                        break;
                    };
                    let items_opt = payload
                        .pointer("/data/items")
                        .and_then(|v| v.as_array())
                        .or_else(|| payload.get("data").and_then(|v| v.as_array()));
                    let Some(items) = items_opt else {
                        completed_gap_pages = true;
                        break;
                    };
                    if items.is_empty() {
                        completed_gap_pages = true;
                        break;
                    }
                    for it in items {
                        let ts = it.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
                        if ts > 0 && ts < oldest_ts_seen {
                            oldest_ts_seen = ts;
                        }
                    }
                    let cnt = items.len();
                    bf_items.extend(items.iter().cloned());
                    if cnt < 100 {
                        completed_gap_pages = true;
                        break;
                    }
                    page += 1;
                }
                if !completed_gap_pages {
                    let next_end_min = (oldest_ts_seen.div_euclid(60) + 1).min(ready_end);
                    if next_end_min > gs {
                        remaining_gaps.push((gs, next_end_min));
                    }
                }
            }
        }

        // 4. Async Video & Image Task Polling (`GET /api/task`) — covers Sora, Veo, Kling, Seedance, Doubao, and Async Image tasks
        let mut task_tail_items: Vec<Value> = Vec::new();
        let mut task_bf_items: Vec<Value> = Vec::new();
        let mut live_task_active: Option<HashMap<String, u64>> = None;
        let mut next_task_api_unsupported = task_api_unsupported;
        let mut next_task_synced = false;
        let mut next_task_bf_done = task_backfill_done;
        let mut next_task_bf_end = if task_backfill_end_ts > 0 {
            task_backfill_end_ts
        } else {
            (now_sec - TASK_LOOKBACK_SEC).max(min_ts_24h)
        };
        let mut next_task_bf_page = task_backfill_page.max(1);

        if need_task_sync && !hit_rate_limit && !bf_rate_limited {
            let task_start_ts = (now_sec - TASK_LOOKBACK_SEC).max(min_ts_24h);
            let mut active_by_grp: HashMap<String, u64> = HashMap::new();
            let mut fetched_task_ok = false;
            for page in 1..=4usize {
                let url = format!(
                    "{}/api/task?p={}&page_size=100&start_timestamp={}",
                    origin, page, task_start_ts
                );
                let Ok(resp) = http
                    .get(&url)
                    .timeout(Duration::from_millis(5000))
                    .header("Accept", "application/json")
                    .header("Authorization", format!("Bearer {}", token))
                    .header("New-Api-User", uid)
                    .send()
                    .await
                else {
                    break;
                };
                let sc = resp.status().as_u16();
                if sc == 404 || sc == 405 {
                    next_task_api_unsupported = true;
                    break;
                }
                if sc == 429 {
                    bf_rate_limited = true;
                    break;
                }
                if !(200..300).contains(&sc) {
                    break;
                }
                let Ok(payload) = resp.json::<Value>().await else {
                    break;
                };
                if payload.get("success").and_then(|v| v.as_bool()) == Some(false) {
                    break;
                }
                fetched_task_ok = true;
                let items_opt = payload
                    .pointer("/data/items")
                    .and_then(|v| v.as_array())
                    .or_else(|| payload.get("data").and_then(|v| v.as_array()));
                let Some(items) = items_opt else {
                    break;
                };
                let cnt = items.len();
                for it in items {
                    let st = it
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_ascii_uppercase();
                    if matches!(st.as_str(), "IN_PROGRESS" | "QUEUED" | "SUBMITTED" | "NOT_START") {
                        let cts = it.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
                        if cts == 0 || cts >= now_sec - 1_800 {
                            let g = it
                                .get("group")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("default")
                                .to_string();
                            *active_by_grp.entry(g).or_insert(0) += 1;
                        }
                    } else if st == "SUCCESS" || st == "FAILURE" {
                        task_tail_items.push(it.clone());
                    }
                }
                if cnt < 100 {
                    break;
                }
            }
            if fetched_task_ok {
                next_task_synced = true;
                live_task_active = Some(active_by_grp);
            }

            // Gentle 24h historical task backfill (1 two-hour slice per tick, resumable 3-page budget)
            if fetched_task_ok && !next_task_api_unsupported && !bf_rate_limited && !next_task_bf_done {
                if next_task_bf_end <= min_ts_24h {
                    next_task_bf_done = true;
                } else {
                    let slice_end = next_task_bf_end;
                    let slice_start = (slice_end - TASK_BACKFILL_STEP_SEC).max(min_ts_24h);
                    let start_page = next_task_bf_page.max(1);
                    let mut reached_slice_end = false;
                    let mut resume_page = start_page;
                    for offset in 0..3usize {
                        let page = start_page + offset;
                        let url = format!(
                            "{}/api/task?p={}&page_size=100&start_timestamp={}&end_timestamp={}",
                            origin, page, slice_start, slice_end
                        );
                        let Ok(resp) = http
                            .get(&url)
                            .timeout(Duration::from_millis(5000))
                            .header("Accept", "application/json")
                            .header("Authorization", format!("Bearer {}", token))
                            .header("New-Api-User", uid)
                            .send()
                            .await
                        else {
                            break;
                        };
                        let sc = resp.status().as_u16();
                        if sc == 429 {
                            bf_rate_limited = true;
                            break;
                        }
                        if !(200..300).contains(&sc) {
                            break;
                        }
                        let Ok(payload) = resp.json::<Value>().await else {
                            break;
                        };
                        let items_opt = payload
                            .pointer("/data/items")
                            .and_then(|v| v.as_array())
                            .or_else(|| payload.get("data").and_then(|v| v.as_array()));
                        let Some(items) = items_opt else {
                            reached_slice_end = true;
                            break;
                        };
                        let cnt = items.len();
                        for it in items {
                            let st = it
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .trim()
                                .to_ascii_uppercase();
                            if st == "SUCCESS" || st == "FAILURE" {
                                task_bf_items.push(it.clone());
                            }
                        }
                        if cnt < 100 {
                            reached_slice_end = true;
                            break;
                        }
                        resume_page = page + 1;
                    }
                    let (upd_end, upd_page, upd_done) = advance_task_backfill_cursor(
                        slice_end,
                        slice_start,
                        min_ts_24h,
                        resume_page,
                        reached_slice_end,
                    );
                    next_task_bf_end = upd_end;
                    next_task_bf_page = upd_page;
                    if upd_done {
                        next_task_bf_done = true;
                    }
                }
            }
        }

        let mut guard = self.sites.lock();
        let acc = guard.entry(site_key.to_string()).or_default();
        acc.initialized = true;
        acc.full_export_synced = !next_export_unsupported;
        acc.export_unsupported = next_export_unsupported;
        acc.pending_gap_slices = remaining_gaps;
        acc.task_api_unsupported = next_task_api_unsupported;
        if next_task_synced {
            acc.task_last_sync_sec = now_sec;
        }
        acc.task_backfill_done = next_task_bf_done;
        acc.task_backfill_end_ts = next_task_bf_end;
        acc.task_backfill_page = next_task_bf_page;
        if let Some(active_map) = live_task_active {
            acc.live_task_active_by_group = active_map;
        }
        if bf_rate_limited {
            acc.cooldown_until_sec = now_sec + RATE_LIMIT_COOLDOWN_SEC;
        }
        if acc.last_query_ts == 0 {
            acc.last_query_ts = now_sec;
        }
        if need_group_sync {
            acc.last_group_sync_sec = now_sec;
            for g in discovered_api_groups {
                let is_media = classify_media_log_family(&g, "").is_some();
                acc.api_known_groups.insert(g.clone());
                acc.group_has_media.entry(g).or_insert(is_media);
            }
        }
        acc.backfill_end_ts = next_bf_end;
        acc.backfill_done = next_bf_done;

        let mut fresh_faults = Vec::new();
        let mut fresh_recent_errs = Vec::new();
        for item in tail_items.iter().rev() {
            let (f_opt, e_opt) = acc.ingest_log_item(site_key, item, min_allowed, true, now_sec);
            if let Some(f) = f_opt {
                fresh_faults.push(f);
            }
            if let Some(e) = e_opt {
                fresh_recent_errs.push(e);
            }
        }
        for item in bf_items.iter().rev() {
            let _ = acc.ingest_log_item(site_key, item, min_allowed, false, now_sec);
        }
        for item in task_tail_items.iter().rev() {
            let (f_opt, e_opt) = acc.ingest_task_item(site_key, item, min_allowed, true, now_sec);
            if let Some(f) = f_opt {
                fresh_faults.push(f);
            }
            if let Some(e) = e_opt {
                fresh_recent_errs.push(e);
            }
        }
        for item in task_bf_items.iter().rev() {
            let _ = acc.ingest_task_item(site_key, item, min_allowed, false, now_sec);
        }
        if !fresh_faults.is_empty() {
            let mut fg = self.pending_ops_faults.lock();
            for f in fresh_faults {
                if fg.len() < 64 {
                    fg.push(f);
                }
            }
        }
        if !fresh_recent_errs.is_empty() {
            let mut eg = self.pending_recent_errors.lock();
            for e in fresh_recent_errs {
                if eg.len() >= 256 {
                    eg.remove(0);
                }
                eg.push(e);
            }
        }
        // Apply authoritative whole-minute export slices AFTER incremental items so partial boundary minutes
        // are cleanly replaced with exact ground-truth counts and all exported IDs are registered in `seen_set`.
        for (s_min, e_min, entries) in export_slices {
            acc.replace_minute_slice(s_min, e_min, entries);
        }
        acc.prune(min_allowed);

        Ok(build_native_site_state_from_acc(
            acc,
            site_cfg,
            now_ms,
            cur_min,
            gateway_inflight_total,
            gateway_peak_total,
        ))
    }

    async fn poll_sub2api_site(
        &self,
        http: &Client,
        site_cfg: &MonitorSiteEntry,
        full_history: bool,
        gateway_inflight_total: u64,
        gateway_peak_total: u64,
    ) -> Result<NativeSiteState, String> {
        let site_key = site_cfg.id.as_str();
        let origin = site_cfg.origin.trim().trim_end_matches('/');
        let token = site_cfg.access_token.trim();
        if origin.is_empty() {
            return Err("未配置 Sub2API 服务地址".into());
        }
        if token.is_empty() {
            return Err("未配置 Sub2API 管理员密钥 (x-api-key)".into());
        }

        let now_ms = now_unix_ms();
        let now_sec = now_ms.div_euclid(1000);
        let cur_min = now_ms.div_euclid(60_000);
        let min_allowed = cur_min - (MINUTE_RING_SIZE as i64) + 1;
        let min_ts_24h = now_sec - 86_400;

        let (
            is_init,
            tail_cutoff_ts,
            need_group_sync,
            backfill_done,
            backfill_page,
            err_backfill_done,
            known_group_map,
        ) = {
            let mut guard = self.sites.lock();
            if let Some(acc) = guard.get_mut(site_key) {
                if acc.cooldown_until_sec > now_sec {
                    if acc.initialized || !acc.group_minutes.is_empty() || !acc.task_group_minutes.is_empty() {
                        return Ok(build_native_site_state_from_acc(
                            acc,
                            site_cfg,
                            now_ms,
                            cur_min,
                            gateway_inflight_total,
                            gateway_peak_total,
                        ));
                    }
                    return Err("Sub2API 接口限流冷却中，稍后自动恢复拉取".into());
                }
                (
                    acc.initialized,
                    if acc.initialized && acc.last_query_ts > 0 {
                        (acc.last_query_ts - 30).max(min_ts_24h)
                    } else {
                        min_ts_24h
                    },
                    now_sec - acc.last_group_sync_sec >= GROUP_SYNC_INTERVAL_SEC,
                    acc.backfill_done,
                    acc.sub2api_backfill_page,
                    acc.task_backfill_done,
                    acc.sub2api_group_map.clone(),
                )
            } else {
                (false, min_ts_24h, true, false, 0usize, false, BTreeMap::new())
            }
        };

        let mut discovered_groups_map: BTreeMap<i64, String> = known_group_map;
        let mut discovered_group_names: Vec<String> = Vec::new();

        // 1. Periodic group discovery via `GET /api/v1/admin/groups/all?include_inactive=true` (fallback `/api/v1/admin/groups`)
        if need_group_sync {
            let mut grp_ok = false;
            let mut grp_rate_limited = false;
            for grp_path in [
                "/api/v1/admin/groups/all?include_inactive=true",
                "/api/v1/admin/groups?page=1&page_size=100",
            ] {
                let grp_url = format!("{}{}", origin, grp_path);
                let req = apply_sub2api_admin_auth(
                    http.get(&grp_url)
                        .timeout(Duration::from_millis(3500))
                        .header("Accept", "application/json"),
                    token,
                );
                if let Ok(resp) = req.send().await {
                    if resp.status().as_u16() == 429 {
                        grp_rate_limited = true;
                        break;
                    }
                    if resp.status().is_success() {
                        if let Ok(payload) = resp.json::<Value>().await {
                            let arr_opt = payload
                                .get("data")
                                .and_then(|v| v.as_array())
                                .or_else(|| payload.pointer("/data/items").and_then(|v| v.as_array()));
                            if let Some(arr) = arr_opt {
                                grp_ok = true;
                                for g in arr {
                                    if let Some(gname) = g.get("name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                                        discovered_group_names.push(gname.to_string());
                                        if let Some(gid) = g.get("id").and_then(|v| v.as_i64()).filter(|&id| id > 0) {
                                            discovered_groups_map.insert(gid, gname.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if grp_ok {
                    break;
                }
            }
            if grp_rate_limited {
                let mut guard = self.sites.lock();
                let acc = guard.entry(site_key.to_string()).or_default();
                acc.cooldown_until_sec = now_sec + RATE_LIMIT_COOLDOWN_SEC;
                if acc.initialized || !acc.group_minutes.is_empty() || !acc.task_group_minutes.is_empty() {
                    acc.prune(min_allowed);
                    return Ok(build_native_site_state_from_acc(
                        acc,
                        site_cfg,
                        now_ms,
                        cur_min,
                        gateway_inflight_total,
                        gateway_peak_total,
                    ));
                }
                return Err("Sub2API 接口触发限流保护 (HTTP 429)，正在自动退避重试".into());
            }
        }

        // 2. Best-effort real-time per-group concurrency via `GET /api/v1/admin/ops/concurrency`
        let mut live_group_concurrency: Option<HashMap<String, u64>> = None;
        {
            let conc_url = format!("{}/api/v1/admin/ops/concurrency", origin);
            let req = apply_sub2api_admin_auth(
                http.get(&conc_url)
                    .timeout(Duration::from_millis(3000))
                    .header("Accept", "application/json"),
                token,
            );
            if let Ok(resp) = req.send().await {
                if resp.status().is_success() {
                    if let Ok(payload) = resp.json::<Value>().await {
                        if payload.pointer("/data/enabled").and_then(|v| v.as_bool()) == Some(true) {
                            let mut cmap: HashMap<String, u64> = HashMap::new();
                            if let Some(gobj) = payload.pointer("/data/group").and_then(|v| v.as_object()) {
                                for (gid_key, info) in gobj {
                                    let in_use = info
                                        .get("current_in_use")
                                        .and_then(|v| v.as_i64())
                                        .unwrap_or(0)
                                        .max(0) as u64;
                                    let gname = info
                                        .get("group_name")
                                        .and_then(|v| v.as_str())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .or_else(|| {
                                            info.get("group_id")
                                                .and_then(|v| v.as_i64())
                                                .or_else(|| gid_key.parse::<i64>().ok())
                                                .and_then(|gid| discovered_groups_map.get(&gid).cloned())
                                        });
                                    if let Some(gn) = gname {
                                        if in_use > 0 {
                                            *cmap.entry(gn).or_insert(0) += in_use;
                                        }
                                    }
                                }
                            }
                            live_group_concurrency = Some(cmap);
                        }
                    }
                }
            }
        }

        // 3. Usage logs via `GET /api/v1/admin/usage` (48h calendar buffer so timezone offsets never clip 24h)
        let start_date_str = chrono::DateTime::from_timestamp(now_sec - 172_800, 0)
            .map(|dt| dt.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "1970-01-01".to_string());

        let max_tail_pages = if is_init { 12usize } else { 15usize };
        let mut fetched_usage_ok = false;
        let mut hit_rate_limit = false;
        let mut last_err_msg = String::new();
        let mut usage_tail_items: Vec<Value> = Vec::new();
        let mut tail_reached_24h_boundary = false;

        for page in 1..=max_tail_pages {
            let url = format!(
                "{}/api/v1/admin/usage?page={}&page_size=100&sort_by=created_at&sort_order=desc&exact_total=false&start_date={}",
                origin, page, start_date_str
            );
            let req = apply_sub2api_admin_auth(
                http.get(&url)
                    .timeout(Duration::from_millis(if is_init { 5000 } else { 8000 }))
                    .header("Accept", "application/json"),
                token,
            );
            let resp = match req.send().await {
                Ok(r) => r,
                Err(_) => {
                    last_err_msg = "连接 Sub2API 服务超时或不可达".into();
                    break;
                }
            };
            let sc = resp.status();
            if !sc.is_success() {
                if sc.as_u16() == 429 {
                    hit_rate_limit = true;
                    last_err_msg = "Sub2API 接口触发限流保护 (HTTP 429)，正在自动退避重试".into();
                } else if sc.as_u16() == 401 {
                    last_err_msg = "Sub2API 管理员密钥无效或已过期 (HTTP 401)".into();
                } else if sc.as_u16() == 403 {
                    last_err_msg = "Sub2API 密钥权限不足，请使用全局管理员密钥或授予 usage.read 权限 (HTTP 403)".into();
                } else {
                    last_err_msg = format!("Sub2API 用量接口返回 HTTP {}", sc.as_u16());
                }
                break;
            }
            let Ok(payload) = resp.json::<Value>().await else {
                last_err_msg = "解析 Sub2API 用量响应 JSON 失败".into();
                break;
            };
            let env_code = payload.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
            if env_code != 0 {
                let msg = payload.get("message").and_then(|v| v.as_str()).unwrap_or("未知错误");
                last_err_msg = format!("Sub2API 用量接口异常 ({}): {}", env_code, msg);
                break;
            }
            let Some(items) = payload.pointer("/data/items").and_then(|v| v.as_array()) else {
                last_err_msg = "Sub2API 用量响应缺少 data.items 数组".into();
                break;
            };
            fetched_usage_ok = true;
            if items.is_empty() {
                tail_reached_24h_boundary = true;
                break;
            }
            let page_len = items.len();
            let mut oldest_ts_on_page = now_sec;
            let mut already_seen_cnt = 0usize;
            {
                let guard = self.sites.lock();
                let seen_opt = guard.get(site_key).map(|a| &a.seen_set);
                for it in items {
                    let ts = parse_sub2api_timestamp_sec(it.get("created_at"));
                    if ts > 0 && ts < oldest_ts_on_page {
                        oldest_ts_on_page = ts;
                    }
                    if let (Some(seen), Some(id)) = (seen_opt, it.get("id").and_then(|v| v.as_i64())) {
                        if id > 0 && seen.contains(&id) {
                            already_seen_cnt += 1;
                        }
                    }
                }
            }
            usage_tail_items.extend(items.iter().cloned());
            if page_len < 100 || oldest_ts_on_page < min_ts_24h {
                tail_reached_24h_boundary = true;
                break;
            }
            if is_init && (oldest_ts_on_page < tail_cutoff_ts || already_seen_cnt == page_len) {
                break;
            }
        }

        // Optional background 24h continuation backfill for high-RPM Sub2API sites (>1,500 rows/24h)
        let mut usage_backfill_items: Vec<Value> = Vec::new();
        let mut next_backfill_done = backfill_done;
        let mut next_backfill_page = backfill_page;
        if fetched_usage_ok && !hit_rate_limit {
            if !is_init {
                if tail_reached_24h_boundary {
                    next_backfill_done = true;
                    next_backfill_page = 0;
                } else {
                    next_backfill_done = false;
                    next_backfill_page = max_tail_pages + 1;
                }
            } else if !backfill_done && (full_history || next_backfill_page > 0) {
                let start_p = next_backfill_page.max(2);
                let end_p = (start_p + 11).min(200);
                let mut reached_end = false;
                let mut cur_p = start_p;
                while cur_p <= end_p {
                    let url = format!(
                        "{}/api/v1/admin/usage?page={}&page_size=100&sort_by=created_at&sort_order=desc&exact_total=false&start_date={}",
                        origin, cur_p, start_date_str
                    );
                    let req = apply_sub2api_admin_auth(
                        http.get(&url)
                            .timeout(Duration::from_millis(6000))
                            .header("Accept", "application/json"),
                        token,
                    );
                    let Ok(resp) = req.send().await else { break };
                    if resp.status().as_u16() == 429 {
                        hit_rate_limit = true;
                        break;
                    }
                    if !resp.status().is_success() {
                        break;
                    }
                    let Ok(payload) = resp.json::<Value>().await else { break };
                    let Some(items) = payload.pointer("/data/items").and_then(|v| v.as_array()) else {
                        break;
                    };
                    if items.is_empty() {
                        reached_end = true;
                        break;
                    }
                    let mut oldest_ts = now_sec;
                    for it in items {
                        let ts = parse_sub2api_timestamp_sec(it.get("created_at"));
                        if ts > 0 && ts < oldest_ts {
                            oldest_ts = ts;
                        }
                    }
                    usage_backfill_items.extend(items.iter().cloned());
                    cur_p += 1;
                    if items.len() < 100 || oldest_ts < min_ts_24h || cur_p > 200 {
                        reached_end = true;
                        break;
                    }
                }
                if reached_end {
                    next_backfill_done = true;
                    next_backfill_page = 0;
                } else {
                    next_backfill_page = cur_p;
                }
            }
        }

        if !fetched_usage_ok {
            let mut guard = self.sites.lock();
            if let Some(acc) = guard.get_mut(site_key) {
                if hit_rate_limit {
                    acc.cooldown_until_sec = now_sec + RATE_LIMIT_COOLDOWN_SEC;
                }
                if hit_rate_limit && (acc.initialized || !acc.group_minutes.is_empty() || !acc.task_group_minutes.is_empty()) {
                    acc.prune(min_allowed);
                    return Ok(build_native_site_state_from_acc(
                        acc,
                        site_cfg,
                        now_ms,
                        cur_min,
                        gateway_inflight_total,
                        gateway_peak_total,
                    ));
                }
            }
            return Err(if last_err_msg.is_empty() {
                "拉取 Sub2API 日志失败".into()
            } else {
                last_err_msg
            });
        }

        // 4. Best-effort error logs via `GET /api/v1/admin/ops/errors?view=all`
        let mut ops_error_items: Vec<Value> = Vec::new();
        let mut next_err_backfill_done = err_backfill_done;
        if !hit_rate_limit {
            let (time_range, max_err_pages) = if !err_backfill_done {
                ("24h", 10usize)
            } else {
                ("30m", 4usize)
            };
            let mut err_ok_any = false;
            for ep in 1..=max_err_pages {
                let err_url = format!(
                    "{}/api/v1/admin/ops/errors?view=all&time_range={}&page={}&page_size=200",
                    origin, time_range, ep
                );
                let req = apply_sub2api_admin_auth(
                    http.get(&err_url)
                        .timeout(Duration::from_millis(5000))
                        .header("Accept", "application/json"),
                    token,
                );
                let Ok(resp) = req.send().await else { break };
                if resp.status().as_u16() == 429 {
                    hit_rate_limit = true;
                    break;
                }
                if !resp.status().is_success() {
                    break;
                }
                let Ok(payload) = resp.json::<Value>().await else { break };
                if payload.get("code").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
                    break;
                }
                let Some(items) = payload.pointer("/data/items").and_then(|v| v.as_array()) else {
                    break;
                };
                err_ok_any = true;
                if items.is_empty() {
                    break;
                }
                let page_len = items.len();
                let mut oldest_ts = now_sec;
                let mut already_seen = 0usize;
                {
                    let guard = self.sites.lock();
                    let seen_opt = guard.get(site_key).map(|a| &a.seen_task_set);
                    for it in items {
                        let ts = parse_sub2api_timestamp_sec(it.get("created_at"));
                        if ts > 0 && ts < oldest_ts {
                            oldest_ts = ts;
                        }
                        if let (Some(seen), Some(id)) = (seen_opt, it.get("id").and_then(|v| v.as_i64())) {
                            if id > 0 && seen.contains(&id) {
                                already_seen += 1;
                            }
                        }
                    }
                }
                ops_error_items.extend(items.iter().cloned());
                if page_len < 200 || oldest_ts < min_ts_24h || (err_backfill_done && already_seen == page_len) {
                    break;
                }
            }
            if err_ok_any && !err_backfill_done {
                next_err_backfill_done = true;
            }
        }

        // 5. Commit all ingested Sub2API telemetry under mutex
        let mut newly_detected_faults: Vec<NewApiDetectedOpsFault> = Vec::new();
        let mut newly_recent_errs: Vec<NewApiRecentError> = Vec::new();
        let next_state = {
            let mut guard = self.sites.lock();
            let acc = guard.entry(site_key.to_string()).or_default();
            if hit_rate_limit {
                acc.cooldown_until_sec = now_sec + RATE_LIMIT_COOLDOWN_SEC;
            }
            if need_group_sync {
                acc.last_group_sync_sec = now_sec;
                for (gid, gname) in discovered_groups_map {
                    acc.sub2api_group_map.insert(gid, gname);
                }
                for gname in discovered_group_names {
                    acc.api_known_groups.insert(gname);
                }
            }
            if let Some(cmap) = live_group_concurrency {
                acc.live_task_active_by_group = cmap;
            }
            // Ingest oldest-first so `last_query_ts` advances monotonically
            for it in usage_tail_items.iter().rev() {
                acc.ingest_sub2api_usage_item(it, min_allowed, true);
            }
            for it in usage_backfill_items.iter().rev() {
                acc.ingest_sub2api_usage_item(it, min_allowed, false);
            }
            for it in ops_error_items.iter().rev() {
                let (_, fault_opt, err_opt) = acc.ingest_sub2api_error_item(site_key, it, min_allowed, true, now_sec);
                if let Some(f) = fault_opt {
                    newly_detected_faults.push(f);
                }
                if let Some(re) = err_opt {
                    newly_recent_errs.push(re);
                }
            }
            acc.initialized = true;
            acc.export_unsupported = true;
            acc.task_api_unsupported = true;
            acc.backfill_done = next_backfill_done;
            acc.sub2api_backfill_page = next_backfill_page;
            acc.task_backfill_done = next_err_backfill_done;
            if acc.last_query_ts == 0 {
                acc.last_query_ts = now_sec;
            }
            acc.prune(min_allowed);
            build_native_site_state_from_acc(
                acc,
                site_cfg,
                now_ms,
                cur_min,
                gateway_inflight_total,
                gateway_peak_total,
            )
        };

        if !newly_detected_faults.is_empty() {
            self.pending_ops_faults.lock().extend(newly_detected_faults);
        }
        if !newly_recent_errs.is_empty() {
            self.pending_recent_errors.lock().extend(newly_recent_errs);
        }

        Ok(next_state)
    }

    pub(crate) fn rebuild_site_state(
        &self,
        site_cfg: &MonitorSiteEntry,
        gateway_inflight_total: u64,
        gateway_peak_total: u64,
    ) -> Option<NativeSiteState> {
        let now_ms = now_unix_ms();
        let cur_min = now_ms.div_euclid(60_000);
        let guard = self.sites.lock();
        let acc = guard.get(&site_cfg.id)?;
        if !acc.initialized && acc.group_minutes.is_empty() && acc.task_group_minutes.is_empty() {
            return None;
        }
        Some(build_native_site_state_from_acc(
            acc,
            site_cfg,
            now_ms,
            cur_min,
            gateway_inflight_total,
            gateway_peak_total,
        ))
    }

    pub(crate) fn load_snapshot(
        &self,
        data_dir: &Path,
        active_sites: &[MonitorSiteEntry],
    ) -> HashMap<String, NativeSiteState> {
        let mut restored = HashMap::new();
        let path = data_dir.join("ops-newapi-snapshot.json");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return restored;
        };
        let Ok(mut loaded) = serde_json::from_str::<HashMap<String, SiteLogAccumulator>>(&raw) else {
            return restored;
        };
        let now_ms = now_unix_ms();
        let cur_min = now_ms.div_euclid(60_000);
        let min_allowed = cur_min - (MINUTE_RING_SIZE as i64) + 1;
        let site_map: HashMap<String, MonitorSiteEntry> = active_sites
            .iter()
            .map(|s| (s.id.clone(), s.clone()))
            .collect();

        let mut guard = self.sites.lock();
        for (sk, mut acc) in loaded.drain() {
            acc.prune(min_allowed);
            for id in acc.recent_seen_ids.drain(..) {
                if acc.seen_set.insert(id) {
                    acc.seen_order.push_back(id);
                }
            }
            for id in acc.recent_seen_task_ids.drain(..) {
                if acc.seen_task_set.insert(id) {
                    acc.seen_task_order.push_back(id);
                }
            }
            for gmap in acc.group_minutes.values().chain(acc.task_group_minutes.values()) {
                for g in gmap.keys() {
                    acc.api_known_groups.insert(g.clone());
                }
            }
            for gmap in acc.model_minutes.values().chain(acc.task_model_minutes.values()) {
                for (g, mmap) in gmap {
                    let has_m = mmap
                        .keys()
                        .any(|m| classify_media_log_family(g, m).is_some())
                        || classify_media_log_family(g, "").is_some();
                    acc.group_has_media
                        .entry(g.clone())
                        .and_modify(|v| *v |= has_m)
                        .or_insert(has_m);
                }
            }
            if !acc.group_minutes.is_empty() || !acc.task_group_minutes.is_empty() {
                acc.initialized = true;
                let fallback_cfg = MonitorSiteEntry {
                    id: sk.clone(),
                    name: sk.clone(),
                    provider: "new-api".into(),
                    origin: String::new(),
                    user_id: "1".into(),
                    access_token: String::new(),
                    ops_key: String::new(),
                    enabled: true,
                    enabled_groups: Vec::new(),
                    hidden_groups: Vec::new(),
                };
                let cfg_ref = site_map.get(&sk).unwrap_or(&fallback_cfg);
                if !cfg_ref.access_token.trim().is_empty() {
                    let mut ns = build_native_site_state_from_acc(&acc, cfg_ref, now_ms, cur_min, 0, 0);
                    ns.connected = true;
                    restored.insert(sk.clone(), ns);
                }
            }
            guard.insert(sk, acc);
        }
        restored
    }

    pub(crate) fn save_snapshot(&self, data_dir: &Path) {
        let payload = {
            let mut guard = self.sites.lock();
            if guard.is_empty() {
                return;
            }
            for acc in guard.values_mut() {
                acc.recent_seen_ids = acc.seen_order.iter().rev().take(8192).copied().rev().collect();
                acc.recent_seen_task_ids = acc.seen_task_order.iter().rev().take(8192).copied().rev().collect();
            }
            serde_json::to_string(&*guard).ok()
        };
        if let Some(json_str) = payload {
            let path = data_dir.join("ops-newapi-snapshot.json");
            let tmp = data_dir.join(format!("ops-newapi-snapshot.{}.tmp", std::process::id()));
            if std::fs::write(&tmp, json_str).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

fn advance_task_backfill_cursor(
    slice_end: i64,
    slice_start: i64,
    min_ts_24h: i64,
    resume_page: usize,
    reached_slice_end: bool,
) -> (i64, usize, bool) {
    if reached_slice_end {
        let done = slice_start <= min_ts_24h;
        (slice_start, 1, done)
    } else {
        (slice_end, resume_page.max(1), false)
    }
}

fn build_native_site_state_from_acc(
    acc: &SiteLogAccumulator,
    site_cfg: &MonitorSiteEntry,
    now_ms: i64,
    cur_min: i64,
    gateway_inflight_total: u64,
    gateway_peak_total: u64,
) -> NativeSiteState {
    let today_start_ms = cst_midnight_ms(now_ms);
    let today_start_min = today_start_ms.div_euclid(60_000);
    let win_defs: [(&str, i64); 4] = [
        ("5m", cur_min - 4),
        ("1h", cur_min - 59),
        ("24h", cur_min - 1439),
        ("today", today_start_min),
    ];

    let mut all_group_models: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    for g in &acc.api_known_groups {
        all_group_models.entry(g.clone()).or_default();
    }
    for gmap in acc.group_minutes.values().chain(acc.task_group_minutes.values()) {
        for g in gmap.keys() {
            all_group_models.entry(g.clone()).or_default();
        }
    }
    for gmap in acc.model_minutes.values().chain(acc.task_model_minutes.values()) {
        for (g, mmap) in gmap {
            let entry = all_group_models.entry(g.clone()).or_default();
            for m in mmap.keys() {
                entry.insert(m.clone());
            }
        }
    }

    // Compute 24h call totals & media classification for every discovered group
    let mut group_totals_24h: HashMap<String, u64> = HashMap::new();
    let h24_start_min = cur_min - 1439;
    for (&m_id, gmap) in acc.group_minutes.iter().chain(acc.task_group_minutes.iter()) {
        if m_id >= h24_start_min {
            for (g, rc) in gmap {
                *group_totals_24h.entry(g.clone()).or_insert(0) += rc.total;
            }
        }
    }

    let site_total_24h: u64 = group_totals_24h.values().sum();

    let mut discovered_groups: Vec<DiscoveredSiteGroup> = Vec::with_capacity(all_group_models.len());
    let mut visible_group_set: HashSet<String> = HashSet::new();

    for (g_name, models) in &all_group_models {
        let total_24h = *group_totals_24h.get(g_name).unwrap_or(&0);
        let is_media = *acc.group_has_media.get(g_name).unwrap_or(&false)
            || classify_media_log_family(g_name, "").is_some()
            || models.iter().any(|m| classify_media_log_family(g_name, m).is_some());
        let default_visible = if site_total_24h > 0 {
            total_24h > 0
        } else {
            true
        };
        let visible = site_cfg.is_group_visible(g_name, default_visible);
        if visible {
            visible_group_set.insert(g_name.clone());
        }
        discovered_groups.push(DiscoveredSiteGroup {
            name: g_name.clone(),
            visible,
            default_visible,
            total_24h,
            is_media,
        });
    }
    discovered_groups.sort_by(|a, b| {
        b.visible
            .cmp(&a.visible)
            .then_with(|| b.total_24h.cmp(&a.total_24h))
            .then_with(|| b.is_media.cmp(&a.is_media))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut group_defs: HashMap<String, RouteCatalogItem> = HashMap::new();
    for (g_name, models) in &all_group_models {
        if !visible_group_set.contains(g_name) {
            continue;
        }
        let inferred_fam = infer_family_from_group_and_models(g_name, models);
        let mut def = build_dynamic_native_group_def(g_name, &inferred_fam);
        if !site_cfg.name.trim().is_empty() {
            def.upstream = site_cfg.name.trim().to_string();
        }
        group_defs.insert(g_name.clone(), def);
    }

    let mut minute_map: HashMap<i64, HashMap<String, (RouteCatalogItem, NativeMinutePoint)>> = HashMap::new();
    for (&m_id, gmap) in acc.group_minutes.iter().chain(acc.task_group_minutes.iter()) {
        let dst_min = minute_map.entry(m_id).or_default();
        for (g_name, rc) in gmap {
            let Some(def) = group_defs.get(g_name) else { continue };
            let entry = dst_min
                .entry(def.id.clone())
                .or_insert_with(|| (def.clone(), NativeMinutePoint::default()));
            entry.1.total += rc.total;
            entry.1.ok += rc.ok2xx;
            entry.1.s400 += rc.s400;
            entry.1.s451 += rc.s451;
            entry.1.err += rc.s429 + rc.s5xx;
            entry.1.lat_sum_ms += rc.ok_dur_sum_ms;
            entry.1.lat_cnt += rc.ok_dur_count;
            entry.1.max_ms = entry.1.max_ms.max(rc.max_lat_ms);
        }
    }
    minute_map.retain(|_, by_g| !by_g.is_empty());

    let counter_to_json = |rc: &RawCounter| -> Value {
        json!({
            "total": rc.total,
            "ok2xx": rc.ok2xx,
            "s400": rc.s400,
            "s451": rc.s451,
            "s429": rc.s429,
            "s5xx": rc.s5xx,
            "okDurSumMs": rc.ok_dur_sum_ms,
            "okDurCount": rc.ok_dur_count,
            "maxLatencyMs": rc.max_lat_ms,
        })
    };

    let explicitly_enabled_ci: HashSet<String> = site_cfg
        .enabled_groups
        .iter()
        .map(|s| s.trim().to_lowercase())
        .collect();

    // Single-pass aggregation across all 4 windows + 24 hourly (ok, err) buckets per group and per model
    let m5_start = cur_min - 4;
    let h1_start = cur_min - 59;
    let mut grp_win_acc: HashMap<String, [RawCounter; 4]> = HashMap::new();
    let mut grp_hourly_acc: HashMap<String, [(u64, u64); 24]> = HashMap::new();
    for (&m_id, gmap) in acc.group_minutes.iter().chain(acc.task_group_minutes.iter()) {
        if m_id > cur_min {
            continue;
        }
        let in_24h = m_id >= h24_start_min;
        let in_today = m_id >= today_start_min;
        let in_1h = m_id >= h1_start;
        let in_5m = m_id >= m5_start;
        if !(in_24h || in_today) {
            continue;
        }
        let h_idx = if in_24h {
            Some(((m_id - h24_start_min) / 60).clamp(0, 23) as usize)
        } else {
            None
        };
        for (g_name, rc) in gmap {
            if !group_defs.contains_key(g_name) {
                continue;
            }
            let wins = grp_win_acc.entry(g_name.clone()).or_default();
            if in_5m {
                wins[0].merge(rc);
            }
            if in_1h {
                wins[1].merge(rc);
            }
            if in_24h {
                wins[2].merge(rc);
            }
            if in_today {
                wins[3].merge(rc);
            }
            if let Some(hi) = h_idx {
                let hb = grp_hourly_acc.entry(g_name.clone()).or_insert([(0u64, 0u64); 24]);
                hb[hi].0 += rc.ok2xx;
                hb[hi].1 += rc.s429 + rc.s5xx;
            }
        }
    }

    let mut mod_win_acc: HashMap<String, HashMap<String, [RawCounter; 4]>> = HashMap::new();
    let mut mod_hourly_acc: HashMap<String, HashMap<String, [(u64, u64); 24]>> = HashMap::new();
    for (&m_id, gmap) in acc.model_minutes.iter().chain(acc.task_model_minutes.iter()) {
        if m_id > cur_min {
            continue;
        }
        let in_24h = m_id >= h24_start_min;
        let in_today = m_id >= today_start_min;
        let in_1h = m_id >= h1_start;
        let in_5m = m_id >= m5_start;
        if !(in_24h || in_today) {
            continue;
        }
        let h_idx = if in_24h {
            Some(((m_id - h24_start_min) / 60).clamp(0, 23) as usize)
        } else {
            None
        };
        for (g_name, mmap) in gmap {
            if !group_defs.contains_key(g_name) {
                continue;
            }
            let g_mw = mod_win_acc.entry(g_name.clone()).or_default();
            let g_mh = mod_hourly_acc.entry(g_name.clone()).or_default();
            for (m_name, rc) in mmap {
                let wins = g_mw.entry(m_name.clone()).or_default();
                if in_5m {
                    wins[0].merge(rc);
                }
                if in_1h {
                    wins[1].merge(rc);
                }
                if in_24h {
                    wins[2].merge(rc);
                }
                if in_today {
                    wins[3].merge(rc);
                }
                if let Some(hi) = h_idx {
                    let hb = g_mh.entry(m_name.clone()).or_insert([(0u64, 0u64); 24]);
                    hb[hi].0 += rc.ok2xx;
                    hb[hi].1 += rc.s429 + rc.s5xx;
                }
            }
        }
    }

    let hourly_to_json = |arr: &[(u64, u64); 24]| -> Value {
        Value::Array(arr.iter().map(|(ok, err)| json!([ok, err])).collect())
    };
    let win_keys = ["5m", "1h", "24h", "today"];
    let _ = win_defs;

    let mut groups_json = Vec::new();
    for (g_name, models_set) in &all_group_models {
        let Some(def) = group_defs.get(g_name) else { continue };
        let user_forced_on = explicitly_enabled_ci.contains(&g_name.trim().to_lowercase());

        let g_arr = grp_win_acc.get(g_name);
        let mut g_wins = serde_json::Map::new();
        for (wi, wk) in win_keys.iter().enumerate() {
            let empty_rc = RawCounter::default();
            let rc = g_arr.map(|a| &a[wi]).unwrap_or(&empty_rc);
            g_wins.insert((*wk).to_string(), counter_to_json(rc));
        }

        // Only display zero-traffic groups discovered from GET /api/group/ if user explicitly enabled them or they have traffic
        let total_24h = g_arr.map(|a| a[2].total).unwrap_or(0);
        if total_24h == 0 && models_set.is_empty() && !user_forced_on {
            continue;
        }

        let g_mw_opt = mod_win_acc.get(g_name);
        let g_mh_opt = mod_hourly_acc.get(g_name);
        let mut models_arr = Vec::new();
        let mut sorted_models: Vec<String> = models_set.iter().cloned().collect();
        sorted_models.sort();
        for m_name in sorted_models {
            let m_arr = g_mw_opt.and_then(|mm| mm.get(&m_name));
            let mut m_wins = serde_json::Map::new();
            for (wi, wk) in win_keys.iter().enumerate() {
                let empty_rc = RawCounter::default();
                let rc = m_arr.map(|a| &a[wi]).unwrap_or(&empty_rc);
                m_wins.insert((*wk).to_string(), counter_to_json(rc));
            }
            let m_hb = g_mh_opt
                .and_then(|mm| mm.get(&m_name))
                .copied()
                .unwrap_or([(0u64, 0u64); 24]);
            models_arr.push(json!({
                "model": m_name,
                "active": 0,
                "windows": Value::Object(m_wins),
                "hourly24h": hourly_to_json(&m_hb),
            }));
        }

        let g_hb = grp_hourly_acc.get(g_name).copied().unwrap_or([(0u64, 0u64); 24]);
        let live_task_act = *acc.live_task_active_by_group.get(g_name).unwrap_or(&0);
        groups_json.push(json!({
            "group": g_name,
            "family": def.family,
            "active": live_task_act,
            "peak_active": live_task_act,
            "windows": Value::Object(g_wins),
            "hourly24h": hourly_to_json(&g_hb),
            "models": models_arr,
        }));
    }

    let total_live_tasks: u64 = acc.live_task_active_by_group.values().sum();
    NativeSiteState {
        connected: true,
        last_error: String::new(),
        peak_active: gateway_peak_total.max(gateway_inflight_total.saturating_add(total_live_tasks)),
        groups: groups_json,
        discovered_groups,
        minute_map,
    }
}

fn is_known_pure_text_model(model_name: &str) -> bool {
    let ml = model_name.trim().to_lowercase();
    if ml.is_empty() {
        return false;
    }
    if ml.contains("image") || ml.contains("banana") || ml.contains("imagen") || ml.contains("video") {
        return false;
    }
    ml.starts_with("gpt-3")
        || ml.starts_with("gpt-4")
        || ml.starts_with("gpt-5")
        || ml.starts_with("chatgpt-")
        || ml.starts_with("o1")
        || ml.starts_with("o3")
        || ml.starts_with("o4")
        || ml.contains("codex")
        || ml.starts_with("claude")
        || ml.starts_with("gemini-")
        || ml.starts_with("deepseek")
        || ml.starts_with("qwen")
        || ml.starts_with("glm")
        || ml.starts_with("llama")
        || ml.starts_with("mistral")
        || ml.contains("embedding")
        || ml.contains("rerank")
        || ml.contains("whisper")
        || ml.contains("tts")
}

pub fn classify_media_log_family(group_name: &str, model_name: &str) -> Option<&'static str> {
    let ml = model_name.trim().to_lowercase();
    if !ml.is_empty() {
        let is_sora_img = ml.contains("sora_image") || ml.contains("sora-image");
        if !is_sora_img
            && (ml.contains("video")
                || ml.contains("seedance")
                || ml.contains("kling")
                || ml.contains("veo")
                || ml.contains("sora")
                || ml.contains("luma")
                || ml.contains("runway")
                || ml.contains("pika")
                || ml.contains("hailuo")
                || ml.contains("vidu")
                || ml.contains("pixverse")
                || ml.contains("mochi")
                || ml.contains("cogvideo")
                || ml.starts_with("wan2")
                || ml.starts_with("wanx")
                || ml.starts_with("wan-"))
        {
            return Some("video");
        }
        if ml.contains("banana") || ml.contains("imagen") || (ml.contains("gemini") && ml.contains("image")) {
            return Some("banana");
        }
        if ml.starts_with("gpt-image")
            || ml.starts_with("dall-e")
            || ml.starts_with("dalle")
            || ml.contains("4o-image")
            || is_sora_img
        {
            return Some("gpt_image");
        }
        if ml.contains("seedream")
            || ml.contains("imagine")
            || ml.starts_with("flux")
            || ml.contains("midjourney")
            || ml.starts_with("mj_")
            || ml.starts_with("mj-")
            || ml.contains("ideogram")
            || ml.contains("recraft")
            || ml.contains("jimeng")
            || ml.contains("kolors")
            || ml.contains("stable-diffusion")
            || ml.starts_with("sdxl")
            || ml.starts_with("sd3")
            || ml.ends_with("-image")
            || ml.ends_with("_image")
        {
            return Some("other_image");
        }

        if is_known_pure_text_model(&ml) {
            return None;
        }
    }

    let gl = group_name.trim().to_lowercase();
    if gl.contains("视频") || gl.contains("video") || gl.contains("seedance") || gl.contains("kling") {
        return Some("video");
    }
    if gl.contains("gemini") || gl.contains("imagen") {
        return Some("banana");
    }
    if gl.contains("gpt-image") || gl.contains("dalle") {
        return Some("gpt_image");
    }
    if gl.contains("画图") || gl.contains("生图") || gl.contains("绘图") || gl.contains("draw") {
        return Some("other_image");
    }
    None
}

fn infer_family_from_group_and_models(group_name: &str, models: &HashSet<String>) -> String {
    for m in models {
        if let Some(fam) = classify_media_log_family(group_name, m) {
            return fam.into();
        }
    }
    if let Some(fam) = classify_media_log_family(group_name, "") {
        return fam.into();
    }
    "custom".into()
}

/// Distinguishes New-API's own local downstream user/token quota & client request rejections
/// (which New-API may log with a selected `channel` ID when `Distribute()` runs before `PreConsumeBilling`)
/// from genuine upstream channel errors (`openai_error`, `upstream_error`, `channel:*`, etc.).
pub fn is_newapi_local_client_or_quota_rejection(
    status: u16,
    content: &str,
    other_json: Option<&Value>,
) -> bool {
    let mut err_type = "";
    if let Some(op) = other_json {
        err_type = op.get("error_type").and_then(|v| v.as_str()).unwrap_or("").trim();
        let err_code = op.get("error_code").and_then(|v| v.as_str()).unwrap_or("").trim();
        if err_type.eq_ignore_ascii_case("new_api_error") {
            let ec_low = err_code.to_ascii_lowercase();
            // In New-API (`relaykit/types/error.go`), `WithOpenAIError` / upstream vendor errors use
            // `openai_error`, `claude_error`, `gemini_error`, `midjourney_error`, or `upstream_error`.
            // Only `channel:*` and explicit upstream transport/response error codes under `new_api_error`
            // represent upstream channel failures; all other `new_api_error` codes (such as
            // `insufficient_user_quota`, `pre_consume_token_quota_failed`, `invalid_request`,
            // `request_rejected`, `access_denied`) are local downstream rejections.
            let is_upstream_newapi_code = ec_low.starts_with("channel:")
                || matches!(
                    ec_low.as_str(),
                    "bad_response_status_code"
                        | "bad_response"
                        | "bad_response_body"
                        | "empty_response"
                        | "do_request_failed"
                        | "read_response_body_failed"
                        | "aws_invoke_error"
                );
            if !ec_low.is_empty() && !is_upstream_newapi_code {
                return true;
            }
        }
    }

    // If `other.error_type` explicitly marks an upstream vendor error (`openai_error`, `upstream_error`, etc.),
    // do not treat quota phrases returned by a commercial upstream New-API vendor as local customer errors.
    let explicitly_upstream_vendor = !err_type.is_empty()
        && !err_type.eq_ignore_ascii_case("new_api_error");
    if explicitly_upstream_vendor {
        return false;
    }

    let low = content.to_lowercase();
    // Local New-API user/token wallet & pre-consume rejections (HTTP 401/403) when `other` metadata is absent:
    if (status == 401 || status == 403)
        && !low.contains("\"error\"")
        && (low.contains("not enough quota to pre-consume")
            || low.contains("insufficient user quota")
            || low.contains("subscription quota is insufficient")
            || low.contains("token quota is not enough")
            || low.contains("token is expired")
            || low.contains("token is disabled")
            || content.contains("预扣费额度失败")
            || content.contains("预扣费额度不足")
            || content.contains("預扣費額度失敗")
            || content.contains("用户额度不足")
            || content.contains("使用者額度不足")
            || content.contains("订阅额度不足")
            || content.contains("令牌额度已用尽")
            || content.contains("该令牌状态不可用")
            || content.contains("该令牌已过期"))
    {
        return true;
    }

    false
}

fn apply_sub2api_admin_auth(req: reqwest::RequestBuilder, raw_token: &str) -> reqwest::RequestBuilder {
    let tok = raw_token
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| raw_token.trim().strip_prefix("bearer "))
        .unwrap_or(raw_token.trim())
        .trim();
    if tok.starts_with("eyJ") && tok.matches('.').count() == 2 {
        req.header("Authorization", format!("Bearer {}", tok))
    } else {
        req.header("x-api-key", tok)
    }
}

pub fn parse_sub2api_timestamp_sec(val: Option<&Value>) -> i64 {
    let Some(v) = val else { return 0 };
    if let Some(n) = v.as_i64() {
        return if n > 10_000_000_000 { n.div_euclid(1000) } else { n };
    }
    let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return dt.timestamp();
    }
    if let Ok(n) = s.parse::<i64>() {
        return if n > 10_000_000_000 { n.div_euclid(1000) } else { n };
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return naive.and_utc().timestamp();
    }
    0
}

pub fn parse_newapi_error_status_code(content: &str, other_json: Option<&Value>) -> u16 {
    if let Some(op) = other_json {
        if let Some(sc) = op
            .get("status_code")
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok())))
        {
            if (400..600).contains(&sc) {
                return sc as u16;
            }
        }
    }

    static STATUS_RE: OnceLock<Regex> = OnceLock::new();
    let re = STATUS_RE.get_or_init(|| Regex::new(r"(?i)(?:status_code|status|code|HTTP)[=:\s]+([45]\d{2})\b").unwrap());
    if let Some(cap) = re.captures(content) {
        if let Some(code) = cap.get(1).and_then(|m| m.as_str().parse::<u16>().ok()) {
            return code;
        }
    }

    let low = content.to_lowercase();
    if low.contains("451") || low.contains("prompt or image unsafe") {
        return 451;
    }
    if low.contains("429") || low.contains("rate limit") || low.contains("too many requests") {
        return 429;
    }
    if low.contains("违反了") || low.contains("invalid") || low.contains("bad request") {
        return 400;
    }
    500
}

#[cfg(test)]
mod tests {
    use super::{
        advance_task_backfill_cursor, classify_media_log_family, CompactLogEntry, RawCounter, SiteLogAccumulator,
        TASK_BACKFILL_STEP_SEC,
    };

    #[test]
    fn test_classify_media_log_family_filters_pure_text_models() {
        assert_eq!(classify_media_log_family("codex", "gpt-5.2-codex"), None);
        assert_eq!(classify_media_log_family("default", "claude-sonnet-4-5"), None);
        assert_eq!(classify_media_log_family("vip", "gemini-2.5-pro"), None);
        assert_eq!(classify_media_log_family("gemini-dual", "gemini-3-pro-image-preview"), Some("banana"));
        assert_eq!(classify_media_log_family("画图分组", "gemini-2.5-flash-image"), Some("banana"));
        assert_eq!(classify_media_log_family("gpt-image codex", "gpt-image-1"), Some("gpt_image"));
        assert_eq!(classify_media_log_family("画图分组", "seedream-5.5"), Some("other_image"));
        assert_eq!(classify_media_log_family("视频分组", "veo-3-fast"), Some("video"));
    }

    #[test]
    fn test_detect_and_heal_historical_gaps_without_double_count() {
        let mut acc = SiteLogAccumulator::default();
        let min_allowed = 1_000i64;
        let cur_min = 1_030i64;
        for m in min_allowed..cur_min {
            if (1_005..=1_010).contains(&m) || (1_018..=1_021).contains(&m) {
                continue; // two simulated restart drop holes
            }
            let mut rc = RawCounter::default();
            let cnt = if m == 1_017 || m == 1_022 { 55 } else { 220 };
            for _ in 0..cnt {
                rc.record(200, 12_000);
            }
            acc.group_minutes
                .entry(m)
                .or_default()
                .insert("gemini-image-group".to_string(), rc);
        }

        acc.detect_and_queue_historical_gaps(min_allowed, cur_min);
        assert_eq!(acc.pending_gap_slices, vec![(1_004, 1_012), (1_017, 1_023)]);

        // Replace slice [1_017..1_023) including partial boundary minutes 1_017 & 1_022
        let mut healed = Vec::new();
        let mut next_id = 50_000i64;
        for m in 1_017..1_023 {
            for _ in 0..200 {
                next_id += 1;
                healed.push(CompactLogEntry {
                    id: next_id,
                    min_id: m,
                    group: "gemini-image-group".into(),
                    model_name: "image-alias-3".into(),
                    is_media: true,
                    dur_ms: 15_000,
                    status_u16: 200,
                });
            }
        }
        acc.replace_minute_slice(1_017, 1_023, healed);
        for m in 1_017..1_023 {
            assert_eq!(acc.minute_total(m), 200);
        }
        assert!(acc.seen_set.contains(&50_001));
    }

    #[test]
    fn test_ingest_async_video_tasks_merges_without_export_clobber() {
        use super::{build_native_site_state_from_acc, MonitorSiteEntry};
        use serde_json::json;

        let mut acc = SiteLogAccumulator::default();
        let now_sec = 1_797_180_000i64;
        let cur_min = now_sec.div_euclid(60);
        let min_allowed = cur_min - 1439;

        // 1. In-progress task is ignored for terminal metrics
        let in_prog = json!({
            "id": 9001,
            "status": "IN_PROGRESS",
            "group": "视频分组",
            "platform": "sora",
            "created_at": now_sec - 30,
            "properties": { "origin_model_name": "sora-2" }
        });
        assert!(acc.ingest_task_item("site1", &in_prog, min_allowed, true, now_sec).1.is_none());
        assert!(acc.task_group_minutes.is_empty());

        // 2. Terminal SUCCESS task (42s duration)
        let ok_task = json!({
            "id": 9001,
            "status": "SUCCESS",
            "group": "视频分组",
            "platform": "sora",
            "created_at": now_sec - 45,
            "submit_time": now_sec - 45,
            "finish_time": now_sec - 3,
            "properties": { "origin_model_name": "sora-2" }
        });
        assert!(acc.ingest_task_item("site1", &ok_task, min_allowed, true, now_sec).1.is_none());
        // Duplicate ID is strictly deduplicated
        assert!(acc.ingest_task_item("site1", &ok_task, min_allowed, true, now_sec).1.is_none());

        // 3. Terminal FAILURE due to content safety -> classified as 451 (no recent_err alert)
        let safe_fail = json!({
            "id": 9002,
            "status": "FAILURE",
            "group": "视频分组",
            "platform": "veo",
            "created_at": now_sec - 20,
            "submit_time": now_sec - 20,
            "finish_time": now_sec - 10,
            "fail_reason": "prompt violated safety policy (451)",
            "properties": { "origin_model_name": "veo-3-fast" }
        });
        assert!(acc.ingest_task_item("site1", &safe_fail, min_allowed, true, now_sec).1.is_none());

        // 4. Terminal FAILURE due to upstream timeout -> classified as 500 + emits recent_err
        let real_fail = json!({
            "id": 9003,
            "status": "FAILURE",
            "group": "视频分组",
            "platform": "kling",
            "created_at": now_sec - 15,
            "submit_time": now_sec - 15,
            "finish_time": now_sec - 5,
            "fail_reason": "upstream gateway timeout 504",
            "properties": { "origin_model_name": "kling-v2" }
        });
        let (_, rec_err) = acc.ingest_task_item("site1", &real_fail, min_allowed, true, now_sec);
        assert!(rec_err.is_some());
        assert_eq!(rec_err.unwrap().model, "kling-v2");

        // 5. Replacing /api/log/export minute slice MUST NOT clobber task_group_minutes
        acc.replace_minute_slice(cur_min - 2, cur_min + 1, Vec::new());

        let site_cfg = MonitorSiteEntry {
            id: "site1".into(),
            name: "Main".into(),
            provider: "new-api".into(),
            origin: "https://api.example.com".into(),
            user_id: "1".into(),
            access_token: "tok".into(),
            ops_key: String::new(),
            enabled: true,
            enabled_groups: Vec::new(),
            hidden_groups: Vec::new(),
        };
        let state = build_native_site_state_from_acc(&acc, &site_cfg, now_sec * 1000, cur_min, 0, 0);
        let vg = state.groups.iter().find(|g| g["group"] == "视频分组").expect("video group present");
        assert_eq!(vg["family"], "video");
        assert_eq!(vg["windows"]["24h"]["total"], 3);
        assert_eq!(vg["windows"]["24h"]["ok2xx"], 1);
        assert_eq!(vg["windows"]["24h"]["s451"], 1);
        assert_eq!(vg["windows"]["24h"]["s5xx"], 1);
        assert_eq!(vg["windows"]["24h"]["okDurSumMs"], 42_000);
        assert_eq!(vg["models"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn test_task_backfill_cursor_resumes_across_pages_and_429() {
        let min_24h = 1_000_000;
        let slice_end = min_24h + 14_400;
        let slice_start = slice_end - TASK_BACKFILL_STEP_SEC;

        // Tick 1 hits 3 full pages (300 items of 350): must stay on same slice and resume at page 4
        let (end1, page1, done1) = advance_task_backfill_cursor(slice_end, slice_start, min_24h, 4, false);
        assert_eq!(end1, slice_end);
        assert_eq!(page1, 4);
        assert!(!done1);

        // Tick 2 gets page 4 with 50 items (< 100, reached_slice_end=true): advances slice and resets page to 1
        let (end2, page2, done2) = advance_task_backfill_cursor(end1, slice_start, min_24h, 4, true);
        assert_eq!(end2, slice_start);
        assert_eq!(page2, 1);
        assert!(!done2);

        // Mid-window HTTP 429 on page 2: stays on same slice and retries page 2 on next tick
        let (end3, page3, done3) = advance_task_backfill_cursor(slice_end, slice_start, min_24h, 2, false);
        assert_eq!(end3, slice_end);
        assert_eq!(page3, 2);
        assert!(!done3);

        // Final window reached min_24h and finished short page -> marks done
        let (end4, page4, done4) = advance_task_backfill_cursor(slice_start, min_24h, min_24h, 1, true);
        assert_eq!(end4, min_24h);
        assert_eq!(page4, 1);
        assert!(done4);
    }

    #[test]
    fn test_downstream_customer_quota_exhaustion_never_triggers_upstream_fault_alert() {
        use serde_json::json;

        let mut acc = SiteLogAccumulator::default();
        let now_sec = 1_797_440_500i64;
        let min_allowed = now_sec.div_euclid(60) - 60;

        // 1. Exact production reproduction: downstream user fails pre-consume after channel #46 selection
        let user_preconsume_item = json!({
            "id": 88001,
            "type": 5,
            "created_at": now_sec - 10,
            "channel": 46,
            "group": "gpt-image",
            "model_name": "gpt-image-2.5",
            "content": "status_code=403, Not enough quota to pre-consume for this request: $ 0.002374 remaining, $ 0.010000 required",
            "other": "{\"error_type\":\"new_api_error\",\"error_code\":\"insufficient_user_quota\",\"status_code\":403}"
        });
        let (fault1, err1) = acc.ingest_log_item("api", &user_preconsume_item, min_allowed, true, now_sec);
        assert!(fault1.is_none(), "downstream pre-consume 403 must never emit upstream quota alert");
        assert!(err1.is_none(), "downstream pre-consume 403 must not pollute recent ops error audit");

        // 2. Fallback without `other` metadata (legacy New-API log row / zh-CN locale)
        let user_zh_item = json!({
            "id": 88002,
            "type": 5,
            "created_at": now_sec - 8,
            "channel": 46,
            "group": "gpt-image",
            "model_name": "gpt-image-2.5",
            "content": "status_code=403, 预扣费额度失败, 用户剩余额度: $0.002374, 需要预扣费额度: $0.010000"
        });
        let (fault2, err2) = acc.ingest_log_item("api", &user_zh_item, min_allowed, true, now_sec);
        assert!(fault2.is_none());
        assert!(err2.is_none());

        // 3. Genuine commercial upstream New-API channel out of balance (`error_type = openai_error`) MUST still alert
        let upstream_exhausted_item = json!({
            "id": 88003,
            "type": 5,
            "created_at": now_sec - 5,
            "channel": 99,
            "group": "画图分组",
            "model_name": "nano-banana-2",
            "content": "status_code=403, Not enough quota to pre-consume for this request: $ 0.000100 remaining, $ 0.050000 required",
            "other": "{\"error_type\":\"openai_error\",\"error_code\":\"insufficient_user_quota\",\"status_code\":403}"
        });
        let (fault3, err3) = acc.ingest_log_item("api", &upstream_exhausted_item, min_allowed, true, now_sec);
        assert!(fault3.is_some(), "genuine upstream commercial channel quota exhaustion must still alert");
        assert_eq!(fault3.unwrap().fault.code, "upstream_quota_exhausted");
        assert!(err3.is_some());
    }

    #[tokio::test]
    async fn test_sub2api_site_poller_ingests_usage_errors_concurrency_and_filters_client_rejections() {
        use axum::{
            extract::Request,
            http::StatusCode,
            response::{IntoResponse, Json},
            routing::get,
            Router,
        };
        use serde_json::json;

        let now_sec = super::now_unix_ms().div_euclid(1000);
        let ts_recent = chrono::DateTime::from_timestamp(now_sec - 20, 0)
            .unwrap()
            .to_rfc3339();
        let ts_recent_2 = chrono::DateTime::from_timestamp(now_sec - 15, 0)
            .unwrap()
            .to_rfc3339();

        let ts1 = ts_recent.clone();
        let ts2 = ts_recent_2.clone();
        let ts_err = ts_recent_2.clone();

        let app = Router::new()
            .route(
                "/api/v1/admin/groups/all",
                get(|req: Request| async move {
                    if req.headers().get("x-api-key").and_then(|v| v.to_str().ok()) != Some("admin-sub2-secret") {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"code": 401, "message": "unauthorized"}))).into_response();
                    }
                    Json(json!({
                        "code": 0,
                        "message": "success",
                        "data": [
                            { "id": 1, "name": "claude-max", "platform": "anthropic", "status": "active" },
                            { "id": 2, "name": "gemini-image", "platform": "gemini", "status": "active" }
                        ]
                    }))
                    .into_response()
                }),
            )
            .route(
                "/api/v1/admin/ops/concurrency",
                get(|| async move {
                    Json(json!({
                        "code": 0,
                        "message": "success",
                        "data": {
                            "enabled": true,
                            "group": {
                                "1": { "group_id": 1, "group_name": "claude-max", "current_in_use": 6 },
                                "2": { "group_id": 2, "group_name": "gemini-image", "current_in_use": 2 }
                            }
                        }
                    }))
                }),
            )
            .route(
                "/api/v1/admin/usage",
                get(move |req: Request| {
                    let t1 = ts1.clone();
                    let t2 = ts2.clone();
                    async move {
                        if req.headers().get("x-api-key").and_then(|v| v.to_str().ok()) != Some("admin-sub2-secret") {
                            return (StatusCode::UNAUTHORIZED, Json(json!({"code": 401, "message": "unauthorized"}))).into_response();
                        }
                        Json(json!({
                            "code": 0,
                            "message": "success",
                            "data": {
                                "items": [
                                    {
                                        "id": 101,
                                        "model": "claude-sonnet-4-5",
                                        "group_id": 1,
                                        "duration_ms": 1800,
                                        "created_at": t1
                                    },
                                    {
                                        "id": 102,
                                        "model": "gemini-3-pro-image-preview",
                                        "group_id": 2,
                                        "group": { "id": 2, "name": "gemini-image" },
                                        "image_count": 1,
                                        "media_type": "image",
                                        "duration_ms": 12400,
                                        "created_at": t2
                                    }
                                ],
                                "page": 1,
                                "page_size": 100,
                                "total": 2
                            }
                        }))
                        .into_response()
                    }
                }),
            )
            .route(
                "/api/v1/admin/ops/errors",
                get(move || {
                    let te = ts_err.clone();
                    async move {
                        Json(json!({
                            "code": 0,
                            "message": "success",
                            "data": {
                                "items": [
                                    // Note: ID 101 intentionally overlaps with usage_logs.id=101 to verify isolated dedup sets!
                                    {
                                        "id": 101,
                                        "created_at": te,
                                        "phase": "auth",
                                        "error_owner": "client",
                                        "status_code": 402,
                                        "group_id": 1,
                                        "group_name": "claude-max",
                                        "requested_model": "claude-sonnet-4-5",
                                        "message": "Insufficient user balance"
                                    },
                                    {
                                        "id": 102,
                                        "created_at": te,
                                        "phase": "request",
                                        "error_owner": "client",
                                        "status_code": 429,
                                        "group_id": 1,
                                        "group_name": "claude-max",
                                        "requested_model": "claude-sonnet-4-5",
                                        "message": "User concurrency limit exceeded"
                                    },
                                    {
                                        "id": 103,
                                        "created_at": te,
                                        "phase": "upstream",
                                        "error_owner": "provider",
                                        "status_code": 400,
                                        "account_id": 77,
                                        "group_id": 2,
                                        "group_name": "gemini-image",
                                        "requested_model": "gemini-3-pro-image-preview",
                                        "message": "prompt or image unsafe"
                                    },
                                    {
                                        "id": 104,
                                        "created_at": te,
                                        "phase": "upstream",
                                        "error_owner": "provider",
                                        "status_code": 403,
                                        "account_id": 88,
                                        "group_id": 1,
                                        "group_name": "claude-max",
                                        "requested_model": "claude-sonnet-4-5",
                                        "message": "insufficient_quota: credit balance is too low"
                                    }
                                ],
                                "page": 1,
                                "page_size": 200,
                                "total": 4
                            }
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let poller = super::NewApiLogPoller::new();
        let http = reqwest::Client::new();
        let site_cfg = super::MonitorSiteEntry {
            id: "sub2_main".into(),
            name: "Sub2API 主站".into(),
            provider: "sub2api".into(),
            origin: format!("http://{}", addr),
            user_id: "1".into(),
            access_token: "admin-sub2-secret".into(),
            ops_key: String::new(),
            enabled: true,
            enabled_groups: Vec::new(),
            hidden_groups: Vec::new(),
        };

        let st1 = poller.poll_site(&http, &site_cfg, true, 0, 0).await.expect("first poll ok");
        assert!(st1.connected);
        assert_eq!(st1.peak_active, 8); // 6 (claude-max) + 2 (gemini-image)

        let claude_grp = st1.groups.iter().find(|g| g["group"] == "claude-max").expect("claude-max group");
        assert_eq!(claude_grp["active"], 6);
        assert_eq!(claude_grp["windows"]["24h"]["ok2xx"], 1);
        // Client 402 + client-owned 429 mapped to s400; provider 403 mapped to s400 (valid_total = ok2xx = 1 -> 100%)
        assert_eq!(claude_grp["windows"]["24h"]["s400"], 3);
        assert_eq!(claude_grp["windows"]["24h"]["s429"], 0);

        let img_grp = st1.groups.iter().find(|g| g["group"] == "gemini-image").expect("gemini-image group");
        assert_eq!(img_grp["active"], 2);
        assert_eq!(img_grp["windows"]["24h"]["ok2xx"], 1);
        assert_eq!(img_grp["windows"]["24h"]["s451"], 1);
        assert_eq!(img_grp["windows"]["24h"]["s429"], 0);
        assert_eq!(img_grp["windows"]["24h"]["s5xx"], 0);
        assert_eq!(img_grp["windows"]["24h"]["okDurSumMs"], 12400);

        // Only the genuine upstream provider quota fault (#104, account 88) triggers an ops fault alert; client #101/#102 do NOT!
        let faults = poller.drain_detected_ops_faults();
        assert_eq!(faults.len(), 1);
        assert_eq!(faults[0].channel_id, 88);
        assert_eq!(faults[0].group, "claude-max");

        // Second poll deduplicates identical IDs cleanly
        let st2 = poller.poll_site(&http, &site_cfg, false, 0, 0).await.expect("second poll ok");
        let claude_grp2 = st2.groups.iter().find(|g| g["group"] == "claude-max").unwrap();
        assert_eq!(claude_grp2["windows"]["24h"]["ok2xx"], 1);
        assert_eq!(claude_grp2["windows"]["24h"]["total"], 4);
    }
}
