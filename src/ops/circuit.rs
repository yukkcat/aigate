use crate::config::{RouteConfig, RouteUpstreamEntry};
use crate::ops::feishu::now_unix_ms;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamSkipReason {
    CircuitOpen {
        entry_id: String,
        remaining_sec: u64,
        model: String,
    },
    EntryOverflow {
        entry_id: String,
        inflight: usize,
        limit: usize,
    },
    PoolOverflow {
        pool_id: String,
        inflight: usize,
        limit: usize,
    },
}

impl UpstreamSkipReason {
    pub fn as_tag(&self) -> &'static str {
        match self {
            Self::CircuitOpen { .. } => "circuit_open",
            Self::EntryOverflow { .. } => "entry_overflow",
            Self::PoolOverflow { .. } => "pool_overflow",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenBreakerInfo {
    pub prefix: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub entry_label: String,
    pub model: String,
    pub mode: String,
    pub remaining_sec: u64,
    pub consecutive_failures: u32,
    pub trip_count: u64,
    pub skipped_count: u64,
    pub last_status: u16,
    pub last_reason: String,
    pub opened_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteBreakerSnapshot {
    pub primary_inflight: usize,
    pub primary_overflow_count: u64,
    pub circuit_skipped_count: u64,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub entry_inflight: HashMap<String, usize>,
    pub open_breakers: Vec<OpenBreakerInfo>,
}

#[derive(Debug, Clone, Default)]
struct BreakerEntry {
    consecutive_failures: u32,
    open_until_ms: i64,
    probe_in_flight: bool,
    last_reason: String,
    last_status: u16,
    opened_at_ms: i64,
    trip_count: u64,
    skipped_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakerEvent {
    pub kind: &'static str,
    pub summary: String,
}

#[derive(Debug, Default)]
struct EntryRuntime {
    label: String,
    inflight: usize,
    model_inflight: HashMap<String, usize>,
    overflow_count: u64,
    circuit_skipped_count: u64,
    models: HashMap<String, BreakerEntry>,
}

#[derive(Debug, Default)]
struct RouteRuntime {
    primary_inflight: usize,
    model_inflight: HashMap<String, usize>,
    primary_overflow_count: u64,
    circuit_skipped_count: u64,
    entries: HashMap<String, EntryRuntime>,
}

pub struct UpstreamLeaseGuard {
    mgr: Arc<RouteBreakerManager>,
    route_prefix: String,
    route_label: String,
    entry_id: String,
    entry_label: String,
    model_key: String,
    pool_id: Option<String>,
    counts_as_primary: bool,
    holds_inflight: bool,
    is_probe: bool,
    cb_enabled: bool,
    cb_threshold: u32,
    cb_cooldown_sec: u64,
    cb_status: Vec<u16>,
    resolved: bool,
}

impl UpstreamLeaseGuard {
    pub fn is_probe(&self) -> bool {
        self.is_probe
    }

    pub fn cb_enabled(&self) -> bool {
        self.cb_enabled
    }

    pub fn cb_status(&self) -> &[u16] {
        &self.cb_status
    }

    pub fn record_success(mut self) -> Option<BreakerEvent> {
        self.resolved = true;
        if self.cb_enabled {
            self.mgr.record_entry_success_at(
                &self.route_prefix,
                &self.route_label,
                &self.entry_id,
                &self.entry_label,
                &self.model_key,
                self.is_probe,
            )
        } else {
            None
        }
    }

    pub fn record_neutral(mut self) -> Option<BreakerEvent> {
        self.resolved = true;
        if self.cb_enabled {
            self.mgr.record_entry_neutral_at(
                &self.route_prefix,
                &self.route_label,
                &self.entry_id,
                &self.entry_label,
                &self.model_key,
                self.is_probe,
            )
        } else {
            None
        }
    }

    pub fn record_failure(mut self, status: u16, reason: &str) -> Option<BreakerEvent> {
        self.resolved = true;
        if self.cb_enabled {
            self.mgr.record_entry_failure_at(
                &self.route_prefix,
                &self.route_label,
                &self.entry_id,
                &self.entry_label,
                &self.model_key,
                self.is_probe,
                self.cb_threshold,
                self.cb_cooldown_sec,
                status,
                reason,
                now_unix_ms(),
            )
        } else {
            None
        }
    }
}

impl Drop for UpstreamLeaseGuard {
    fn drop(&mut self) {
        let mut guard = self.mgr.routes.lock();
        if let Some(rt) = guard.get_mut(&self.route_prefix) {
            if self.holds_inflight {
                if self.counts_as_primary {
                    rt.primary_inflight = rt.primary_inflight.saturating_sub(1);
                    if let Some(mc) = rt.model_inflight.get_mut(&self.model_key) {
                        *mc = mc.saturating_sub(1);
                        if *mc == 0 {
                            rt.model_inflight.remove(&self.model_key);
                        }
                    }
                }
                if let Some(er) = rt.entries.get_mut(&self.entry_id) {
                    er.inflight = er.inflight.saturating_sub(1);
                    if let Some(mc) = er.model_inflight.get_mut(&self.model_key) {
                        *mc = mc.saturating_sub(1);
                        if *mc == 0 {
                            er.model_inflight.remove(&self.model_key);
                        }
                    }
                    if !self.resolved && self.is_probe {
                        if let Some(entry) = er.models.get_mut(&self.model_key) {
                            entry.probe_in_flight = false;
                        }
                    }
                }
            }
        }
        if let Some(ref pid) = self.pool_id {
            let mut pguard = self.mgr.pool_inflight.lock();
            if let Some(cnt) = pguard.get_mut(pid) {
                *cnt = cnt.saturating_sub(1);
                if *cnt == 0 {
                    pguard.remove(pid);
                }
            }
        }
    }
}

pub enum UpstreamLeaseDecision {
    Acquired(UpstreamLeaseGuard),
    Skipped(UpstreamSkipReason),
}

#[derive(Default)]
pub struct RouteBreakerManager {
    routes: Mutex<HashMap<String, RouteRuntime>>,
    pool_inflight: Mutex<HashMap<String, usize>>,
}

pub fn normalize_breaker_model_key(model: &str) -> String {
    let clean = model.trim().to_ascii_lowercase();
    if clean.is_empty() {
        "_default".to_string()
    } else {
        clean
    }
}

impl RouteBreakerManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn enter_upstream_entry(
        self: &Arc<Self>,
        route_cfg: &RouteConfig,
        entry: &RouteUpstreamEntry,
        entry_id: &str,
        entry_label: &str,
        is_top_tier: bool,
        pool_id: Option<&str>,
        pool_max_inflight: usize,
        model: &str,
        has_other_candidates: bool,
    ) -> UpstreamLeaseDecision {
        self.enter_upstream_entry_at(
            route_cfg,
            entry,
            entry_id,
            entry_label,
            is_top_tier,
            pool_id,
            pool_max_inflight,
            model,
            has_other_candidates,
            now_unix_ms(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enter_upstream_entry_at(
        self: &Arc<Self>,
        route_cfg: &RouteConfig,
        entry: &RouteUpstreamEntry,
        entry_id: &str,
        entry_label: &str,
        is_top_tier: bool,
        pool_id: Option<&str>,
        pool_max_inflight: usize,
        model: &str,
        has_other_candidates: bool,
        now_ms: i64,
    ) -> UpstreamLeaseDecision {
        let pfx = route_cfg.prefix.trim().to_string();
        let lbl = if route_cfg.label.trim().is_empty() {
            pfx.clone()
        } else {
            route_cfg.label.trim().to_string()
        };
        let mkey = normalize_breaker_model_key(model);
        let cb_enabled = entry.effective_cb_enabled_for_model(model);
        let cb_threshold = entry.effective_cb_threshold_for_model(model);
        let cb_cooldown_sec = entry.effective_cb_cooldown_sec_for_model(model);
        let cb_status = entry.circuit_breaker_status.clone();
        let entry_cap = entry.max_inflight.min(2000);
        let model_cap_opt = entry.effective_model_max_inflight(model);
        let pool_cap = pool_max_inflight.min(10000);
        let clean_pool_id = pool_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

        let mut guard = self.routes.lock();
        let rt = guard.entry(pfx.clone()).or_default();
        let er = rt.entries.entry(entry_id.to_string()).or_default();
        if !entry_label.trim().is_empty() {
            er.label = entry_label.trim().to_string();
        }

        // 1. Check per-entry per-model circuit breaker
        let mut is_probe = false;
        if cb_enabled && has_other_candidates {
            if let Some(be) = er.models.get_mut(&mkey) {
                if be.open_until_ms > 0 {
                    if now_ms < be.open_until_ms {
                        be.skipped_count = be.skipped_count.saturating_add(1);
                        er.circuit_skipped_count = er.circuit_skipped_count.saturating_add(1);
                        rt.circuit_skipped_count = rt.circuit_skipped_count.saturating_add(1);
                        let rem_sec = ((be.open_until_ms - now_ms + 999) / 1000).max(1) as u64;
                        return UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen {
                            entry_id: entry_id.to_string(),
                            remaining_sec: rem_sec,
                            model: mkey,
                        });
                    }
                    if be.probe_in_flight {
                        be.skipped_count = be.skipped_count.saturating_add(1);
                        er.circuit_skipped_count = er.circuit_skipped_count.saturating_add(1);
                        rt.circuit_skipped_count = rt.circuit_skipped_count.saturating_add(1);
                        return UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen {
                            entry_id: entry_id.to_string(),
                            remaining_sec: 0,
                            model: mkey,
                        });
                    }
                    be.probe_in_flight = true;
                    is_probe = true;
                }
            }
        }

        // 2. Check per-entry concurrency cap (plus per-entry per-model policy override on ANY hop)
        if !is_probe && has_other_candidates {
            let model_cur = er.model_inflight.get(&mkey).copied().unwrap_or(0);
            if let Some(model_cap) = model_cap_opt {
                if model_cap > 0 && model_cur >= model_cap {
                    er.overflow_count = er.overflow_count.saturating_add(1);
                    if is_top_tier {
                        rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                    }
                    return UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow {
                        entry_id: entry_id.to_string(),
                        inflight: model_cur,
                        limit: model_cap,
                    });
                }
                if model_cap > 0 && entry_cap > 0 && er.inflight >= entry_cap {
                    er.overflow_count = er.overflow_count.saturating_add(1);
                    if is_top_tier {
                        rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                    }
                    return UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow {
                        entry_id: entry_id.to_string(),
                        inflight: er.inflight,
                        limit: entry_cap,
                    });
                }
            } else if entry_cap > 0 && er.inflight >= entry_cap {
                er.overflow_count = er.overflow_count.saturating_add(1);
                if is_top_tier {
                    rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                }
                return UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow {
                    entry_id: entry_id.to_string(),
                    inflight: er.inflight,
                    limit: entry_cap,
                });
            }
        }

        // 3. Check global physical pool concurrency hard cap (lock order: routes -> pool_inflight)
        let mut pguard = self.pool_inflight.lock();
        if let Some(ref pid) = clean_pool_id {
            if !is_probe && has_other_candidates && pool_cap > 0 {
                let p_cur = pguard.get(pid).copied().unwrap_or(0);
                if p_cur >= pool_cap {
                    er.overflow_count = er.overflow_count.saturating_add(1);
                    if is_top_tier {
                        rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                    }
                    return UpstreamLeaseDecision::Skipped(UpstreamSkipReason::PoolOverflow {
                        pool_id: pid.clone(),
                        inflight: p_cur,
                        limit: pool_cap,
                    });
                }
            }
            let pc = pguard.entry(pid.clone()).or_insert(0);
            *pc = pc.saturating_add(1);
        }
        drop(pguard);

        er.inflight = er.inflight.saturating_add(1);
        let emc = er.model_inflight.entry(mkey.clone()).or_insert(0);
        *emc = emc.saturating_add(1);
        if is_top_tier {
            rt.primary_inflight = rt.primary_inflight.saturating_add(1);
            let rmc = rt.model_inflight.entry(mkey.clone()).or_insert(0);
            *rmc = rmc.saturating_add(1);
        }

        UpstreamLeaseDecision::Acquired(UpstreamLeaseGuard {
            mgr: self.clone(),
            route_prefix: pfx,
            route_label: lbl,
            entry_id: entry_id.to_string(),
            entry_label: entry_label.trim().to_string(),
            model_key: mkey,
            pool_id: clean_pool_id,
            counts_as_primary: is_top_tier,
            holds_inflight: true,
            is_probe,
            cb_enabled,
            cb_threshold,
            cb_cooldown_sec,
            cb_status,
            resolved: false,
        })
    }

    pub fn pool_inflight_count(&self, pool_id: &str) -> usize {
        self.pool_inflight.lock().get(pool_id.trim()).copied().unwrap_or(0)
    }

    pub fn pool_inflight_snapshot(&self) -> HashMap<String, usize> {
        self.pool_inflight.lock().clone()
    }

    fn record_entry_success_at(
        &self,
        prefix: &str,
        label: &str,
        entry_id: &str,
        entry_label: &str,
        model_key: &str,
        was_probe: bool,
    ) -> Option<BreakerEvent> {
        let mut guard = self.routes.lock();
        let rt = guard.entry(prefix.to_string()).or_default();
        if let Some(er) = rt.entries.get_mut(entry_id) {
            if let Some(be) = er.models.get_mut(model_key) {
                if be.open_until_ms > 0 && !was_probe {
                    return None;
                }
                let was_open = was_probe || be.open_until_ms > 0;
                be.consecutive_failures = 0;
                be.open_until_ms = 0;
                be.probe_in_flight = false;
                be.opened_at_ms = 0;
                if was_open {
                    let target_lbl = if !entry_label.is_empty() { entry_label } else { entry_id };
                    return Some(BreakerEvent {
                        kind: "circuit_recovered",
                        summary: format!(
                            "[熔断恢复] {} / {} ({}) 探活成功，已恢复调度",
                            label, model_key, target_lbl
                        ),
                    });
                }
            }
        }
        None
    }

    fn record_entry_neutral_at(
        &self,
        prefix: &str,
        label: &str,
        entry_id: &str,
        entry_label: &str,
        model_key: &str,
        was_probe: bool,
    ) -> Option<BreakerEvent> {
        let mut guard = self.routes.lock();
        let rt = guard.entry(prefix.to_string()).or_default();
        if let Some(er) = rt.entries.get_mut(entry_id) {
            if let Some(be) = er.models.get_mut(model_key) {
                if be.open_until_ms > 0 && !was_probe {
                    return None;
                }
                let was_open = was_probe || be.open_until_ms > 0;
                be.consecutive_failures = 0;
                be.probe_in_flight = false;
                if was_open {
                    be.open_until_ms = 0;
                    be.opened_at_ms = 0;
                    let target_lbl = if !entry_label.is_empty() { entry_label } else { entry_id };
                    return Some(BreakerEvent {
                        kind: "circuit_recovered",
                        summary: format!(
                            "[熔断恢复] {} / {} ({}) 探活已连通，已恢复调度",
                            label, model_key, target_lbl
                        ),
                    });
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_entry_failure_at(
        &self,
        prefix: &str,
        label: &str,
        entry_id: &str,
        entry_label: &str,
        model_key: &str,
        was_probe: bool,
        threshold: u32,
        cooldown_sec: u64,
        status: u16,
        reason: &str,
        now_ms: i64,
    ) -> Option<BreakerEvent> {
        let eff_threshold = threshold.clamp(1, 50);
        let eff_cooldown = cooldown_sec.clamp(15, 86400);
        let clean_reason: String = reason.trim().chars().take(120).collect();
        let target_lbl = if !entry_label.is_empty() { entry_label } else { entry_id };

        let mut guard = self.routes.lock();
        let rt = guard.entry(prefix.to_string()).or_default();
        let er = rt.entries.entry(entry_id.to_string()).or_default();
        if !entry_label.is_empty() {
            er.label = entry_label.to_string();
        }
        let be = er.models.entry(model_key.to_string()).or_default();
        be.probe_in_flight = false;
        be.last_status = status;
        if !clean_reason.is_empty() {
            be.last_reason = clean_reason;
        } else if status > 0 {
            be.last_reason = format!("HTTP {}", status);
        } else {
            be.last_reason = "upstream error".into();
        }

        if was_probe {
            be.open_until_ms = now_ms + (eff_cooldown as i64) * 1000;
            be.opened_at_ms = now_ms;
            be.trip_count = be.trip_count.saturating_add(1);
            return Some(BreakerEvent {
                kind: "circuit_open",
                summary: format!(
                    "[熔断延续] {} / {} ({}) 探活仍失败 ({})，继续冷却 {}s",
                    label, model_key, target_lbl, be.last_reason, eff_cooldown
                ),
            });
        }

        be.consecutive_failures = be.consecutive_failures.saturating_add(1);
        if be.consecutive_failures >= eff_threshold && be.open_until_ms <= now_ms {
            be.open_until_ms = now_ms + (eff_cooldown as i64) * 1000;
            be.opened_at_ms = now_ms;
            be.trip_count = be.trip_count.saturating_add(1);
            let mins_disp = if eff_cooldown >= 3600 && eff_cooldown % 3600 == 0 {
                format!("{} 小时", eff_cooldown / 3600)
            } else if eff_cooldown >= 60 && eff_cooldown % 60 == 0 {
                format!("{} 分钟", eff_cooldown / 60)
            } else {
                format!("{} 秒", eff_cooldown)
            };
            return Some(BreakerEvent {
                kind: "circuit_open",
                summary: format!(
                    "[熔断开启] {} / {} ({}) 连续失败 {} 次 ({})，暂停调度 {}",
                    label, model_key, target_lbl, be.consecutive_failures, be.last_reason, mins_disp
                ),
            });
        }
        None
    }

    pub fn reset(&self, prefix: Option<&str>, model: Option<&str>) -> usize {
        let pfx_filter = prefix.map(|s| s.trim().trim_end_matches('/')).filter(|s| !s.is_empty());
        let model_filter = model
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut cleared = 0usize;
        let mut guard = self.routes.lock();
        for (pfx, rt) in guard.iter_mut() {
            if let Some(pf) = pfx_filter {
                if pfx != pf {
                    continue;
                }
            }
            for er in rt.entries.values_mut() {
                for (mk, be) in er.models.iter_mut() {
                    if let Some(ref mf) = model_filter {
                        if mk != mf {
                            continue;
                        }
                    }
                    if be.open_until_ms > 0 || be.consecutive_failures > 0 || be.probe_in_flight {
                        be.open_until_ms = 0;
                        be.opened_at_ms = 0;
                        be.consecutive_failures = 0;
                        be.probe_in_flight = false;
                        cleared += 1;
                    }
                }
            }
        }
        cleared
    }

    pub fn snapshot_for_route(&self, prefix: &str) -> RouteBreakerSnapshot {
        self.snapshot_for_route_at(prefix, now_unix_ms())
    }

    pub(crate) fn snapshot_for_route_at(&self, prefix: &str, now_ms: i64) -> RouteBreakerSnapshot {
        let guard = self.routes.lock();
        let Some(rt) = guard.get(prefix) else {
            return RouteBreakerSnapshot::default();
        };
        let mut open_breakers: Vec<OpenBreakerInfo> = Vec::new();
        let mut entry_inflight: HashMap<String, usize> = HashMap::new();
        for (eid, er) in &rt.entries {
            if er.inflight > 0 {
                entry_inflight.insert(eid.clone(), er.inflight);
            }
            for (mk, e) in &er.models {
                if e.open_until_ms > 0 {
                    let is_half = now_ms >= e.open_until_ms;
                    let rem_sec = if is_half {
                        0
                    } else {
                        ((e.open_until_ms - now_ms + 999) / 1000).max(1) as u64
                    };
                    open_breakers.push(OpenBreakerInfo {
                        prefix: prefix.to_string(),
                        entry_id: eid.clone(),
                        entry_label: er.label.clone(),
                        model: mk.clone(),
                        mode: if is_half { "half_open".into() } else { "open".into() },
                        remaining_sec: rem_sec,
                        consecutive_failures: e.consecutive_failures,
                        trip_count: e.trip_count,
                        skipped_count: e.skipped_count,
                        last_status: e.last_status,
                        last_reason: e.last_reason.clone(),
                        opened_at_ms: e.opened_at_ms,
                    });
                }
            }
        }
        open_breakers.sort_by(|a, b| b.remaining_sec.cmp(&a.remaining_sec).then_with(|| a.model.cmp(&b.model)));
        RouteBreakerSnapshot {
            primary_inflight: rt.primary_inflight,
            primary_overflow_count: rt.primary_overflow_count,
            circuit_skipped_count: rt.circuit_skipped_count,
            entry_inflight,
            open_breakers,
        }
    }

    pub fn all_open_breakers(&self) -> Vec<OpenBreakerInfo> {
        let now_ms = now_unix_ms();
        let guard = self.routes.lock();
        let mut out = Vec::new();
        for (pfx, rt) in guard.iter() {
            for (eid, er) in &rt.entries {
                for (mk, e) in &er.models {
                    if e.open_until_ms > 0 {
                        let is_half = now_ms >= e.open_until_ms;
                        let rem_sec = if is_half {
                            0
                        } else {
                            ((e.open_until_ms - now_ms + 999) / 1000).max(1) as u64
                        };
                        out.push(OpenBreakerInfo {
                            prefix: pfx.clone(),
                            entry_id: eid.clone(),
                            entry_label: er.label.clone(),
                            model: mk.clone(),
                            mode: if is_half { "half_open".into() } else { "open".into() },
                            remaining_sec: rem_sec,
                            consecutive_failures: e.consecutive_failures,
                            trip_count: e.trip_count,
                            skipped_count: e.skipped_count,
                            last_status: e.last_status,
                            last_reason: e.last_reason.clone(),
                            opened_at_ms: e.opened_at_ms,
                        });
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.remaining_sec
                .cmp(&a.remaining_sec)
                .then_with(|| a.prefix.cmp(&b.prefix))
                .then_with(|| a.model.cmp(&b.model))
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RouteKind;
    use std::collections::BTreeMap;

    fn test_route(cb_enabled: bool, threshold: u32, cooldown_sec: u64, max_inflight: usize) -> RouteConfig {
        RouteConfig {
            id: "test_route".into(),
            label: "Test Route".into(),
            prefix: "/test".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
            model_map: BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![
                RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: "http://primary".into(),
                    max_inflight,
                    circuit_breaker_enabled: cb_enabled,
                    circuit_breaker_threshold: threshold,
                    circuit_breaker_cooldown_sec: cooldown_sec,
                    enabled: true,
                    ..Default::default()
                },
                RouteUpstreamEntry {
                    id: "u_2".into(),
                    priority: 2,
                    weight: 1,
                    origin: "http://backup".into(),
                    enabled: true,
                    ..Default::default()
                },
            ],
            fallback_group: String::new(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "t".into(),
            is_self_pool: true,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: false,
            enable_fallback: true,
            size_intercept_enabled: false,
            fallback_retries: None,
            metric_route_id: "test".into(),
            family: "banana".into(),
            in_draw_group: false,
        }
    }

    #[test]
    fn breaker_trips_skips_probes_and_recovers_per_model() {
        let mgr = RouteBreakerManager::new();
        let rc = test_route(true, 3, 60, 0);
        let e1 = rc.upstreams[0].clone();
        let t0 = 1_700_000_000_000i64;

        // 2 failures -> still closed
        for _ in 0..2 {
            let UpstreamLeaseDecision::Acquired(g) =
                mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", true, t0)
            else {
                panic!("expected Acquired");
            };
            assert!(mgr.record_entry_failure_at("/test", "Test", "u_1", "Primary", "model-a", g.is_probe(), 3, 60, 429, "quota", t0).is_none());
            drop(g);
        }
        // 3rd failure -> trips Open!
        {
            let UpstreamLeaseDecision::Acquired(g) =
                mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", true, t0)
            else {
                panic!("expected Acquired on 3rd");
            };
            let ev = mgr.record_entry_failure_at("/test", "Test", "u_1", "Primary", "model-a", g.is_probe(), 3, 60, 429, "quota", t0).unwrap();
            assert_eq!(ev.kind, "circuit_open");
            assert!(ev.summary.contains("熔断开启"));
            drop(g);
        }

        // While Open: model-a skips straight to fallback, model-b still runs on primary!
        match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", true, t0 + 10_000) {
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen { remaining_sec, .. }) => {
                assert_eq!(remaining_sec, 50);
            }
            _ => panic!("expected CircuitOpen skip for model-a"),
        }
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-b", true, t0 + 10_000),
            UpstreamLeaseDecision::Acquired(_)
        ));

        // Fail-open when has_other_candidates = false
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", false, t0 + 10_000),
            UpstreamLeaseDecision::Acquired(_)
        ));

        // After cooldown -> Half-Open allows ONLY 1 single probe; concurrent 2nd request skips!
        let probe = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", true, t0 + 61_000) {
            UpstreamLeaseDecision::Acquired(g) => {
                assert!(g.is_probe());
                g
            }
            _ => panic!("expected Half-Open probe"),
        };
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", true, t0 + 61_000),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen { remaining_sec: 0, .. })
        ));

        // Probe dropped without resolving (e.g. client cancel) -> must release probe lock cleanly!
        drop(probe);
        let probe2 = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "model-a", true, t0 + 62_000) {
            UpstreamLeaseDecision::Acquired(g) => {
                assert!(g.is_probe());
                g
            }
            _ => panic!("expected Half-Open probe after canceled probe drop"),
        };

        // Probe succeeds -> closes breaker!
        let rec_ev = probe2.record_success().unwrap();
        assert_eq!(rec_ev.kind, "circuit_recovered");
        assert!(rec_ev.summary.contains("熔断恢复"));
        assert!(mgr.snapshot_for_route_at("/test", t0 + 63_000).open_breakers.is_empty());
    }

    #[test]
    fn pre_trip_inflight_completion_does_not_clear_open_breaker() {
        let mgr = RouteBreakerManager::new();
        let rc = test_route(true, 2, 300, 0);
        let e1 = rc.upstreams[0].clone();
        let t0 = 1_700_000_000_000i64;

        // Slow image request #1 enters BEFORE the breaker trips (`is_probe == false`)
        let slow_inflight = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "pro-image", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => {
                assert!(!g.is_probe());
                g
            }
            _ => panic!("expected Acquired for pre-trip request"),
        };

        // Two fast 429 requests trip the 300s circuit breaker at t0 + 5s
        for _ in 0..2 {
            let g = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "pro-image", true, t0 + 5_000) {
                UpstreamLeaseDecision::Acquired(g) => g,
                _ => panic!("expected Acquired"),
            };
            let _ = g.record_failure(429, "HTTP 429 quota exhausted");
        }
        assert_eq!(mgr.snapshot_for_route_at("/test", t0 + 6_000).open_breakers.len(), 1);

        // Slow pre-trip request finishes with 200 OK at t0 + 7s -> MUST NOT clear the open breaker!
        assert!(slow_inflight.record_success().is_none());
        assert_eq!(mgr.snapshot_for_route_at("/test", t0 + 7_000).open_breakers.len(), 1);
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "pro-image", true, t0 + 10_000),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen { .. })
        ));
    }

    #[test]
    fn primary_overflow_spills_without_tripping_breaker() {
        let mgr = RouteBreakerManager::new();
        let rc = test_route(true, 3, 60, 2);
        let e1 = rc.upstreams[0].clone();
        let t0 = 1_700_000_000_000i64;

        let g1 = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("slot 1 should be allowed"),
        };
        let g2 = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("slot 2 should be allowed"),
        };
        // 3rd concurrent request overflows smoothly to fallback
        match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "m1", true, t0) {
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow { inflight, limit, .. }) => {
                assert_eq!(inflight, 2);
                assert_eq!(limit, 2);
            }
            _ => panic!("expected EntryOverflow"),
        }
        let snap = mgr.snapshot_for_route_at("/test", t0);
        assert_eq!(snap.primary_inflight, 2);
        assert_eq!(snap.primary_overflow_count, 1);
        assert!(snap.open_breakers.is_empty());

        // Release slot 1 -> next request enters primary again
        drop(g1);
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "m1", true, t0),
            UpstreamLeaseDecision::Acquired(_)
        ));
        drop(g2);
        assert_eq!(mgr.snapshot_for_route_at("/test", t0).primary_inflight, 0);
    }

    #[test]
    fn manual_reset_clears_open_breaker() {
        let mgr = RouteBreakerManager::new();
        let t0 = 1_700_000_000_000i64;
        let _ = mgr.record_entry_failure_at("/test", "Test", "u_1", "Primary", "m1", false, 1, 600, 503, "down", t0);
        assert_eq!(mgr.snapshot_for_route_at("/test", t0 + 1_000).open_breakers.len(), 1);
        assert_eq!(mgr.reset(Some("/test"), Some("m1")), 1);
        assert!(mgr.snapshot_for_route_at("/test", t0 + 1_000).open_breakers.is_empty());
    }

    #[test]
    fn per_hop_model_policies_enforce_independent_caps_and_timeouts_across_tiers() {
        use crate::config::UpstreamModelPolicy;
        let mgr = RouteBreakerManager::new();
        let rc = test_route(true, 2, 120, 4);
        let mut e1 = rc.upstreams[0].clone();
        e1.timeout_sec = Some(120);
        e1.model_policies = vec![
            UpstreamModelPolicy {
                model: "*-pro*".into(),
                max_inflight: Some(1),
                timeout_sec: Some(90),
                circuit_breaker_enabled: Some(true),
                circuit_breaker_threshold: Some(3),
                circuit_breaker_cooldown_sec: Some(180),
            },
            UpstreamModelPolicy {
                model: "*-exempt*".into(),
                max_inflight: Some(0),
                timeout_sec: Some(180),
                circuit_breaker_enabled: Some(false),
                circuit_breaker_threshold: None,
                circuit_breaker_cooldown_sec: None,
            },
        ];
        let mut e2 = rc.upstreams[1].clone();
        e2.max_inflight = 5;
        e2.timeout_sec = Some(60);
        e2.model_policies = vec![UpstreamModelPolicy {
            model: "*-pro*".into(),
            max_inflight: Some(2),
            timeout_sec: Some(45),
            ..Default::default()
        }];
        let t0 = 1_700_000_000_000i64;

        // Per-hop per-model timeout overrides hop default timeout
        assert_eq!(e1.effective_timeout_ms_for_model("gemini-pro"), Some(90_000));
        assert_eq!(e1.effective_timeout_ms_for_model("gemini-flash"), Some(120_000));
        assert_eq!(e1.effective_timeout_ms_for_model("gemini-exempt"), Some(180_000));
        assert_eq!(e2.effective_timeout_ms_for_model("gemini-pro"), Some(45_000));
        assert_eq!(e2.effective_timeout_ms_for_model("gemini-flash"), Some(60_000));

        // Hop #1 per-model cap = 1 on "gemini-pro": 2nd concurrent request spills even though entry cap is 4!
        let g1 = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "gemini-pro", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("first pro allowed on u_1"),
        };
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "gemini-pro", true, t0),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow { inflight: 1, limit: 1, .. })
        ));
        // Hop #2 ALSO enforces its OWN per-model cap = 2 independently (not restricted to top tier!)
        let g2_a = match mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Backup", false, None, 0, "gemini-pro", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("first pro allowed on u_2"),
        };
        let g2_b = match mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Backup", false, None, 0, "gemini-pro", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("second pro allowed on u_2"),
        };
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Backup", false, None, 0, "gemini-pro", true, t0),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow { inflight: 2, limit: 2, .. })
        ));
        drop(g2_a);
        drop(g2_b);

        // Another model is unaffected by gemini-pro's per-model cap
        let g_other = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "gemini-flash", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("flash allowed"),
        };
        drop(g_other);

        // Per-model breaker override on e1: gemini-pro uses threshold=3 & cooldown=180s (instead of hop default 2 & 120s)
        assert!(g1.record_failure(429, "quota").is_none());
        let g1_second = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "gemini-pro", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("second pro allowed after release"),
        };
        assert!(g1_second.record_failure(429, "quota").is_none());
        let g1_third = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "gemini-pro", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("third pro allowed after release"),
        };
        let ev = g1_third.record_failure(429, "quota").unwrap();
        assert_eq!(ev.kind, "circuit_open");
        assert!(ev.summary.contains("3 分钟"));

        // Exempt model (circuit_breaker_enabled=Some(false)) never trips even after repeated failures
        for _ in 0..6 {
            let ge = match mgr.enter_upstream_entry_at(&rc, &e1, "u_1", "Primary", true, None, 0, "gemini-exempt", true, t0) {
                UpstreamLeaseDecision::Acquired(g) => g,
                _ => panic!("exempt model always allowed"),
            };
            assert!(ge.record_failure(503, "err").is_none());
        }
    }

    #[test]
    fn tiered_entry_overflow_and_global_pool_hard_cap() {
        let mgr = RouteBreakerManager::new();
        let rc_a = test_route(false, 5, 600, 0);
        let mut rc_b = test_route(false, 5, 600, 0);
        rc_b.prefix = "/test-b".into();
        let t0 = 1_700_000_000_000i64;

        let e1 = RouteUpstreamEntry {
            id: "u_1".into(),
            priority: 1,
            max_inflight: 1,
            ..Default::default()
        };
        let e2 = RouteUpstreamEntry {
            id: "u_2".into(),
            priority: 2,
            max_inflight: 2,
            ..Default::default()
        };
        let e3 = RouteUpstreamEntry {
            id: "u_3".into(),
            priority: 3,
            max_inflight: 0,
            ..Default::default()
        };

        // Tier 1 cap=1 fills -> spills to Tier 2 cap=2 -> spills to Tier 3 unlimited
        let g1 = match mgr.enter_upstream_entry_at(&rc_a, &e1, "u_1", "Tier1", true, None, 0, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("u_1 slot 1 must acquire"),
        };
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc_a, &e1, "u_1", "Tier1", true, None, 0, "m1", true, t0),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow { limit: 1, .. })
        ));
        let g2a = match mgr.enter_upstream_entry_at(&rc_a, &e2, "u_2", "Tier2", false, None, 0, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("u_2 slot 1 must acquire"),
        };
        let g2b = match mgr.enter_upstream_entry_at(&rc_a, &e2, "u_2", "Tier2", false, None, 0, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("u_2 slot 2 must acquire"),
        };
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc_a, &e2, "u_2", "Tier2", false, None, 0, "m1", true, t0),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::EntryOverflow { limit: 2, .. })
        ));
        let g3 = match mgr.enter_upstream_entry_at(&rc_a, &e3, "u_3", "Tier3", false, None, 0, "m1", false, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("u_3 unlimited must acquire"),
        };
        drop(g1);
        drop(g2a);
        drop(g2b);
        drop(g3);
        assert_eq!(mgr.snapshot_for_route_at("/test", t0).primary_inflight, 0);

        // Global physical pool hard cap shared across two independent routes (/test and /test-b)
        let e_shared = RouteUpstreamEntry {
            id: "u_shared".into(),
            priority: 1,
            max_inflight: 0,
            ..Default::default()
        };
        let p1 = match mgr.enter_upstream_entry_at(&rc_a, &e_shared, "u_shared", "Shared", true, Some("pool_x"), 2, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("pool_x slot 1"),
        };
        let p2 = match mgr.enter_upstream_entry_at(&rc_a, &e_shared, "u_shared", "Shared", true, Some("pool_x"), 2, "m1", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("pool_x slot 2"),
        };
        assert_eq!(mgr.pool_inflight_count("pool_x"), 2);
        // Second route immediately sees PoolOverflow on pool_x!
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc_b, &e_shared, "u_shared", "Shared", true, Some("pool_x"), 2, "m1", true, t0),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::PoolOverflow { inflight: 2, limit: 2, .. })
        ));
        drop(p1);
        drop(p2);
        assert_eq!(mgr.pool_inflight_count("pool_x"), 0);
    }

    #[test]
    fn independent_tier2_circuit_breaker_trips_skips_and_recovers() {
        let mgr = RouteBreakerManager::new();
        let rc = test_route(false, 2, 120, 0);
        let t0 = 1_700_000_000_000i64;

        let e2 = RouteUpstreamEntry {
            id: "u_2".into(),
            priority: 2,
            circuit_breaker_enabled: true,
            circuit_breaker_threshold: 2,
            circuit_breaker_cooldown_sec: 120,
            ..Default::default()
        };
        // 2 consecutive failures on Tier 2 open u_2's breaker
        let g1 = match mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Tier2-S1", false, None, 0, "banana-3", true, t0) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("attempt 1"),
        };
        assert!(g1.record_failure(503, "down").is_none());
        let _ = mgr.record_entry_failure_at("/test", "Test", "u_2", "Tier2-S1", "banana-3", false, 2, 120, 503, "down", t0);
        let snap = mgr.snapshot_for_route_at("/test", t0 + 1_000);
        assert_eq!(snap.open_breakers.len(), 1);
        assert_eq!(snap.open_breakers[0].entry_id, "u_2");
        assert_eq!(snap.open_breakers[0].entry_label, "Tier2-S1");

        // During cooldown -> skipped
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Tier2-S1", false, None, 0, "banana-3", true, t0 + 10_000),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen { .. })
        ));
        // After cooldown -> single half-open probe allowed, concurrent 2nd skipped
        let probe = match mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Tier2-S1", false, None, 0, "banana-3", true, t0 + 121_000) {
            UpstreamLeaseDecision::Acquired(g) => g,
            _ => panic!("probe must be allowed after cooldown"),
        };
        assert!(probe.is_probe());
        assert!(matches!(
            mgr.enter_upstream_entry_at(&rc, &e2, "u_2", "Tier2-S1", false, None, 0, "banana-3", true, t0 + 121_500),
            UpstreamLeaseDecision::Skipped(UpstreamSkipReason::CircuitOpen { .. })
        ));
        let rec = probe.record_success().expect("probe success must emit circuit_recovered");
        assert_eq!(rec.kind, "circuit_recovered");
        assert!(mgr.snapshot_for_route_at("/test", t0 + 122_000).open_breakers.is_empty());
    }
}
