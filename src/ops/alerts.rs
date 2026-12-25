//! Feishu operational alert patrol, incident cooldown tracking, and upstream fault notification.

use super::{IncidentRecord, OpsState};
use crate::ops::feishu::{format_cst_time, now_unix_ms};
use std::sync::Arc;

impl OpsState {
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
        self.push_event_for_site(
            site,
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
                    self.push_event_for_site(&cfg.site, "route_error", &format!("[号池告警] {} / {} {}", site_label, cfg.name, reason));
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
                    self.push_event_for_site(&cfg.site, "feishu_recovery", &format!("[号池恢复] {} / {} 已恢复正常", site_label, cfg.name));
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
                        let excl_codes = crate::config::HealthExcludeMask::from_codes(
                            &self.cfg.controls.read().health_exclude_codes,
                        )
                        .label_codes();
                        let excl_note = if excl_codes.is_empty() {
                            "全量状态码计入失败".to_string()
                        } else {
                            format!("{} 不计入失败", excl_codes)
                        };
                        let card = self.feishu.build_digest_card(
                            tpl,
                            &format!("分组告警 | {} / {}", site_label, label),
                            &format!("实收成功率 {:.1}%", valid_pct),
                            tpl,
                            &kpis,
                            &sections,
                            &format!(
                                "告警时间：{} CST | 同分组 {} 分钟内免重复推送（{}）",
                                format_cst_time(now_ms),
                                policy.group_cooldown_min,
                                excl_note
                            ),
                            &self.dashboard_url(),
                        );
                        let _ = self.feishu.send_card(card).await;
                        let ev_msg = if top_cause_brief.is_empty() {
                            format!("[飞书告警] {} / {} 近5分实收成功率 {:.1}%", site_label, label, valid_pct)
                        } else {
                            format!("[飞书告警] {} / {} 近5分实收成功率 {:.1}% | {}", site_label, label, valid_pct, top_cause_brief)
                        };
                        self.push_event_for_site(sk, "route_error", &ev_msg);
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
                            self.push_event_for_site(sk, "feishu_recovery", &format!("[已恢复] {} / {} 恢复平稳", site_label, label));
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
