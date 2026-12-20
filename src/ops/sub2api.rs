//! Sub2API read-only site telemetry poller (groups, usage logs, error stream, live concurrency).

use crate::config::MonitorSiteEntry;
use crate::ops::feishu::now_unix_ms;
use crate::ops::newapi::{
    build_native_site_state_from_acc, NewApiDetectedOpsFault, NewApiLogPoller, NewApiRecentError,
    GROUP_SYNC_INTERVAL_SEC, RATE_LIMIT_COOLDOWN_SEC,
};
use crate::ops::{NativeSiteState, MINUTE_RING_SIZE};
use reqwest::Client;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

impl NewApiLogPoller {
    pub(super) async fn poll_sub2api_site(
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

