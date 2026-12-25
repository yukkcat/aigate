use crate::config::RouteConfig;
use crate::ops::feishu::now_unix_ms;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimarySkipReason {
    CircuitOpen {
        remaining_sec: u64,
        model: String,
    },
    PrimaryOverflow {
        inflight: usize,
        limit: usize,
    },
}

impl PrimarySkipReason {
    pub fn as_tag(&self) -> &'static str {
        match self {
            Self::CircuitOpen { .. } => "circuit_open",
            Self::PrimaryOverflow { .. } => "primary_overflow",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenBreakerInfo {
    pub prefix: String,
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
struct RouteRuntime {
    primary_inflight: usize,
    model_inflight: HashMap<String, usize>,
    primary_overflow_count: u64,
    circuit_skipped_count: u64,
    models: HashMap<String, BreakerEntry>,
}

pub struct PrimaryLeaseGuard {
    mgr: Arc<RouteBreakerManager>,
    route_prefix: String,
    route_label: String,
    model_key: String,
    holds_inflight: bool,
    is_probe: bool,
    cb_enabled: bool,
    cb_threshold: u32,
    cb_cooldown_sec: u64,
    resolved: bool,
}

impl PrimaryLeaseGuard {
    pub fn is_probe(&self) -> bool {
        self.is_probe
    }

    pub fn record_success(mut self) -> Option<BreakerEvent> {
        self.resolved = true;
        if self.cb_enabled {
            self.mgr
                .record_success_at(&self.route_prefix, &self.route_label, &self.model_key, self.is_probe)
        } else {
            None
        }
    }

    pub fn record_neutral(mut self) -> Option<BreakerEvent> {
        self.resolved = true;
        if self.cb_enabled {
            self.mgr
                .record_neutral_at(&self.route_prefix, &self.route_label, &self.model_key, self.is_probe)
        } else {
            None
        }
    }

    pub fn record_failure(mut self, _threshold: u32, _cooldown_sec: u64, status: u16, reason: &str) -> Option<BreakerEvent> {
        self.resolved = true;
        if self.cb_enabled {
            self.mgr.record_failure_at(
                &self.route_prefix,
                &self.route_label,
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

impl Drop for PrimaryLeaseGuard {
    fn drop(&mut self) {
        let mut guard = self.mgr.routes.lock();
        if let Some(rt) = guard.get_mut(&self.route_prefix) {
            if self.holds_inflight {
                rt.primary_inflight = rt.primary_inflight.saturating_sub(1);
                if let Some(mc) = rt.model_inflight.get_mut(&self.model_key) {
                    *mc = mc.saturating_sub(1);
                    if *mc == 0 {
                        rt.model_inflight.remove(&self.model_key);
                    }
                }
            }
            if !self.resolved && self.is_probe {
                if let Some(entry) = rt.models.get_mut(&self.model_key) {
                    entry.probe_in_flight = false;
                }
            }
        }
    }
}

pub enum PrimaryDispatchDecision {
    AllowPrimary(PrimaryLeaseGuard),
    SkipToFallback(PrimarySkipReason),
}

#[derive(Default)]
pub struct RouteBreakerManager {
    routes: Mutex<HashMap<String, RouteRuntime>>,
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

    pub fn enter_primary(
        self: &Arc<Self>,
        route_cfg: &RouteConfig,
        model: &str,
        has_available_fallback: bool,
    ) -> PrimaryDispatchDecision {
        self.enter_primary_at(route_cfg, model, has_available_fallback, now_unix_ms())
    }

    pub(crate) fn enter_primary_at(
        self: &Arc<Self>,
        route_cfg: &RouteConfig,
        model: &str,
        has_available_fallback: bool,
        now_ms: i64,
    ) -> PrimaryDispatchDecision {
        let pfx = route_cfg.prefix.trim().to_string();
        let lbl = if route_cfg.label.trim().is_empty() {
            pfx.clone()
        } else {
            route_cfg.label.trim().to_string()
        };
        let mkey = normalize_breaker_model_key(model);
        let eff = route_cfg.resolve_model_resilience(model);
        let cb_enabled = eff.circuit_breaker_enabled;

        let mut guard = self.routes.lock();
        let rt = guard.entry(pfx.clone()).or_default();

        let mut is_probe = false;
        if cb_enabled && has_available_fallback {
            if let Some(entry) = rt.models.get_mut(&mkey) {
                if entry.open_until_ms > 0 {
                    if now_ms < entry.open_until_ms {
                        entry.skipped_count = entry.skipped_count.saturating_add(1);
                        rt.circuit_skipped_count = rt.circuit_skipped_count.saturating_add(1);
                        let rem_sec = ((entry.open_until_ms - now_ms + 999) / 1000).max(1) as u64;
                        return PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::CircuitOpen {
                            remaining_sec: rem_sec,
                            model: mkey,
                        });
                    }
                    // Cooldown expired -> Half-Open single probe
                    if entry.probe_in_flight {
                        entry.skipped_count = entry.skipped_count.saturating_add(1);
                        rt.circuit_skipped_count = rt.circuit_skipped_count.saturating_add(1);
                        return PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::CircuitOpen {
                            remaining_sec: 0,
                            model: mkey,
                        });
                    }
                    entry.probe_in_flight = true;
                    is_probe = true;
                }
            }
        }

        if !is_probe && has_available_fallback {
            let model_cur = rt.model_inflight.get(&mkey).copied().unwrap_or(0);
            if let Some(model_cap) = eff.model_max_inflight {
                if model_cap > 0 && model_cur >= model_cap {
                    rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                    return PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::PrimaryOverflow {
                        inflight: model_cur,
                        limit: model_cap,
                    });
                }
                // If model_cap > 0, still honor route-wide cap if set; if model_cap == 0, model is explicitly exempt.
                if model_cap > 0 && eff.route_max_inflight > 0 && rt.primary_inflight >= eff.route_max_inflight {
                    rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                    return PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::PrimaryOverflow {
                        inflight: rt.primary_inflight,
                        limit: eff.route_max_inflight,
                    });
                }
            } else if eff.route_max_inflight > 0 && rt.primary_inflight >= eff.route_max_inflight {
                rt.primary_overflow_count = rt.primary_overflow_count.saturating_add(1);
                return PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::PrimaryOverflow {
                    inflight: rt.primary_inflight,
                    limit: eff.route_max_inflight,
                });
            }
        }

        rt.primary_inflight = rt.primary_inflight.saturating_add(1);
        let mc = rt.model_inflight.entry(mkey.clone()).or_insert(0);
        *mc = mc.saturating_add(1);
        PrimaryDispatchDecision::AllowPrimary(PrimaryLeaseGuard {
            mgr: self.clone(),
            route_prefix: pfx,
            route_label: lbl,
            model_key: mkey,
            holds_inflight: true,
            is_probe,
            cb_enabled,
            cb_threshold: eff.threshold,
            cb_cooldown_sec: eff.cooldown_sec,
            resolved: false,
        })
    }

    fn record_success_at(&self, prefix: &str, label: &str, model_key: &str, was_probe: bool) -> Option<BreakerEvent> {
        let mut guard = self.routes.lock();
        let rt = guard.entry(prefix.to_string()).or_default();
        if let Some(entry) = rt.models.get_mut(model_key) {
            let was_open = was_probe || entry.open_until_ms > 0;
            entry.consecutive_failures = 0;
            entry.open_until_ms = 0;
            entry.probe_in_flight = false;
            entry.opened_at_ms = 0;
            if was_open {
                return Some(BreakerEvent {
                    kind: "circuit_recovered",
                    summary: format!(
                        "[熔断恢复] {} / {} 探活成功，已恢复主上游",
                        label, model_key
                    ),
                });
            }
        }
        None
    }

    fn record_neutral_at(&self, prefix: &str, label: &str, model_key: &str, was_probe: bool) -> Option<BreakerEvent> {
        let mut guard = self.routes.lock();
        let rt = guard.entry(prefix.to_string()).or_default();
        if let Some(entry) = rt.models.get_mut(model_key) {
            let was_open = was_probe || entry.open_until_ms > 0;
            entry.consecutive_failures = 0;
            entry.probe_in_flight = false;
            if was_open {
                entry.open_until_ms = 0;
                entry.opened_at_ms = 0;
                return Some(BreakerEvent {
                    kind: "circuit_recovered",
                    summary: format!(
                        "[熔断恢复] {} / {} 探活已连通，已恢复主上游",
                        label, model_key
                    ),
                });
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_failure_at(
        &self,
        prefix: &str,
        label: &str,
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

        let mut guard = self.routes.lock();
        let rt = guard.entry(prefix.to_string()).or_default();
        let entry = rt.models.entry(model_key.to_string()).or_default();
        entry.probe_in_flight = false;
        entry.last_status = status;
        if !clean_reason.is_empty() {
            entry.last_reason = clean_reason.clone();
        } else if status > 0 {
            entry.last_reason = format!("HTTP {}", status);
        } else {
            entry.last_reason = "upstream error".into();
        }

        if was_probe {
            entry.open_until_ms = now_ms + (eff_cooldown as i64) * 1000;
            entry.opened_at_ms = now_ms;
            entry.trip_count = entry.trip_count.saturating_add(1);
            return Some(BreakerEvent {
                kind: "circuit_open",
                summary: format!(
                    "[熔断延续] {} / {} 探活仍失败 ({})，继续跳过主上游 {}s",
                    label, model_key, entry.last_reason, eff_cooldown
                ),
            });
        }

        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if entry.consecutive_failures >= eff_threshold && entry.open_until_ms <= now_ms {
            entry.open_until_ms = now_ms + (eff_cooldown as i64) * 1000;
            entry.opened_at_ms = now_ms;
            entry.trip_count = entry.trip_count.saturating_add(1);
            let mins_disp = if eff_cooldown >= 60 && eff_cooldown % 60 == 0 {
                format!("{} 分钟", eff_cooldown / 60)
            } else {
                format!("{} 秒", eff_cooldown)
            };
            return Some(BreakerEvent {
                kind: "circuit_open",
                summary: format!(
                    "[熔断开启] {} / {} 连续失败 {} 次 ({})，跳过主上游 {}",
                    label, model_key, entry.consecutive_failures, entry.last_reason, mins_disp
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
            for (mk, entry) in rt.models.iter_mut() {
                if let Some(ref mf) = model_filter {
                    if mk != mf {
                        continue;
                    }
                }
                if entry.open_until_ms > 0 || entry.consecutive_failures > 0 || entry.probe_in_flight {
                    entry.open_until_ms = 0;
                    entry.opened_at_ms = 0;
                    entry.consecutive_failures = 0;
                    entry.probe_in_flight = false;
                    cleared += 1;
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
        let mut open_breakers: Vec<OpenBreakerInfo> = rt
            .models
            .iter()
            .filter(|(_, e)| e.open_until_ms > 0)
            .map(|(mk, e)| {
                let is_half = now_ms >= e.open_until_ms;
                let rem_sec = if is_half {
                    0
                } else {
                    ((e.open_until_ms - now_ms + 999) / 1000).max(1) as u64
                };
                OpenBreakerInfo {
                    prefix: prefix.to_string(),
                    model: mk.clone(),
                    mode: if is_half {
                        "half_open".to_string()
                    } else {
                        "open".to_string()
                    },
                    remaining_sec: rem_sec,
                    consecutive_failures: e.consecutive_failures,
                    trip_count: e.trip_count,
                    skipped_count: e.skipped_count,
                    last_status: e.last_status,
                    last_reason: e.last_reason.clone(),
                    opened_at_ms: e.opened_at_ms,
                }
            })
            .collect();
        open_breakers.sort_by(|a, b| b.remaining_sec.cmp(&a.remaining_sec).then_with(|| a.model.cmp(&b.model)));
        RouteBreakerSnapshot {
            primary_inflight: rt.primary_inflight,
            primary_overflow_count: rt.primary_overflow_count,
            circuit_skipped_count: rt.circuit_skipped_count,
            open_breakers,
        }
    }

    pub fn all_open_breakers(&self) -> Vec<OpenBreakerInfo> {
        let now_ms = now_unix_ms();
        let guard = self.routes.lock();
        let mut out = Vec::new();
        for (pfx, rt) in guard.iter() {
            for (mk, e) in &rt.models {
                if e.open_until_ms > 0 {
                    let is_half = now_ms >= e.open_until_ms;
                    let rem_sec = if is_half {
                        0
                    } else {
                        ((e.open_until_ms - now_ms + 999) / 1000).max(1) as u64
                    };
                    out.push(OpenBreakerInfo {
                        prefix: pfx.clone(),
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
            primary_origin: "http://primary".into(),
            primary_pools: Vec::new(),
            primary_lb_mode: String::new(),
            primary_pool_weights: BTreeMap::new(),
            model_map: BTreeMap::new(),
            oss_origin: String::new(),
            fallback_origin: "http://backup".into(),
            fallback_pools: Vec::new(),
            fallback_chain: Vec::new(),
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
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            primary_max_inflight: max_inflight,
            circuit_breaker_enabled: cb_enabled,
            circuit_breaker_threshold: threshold,
            circuit_breaker_cooldown_sec: cooldown_sec,
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "test".into(),
            family: "banana".into(),
            in_draw_group: false,
            internal_alias: false,
        }
    }

    #[test]
    fn breaker_trips_skips_probes_and_recovers_per_model() {
        let mgr = RouteBreakerManager::new();
        let rc = test_route(true, 3, 60, 0);
        let t0 = 1_700_000_000_000i64;

        // 2 failures -> still closed
        for _ in 0..2 {
            let PrimaryDispatchDecision::AllowPrimary(g) = mgr.enter_primary_at(&rc, "model-a", true, t0) else {
                panic!("expected AllowPrimary");
            };
            assert!(mgr.record_failure_at("/test", "Test", "model-a", g.is_probe(), 3, 60, 429, "quota", t0).is_none());
            drop(g);
        }
        // 3rd failure -> trips Open!
        {
            let PrimaryDispatchDecision::AllowPrimary(g) = mgr.enter_primary_at(&rc, "model-a", true, t0) else {
                panic!("expected AllowPrimary on 3rd");
            };
            let ev = mgr.record_failure_at("/test", "Test", "model-a", g.is_probe(), 3, 60, 429, "quota", t0).unwrap();
            assert_eq!(ev.kind, "circuit_open");
            assert!(ev.summary.contains("熔断开启"));
            drop(g);
        }

        // While Open: model-a skips straight to fallback, model-b still runs on primary!
        match mgr.enter_primary_at(&rc, "model-a", true, t0 + 10_000) {
            PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::CircuitOpen { remaining_sec, .. }) => {
                assert_eq!(remaining_sec, 50);
            }
            _ => panic!("expected CircuitOpen skip for model-a"),
        }
        assert!(matches!(
            mgr.enter_primary_at(&rc, "model-b", true, t0 + 10_000),
            PrimaryDispatchDecision::AllowPrimary(_)
        ));

        // Fail-open when has_available_fallback = false
        assert!(matches!(
            mgr.enter_primary_at(&rc, "model-a", false, t0 + 10_000),
            PrimaryDispatchDecision::AllowPrimary(_)
        ));

        // After cooldown -> Half-Open allows ONLY 1 single probe; concurrent 2nd request skips!
        let probe = match mgr.enter_primary_at(&rc, "model-a", true, t0 + 61_000) {
            PrimaryDispatchDecision::AllowPrimary(g) => {
                assert!(g.is_probe());
                g
            }
            _ => panic!("expected Half-Open probe"),
        };
        assert!(matches!(
            mgr.enter_primary_at(&rc, "model-a", true, t0 + 61_000),
            PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::CircuitOpen { remaining_sec: 0, .. })
        ));

        // Probe dropped without resolving (e.g. client cancel) -> must release probe lock cleanly!
        drop(probe);
        let probe2 = match mgr.enter_primary_at(&rc, "model-a", true, t0 + 62_000) {
            PrimaryDispatchDecision::AllowPrimary(g) => {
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
    fn primary_overflow_spills_without_tripping_breaker() {
        let mgr = RouteBreakerManager::new();
        let rc = test_route(true, 3, 60, 2);
        let t0 = 1_700_000_000_000i64;

        let g1 = match mgr.enter_primary_at(&rc, "m1", true, t0) {
            PrimaryDispatchDecision::AllowPrimary(g) => g,
            _ => panic!("slot 1 should be allowed"),
        };
        let g2 = match mgr.enter_primary_at(&rc, "m1", true, t0) {
            PrimaryDispatchDecision::AllowPrimary(g) => g,
            _ => panic!("slot 2 should be allowed"),
        };
        // 3rd concurrent request overflows smoothly to fallback
        match mgr.enter_primary_at(&rc, "m1", true, t0) {
            PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::PrimaryOverflow { inflight, limit }) => {
                assert_eq!(inflight, 2);
                assert_eq!(limit, 2);
            }
            _ => panic!("expected PrimaryOverflow"),
        }
        let snap = mgr.snapshot_for_route_at("/test", t0);
        assert_eq!(snap.primary_inflight, 2);
        assert_eq!(snap.primary_overflow_count, 1);
        assert!(snap.open_breakers.is_empty());

        // Release slot 1 -> next request enters primary again
        drop(g1);
        assert!(matches!(
            mgr.enter_primary_at(&rc, "m1", true, t0),
            PrimaryDispatchDecision::AllowPrimary(_)
        ));
        drop(g2);
        assert_eq!(mgr.snapshot_for_route_at("/test", t0).primary_inflight, 0);
    }

    #[test]
    fn manual_reset_clears_open_breaker() {
        let mgr = RouteBreakerManager::new();
        let t0 = 1_700_000_000_000i64;
        let _ = mgr.record_failure_at("/test", "Test", "m1", false, 1, 600, 503, "down", t0);
        assert_eq!(mgr.snapshot_for_route_at("/test", t0 + 1_000).open_breakers.len(), 1);
        assert_eq!(mgr.reset(Some("/test"), Some("m1")), 1);
        assert!(mgr.snapshot_for_route_at("/test", t0 + 1_000).open_breakers.is_empty());
    }

    #[test]
    fn per_model_resilience_overrides_cap_threshold_and_disable() {
        use crate::config::RouteModelResilienceRule;
        let mgr = RouteBreakerManager::new();
        let mut rc = test_route(true, 5, 1800, 4);
        rc.model_resilience = vec![
            RouteModelResilienceRule {
                model: "*-pro*".into(),
                primary_max_inflight: Some(1),
                circuit_breaker_enabled: Some(true),
                circuit_breaker_threshold: Some(2),
                circuit_breaker_cooldown_sec: Some(120),
            },
            RouteModelResilienceRule {
                model: "*-exempt*".into(),
                primary_max_inflight: Some(0),
                circuit_breaker_enabled: Some(false),
                circuit_breaker_threshold: None,
                circuit_breaker_cooldown_sec: None,
            },
        ];
        let t0 = 1_700_000_000_000i64;

        // Per-model cap = 1 on "gemini-pro": 2nd concurrent request spills even though route cap is 4!
        let g1 = match mgr.enter_primary_at(&rc, "gemini-pro", true, t0) {
            PrimaryDispatchDecision::AllowPrimary(g) => g,
            _ => panic!("first pro allowed"),
        };
        assert!(matches!(
            mgr.enter_primary_at(&rc, "gemini-pro", true, t0),
            PrimaryDispatchDecision::SkipToFallback(PrimarySkipReason::PrimaryOverflow { inflight: 1, limit: 1 })
        ));
        // Another model is unaffected by gemini-pro's per-model cap
        let g_other = match mgr.enter_primary_at(&rc, "gemini-flash", true, t0) {
            PrimaryDispatchDecision::AllowPrimary(g) => g,
            _ => panic!("flash allowed"),
        };
        drop(g_other);
        // 2 failures (override threshold=2, not route default 5) trip breaker with 120s cooldown
        assert!(g1.record_failure(5, 1800, 429, "quota").is_none());
        let g2 = match mgr.enter_primary_at(&rc, "gemini-pro", true, t0) {
            PrimaryDispatchDecision::AllowPrimary(g) => g,
            _ => panic!("second pro allowed"),
        };
        let ev = g2.record_failure(5, 1800, 429, "quota").unwrap();
        assert_eq!(ev.kind, "circuit_open");
        assert!(ev.summary.contains("2 分钟"));

        // Exempt model: circuit_breaker_enabled=false never trips even after repeated failures
        for _ in 0..6 {
            let ge = match mgr.enter_primary_at(&rc, "gemini-exempt", true, t0) {
                PrimaryDispatchDecision::AllowPrimary(g) => g,
                _ => panic!("exempt model always allowed"),
            };
            assert!(ge.record_failure(5, 1800, 503, "err").is_none());
        }
    }
}
