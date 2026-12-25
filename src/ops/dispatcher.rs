use crate::config::{RouteConfig, RouteKind, RouteUpstreamEntry};
use crate::ops::circuit::{BreakerEvent, UpstreamLeaseDecision, UpstreamLeaseGuard, UpstreamSkipReason};
use crate::ops::poller::{mask_origin_display, PoolConfigEntry};
use crate::ops::OpsState;
use crate::rules::RuleDef;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Debug, Clone)]
struct CandidateMeta {
    entry: RouteUpstreamEntry,
    entry_id: String,
    priority: u32,
    weight: u32,
    pool_id: Option<String>,
    pool_max_inflight: usize,
    origin: String,
    api_key: String,
    label: String,
    is_commercial_relay: bool,
    self_pool_semantics: bool,
    model_map: HashMap<String, String>,
    has_slot_limit: bool,
    available_slots: u64,
    active_accounts: u64,
    degraded: bool,
}

pub struct ResolvedUpstreamTarget {
    pub entry_id: String,
    pub priority: u32,
    pub is_top_tier: bool,
    pub pool_id: Option<String>,
    pub pool_max_inflight: usize,
    pub origin: String,
    pub api_key: String,
    pub label: String,
    pub is_commercial_relay: bool,
    pub self_pool_semantics: bool,
    pub model_map: HashMap<String, String>,
    pub entry: RouteUpstreamEntry,
    pub lease: UpstreamLeaseGuard,
}

impl ResolvedUpstreamTarget {
    pub fn record_success(self) -> Option<BreakerEvent> {
        self.lease.record_success()
    }

    pub fn record_neutral(self) -> Option<BreakerEvent> {
        self.lease.record_neutral()
    }

    pub fn should_trip_circuit(&self, status: u16, rule: &RuleDef, body_text: &str, model: &str) -> bool {
        if !self.lease.cb_enabled() {
            return false;
        }
        if status == 451 || crate::relay::banana_models::is_upstream_safety_block(body_text) {
            return false;
        }
        if !self.lease.cb_status().is_empty() {
            return self.lease.cb_status().contains(&status);
        }
        if status == 0 {
            return true;
        }
        rule.failover.should_retry_on_error(status, body_text, model)
    }

    pub fn finish_circuit_guard(
        self,
        ops: &OpsState,
        site: &str,
        status: u16,
        rule: &RuleDef,
        trip_text: &str,
        summary_text: &str,
        model: &str,
    ) {
        let ev: Option<BreakerEvent> = if (200..300).contains(&status) {
            self.lease.record_success()
        } else if self.should_trip_circuit(status, rule, trip_text, model) {
            self.lease.record_failure(status, summary_text)
        } else {
            self.lease.record_neutral()
        };
        if let Some(ev) = ev {
            ops.push_event_for_site(site, ev.kind, &ev.summary);
        }
    }
}

pub struct UpstreamDispatchPlan {
    ops: Arc<OpsState>,
    route_cfg: RouteConfig,
    entries: Vec<RouteUpstreamEntry>,
    top_priority: u32,
    model_name: String,
    is_gemini_dual: bool,
    allow_cascade: bool,
    tried_entry_ids: HashSet<String>,
    tried_origins: Vec<String>,
    skipped_reasons: Vec<UpstreamSkipReason>,
    attempt_count: usize,
}

impl UpstreamDispatchPlan {
    pub fn top_priority(&self) -> u32 {
        self.top_priority
    }

    pub fn attempt_count(&self) -> usize {
        self.attempt_count
    }

    pub fn skipped_reasons(&self) -> &[UpstreamSkipReason] {
        &self.skipped_reasons
    }

    pub fn had_skip(&self) -> bool {
        !self.skipped_reasons.is_empty()
    }

    pub fn has_lower_tiers(&self) -> bool {
        self.entries.iter().any(|e| e.enabled && e.effective_priority() > self.top_priority)
    }

    pub fn entries(&self) -> &[RouteUpstreamEntry] {
        &self.entries
    }

    pub fn any_lower_tier_accepts(&self, status_code: Option<u16>, reason_text: &str) -> bool {
        self.entries.iter().any(|e| {
            e.enabled
                && !e.is_empty_target()
                && !self.tried_entry_ids.contains(&e.id)
                && e.allows_trigger(status_code, reason_text)
        })
    }

    pub fn any_lower_tier_explicitly_matches(&self, status_code: Option<u16>, reason_text: &str) -> bool {
        self.entries.iter().any(|e| {
            e.enabled
                && !e.is_empty_target()
                && !self.tried_entry_ids.contains(&e.id)
                && e.explicitly_matches_trigger(status_code, reason_text)
        })
    }

    pub fn mark_origin_tried(&mut self, origin: &str) {
        let clean = origin.trim().trim_end_matches('/').to_string();
        if clean.is_empty() {
            return;
        }
        if !self.tried_origins.iter().any(|o| o.eq_ignore_ascii_case(&clean)) {
            self.tried_origins.push(clean.clone());
        }
        let pools_cfg = self.ops.pools_cfg.read();
        for e in &self.entries {
            if !e.origin.trim().is_empty()
                && e.origin.trim().trim_end_matches('/').eq_ignore_ascii_case(&clean)
            {
                self.tried_entry_ids.insert(e.id.clone());
            } else if !e.pool_id.trim().is_empty() {
                if let Some(pe) = pools_cfg
                    .iter()
                    .find(|p| p.id == e.pool_id.trim() || p.name.eq_ignore_ascii_case(e.pool_id.trim()))
                {
                    if pe.effective_relay_origin().eq_ignore_ascii_case(&clean) {
                        self.tried_entry_ids.insert(e.id.clone());
                    }
                }
            }
        }
    }

    pub fn mark_entry_tried(&mut self, entry_id: &str) {
        if !entry_id.trim().is_empty() {
            self.tried_entry_ids.insert(entry_id.trim().to_string());
        }
    }

    /// Selects and leases the next eligible upstream target across ordered priority tiers.
    /// Within the same priority tier, candidates load-balance by `weight` (or live free slots when
    /// all candidates are equal-weight account pools with slot telemetry).
    pub fn next_target(
        &mut self,
        trigger_status: Option<u16>,
        trigger_reason: &str,
        prev_key: Option<&str>,
        allow_lower_tiers: bool,
    ) -> Option<ResolvedUpstreamTarget> {
        let effective_cascade = self.allow_cascade && allow_lower_tiers;
        let mut priorities: Vec<u32> = self
            .entries
            .iter()
            .filter(|e| e.enabled && !e.is_empty_target())
            .map(|e| e.effective_priority())
            .collect();
        priorities.sort_unstable();
        priorities.dedup();

        let is_error_cascade = trigger_status.is_some() || !trigger_reason.trim().is_empty();

        for (p_idx, &pri) in priorities.iter().enumerate() {
            let is_top = pri == self.top_priority;
            if !is_top && !effective_cascade {
                break;
            }

            let mut tier_cands = self.resolve_tier_candidates(
                pri,
                is_error_cascade,
                trigger_status,
                trigger_reason,
                prev_key,
                !is_top,
            );
            if tier_cands.is_empty() {
                continue;
            }

            let has_later_tier = effective_cascade
                && priorities[p_idx + 1..].iter().any(|&later_pri| {
                    !self
                        .resolve_tier_candidates(
                            later_pri,
                            is_error_cascade,
                            trigger_status,
                            trigger_reason,
                            prev_key,
                            true,
                        )
                        .is_empty()
                });

            // Partition healthy vs degraded relays within this tier
            while !tier_cands.is_empty() {
                let healthy_indices: Vec<usize> = tier_cands
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| if !c.degraded { Some(i) } else { None })
                    .collect();
                let active_pool: Vec<usize> = if !healthy_indices.is_empty() {
                    healthy_indices
                } else {
                    (0..tier_cands.len()).collect()
                };

                let chosen_pos = self.pick_within_tier(&tier_cands, &active_pool);
                let cand = tier_cands.remove(chosen_pos);
                let has_other_candidates = !tier_cands.is_empty() || has_later_tier;

                match self.ops.breakers.enter_upstream_entry(
                    &self.route_cfg,
                    &cand.entry,
                    &cand.entry_id,
                    &cand.label,
                    is_top,
                    cand.pool_id.as_deref(),
                    cand.pool_max_inflight,
                    &self.model_name,
                    has_other_candidates,
                ) {
                    UpstreamLeaseDecision::Acquired(lease) => {
                        self.tried_entry_ids.insert(cand.entry_id.clone());
                        self.mark_origin_tried(&cand.origin);
                        self.attempt_count += 1;
                        return Some(ResolvedUpstreamTarget {
                            entry_id: cand.entry_id,
                            priority: cand.priority,
                            is_top_tier: is_top,
                            pool_id: cand.pool_id,
                            pool_max_inflight: cand.pool_max_inflight,
                            origin: cand.origin,
                            api_key: cand.api_key,
                            label: cand.label,
                            is_commercial_relay: cand.is_commercial_relay,
                            self_pool_semantics: cand.self_pool_semantics,
                            model_map: cand.model_map,
                            entry: cand.entry,
                            lease,
                        });
                    }
                    UpstreamLeaseDecision::Skipped(reason) => {
                        self.tried_entry_ids.insert(cand.entry_id.clone());
                        self.skipped_reasons.push(reason);
                    }
                }
            }
        }
        None
    }

    fn pick_within_tier(&self, all: &[CandidateMeta], indices: &[usize]) -> usize {
        if indices.len() <= 1 {
            return indices[0];
        }
        let rr = self.ops.pool_rr_cursor.fetch_add(1, Ordering::Relaxed);
        let first_w = all[indices[0]].weight;
        let all_same_weight = indices.iter().all(|&i| all[i].weight == first_w);
        let all_have_slots = indices.iter().all(|&i| all[i].has_slot_limit);

        if all_same_weight && all_have_slots {
            // Equal-weight account pools with live slot telemetry: automatically prefer most available slots.
            let n = indices.len();
            let mut best = indices[0];
            let mut best_score = (0u64, 0u64, 0usize);
            for (pos, &idx) in indices.iter().enumerate() {
                let c = &all[idx];
                let tie = n - ((pos + n - (rr % n)) % n);
                let score = (c.available_slots, c.active_accounts, tie);
                if pos == 0 || score > best_score {
                    best_score = score;
                    best = idx;
                }
            }
            return best;
        }

        let total_w: u64 = indices.iter().map(|&i| all[i].weight.clamp(1, 100) as u64).sum();
        if total_w > 0 {
            let mut slot = (rr as u64) % total_w;
            for &idx in indices {
                let w = all[idx].weight.clamp(1, 100) as u64;
                if slot < w {
                    return idx;
                }
                slot -= w;
            }
        }
        indices[rr % indices.len()]
    }

    fn resolve_tier_candidates(
        &self,
        pri: u32,
        is_error_cascade: bool,
        trigger_status: Option<u16>,
        trigger_reason: &str,
        prev_key: Option<&str>,
        allow_global_fallback_key: bool,
    ) -> Vec<CandidateMeta> {
        let pools_cfg = self.ops.pools_cfg.read();
        let snaps = self.ops.pool_snaps.read();
        let mut out = Vec::new();

        for entry in &self.entries {
            if !entry.enabled || entry.is_empty_target() || entry.effective_priority() != pri {
                continue;
            }
            if self.tried_entry_ids.contains(&entry.id) {
                continue;
            }
            if !self.model_name.trim().is_empty()
                && !entry.matches_model(&self.model_name, &self.ops.cfg, self.is_gemini_dual)
            {
                continue;
            }
            if is_error_cascade && !entry.allows_trigger(trigger_status, trigger_reason) {
                continue;
            }

            if !entry.pool_id.trim().is_empty() {
                let pid_q = entry.pool_id.trim();
                let Some(pe) = pools_cfg
                    .iter()
                    .find(|p| p.enabled && (p.id == pid_q || p.name.eq_ignore_ascii_case(pid_q)))
                else {
                    continue;
                };
                let eff_orig = pe.effective_relay_origin();
                if eff_orig.is_empty()
                    || self.tried_origins.iter().any(|ex| ex.eq_ignore_ascii_case(&eff_orig))
                {
                    continue;
                }
                let mut merged_map = pe.model_map.clone();
                for (k, v) in &entry.model_map {
                    merged_map.insert(k.clone(), v.clone());
                }
                let is_top_tier = pri == self.top_priority;
                if !self.model_name.trim().is_empty() && !is_top_tier {
                    if !pe.allows_model(&self.model_name, &self.ops.cfg, self.is_gemini_dual) {
                        continue;
                    }
                    let map_opt = if merged_map.is_empty() { None } else { Some(&merged_map) };
                    if !pe.has_explicit_model_allowlist()
                        && !self.ops.origin_supports_model_with_map(
                            &eff_orig,
                            &self.model_name,
                            self.is_gemini_dual,
                            map_opt,
                        )
                    {
                        continue;
                    }
                } else if !self.model_name.trim().is_empty() && pe.has_explicit_model_allowlist() {
                    if !pe.allows_model(&self.model_name, &self.ops.cfg, self.is_gemini_dual) {
                        continue;
                    }
                }
                let (has_slot_limit, available_slots, active_accounts, degraded) =
                    if let Some(sn) = snaps.get(&pe.id) {
                        if !sn.connected {
                            if pe.is_relay_upstream() || sn.accounts.total == 0 {
                                (false, 0, 0, true)
                            } else {
                                continue;
                            }
                        } else if sn.concurrency.slot_limit > 0 && sn.concurrency.available_slots == 0 {
                            continue;
                        } else if sn.accounts.total > 0 && sn.accounts.active == 0 {
                            continue;
                        } else {
                            (
                                sn.concurrency.slot_limit > 0,
                                sn.concurrency.available_slots,
                                sn.accounts.active,
                                false,
                            )
                        }
                    } else {
                        (false, 0, 0, false)
                    };

                let is_comm = pe.is_commercial_api_relay();
                let lbl = if !entry.label.trim().is_empty() {
                    entry.label.trim().to_string()
                } else {
                    pe.name.clone()
                };
                out.push(CandidateMeta {
                    entry: entry.clone(),
                    entry_id: entry.id.clone(),
                    priority: pri,
                    weight: entry.effective_weight(),
                    pool_id: Some(pe.id.clone()),
                    pool_max_inflight: pe.max_inflight,
                    origin: eff_orig,
                    api_key: pe.effective_relay_key(),
                    label: lbl,
                    is_commercial_relay: is_comm,
                    self_pool_semantics: entry.self_pool_semantics && !is_comm,
                    model_map: merged_map,
                    has_slot_limit,
                    available_slots,
                    active_accounts,
                    degraded,
                });
            } else {
                let orig = entry.origin.trim().trim_end_matches('/').to_string();
                if orig.is_empty() || self.tried_origins.iter().any(|ex| ex.eq_ignore_ascii_case(&orig)) {
                    continue;
                }
                let matched_pool: Option<&PoolConfigEntry> = pools_cfg
                    .iter()
                    .find(|e| e.enabled && e.effective_relay_origin().eq_ignore_ascii_case(&orig));
                let mut merged_map = matched_pool.map(|p| p.model_map.clone()).unwrap_or_default();
                for (k, v) in &entry.model_map {
                    merged_map.insert(k.clone(), v.clone());
                }
                let map_opt = if merged_map.is_empty() { None } else { Some(&merged_map) };
                let explicit_pool_allow = matched_pool.map_or(false, |p| {
                    p.has_explicit_model_allowlist()
                        && p.allows_model(&self.model_name, &self.ops.cfg, self.is_gemini_dual)
                });
                let is_top_tier = pri == self.top_priority;
                if !is_top_tier
                    && !self.model_name.trim().is_empty()
                    && !explicit_pool_allow
                    && !self.ops.origin_supports_model_with_map(
                        &orig,
                        &self.model_name,
                        self.is_gemini_dual,
                        map_opt,
                    )
                {
                    continue;
                }
                let is_comm = matched_pool.map_or(false, |p| p.is_commercial_api_relay());
                let eff_self_pool = entry.self_pool_semantics && !is_comm;
                let key = if !entry.api_key.trim().is_empty() {
                    entry.api_key.trim().to_string()
                } else if let Some(pk) = matched_pool
                    .map(|p| p.effective_relay_key())
                    .filter(|k| !k.is_empty())
                {
                    pk
                } else if allow_global_fallback_key && eff_self_pool {
                    self.ops.cfg.pick_fallback_key(prev_key).unwrap_or_default()
                } else {
                    String::new()
                };
                let lbl = if !entry.label.trim().is_empty() {
                    entry.label.trim().to_string()
                } else if let Some(p) = matched_pool {
                    p.name.clone()
                } else {
                    mask_origin_display(&orig, "")
                };
                out.push(CandidateMeta {
                    entry: entry.clone(),
                    entry_id: entry.id.clone(),
                    priority: pri,
                    weight: entry.effective_weight(),
                    pool_id: matched_pool.map(|p| p.id.clone()),
                    pool_max_inflight: matched_pool.map_or(0, |p| p.max_inflight),
                    origin: orig,
                    api_key: key,
                    label: lbl,
                    is_commercial_relay: is_comm,
                    self_pool_semantics: eff_self_pool,
                    model_map: merged_map,
                    has_slot_limit: false,
                    available_slots: 0,
                    active_accounts: 0,
                    degraded: false,
                });
            }
        }
        out
    }
}

impl OpsState {
    /// Returns the route's unified flat upstream table (`priority 1 -> 2 -> 3 ...`).
    /// When `rc.upstreams` is populated, uses it directly; otherwise synthesizes an equivalent
    /// table transparently from legacy `primary_*` + `fallback_chain` / `fallback_*` fields.
    pub fn effective_upstreams(&self, rc: &RouteConfig) -> Vec<RouteUpstreamEntry> {
        if !rc.upstreams.is_empty() {
            let mut out: Vec<RouteUpstreamEntry> = rc
                .upstreams
                .iter()
                .enumerate()
                .filter(|(_, u)| u.enabled && !u.is_empty_target())
                .map(|(i, u)| {
                    let mut c = u.clone();
                    c.id = u.effective_id(i);
                    c.priority = u.effective_priority();
                    c.weight = u.effective_weight();
                    c
                })
                .collect();
            out.sort_by_key(|u| u.priority);
            return out;
        }

        // Legacy compatibility synthesis (100% zero-config backward compatibility)
        let mut out: Vec<RouteUpstreamEntry> = Vec::new();
        let route_mm: HashMap<String, String> = rc
            .model_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        if !rc.primary_pools.is_empty() {
            for (i, pid) in rc.primary_pools.iter().enumerate() {
                if pid.trim().is_empty() {
                    continue;
                }
                let w = rc
                    .primary_pool_weights
                    .get(pid)
                    .copied()
                    .unwrap_or(1)
                    .clamp(1, 100);
                out.push(RouteUpstreamEntry {
                    id: format!("u_p_{}", i + 1),
                    priority: 1,
                    weight: w,
                    pool_id: pid.trim().to_string(),
                    max_inflight: rc.primary_max_inflight,
                    circuit_breaker_enabled: rc.circuit_breaker_enabled,
                    model_map: route_mm.clone(),
                    self_pool_semantics: rc.is_self_pool,
                    enabled: true,
                    ..Default::default()
                });
            }
        } else if !rc.primary_origin.trim().is_empty() {
            out.push(RouteUpstreamEntry {
                id: "u_p_1".into(),
                priority: 1,
                weight: 1,
                origin: rc.primary_origin.trim().trim_end_matches('/').to_string(),
                max_inflight: rc.primary_max_inflight,
                circuit_breaker_enabled: rc.circuit_breaker_enabled,
                model_map: route_mm,
                self_pool_semantics: rc.is_self_pool,
                enabled: true,
                ..Default::default()
            });
        }

        let legacy_chain = self.configured_fallback_chain(rc);
        for (s_idx, st) in legacy_chain.into_iter().enumerate() {
            if !st.enabled || st.is_empty_target() {
                continue;
            }
            let pri = (s_idx as u32) + 2;
            if !st.pools.is_empty() {
                for (j, pid) in st.pools.iter().enumerate() {
                    if pid.trim().is_empty() {
                        continue;
                    }
                    let w = st.pool_weights.get(pid).copied().unwrap_or(1).clamp(1, 100);
                    out.push(RouteUpstreamEntry {
                        id: format!("u_f_{}_{}", s_idx + 1, j + 1),
                        priority: pri,
                        weight: w,
                        pool_id: pid.trim().to_string(),
                        label: st.label.clone(),
                        models: st.models.clone(),
                        model_map: st.model_map.clone(),
                        retry_status: st.retry_status.clone(),
                        abort_status: st.abort_status.clone(),
                        retry_keywords: st.retry_keywords.clone(),
                        abort_keywords: st.abort_keywords.clone(),
                        self_pool_semantics: st.self_pool_semantics,
                        enabled: st.enabled,
                        ..Default::default()
                    });
                }
            } else if !st.origin.trim().is_empty() {
                out.push(RouteUpstreamEntry {
                    id: format!("u_f_{}", s_idx + 1),
                    priority: pri,
                    weight: 1,
                    origin: st.origin.trim().trim_end_matches('/').to_string(),
                    api_key: st.api_key.clone(),
                    has_api_key: st.has_api_key,
                    label: st.label.clone(),
                    models: st.models.clone(),
                    model_map: st.model_map.clone(),
                    retry_status: st.retry_status.clone(),
                    abort_status: st.abort_status.clone(),
                    retry_keywords: st.retry_keywords.clone(),
                    abort_keywords: st.abort_keywords.clone(),
                    self_pool_semantics: st.self_pool_semantics,
                    enabled: st.enabled,
                    ..Default::default()
                });
            }
        }
        out
    }

    /// Creates a unified per-request dispatch plan for any protocol handler.
    pub fn begin_upstream_dispatch(
        self: &Arc<Self>,
        route_cfg: &RouteConfig,
        model_name: &str,
        allow_cascade: bool,
    ) -> UpstreamDispatchPlan {
        let entries = self.effective_upstreams(route_cfg);
        let top_priority = entries
            .iter()
            .map(|e| e.effective_priority())
            .min()
            .unwrap_or(1);
        UpstreamDispatchPlan {
            ops: self.clone(),
            route_cfg: route_cfg.clone(),
            entries,
            top_priority,
            model_name: model_name.trim().to_string(),
            is_gemini_dual: matches!(route_cfg.kind, RouteKind::GeminiDual),
            allow_cascade,
            tried_entry_ids: HashSet::new(),
            tried_origins: Vec::new(),
            skipped_reasons: Vec::new(),
            attempt_count: 0,
        }
    }

    /// Synthesizes legacy `FallbackChainStep` tiers for lower priorities (`priority > top_priority`)
    /// so existing telemetry cards, route capability checks, and shrink-redraw keep working seamlessly
    /// even when a route is configured exclusively via unified `rc.upstreams`.
    pub(crate) fn fallback_steps_from_upstreams(&self, rc: &RouteConfig) -> Vec<crate::config::FallbackChainStep> {
        let entries = self.effective_upstreams(rc);
        let Some(top_pri) = entries.iter().map(|e| e.effective_priority()).min() else {
            return Vec::new();
        };
        let mut by_pri: BTreeMap<u32, Vec<&RouteUpstreamEntry>> = BTreeMap::new();
        for e in &entries {
            if e.effective_priority() > top_pri {
                by_pri.entry(e.effective_priority()).or_default().push(e);
            }
        }
        let mut steps = Vec::new();
        for (_, group) in by_pri {
            let all_pools = group.iter().all(|e| !e.pool_id.trim().is_empty());
            if all_pools && group.len() >= 1 {
                let mut weights = BTreeMap::new();
                let mut pools = Vec::new();
                for e in &group {
                    pools.push(e.pool_id.clone());
                    if e.effective_weight() != 1 || group.len() >= 2 {
                        weights.insert(e.pool_id.clone(), e.effective_weight());
                    }
                }
                let first = group[0];
                steps.push(crate::config::FallbackChainStep {
                    pools,
                    lb_mode: if group.len() >= 2 { "weighted".into() } else { String::new() },
                    pool_weights: weights,
                    label: if group.len() == 1 { first.label.clone() } else { String::new() },
                    models: first.models.clone(),
                    model_map: first.model_map.clone(),
                    retry_status: first.retry_status.clone(),
                    abort_status: first.abort_status.clone(),
                    retry_keywords: first.retry_keywords.clone(),
                    abort_keywords: first.abort_keywords.clone(),
                    self_pool_semantics: first.self_pool_semantics,
                    enabled: true,
                    ..Default::default()
                });
            } else {
                for e in group {
                    steps.push(crate::config::FallbackChainStep {
                        pools: if e.pool_id.is_empty() { Vec::new() } else { vec![e.pool_id.clone()] },
                        origin: e.origin.clone(),
                        api_key: e.api_key.clone(),
                        has_api_key: e.has_api_key,
                        label: e.label.clone(),
                        models: e.models.clone(),
                        model_map: e.model_map.clone(),
                        retry_status: e.retry_status.clone(),
                        abort_status: e.abort_status.clone(),
                        retry_keywords: e.retry_keywords.clone(),
                        abort_keywords: e.abort_keywords.clone(),
                        self_pool_semantics: e.self_pool_semantics,
                        enabled: e.enabled,
                        ..Default::default()
                    });
                }
            }
        }
        steps
    }
}
