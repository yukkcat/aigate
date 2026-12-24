//! Guest-mode privacy sanitization and anti-inference quantization.
//!
//! Public `/status` and unauthenticated `/ops/stats` responses must never allow
//! external observers to recover request volumes via continued fractions on
//! high-precision success percentages, infer minute-level RPM from `series24h`,
//! rank models by volume, or discover private monitored sites hidden from guests.

use serde_json::{json, Value};
use std::collections::HashSet;

/// Minimum valid requests required before a guest percentage drops below `100%`.
/// Prevents small-denominator recovery (e.g., `1/2 = 50%`, `23/24 = 95.83%`).
pub const GUEST_MIN_VALID_FOR_DEGRADATION: u64 = 20;

/// Quantizes a success ratio into a coarse public tier that resists
/// continued-fraction denominator extraction:
/// - `valid_total < 20` or `ok2xx >= valid_total` -> `100.0`
/// - `99.9% <= rate < 100%` -> `99.9`
/// - `< 99.9%` -> integer floor percentage (`99.0`, `98.0`, ..., `0.0`)
pub fn quantize_guest_pct(ok2xx: u64, valid_total: u64) -> f64 {
    if valid_total < GUEST_MIN_VALID_FOR_DEGRADATION || ok2xx >= valid_total {
        return 100.0;
    }
    let raw = (ok2xx as f64 / valid_total as f64) * 100.0;
    if raw >= 99.9 {
        99.9
    } else {
        raw.floor().clamp(0.0, 99.0)
    }
}

/// Quantizes a pre-computed percentage value (e.g., `uptime24h` hourly bar)
/// into the same coarse tiers (`-1.0` preserved for idle hours).
pub fn quantize_guest_rate_value(raw_pct: f64) -> f64 {
    if raw_pct < 0.0 {
        return -1.0;
    }
    if raw_pct >= 100.0 {
        return 100.0;
    }
    if raw_pct >= 99.9 {
        return 99.9;
    }
    raw_pct.floor().clamp(0.0, 99.0)
}

fn quantize_guest_latency_sec(raw_sec: f64) -> f64 {
    if !raw_sec.is_finite() || raw_sec <= 0.0 {
        0.0
    } else {
        raw_sec.round()
    }
}

fn strip_stat_block(v: &Value, include_model: bool) -> Value {
    let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0);
    let ok2xx = v.get("ok2xx").and_then(|x| x.as_u64()).unwrap_or(0);
    let valid_total = v.get("validTotal").and_then(|x| x.as_u64()).unwrap_or(0);
    let s400 = v.get("s400").and_then(|x| x.as_u64()).unwrap_or(0);
    let s451 = v.get("s451").and_then(|x| x.as_u64()).unwrap_or(0);

    let pct = if valid_total > 0 {
        quantize_guest_pct(ok2xx, valid_total)
    } else if let Some(raw) = v.get("validSuccessPct").and_then(|x| x.as_f64()) {
        quantize_guest_rate_value(raw)
    } else {
        100.0
    };

    let avg_lat = v
        .get("avgLatencySec")
        .and_then(|x| x.as_f64())
        .map(quantize_guest_latency_sec)
        .unwrap_or(0.0);

    let mut m = serde_json::Map::new();
    if include_model {
        if let Some(mn) = v.get("model").and_then(|x| x.as_str()) {
            m.insert("model".into(), Value::String(mn.to_string()));
        }
    }
    m.insert("hasTraffic".into(), Value::Bool(total > 0));
    m.insert("hasValid".into(), Value::Bool(valid_total > 0));
    m.insert(
        "onlyClientFiltered".into(),
        Value::Bool(total > 0 && valid_total == 0 && (s400 + s451) > 0),
    );
    m.insert("validSuccessPct".into(), json!(pct));
    m.insert("avgLatencySec".into(), json!(avg_lat));
    Value::Object(m)
}

/// Coarsens a 1-minute columnar series into 15-minute quantized windows.
/// Omits peak latency outliers and counts so minute-level RPM / continued-fraction
/// denominator inference and single-request latency probing are prevented.
fn coarsen_series_columns(
    len: usize,
    ok_arr: Option<&Vec<Value>>,
    err_arr: Option<&Vec<Value>>,
    rate_arr: Option<&Vec<Value>>,
    lat_arr: Option<&Vec<Value>>,
) -> (Vec<f64>, Vec<f64>) {
    let mut out_rate = vec![-1.0f64; len];
    let mut out_lat = vec![0.0f64; len];
    if len == 0 {
        return (out_rate, out_lat);
    }

    let step = 15usize;
    let mut start = 0usize;
    while start < len {
        let end = (start + step).min(len);
        let mut sum_ok = 0u64;
        let mut sum_err = 0u64;
        let mut has_count_data = false;
        let mut fallback_rates: Vec<f64> = Vec::new();
        let mut lat_sum = 0.0f64;
        let mut lat_cnt = 0u64;

        for idx in start..end {
            if let (Some(oa), Some(ea)) = (ok_arr, err_arr) {
                let o = oa.get(idx).and_then(|v| v.as_u64()).unwrap_or(0);
                let e = ea.get(idx).and_then(|v| v.as_u64()).unwrap_or(0);
                sum_ok += o;
                sum_err += e;
                has_count_data = true;
            } else if let Some(ra) = rate_arr {
                if let Some(r) = ra.get(idx).and_then(|v| v.as_f64()) {
                    if r >= 0.0 {
                        fallback_rates.push(r);
                    }
                }
            }
            if let Some(la) = lat_arr {
                if let Some(l) = la.get(idx).and_then(|v| v.as_f64()) {
                    if l > 0.0 {
                        lat_sum += l;
                        lat_cnt += 1;
                    }
                }
            }
        }

        let blk_rate = if has_count_data {
            let valid = sum_ok + sum_err;
            if valid > 0 {
                quantize_guest_pct(sum_ok, valid)
            } else {
                -1.0
            }
        } else if !fallback_rates.is_empty() {
            let avg = fallback_rates.iter().sum::<f64>() / (fallback_rates.len() as f64);
            quantize_guest_rate_value(avg)
        } else {
            -1.0
        };

        let blk_lat = if lat_cnt > 0 {
            quantize_guest_latency_sec(lat_sum / (lat_cnt as f64))
        } else {
            0.0
        };

        for idx in start..end {
            out_rate[idx] = blk_rate;
            out_lat[idx] = blk_lat;
        }
        start = end;
    }

    (out_rate, out_lat)
}

fn quantize_uptime_array(val: Option<&Value>) -> Value {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return json!([]);
    };
    let out: Vec<Value> = arr
        .iter()
        .map(|item| {
            let r = item.as_f64().unwrap_or(-1.0);
            if r < 0.0 {
                json!(-1)
            } else {
                json!(quantize_guest_rate_value(r))
            }
        })
        .collect();
    Value::Array(out)
}

fn sanitize_uptime24h_for_guest(
    uptime: Option<&Value>,
    valid_models: &HashSet<(String, String)>,
) -> Value {
    let start_min = uptime
        .and_then(|u| u.get("startMin"))
        .cloned()
        .unwrap_or_else(|| json!(0));
    let gen_q = quantize_uptime_array(uptime.and_then(|u| u.get("gen")));

    let mut routes_q = serde_json::Map::new();
    if let Some(rmap) = uptime.and_then(|u| u.get("routes")).and_then(|v| v.as_object()) {
        for (rid, arr) in rmap {
            routes_q.insert(rid.clone(), quantize_uptime_array(Some(arr)));
        }
    }

    let mut models_q = serde_json::Map::new();
    if let Some(mmap) = uptime.and_then(|u| u.get("models")).and_then(|v| v.as_object()) {
        for (rid, m_obj) in mmap {
            let mut inner = serde_json::Map::new();
            if let Some(m_inner) = m_obj.as_object() {
                for (m_name, arr) in m_inner {
                    if valid_models.contains(&(rid.clone(), m_name.clone())) {
                        inner.insert(m_name.clone(), quantize_uptime_array(Some(arr)));
                    }
                }
            }
            models_q.insert(rid.clone(), Value::Object(inner));
        }
    }

    json!({
        "startMin": start_min,
        "gen": gen_q,
        "routes": Value::Object(routes_q),
        "models": Value::Object(models_q),
    })
}

/// Produces a strictly privacy-hardened snapshot safe for public `/status` visitors.
pub fn sanitize_snapshot_for_guest(snap: Value, hidden_sites: &[String]) -> Value {
    let hidden_set: HashSet<String> = hidden_sites
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let monitor_sites: Vec<Value> = snap
        .get("monitorSites")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|s| {
                    let sid = s.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_ascii_lowercase();
                    !hidden_set.contains(&sid)
                })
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

    // Collect models that had at least one valid (non-client-filtered) call in 24H (or 1H fallback)
    // so phantom/invalid model names rejected solely by 400/451 never pollute public /status.
    let mut valid_models: HashSet<(String, String)> = HashSet::new();
    let ref_win = snap
        .pointer("/windows/h24/routes")
        .or_else(|| snap.pointer("/windows/h1/routes"))
        .and_then(|v| v.as_object());
    if let Some(r_obj) = ref_win {
        for (rid, rv) in r_obj {
            if let Some(marr) = rv.get("models").and_then(|v| v.as_array()) {
                for mr in marr {
                    let vt = mr.get("validTotal").and_then(|x| x.as_u64()).unwrap_or(0);
                    let hv = mr.get("hasValid").and_then(|x| x.as_bool()).unwrap_or(false);
                    if vt > 0 || hv {
                        if let Some(mn) = mr.get("model").and_then(|x| x.as_str()) {
                            valid_models.insert((rid.clone(), mn.to_string()));
                        }
                    }
                }
            }
        }
    }

    let mut windows_clean = serde_json::Map::new();
    if let Some(w_obj) = snap.get("windows").and_then(|v| v.as_object()) {
        for (wk, wv) in w_obj {
            // Expose only coarse h1 & h24 windows to public guests (strip m5 live activity & today midnight resets)
            if wk != "h1" && wk != "h24" {
                continue;
            }
            let gen_clean = wv
                .get("gen")
                .map(|g| strip_stat_block(g, false))
                .unwrap_or_else(|| {
                    json!({
                        "hasTraffic": false,
                        "hasValid": false,
                        "onlyClientFiltered": false,
                        "validSuccessPct": 100.0,
                        "avgLatencySec": 0.0
                    })
                });
            let mut routes_clean = serde_json::Map::new();
            if let Some(r_obj) = wv.get("routes").and_then(|v| v.as_object()) {
                for (rid, rv) in r_obj {
                    let mut rc = strip_stat_block(rv, false);
                    let mut models_clean: Vec<Value> = rv
                        .get("models")
                        .and_then(|v| v.as_array())
                        .map(|marr| {
                            marr.iter()
                                .filter(|mr| {
                                    mr.get("model")
                                        .and_then(|x| x.as_str())
                                        .map(|mn| valid_models.contains(&(rid.clone(), mn.to_string())))
                                        .unwrap_or(false)
                                })
                                .map(|mr| strip_stat_block(mr, true))
                                .collect()
                        })
                        .unwrap_or_default();
                    // Sort alphabetically to eliminate traffic-volume rank leakage
                    models_clean.sort_by(|a, b| {
                        let am = a.get("model").and_then(|v| v.as_str()).unwrap_or("");
                        let bm = b.get("model").and_then(|v| v.as_str()).unwrap_or("");
                        am.cmp(bm)
                    });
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

    let series_len = snap
        .pointer("/series24h/len")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let (gen_rate_q, gen_lat_q) = coarsen_series_columns(
        series_len,
        snap.pointer("/series24h/ok").and_then(|v| v.as_array()),
        snap.pointer("/series24h/err").and_then(|v| v.as_array()),
        snap.pointer("/series24h/rate").and_then(|v| v.as_array()),
        snap.pointer("/series24h/latGen").and_then(|v| v.as_array()),
    );

    let mut by_grp_clean = serde_json::Map::new();
    if let Some(bg) = snap.pointer("/series24h/byGroup").and_then(|v| v.as_object()) {
        for (gid, gv) in bg {
            let (gr, gl) = coarsen_series_columns(
                series_len,
                gv.get("ok").and_then(|v| v.as_array()),
                gv.get("err").and_then(|v| v.as_array()),
                gv.get("rate").and_then(|v| v.as_array()),
                gv.get("lat").and_then(|v| v.as_array()),
            );
            by_grp_clean.insert(
                gid.clone(),
                json!({
                    "label": gv.get("label").and_then(|x| x.as_str()).unwrap_or(gid),
                    "rate": gr,
                    "lat": gl,
                }),
            );
        }
    }
    let series_clean = json!({
        "startMin": snap.pointer("/series24h/startMin").cloned().unwrap_or_else(|| json!(0)),
        "len": series_len,
        "rate": gen_rate_q,
        "latGen": gen_lat_q,
        "byGroup": Value::Object(by_grp_clean),
    });

    json!({
        "ok": true,
        "guestMode": true,
        "site": snap.get("site").cloned().unwrap_or_else(|| json!("all")),
        "service": snap.get("service").cloned().unwrap_or_else(|| json!("aigate")),
        "version": "",
        "buildId": "",
        "serverTimeCst": snap.get("serverTimeCst").cloned().unwrap_or_else(|| json!("--")),
        "monitorSites": monitor_sites,
        "routeCatalog": route_catalog,
        "siteBadges": {},
        "controls": { "guestModeEnabled": true },
        "accountPools": { "pools": [], "globalSummary": {}, "siteSummary": {} },
        "concurrency": {},
        "windows": Value::Object(windows_clean),
        "uptime24h": sanitize_uptime24h_for_guest(snap.get("uptime24h"), &valid_models),
        "series24h": series_clean,
        "recentEvents": [],
        "shrinkRecords": [],
    })
}

/// Returns an empty guest snapshot when every monitored site is hidden from guests.
pub fn empty_guest_snapshot(service: &str, server_time_cst: &str) -> Value {
    json!({
        "ok": true,
        "guestMode": true,
        "site": "all",
        "service": service,
        "version": "",
        "buildId": "",
        "serverTimeCst": server_time_cst,
        "monitorSites": [],
        "routeCatalog": [],
        "siteBadges": {},
        "controls": { "guestModeEnabled": true },
        "accountPools": { "pools": [], "globalSummary": {}, "siteSummary": {} },
        "concurrency": {},
        "windows": {},
        "uptime24h": { "startMin": 0, "gen": [], "routes": {}, "models": {} },
        "series24h": { "startMin": 0, "len": 0, "rate": [], "latGen": [], "byGroup": {} },
        "recentEvents": [],
        "shrinkRecords": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_defeats_small_n_and_continued_fractions() {
        assert_eq!(quantize_guest_pct(0, 0), 100.0);
        assert_eq!(quantize_guest_pct(10, 19), 100.0);
        assert_eq!(quantize_guest_pct(23, 24), 95.0);
        assert_eq!(quantize_guest_pct(999, 1000), 99.9);
        assert_eq!(quantize_guest_pct(9999, 10000), 99.9);
        assert_eq!(quantize_guest_pct(1000, 1000), 100.0);
        assert_eq!(quantize_guest_pct(9909, 10000), 99.0);
    }

    #[test]
    fn guest_sanitizer_hides_sites_sorts_alphabetically_and_coarsens_series() {
        let mut ok_vec = vec![json!(0); 120];
        let mut err_vec = vec![json!(0); 120];
        let mut rate_vec = vec![json!(-1.0); 120];
        let mut lat_vec = vec![json!(0.0); 120];
        let mut max_vec = vec![json!(0.0); 120];
        // Minute 5 in hour 0 has 999 ok + 1 err -> 99.9% in minute 5
        ok_vec[5] = json!(999);
        err_vec[5] = json!(1);
        rate_vec[5] = json!(99.9);
        lat_vec[5] = json!(22.4);
        max_vec[5] = json!(58.7);
        // Minute 65 in hour 1 has 10 ok + 2 err (valid=12 < 20) -> must quantize to 100.0
        ok_vec[65] = json!(10);
        err_vec[65] = json!(2);
        rate_vec[65] = json!(83.3);
        lat_vec[65] = json!(11.2);
        max_vec[65] = json!(14.8);

        let snap = json!({
            "site": "all",
            "service": "aigate",
            "version": "0.1.5",
            "buildId": "0.1.5",
            "serverTimeCst": "2026-12-20 04:00:00",
            "monitorSites": [
                { "id": "dedicated", "name": "Private Line", "provider": "new-api", "connected": true },
                { "id": "api", "name": "Public API", "provider": "new-api", "connected": true }
            ],
            "routeCatalog": [],
            "windows": {
                "m5": {
                    "gen": { "total": 5, "ok2xx": 5, "validTotal": 5, "validSuccessPct": 100.0, "avgLatencySec": 12.0, "maxLatencySec": 20.0 },
                    "routes": {}
                },
                "today": {
                    "gen": { "total": 24, "ok2xx": 23, "validTotal": 24, "validSuccessPct": 95.83, "avgLatencySec": 22.3, "maxLatencySec": 58.7 },
                    "routes": {}
                },
                "h1": {
                    "gen": { "total": 24, "ok2xx": 23, "validTotal": 24, "validSuccessPct": 95.83, "avgLatencySec": 22.3, "maxLatencySec": 58.7 },
                    "routes": {
                        "grp_1": {
                            "total": 24, "ok2xx": 23, "validTotal": 24, "validSuccessPct": 95.83, "avgLatencySec": 22.3, "maxLatencySec": 58.7,
                            "models": [
                                { "model": "z-model", "total": 200, "ok2xx": 199, "validTotal": 200, "validSuccessPct": 99.5, "avgLatencySec": 5.4, "maxLatencySec": 9.8 },
                                { "model": "phantom-400", "total": 7, "ok2xx": 0, "validTotal": 0, "s400": 7, "s451": 0, "validSuccessPct": 100.0, "avgLatencySec": 0.0, "maxLatencySec": 0.0 },
                                { "model": "a-model", "total": 10, "ok2xx": 8, "validTotal": 10, "validSuccessPct": 80.0, "avgLatencySec": 3.2, "maxLatencySec": 6.1 }
                            ]
                        }
                    }
                },
                "h24": {
                    "gen": { "total": 24, "ok2xx": 23, "validTotal": 24, "validSuccessPct": 95.83, "avgLatencySec": 22.3, "maxLatencySec": 58.7 },
                    "routes": {
                        "grp_1": {
                            "total": 24, "ok2xx": 23, "validTotal": 24, "validSuccessPct": 95.83, "avgLatencySec": 22.3, "maxLatencySec": 58.7,
                            "models": [
                                { "model": "z-model", "total": 200, "ok2xx": 199, "validTotal": 200, "validSuccessPct": 99.5, "avgLatencySec": 5.4, "maxLatencySec": 9.8 },
                                { "model": "phantom-400", "total": 7, "ok2xx": 0, "validTotal": 0, "s400": 7, "s451": 0, "validSuccessPct": 100.0, "avgLatencySec": 0.0, "maxLatencySec": 0.0 },
                                { "model": "a-model", "total": 10, "ok2xx": 8, "validTotal": 10, "validSuccessPct": 80.0, "avgLatencySec": 3.2, "maxLatencySec": 6.1 }
                            ]
                        }
                    }
                }
            },
            "uptime24h": {
                "startMin": 1000,
                "gen": [99.94, 99.6, 100.0, -1],
                "routes": { "grp_1": [95.83, 100.0] },
                "models": { "grp_1": { "a-model": [99.92, 97.4], "phantom-400": [-1, -1] } },
                "counts": {
                    "gen": [[1666, 1], [249, 1], [100, 0], [0, 0]],
                    "routes": { "grp_1": [[23, 1], [50, 0]] },
                    "models": { "grp_1": { "a-model": [[1249, 1], [37, 1]] } }
                }
            },
            "series24h": {
                "startMin": 1000,
                "len": 120,
                "ok": ok_vec,
                "err": err_vec,
                "rate": rate_vec,
                "latGen": lat_vec,
                "latMax": max_vec,
                "byGroup": {}
            }
        });

        let out = sanitize_snapshot_for_guest(snap, &["dedicated".into()]);
        // Private site hidden
        let sites = out["monitorSites"].as_array().unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0]["id"], "api");
        // Version stripped
        assert_eq!(out["version"], "");
        // Short-window m5 & today stripped; only h1 & h24 exposed
        assert!(out["windows"].get("m5").is_none());
        assert!(out["windows"].get("today").is_none());
        assert!(out["windows"].get("h1").is_some());
        assert!(out["windows"].get("h24").is_some());
        // Quantized window pct + alphabetical model sort + small-N -> 100.0 + peak latency stripped + phantom 400-only model filtered out
        assert_eq!(out["windows"]["h1"]["gen"]["validSuccessPct"], 95.0);
        assert_eq!(out["windows"]["h1"]["gen"]["avgLatencySec"], 22.0);
        assert!(out["windows"]["h1"]["gen"].get("maxLatencySec").is_none());
        let models = out["windows"]["h1"]["routes"]["grp_1"]["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["model"], "a-model");
        assert_eq!(models[0]["validSuccessPct"], 100.0);
        assert_eq!(models[1]["model"], "z-model");
        assert_eq!(models[1]["validSuccessPct"], 99.0);
        // Uptime quantized & phantom model removed & raw hourly counts stripped
        assert_eq!(out["uptime24h"]["gen"], json!([99.9, 99.0, 100.0, -1]));
        assert_eq!(out["uptime24h"]["routes"]["grp_1"], json!([95.0, 100.0]));
        assert!(out["uptime24h"]["models"]["grp_1"].get("phantom-400").is_none());
        assert!(out["uptime24h"]["models"]["grp_1"].get("a-model").is_some());
        assert!(out["uptime24h"].get("counts").is_none());
        // Series coarsened to 15-minute quantized windows & peak latency stripped
        let sr = out["series24h"]["rate"].as_array().unwrap();
        assert_eq!(sr[0], json!(99.9));
        assert_eq!(sr[14], json!(99.9));
        assert_eq!(sr[15], json!(-1.0));
        assert_eq!(sr[60], json!(100.0));
        assert_eq!(sr[74], json!(100.0));
        assert!(out["series24h"].get("ok").is_none());
        assert!(out["series24h"].get("err").is_none());
        assert!(out["series24h"].get("latMax").is_none());
    }
}
