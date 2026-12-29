use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use aigate::{bind_reuseport_listener, build_full_gateway_router};
use aigate::config::{
    default_fallback_group_defs, AppConfig, FeishuConfig, R2Config, RouteConfig, RouteKind, RouteUpstreamEntry, RunMode,
    RuntimeControls, UpstreamScrubber,
};
use aigate::media::build_multipart_body;
use aigate::ops::OpsState;
use aigate::r2::MediaStorage;
use aigate::relay::GatewayState;
use aigate::tasks::TaskStore;
use parking_lot::{Mutex, RwLock};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;

/// Build a valid minimal PNG header + IEND with arbitrary width & height so dimension parsers see exact WxH.
fn make_fake_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    // PNG signature
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    // IHDR chunk length = 13
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    out.extend_from_slice(&0u32.to_be_bytes()); // CRC placeholder
    // IEND
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"IEND");
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

#[derive(Clone, Default)]
struct MockUpstreamState {
    primary_mode: Arc<Mutex<String>>,
    fallback_mode: Arc<Mutex<String>>,
    last_primary_path: Arc<Mutex<String>>,
    last_primary_body: Arc<Mutex<Value>>,
    last_fallback_body: Arc<Mutex<Value>>,
    last_codex_body: Arc<Mutex<Value>>,
    last_seedream_body: Arc<Mutex<Value>>,
    primary_hits: Arc<AtomicUsize>,
    fallback_hits: Arc<AtomicUsize>,
}

async fn mock_primary_handler(State(st): State<MockUpstreamState>, req: Request) -> Response {
    st.primary_hits.fetch_add(1, Ordering::Relaxed);
    let path = req.uri().path().to_string();
    *st.last_primary_path.lock() = path.clone();
    let body_bytes = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
    *st.last_primary_body.lock() = parsed.clone();

    let mode = st.primary_mode.lock().clone();
    match mode.as_str() {
        "fail_502" => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": { "message": "upstream secret-vendor.internal:8443 overloaded (502)" }
                })),
            )
                .into_response();
        }
        "fail_451" => {
            return (
                StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                Json(json!({ "error": { "message": "unsafe content" } })),
            )
                .into_response();
        }
        "shrink_1k" => {
            let b64 = B64.encode(make_fake_png(1024, 1024));
            return Json(json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
                    }
                }]
            }))
            .into_response();
        }
        "three_layers" => {
            let p1 = B64.encode(make_fake_png(2048, 2048));
            let p2 = B64.encode(make_fake_png(2048, 2048));
            let p3 = B64.encode(make_fake_png(2048, 2048));
            return Json(json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "inlineData": { "mimeType": "image/png", "data": p1 } },
                            { "inlineData": { "mimeType": "image/png", "data": p2 } },
                            { "inlineData": { "mimeType": "image/png", "data": p3 } }
                        ]
                    }
                }]
            }))
            .into_response();
        }
        _ => {}
    }

    if path.contains(":streamGenerateContent") {
        let b64 = B64.encode(make_fake_png(2048, 2048));
        let chunk = json!({
            "candidates": [{
                "content": {
                    "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
                }
            }]
        });
        let sse = format!("data: {}\n\n", serde_json::to_string(&chunk).unwrap());
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }

    // Enforce Banana 3 real s1 rule: responseModalities must include IMAGE!
    if path.contains("banana-3") {
        let mods = parsed
            .pointer("/generationConfig/responseModalities")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if !mods.is_empty() && !mods.iter().any(|m| m.as_str() == Some("IMAGE")) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": { "code": 400, "message": "Banana 3 responseModalities must include IMAGE" }
                })),
            )
                .into_response();
        }
    }

    let b64 = B64.encode(make_fake_png(2048, 2048));
    if path.contains("/images/") {
        return Json(json!({
            "created": 1700000000,
            "data": [{ "b64_json": b64 }]
        }))
        .into_response();
    }

    Json(json!({
        "candidates": [{
            "content": {
                "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": 312,
            "candidatesTokenCount": 1290,
            "totalTokenCount": 1602,
            "promptTokensDetails": [
                { "modality": "TEXT", "tokenCount": 54 },
                { "modality": "IMAGE", "tokenCount": 258 }
            ]
        }
    }))
    .into_response()
}

async fn mock_fallback_handler(State(st): State<MockUpstreamState>, req: Request) -> Response {
    st.fallback_hits.fetch_add(1, Ordering::Relaxed);
    let path = req.uri().path().to_string();
    let body_bytes = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
    *st.last_fallback_body.lock() = parsed;

    let mode = st.fallback_mode.lock().clone();
    if mode == "fail_503" {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": { "message": "self-pool secret-pool.local:3000 saturated" } })),
        )
            .into_response();
    }

    let b64 = B64.encode(make_fake_png(2048, 2048));
    if path.contains("/images/") {
        return Json(json!({
            "created": 1700000001,
            "data": [{ "b64_json": b64 }]
        }))
        .into_response();
    }
    Json(json!({
        "candidates": [{
            "content": {
                "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": 312,
            "candidatesTokenCount": 1290,
            "totalTokenCount": 1602,
            "promptTokensDetails": [
                { "modality": "TEXT", "tokenCount": 54 },
                { "modality": "IMAGE", "tokenCount": 258 }
            ]
        }
    }))
    .into_response()
}

async fn mock_codex_handler(State(st): State<MockUpstreamState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let ct = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body_bytes = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
    if path.ends_with("/images/edits") && ct.contains("application/json") {
        if let Some(img_str) = parsed.get("image").and_then(|v| v.as_str()) {
            if !img_str.starts_with("http://") && !img_str.starts_with("https://") && !img_str.starts_with("data:") {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": { "message": "invalid base64 image data" } })),
                )
                    .into_response();
            }
        }
    }
    *st.last_codex_body.lock() = parsed;
    let b64 = B64.encode(make_fake_png(1536, 1024));
    Json(json!({
        "created": 1700000002,
        "data": [{ "b64_json": b64 }]
    }))
    .into_response()
}

async fn mock_seedream_handler(State(st): State<MockUpstreamState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path.starts_with("/oss/i/") {
        let png = make_fake_png(2560, 1440);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .body(Body::from(png))
            .unwrap();
    }
    let body_bytes = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
    *st.last_seedream_body.lock() = parsed;
    Json(json!({
        "created": 1700000003,
        "data": [{ "url": "__SEEDREAM_OSS__/i/a1b2c3d4e5f60718293a4b5c.png" }]
    }))
    .into_response()
}

async fn mock_grok_handler(req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path.starts_with("/grok-assets/") {
        let png = make_fake_png(1024, 1024);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .body(Body::from(png))
            .unwrap();
    }
    Json(json!({
        "created": 1700000004,
        "data": [{ "url": "__GROK_OSS__/images/result_01.png" }]
    }))
    .into_response()
}

async fn mock_pool_handler() -> Response {
    Json(json!({
        "schema": "aigate-pool-v1",
        "accounts": {
            "total": 500,
            "active": 480,
            "limited": 15,
            "abnormal": 3,
            "disabled": 2,
            "remaining_quota": 24000,
            "last_checked_at": "2026-12-10T00:00:00Z"
        },
        "concurrency": {
            "inflight": 12,
            "slot_limit": 250,
            "available_slots": 238
        },
        "traffic_24h": {
            "total": 4000,
            "success": 3980,
            "failed": 10,
            "rejected": 10,
            "avg_duration_ms": 18400
        }
    }))
    .into_response()
}

async fn spawn_router(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    addr
}

#[tokio::test]
async fn test_full_multiprotocol_gateway_failover_and_ops_suite() {
    let mock_st = MockUpstreamState::default();
    *mock_st.primary_mode.lock() = "ok".into();
    *mock_st.fallback_mode.lock() = "ok".into();

    // 1. Spawn mock upstreams
    let pri_addr = spawn_router(Router::new().fallback(any(mock_primary_handler)).with_state(mock_st.clone())).await;
    let fb_addr = spawn_router(Router::new().fallback(any(mock_fallback_handler)).with_state(mock_st.clone())).await;
    let codex_addr = spawn_router(Router::new().fallback(any(mock_codex_handler)).with_state(mock_st.clone())).await;
    let pool_addr = spawn_router(Router::new().route("/pool-status", get(mock_pool_handler))).await;

    // Seedream & Grok mock servers referencing their own ephemeral OSS URLs
    let sd_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_addr = sd_listener.local_addr().unwrap();
    let sd_oss_base = format!("http://{}/oss", sd_addr);
    let sd_st = mock_st.clone();
    let sd_oss_cl = sd_oss_base.clone();
    tokio::spawn(async move {
        let app = Router::new().fallback(any(move |State(s): State<MockUpstreamState>, req: Request| {
            let oss = sd_oss_cl.clone();
            async move {
                let resp = mock_seedream_handler(State(s), req).await;
                if resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) == Some("image/png") {
                    return resp;
                }
                let b = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
                let txt = String::from_utf8_lossy(&b).replace("__SEEDREAM_OSS__", &oss);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(txt))
                    .unwrap()
            }
        })).with_state(sd_st);
        let _ = axum::serve(sd_listener, app).await;
    });

    let gk_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gk_addr = gk_listener.local_addr().unwrap();
    let gk_oss_base = format!("http://{}/grok-assets", gk_addr);
    let gk_oss_cl = gk_oss_base.clone();
    tokio::spawn(async move {
        let app = Router::new().fallback(any(move |req: Request| {
            let oss = gk_oss_cl.clone();
            async move {
                let resp = mock_grok_handler(req).await;
                if resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) == Some("image/png") {
                    return resp;
                }
                let b = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
                let txt = String::from_utf8_lossy(&b).replace("__GROK_OSS__", &oss);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(txt))
                    .unwrap()
            }
        }));
        let _ = axum::serve(gk_listener, app).await;
    });

    // 2. Build AIGate configuration & spawn full gateway + ops server
    let tmp = TempDir::new().unwrap();
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let pri_origin = format!("http://{}", pri_addr);
    let fb_origin = format!("http://{}", fb_addr);
    let codex_origin = format!("http://{}", codex_addr);
    let sd_origin = format!("http://{}", sd_addr);
    let gk_origin = format!("http://{}", gk_addr);

    let mut fb_groups = BTreeMap::new();
    for k in [
        "香蕉分组",
        "画图分组",
        "香蕉-base64",
    ] {
        fb_groups.insert(k.to_string(), true);
    }
    let fb_models = BTreeMap::new();

    let mk_gem = |id: &str, prefix: &str, orig: &str, is_self: bool, dual: bool, fb64: bool, furl: bool, rev_fb: bool, grp: &str, df_models: Vec<String>| RouteConfig {
        id: id.into(),
        label: grp.into(),
        prefix: prefix.into(),
        kind: RouteKind::GeminiDual,
        rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
        oss_origin: String::new(),
        upstreams: {
            let mut v = vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: orig.into(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: is_self,
                enabled: true,
                ..Default::default()
            }];
            let fb_o: String = if is_self && !rev_fb { String::new() } else if rev_fb { pri_origin.clone() } else { fb_origin.clone() };
            if !fb_o.trim().is_empty() {
                v.push(RouteUpstreamEntry {
                    id: "u_2".into(),
                    priority: 2,
                    weight: 1,
                    origin: fb_o,
                    self_pool_semantics: !(rev_fb),
                    enabled: true,
                    ..Default::default()
                });
            }
            v
        },
        fallback_group: grp.into(),
        oai_fallback_group: if dual { "画图分组".into() } else { String::new() },
        direct_fallback_models: df_models,
        direct_fallback_sites: vec!["api".into()],
        asset_proxy_prefix: String::new(),
        async_model_prefixes: Vec::new(),
        folder: "bn".into(),
        is_self_pool: is_self,
        dual_protocol: dual,
        force_base64: fb64,
        force_url: furl,
        allow_text_modality_url: dual,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: false,
        enable_fallback: !is_self,
        size_intercept_enabled: false,
        enable_reverse_fallback: rev_fb,
        fallback_retries: None,
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: if is_self { "banana_as".into() } else if furl { "banana_url".into() } else { "banana_b64".into() },
        family: "banana".into(),
        in_draw_group: grp == "画图分组",
        internal_alias: !dual,
    };

    let routes = vec![
        mk_gem("banana_as_dual", "/banana-as-dual", &fb_origin, true, true, false, false, false, "香蕉分组", Vec::new()),
        mk_gem("banana_as_url", "/banana-as-url", &fb_origin, true, false, false, true, true, "香蕉分组", Vec::new()),
        mk_gem("banana_as", "/banana-as", &fb_origin, true, false, false, false, false, "香蕉分组", Vec::new()),
        mk_gem(
            "banana_dual",
            "/banana-dual",
            &pri_origin,
            false,
            true,
            false,
            false,
            false,
            "香蕉分组",
            vec!["*lite*".into(), "*2.5-flash*".into(), "image-alias".into()],
        ),
        mk_gem("banana_b64", "/banana-b64", &pri_origin, false, false, true, false, false, "香蕉-base64", Vec::new()),
        RouteConfig {
            id: "oai_codex".into(),
            label: "gpt-image codex".into(),
            prefix: "/oai-codex".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-codex".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: codex_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "gpt-image codex".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "cx".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: true,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: true,
            keep_ext_fields: false,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_codex".into(),
            family: "gpt_image".into(),
            in_draw_group: false,
            internal_alias: false,
        },
        RouteConfig {
            id: "seedream".into(),
            label: "JSON URL Channel A".into(),
            prefix: "/seedream".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-json-url".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: sd_oss_base.clone(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: sd_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "画图分组".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: "/i".into(),
            async_model_prefixes: vec!["doubao-*".into(), "seedream-*".into()],
            folder: "sd".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: true,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "seedream".into(),
            family: "other_image".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "grok".into(),
            label: "JSON URL Channel B".into(),
            prefix: "/grok".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-json-url".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: gk_oss_base.clone(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: gk_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "画图分组".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: "/g".into(),
            async_model_prefixes: vec!["grok-*".into()],
            folder: "gk".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: true,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "grok".into(),
            family: "other_image".into(),
            in_draw_group: true,
            internal_alias: false,
        },
    ];

    let mut allowed = HashSet::new();
    for o in [&pri_origin, &fb_origin, &codex_origin, &sd_origin, &sd_oss_base, &gk_origin, &gk_oss_base] {
        allowed.insert(o.clone());
    }

    let scrubber = UpstreamScrubber::new(
        &[pri_origin.clone(), fb_origin.clone()],
        &["secret-vendor.internal".into(), "secret-pool.local".into()],
        "aigate",
    );

    let cfg = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate Test Console".into(),
        brand_slug: "custombrand".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_secret_123".into(),
        ops_token: "test_ops_token_456".into(),
        internal_ops_key: "test_internal_ops_789".into(),
        tasks_dir: tmp.path().join("tasks"),
        data_dir: tmp.path().join("data"),
        local_storage_dir: tmp.path().join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: fb_origin.clone(),
        fallback_keys: vec!["fb_key_alpha".into(), "fb_key_beta".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: default_fallback_group_defs(),
        allowed_upstream_origins: allowed,
        gemini_primary_model_map: test_gemini_primary_model_map(),
        oai_primary_model_map: test_oai_primary_model_map(),
        self_pool_model_map: test_self_pool_model_map(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            fallback_groups: fb_groups,
            fallback_models: fb_models,
            group_models: BTreeMap::new(),
            prefer_self_pool_sites: BTreeMap::new(),
            guest_mode_enabled: false,
            guest_hidden_sites: Vec::new(),
            video_rehost_enabled: false,
            size_detect_groups: BTreeMap::new(),
            size_intercept_groups: BTreeMap::new(),
            size_intercept_models: BTreeMap::new(),
            fallback_concurrency_limit: 20,
            max_image_batch_n: 10,
            upstream_timeout_sec: 600,
            hop_timeout_sec: 0,
            image_batch_fanout: true,
            size_detect_enabled: true,
            size_intercept_enabled: false,
            alerts_enabled: false,
            alerts_muted_until_ms: 0,
            alert_policy: Default::default(),
            health_exclude_codes: aigate::config::default_health_exclude_codes(),
            trusted_cdn_domains: Vec::new(),
        }),
        scrubber,
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    cfg.save_web_overrides(&aigate::config::WebSettingsOverride {
        routes: Some(routes),
        ..Default::default()
    })
    .unwrap();

    let http = Client::builder().timeout(Duration::from_secs(30)).build().unwrap();
    let ops = OpsState::new(cfg.clone(), http.clone());
    let storage = MediaStorage::new(cfg.clone(), http.clone());
    let tasks = TaskStore::new(cfg.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };

    let router = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(
            gw_listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // =========================================================================
    // TEST 1: Healthz, Ops Auth, 0-Call Gray Idle Bars & Custom Pool Management
    // =========================================================================
    let hz: Value = http
        .get(format!("{}/healthz", gw_base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz["ok"], true);
    assert_eq!(hz["service"], "aigate");
    assert_eq!(hz["runtime"], "rust-tokio");

    // Unauthorized without ops token
    let unauth = http.get(format!("{}/ops/stats", gw_base)).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authorized with ops token: verify 0-call gray bars (rate == -1.0)
    let st0: Value = http
        .get(format!("{}/ops/stats?tail=5&site=api", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st0["ok"], true);
    let rates0 = st0["series24h"]["rate"].as_array().unwrap();
    assert_eq!(rates0.len(), 5);
    assert!(rates0.iter().all(|v| v.as_f64() == Some(-1.0)));

    // Dashboard HTML renders custom brand title without middle dots
    let dash_html = http
        .get(format!("{}/ops/dashboard?token=test_ops_token_456", gw_base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dash_html.contains("AIGate Test Console"));
    assert!(!dash_html.contains('\u{00b7}'));

    // Add & update standard-json account pool
    let pool_res: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .json(&json!({
            "action": "add",
            "name": "Test Pool Alpha",
            "site": "api",
            "provider": "standard-json",
            "origin": format!("http://{}/pool-status", pool_addr),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pool_res["ok"], true);
    assert_eq!(pool_res["schemaVersion"], "aigate-pool-v2");
    assert!(pool_res["mappingPresets"].as_array().map_or(false, |a| !a.is_empty()));
    assert_eq!(pool_res["globalSummary"]["activeAccounts"], 480);
    let added_pool_id = pool_res["pools"][0]["id"].as_str().unwrap().to_string();

    let upd_pool: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .json(&json!({
            "action": "update",
            "id": added_pool_id,
            "name": "Test Pool Alpha Renamed",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd_pool["pools"][0]["name"], "Test Pool Alpha Renamed");

    // =========================================================================
    // TEST 2: Gemini Native :generateContent (["TEXT"] -> Banana 3 s1 auto IMAGE upgrade + /f/ URL) & SSE Stream
    // =========================================================================
    let gem_resp: Value = http
        .post(format!(
            "{}/banana-dual/v1beta/models/gemini-image-alias-3:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .header("x-custombrand-site", "api")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "draw a rust crab" }] }],
            "generationConfig": { "responseModalities": ["TEXT"] }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Primary mock rejects ["TEXT"] alone on banana-3, so 200 proves gateway upgraded to ["IMAGE"]
    // and converted inlineData into a markdown/text URL pointing to local storage /f/{key}!
    assert_eq!(
        mock_st.last_primary_body.lock()["generationConfig"]["responseModalities"],
        json!(["IMAGE"]),
        "Legacy ['TEXT'] URL mode must upgrade upstream responseModalities to ['IMAGE']"
    );
    let part_text = gem_resp["candidates"][0]["content"]["parts"][0]["text"]
        .as_str()
        .expect("Expected text URL output when caller requested ['TEXT']");
    assert!(part_text.contains(&format!("{}/f/bn/", gw_base)));

    // SSE :streamGenerateContent rewrites inlineData to /f/{key} when responseModalities == ["TEXT"]
    let sse_txt = http
        .post(format!(
            "{}/banana-dual/v1beta/models/gemini-image-alias-3:streamGenerateContent?alt=sse",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "stream crab" }] }],
            "generationConfig": { "responseModalities": ["TEXT"] }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sse_txt.contains("/f/bn/"));

    // =========================================================================
    // TEST 3: Banana 3 OpenAI Images Bridge (8K, transparent, multi-layer 3 PNGs, upscale, multipart aspect-ratio preservation)
    // =========================================================================
    *mock_st.primary_mode.lock() = "three_layers".into();
    let b3_layers: Value = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer primary_test_key")
        .header("x-custombrand-site", "api")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "decompose image into 3 RGBA layers",
            "size": "8K",
            "background": "transparent",
            "output_format": "png"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let data_arr = b3_layers["data"].as_array().expect("Expected OAI data array");
    assert_eq!(data_arr.len(), 3, "Multi-layer decomposition must return all 3 layers");
    let sent_pri = mock_st.last_primary_body.lock().clone();
    assert_eq!(
        sent_pri["generationConfig"]["responseModalities"],
        json!(["IMAGE"]),
        "OpenAI /v1/images/* bridge must send official image-only responseModalities: ['IMAGE']"
    );
    assert_eq!(sent_pri["generationConfig"]["imageConfig"]["imageSize"], "8K");
    assert!(
        sent_pri["generationConfig"]["imageConfig"].get("outputMimeType").is_none(),
        "Non-self-pool Gemini primary must omit non-standard outputMimeType"
    );
    assert!(
        sent_pri["generationConfig"]["imageConfig"].get("background").is_none(),
        "Non-self-pool Gemini primary must omit non-standard background"
    );
    assert!(
        sent_pri["generationConfig"].get("responseFormat").is_none(),
        "Non-self-pool Gemini primary must omit non-standard responseFormat"
    );
    *mock_st.primary_mode.lock() = "ok".into();

    // Banana 3 UPSCALE mode on explicit self-pool route strips text prompt, aspectRatio & tools
    let ref_png_b64 = format!("data:image/png;base64,{}", B64.encode(make_fake_png(1024, 1024)));
    let fb_before_up = mock_st.fallback_hits.load(Ordering::Relaxed);
    let up_resp = http
        .post(format!("{}/banana-as/v1/images/edits", gw_base))
        .header("Authorization", "Bearer primary_test_key")
        .json(&json!({
            "model": "image-alias-3",
            "task": "upscale",
            "prompt": "should be stripped in upscale mode",
            "aspect_ratio": "16:9",
            "size": "4K",
            "image": ref_png_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    assert!(
        mock_st.fallback_hits.load(Ordering::Relaxed) > fb_before_up,
        "explicit self-pool route /banana-as must serve task=upscale directly"
    );
    let up_sent = mock_st.last_fallback_body.lock().clone();
    assert_eq!(up_sent["generationConfig"]["imageConfig"]["task"], "UPSCALE");
    assert_eq!(up_sent["generationConfig"]["imageConfig"]["imageSize"], "4K");
    assert!(up_sent["generationConfig"]["imageConfig"].get("aspectRatio").is_none());
    let parts_sent = up_sent["contents"][0]["parts"].as_array().unwrap();
    assert_eq!(parts_sent.len(), 1, "Upscale must only send image inlineData without text prompt");

    // Multipart /v1/images/edits without aspect_ratio preserves 16:9 from 1600x900 input PNG!
    let wide_png = make_fake_png(1600, 900);
    let (mp_ct, mp_body) = build_multipart_body(
        &[
            ("model".into(), "image-alias-3".into()),
            ("prompt".into(), "enhance lighting".into()),
        ],
        &[("image".into(), "wide.png".into(), "image/png".into(), Bytes::from(wide_png))],
    );
    let mp_resp = http
        .post(format!("{}/banana-dual/v1/images/edits", gw_base))
        .header("Authorization", "Bearer primary_test_key")
        .header("Content-Type", mp_ct)
        .body(mp_body)
        .send()
        .await
        .unwrap();
    assert_eq!(mp_resp.status(), StatusCode::OK);
    let mp_sent = mock_st.last_primary_body.lock().clone();
    assert!(
        mp_sent["generationConfig"]["imageConfig"].get("aspectRatio").is_none(),
        "Image edits without explicit aspect_ratio must omit aspectRatio so Gemini preserves native input dimensions"
    );

    // API site non-primary model (image-alias-2-lite) auto-switches directly to self-pool (:3000)
    let fb_before = mock_st.fallback_hits.load(Ordering::Relaxed);
    let lite_resp = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer primary_test_key")
        .header("x-custombrand-site", "api")
        .json(&json!({
            "model": "image-alias-2-lite",
            "prompt": "cute dinosaur icon"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(lite_resp.status(), StatusCode::OK);
    assert!(
        mock_st.fallback_hits.load(Ordering::Relaxed) > fb_before,
        "image-alias-2-lite on /banana-dual must auto-route to self-pool"
    );

    // =========================================================================
    // TEST 4: Failover Rescue, 451 Safety Non-Fallback, Vendor Scrubbing, 2K Shrink Intercept & Reverse Fallback
    // =========================================================================
    // 4a. Primary 502 -> rescued by fallback (:3000)
    *mock_st.primary_mode.lock() = "fail_502".into();
    let rescued_resp: Value = http
        .post(format!(
            "{}/banana-b64/v1beta/models/gemini-3.1-flash-image-preview:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .header("x-custombrand-site", "dedicated")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "rescue me" }] }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(rescued_resp["candidates"][0]["content"]["parts"][0]["inlineData"]["data"].is_string());

    // 4b. Both primary AND fallback fail -> upstream hostnames are dynamically scrubbed!
    *mock_st.fallback_mode.lock() = "fail_503".into();
    let both_fail = http
        .post(format!(
            "{}/banana-b64/v1beta/models/gemini-3.1-flash-image-preview:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "scrub check" }] }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(both_fail.status(), StatusCode::BAD_GATEWAY);
    let fail_txt = both_fail.text().await.unwrap();
    assert!(!fail_txt.contains("secret-vendor.internal"));
    assert!(!fail_txt.contains("secret-pool.local"));
    assert!(!fail_txt.contains(&pri_addr.port().to_string()));
    *mock_st.fallback_mode.lock() = "ok".into();

    // 4c. Primary 451 -> returns 451 immediately WITHOUT calling fallback!
    *mock_st.primary_mode.lock() = "fail_451".into();
    let fb_before_451 = mock_st.fallback_hits.load(Ordering::Relaxed);
    let r451 = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer primary_test_key")
        .header("x-custombrand-site", "api")
        .json(&json!({ "model": "image-alias-2", "prompt": "blocked prompt" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r451.status(), StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS);
    assert_eq!(
        mock_st.fallback_hits.load(Ordering::Relaxed),
        fb_before_451,
        "HTTP 451 must never trigger fallback pool"
    );

    // 4d. Enable 2K shrink interception via POST /ops/config -> primary returns 1024x1024 for 2K request -> intercepted & rescued by 2048x2048 fallback!
    let cfg_upd: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .json(&json!({
            "section": "route_toggle",
            "prefix": "/banana-b64",
            "size_intercept_enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_upd["ok"], true);

    *mock_st.primary_mode.lock() = "shrink_1k".into();
    let shrink_rescued: Value = http
        .post(format!(
            "{}/banana-b64/v1beta/models/gemini-3.1-flash-image-preview:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .header("x-custombrand-site", "api")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "2K sharp wallpaper" }] }],
            "generationConfig": { "imageConfig": { "imageSize": "2K" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rescued_b64 = shrink_rescued["candidates"][0]["content"]["parts"][0]["inlineData"]["data"]
        .as_str()
        .unwrap();
    let rescued_png = B64.decode(rescued_b64).unwrap();
    let dims = aigate::media::extract_image_dimensions(&rescued_png).unwrap();
    assert_eq!(dims.width, 2048);
    assert_eq!(dims.height, 2048);
    *mock_st.primary_mode.lock() = "ok".into();

    // 4e. Reverse fallback on /banana-as-url: self-pool fails 503 -> rescued by primary via x-primary-fallback-key
    *mock_st.fallback_mode.lock() = "fail_503".into();
    let rev_resp = http
        .post(format!("{}/banana-as-url/v1/images/generations", gw_base))
        .header("Authorization", "Bearer self_pool_key")
        .header("x-primary-fallback-key", "primary_rescue_key")
        .json(&json!({ "model": "image-alias-2", "prompt": "reverse rescue" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev_resp.status(), StatusCode::OK);
    *mock_st.fallback_mode.lock() = "ok".into();

    // =========================================================================
    // TEST 5: /oai-codex + /f/{key} 206 Partial Content Range, /seedream, /grok & /async-image/* Fanout
    // =========================================================================
    let codex_res: Value = http
        .post(format!("{}/oai-codex/v1/images/generations", gw_base))
        .header("Authorization", "Bearer codex_key")
        .json(&json!({
            "model": "gpt-image-1",
            "prompt": "neon skyline",
            "aspect_ratio": "21:9"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex_sent = mock_st.last_codex_body.lock().clone();
    assert!(codex_sent["prompt"].as_str().unwrap().contains("21:9"));
    assert_eq!(codex_sent["size"], "1536x1024");
    let f_url = codex_res["data"][0]["url"].as_str().unwrap().to_string();
    assert!(f_url.contains("/f/cx/"));

    // Verify `/oai-codex/v1/chat/completions` for `gpt-image-1` also bridges directly to standard `/v1/images/generations` + R2/local URL!
    let codex_chat_res: Value = http
        .post(format!("{}/oai-codex/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer codex_key")
        .json(&json!({
            "model": "gpt-image-1",
            "aspect_ratio": "16:9",
            "messages": [{ "role": "user", "content": "cyberpunk harbor" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex_chat_md = codex_chat_res["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(codex_chat_md.contains("/f/cx/"), "oai-codex chat must bridge to /v1/images and solidify to /f/cx/: {}", codex_chat_md);
    assert!(mock_st.last_codex_body.lock()["prompt"].as_str().unwrap().contains("16:9"));

    // Verify HTTP Range (206 Partial Content) on /f/{key} returns exact 8-byte PNG signature
    let range_resp = http
        .get(&f_url)
        .header("Range", "bytes=0-7")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    let sig = range_resp.bytes().await.unwrap();
    assert_eq!(&sig[..], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    // Legacy /seedream alias -> OpenAI `openai-json-url` rule (preserves size/aspect_ratio & re-hosts OSS image to /f/sd/) + /i/{hash} CDN compatibility
    let sd_res: Value = http
        .post(format!("{}/seedream/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sd_key")
        .json(&json!({
            "model": "doubao-seedream-5.0-lite",
            "prompt": "mountain lake",
            "size": "2K",
            "aspect_ratio": "16:9"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mock_st.last_seedream_body.lock()["size"], "2K");
    assert_eq!(mock_st.last_seedream_body.lock()["aspect_ratio"], "16:9");
    let sd_f_url = sd_res["data"][0]["url"].as_str().unwrap();
    assert!(sd_f_url.contains("/f/sd/"));
    let sd_f_img = http.get(sd_f_url).send().await.unwrap();
    assert_eq!(sd_f_img.status(), StatusCode::OK);
    let i_img = http
        .get(format!("{}/i/a1b2c3d4e5f60718293a4b5c.png", gw_base))
        .send()
        .await
        .unwrap();
    assert_eq!(i_img.status(), StatusCode::OK);

    // Legacy /grok alias -> OpenAI `openai-json-url` rule (/v1/images/generations + /v1/chat/completions bridge + /g/* CDN compatibility)
    let gk_res: Value = http
        .post(format!("{}/grok/v1/images/generations", gw_base))
        .header("Authorization", "Bearer gk_key")
        .json(&json!({
            "model": "grok-imagine-1.0",
            "prompt": "mars rover"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(gk_res["data"][0]["url"].as_str().unwrap().contains("/f/gk/"));

    let gk_chat: Value = http
        .post(format!("{}/grok/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer gk_key")
        .json(&json!({
            "model": "grok-imagine-1.0",
            "messages": [{ "role": "user", "content": "mars rover sunset" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(gk_chat["choices"][0]["message"]["content"].as_str().unwrap().contains("!["));

    let g_img = http.get(format!("{}/g/images/result_01.png", gw_base)).send().await.unwrap();
    assert_eq!(g_img.status(), StatusCode::OK);

    // Async image task submission with __custombrand_b64__: token materialization + n=2 fanout + auth_hash isolation
    let inline_token = format!("__custombrand_b64__:image/png:{}", B64.encode(make_fake_png(512, 512)));
    let submit_res: Value = http
        .post(format!("{}/async-image/submit", gw_base))
        .header("Authorization", "Bearer tenant_secret_token")
        .header("X-Target-Route", "/banana-dual")
        .header("x-custombrand-site", "api")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "async twin stars",
            "n": 2,
            "image": inline_token
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let task_id = submit_res["id"].as_str().unwrap().to_string();
    assert!(task_id.starts_with("img_"));

    // Wrong tenant token gets 404 (isolation)
    let wrong_poll = http
        .get(format!("{}/async-image/tasks/{}", gw_base, task_id))
        .header("Authorization", "Bearer attacker_other_token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_poll.status(), StatusCode::NOT_FOUND);

    // Poll with right token until completed
    let mut final_task = Value::Null;
    for _ in 0..30 {
        let p: Value = http
            .get(format!("{}/async-image/tasks/{}", gw_base, task_id))
            .header("Authorization", "Bearer tenant_secret_token")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["status"] == "completed" {
            final_task = p;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_task["status"], "completed");
    assert_eq!(final_task["data"].as_array().unwrap().len(), 2);

    // Multipart __payload async image_edit submission using a different slug prefix (__otherbrand_part__:f0)
    // routed to OpenAI /v1/images/edits must materialize to multipart binary upload instead of leaking placeholder JSON
    let mp_payload_json = serde_json::to_string(&json!({
        "model": "gpt-image-2.6",
        "prompt": "edit reference image cleanly",
        "n": 1,
        "aspect_ratio": "4:3",
        "image_size": "1K",
        "output_format": "png",
        "image": "__otherbrand_part__:f0"
    }))
    .unwrap();
    let ref_png = Bytes::from(make_fake_png(512, 512));
    let (mp_submit_ct, mp_submit_body) = aigate::media::build_multipart_body(
        &[("__payload".to_string(), mp_payload_json)],
        &[("f0".to_string(), "reference-1.png".to_string(), "image/png".to_string(), ref_png)],
    );
    let mp_submit_res: Value = http
        .post(format!("{}/async-image/submit", gw_base))
        .header("Authorization", "Bearer tenant_secret_token")
        .header("X-Async-Route", "/oai-codex")
        .header("Content-Type", mp_submit_ct)
        .body(mp_submit_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mp_task_id = mp_submit_res["id"].as_str().unwrap().to_string();
    let mut mp_final_task = Value::Null;
    for _ in 0..30 {
        let p: Value = http
            .get(format!("{}/async-image/tasks/{}", gw_base, mp_task_id))
            .header("Authorization", "Bearer tenant_secret_token")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["status"] == "completed" || p["status"] == "failed" {
            mp_final_task = p;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(mp_final_task["status"], "completed", "mp_final_task={}", mp_final_task);
    assert_eq!(mp_final_task["data"].as_array().unwrap().len(), 1);

    // Verify Ops Stats recorded shrink ledger & rescued fallbacks
    let st_final: Value = http
        .get(format!("{}/ops/stats?tail=5&site=all", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(st_final["windows"]["m5"]["fbRescued"].as_u64().unwrap_or(0) >= 2);
    assert!(st_final["windows"]["m5"]["sizeShrink"].as_u64().unwrap_or(0) >= 1);
    assert!(!st_final["shrinkRecords"].as_array().unwrap().is_empty());

    // -------------------------------------------------------------------------
    // 17. Authentic Gemini usageMetadata -> OpenAI Images usage + X-Backfill-Usage
    // -------------------------------------------------------------------------
    *mock_st.primary_mode.lock() = "ok".into();
    let b3_usage_res: Value = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer pri_key")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "a crystal dragon over snowy peaks",
            "size": "2K"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b3_usage_res["usage"]["input_tokens"], 312);
    assert_eq!(b3_usage_res["usage"]["output_tokens"], 1290);
    assert_eq!(b3_usage_res["usage"]["total_tokens"], 1602);
    assert_eq!(b3_usage_res["usage"]["input_tokens_details"]["text_tokens"], 54);
    assert_eq!(b3_usage_res["usage"]["input_tokens_details"]["image_tokens"], 258);

    // Without X-Backfill-Usage and backfill_image_usage=false, upstream omitting usage stays omitted
    let codex_no_usage: Value = http
        .post(format!("{}/oai-codex/v1/images/generations", gw_base))
        .header("Authorization", "Bearer codex_key")
        .json(&json!({
            "model": "gpt-image-1",
            "prompt": "minimalist poster"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(codex_no_usage.get("usage").is_none());

    // With X-Backfill-Usage: 1 header, usage is deterministically populated
    let codex_with_usage: Value = http
        .post(format!("{}/oai-codex/v1/images/generations", gw_base))
        .header("Authorization", "Bearer codex_key")
        .header("X-Backfill-Usage", "1")
        .json(&json!({
            "model": "gpt-image-1",
            "prompt": "minimalist poster with sunset"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(codex_with_usage["usage"]["input_tokens"].as_u64().unwrap() >= 1);
    assert_eq!(codex_with_usage["usage"]["output_tokens"], 1056);

    // -------------------------------------------------------------------------
    // 18. Zero-Drop In-Memory .env Hot Reload & /ops/reload Endpoint
    // -------------------------------------------------------------------------
    let env_file = tmp.path().join("hot_reload.env");
    std::fs::write(
        &env_file,
        format!(
            "GEMINI_UPSTREAM_ORIGIN={}\nFALLBACK_UPSTREAM_ORIGIN={}\nOPENAI_UPSTREAM_ORIGIN={}\nBACKFILL_IMAGE_USAGE=true\nDIRECT_PEER_ALLOW_IPS=203.0.113.88\n",
            pri_origin, fb_origin, codex_origin
        ),
    )
    .unwrap();
    let gen = cfg.reload_from_env_file(Some(&env_file)).unwrap();
    assert!(gen >= 2);
    assert!(cfg.active_backfill_image_usage());
    assert!(cfg.is_allowed_direct_peer_ip("203.0.113.88".parse().unwrap()));

    // Verify /ops/reload authenticated HTTP endpoint works without dropping connections
    let reload_http = http
        .post(format!("{}/ops/reload", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .send()
        .await
        .unwrap();
    assert_eq!(reload_http.status(), StatusCode::OK);
    let reload_json: Value = reload_http.json().await.unwrap();
    assert_eq!(reload_json["ok"], true);

    // -------------------------------------------------------------------------
    // 19. Per-Group Size Detection & Shrink Interception + `/@<group>/...` Inline URL Prefix
    // -------------------------------------------------------------------------
    let pol_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .json(&json!({
            "section": "policies",
            "sizeInterceptEnabled": false,
            "fallbackGroups": {
                "企业高清组": true,
                "特价大甩卖组": true
            },
            "sizeDetectGroups": {
                "企业高清组": true,
                "特价大甩卖组": false
            },
            "sizeInterceptGroups": {
                "企业高清组": true,
                "特价大甩卖组": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pol_res["ok"], true);

    *mock_st.primary_mode.lock() = "shrink_1k".into();
    *mock_st.fallback_mode.lock() = "ok".into();

    // 19a. Toggle size_intercept_enabled=false on /banana-b64 -> returns 1024x1024 directly WITHOUT burning fallback pool!
    let _ = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .json(&json!({ "section": "route_toggle", "prefix": "/banana-b64", "size_intercept_enabled": false }))
        .send()
        .await
        .unwrap();
    let fb_before_promo = mock_st.fallback_hits.load(Ordering::Relaxed);
    let promo_resp: Value = http
        .post(format!(
            "{}/banana-b64/v1beta/models/gemini-3.1-flash-image-preview:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "2K promo wallpaper" }] }],
            "generationConfig": { "imageConfig": { "imageSize": "2K" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mock_st.fallback_hits.load(Ordering::Relaxed), fb_before_promo);
    let promo_b64 = promo_resp["candidates"][0]["content"]["parts"][0]["inlineData"]["data"].as_str().unwrap();
    let promo_dims = aigate::media::extract_image_dimensions(&B64.decode(promo_b64).unwrap()).unwrap();
    assert_eq!(promo_dims.width, 1024);

    // 19b. Toggle size_intercept_enabled=true on /banana-b64 (even with enable_fallback=false!) -> intercepts 1024x1024 shrink and rescues 2048x2048 via fallback!
    let _ = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_token_456")
        .json(&json!({ "section": "route_toggle", "prefix": "/banana-b64", "enable_fallback": false, "size_intercept_enabled": true }))
        .send()
        .await
        .unwrap();
    let ent_resp: Value = http
        .post(format!(
            "{}/banana-b64/v1beta/models/gemini-3.1-flash-image-preview:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer primary_test_key")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "2K enterprise wallpaper" }] }],
            "generationConfig": { "imageConfig": { "imageSize": "2K" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(mock_st.fallback_hits.load(Ordering::Relaxed) > fb_before_promo);
    let ent_b64 = ent_resp["candidates"][0]["content"]["parts"][0]["inlineData"]["data"].as_str().unwrap();
    let ent_dims = aigate::media::extract_image_dimensions(&B64.decode(ent_b64).unwrap()).unwrap();
    assert_eq!(ent_dims.width, 2048);
    *mock_st.primary_mode.lock() = "ok".into();
}

#[cfg(unix)]
#[tokio::test]
async fn test_so_reuseport_zero_drop_handoff_and_graceful_drain() {
    // Pick a free localhost port first, then bind two concurrent SO_REUSEPORT listeners on it
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let shared_addr = probe.local_addr().unwrap();
    drop(probe);

    let listener_old = bind_reuseport_listener(shared_addr).unwrap();
    let (tx_shutdown_old, rx_shutdown_old) = tokio::sync::oneshot::channel::<()>();

    let app_old = Router::new().route(
        "/work",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(220)).await;
            Json(json!({ "worker": "old", "completed": true }))
        }),
    );

    let handle_old = tokio::spawn(async move {
        let _ = axum::serve(listener_old, app_old)
            .with_graceful_shutdown(async move {
                let _ = rx_shutdown_old.await;
            })
            .await;
    });

    let client_inflight = Client::builder().pool_max_idle_per_host(0).build().unwrap();
    let url = format!("http://{}/work", shared_addr);

    // 1. Dispatch an in-flight long-running request to the old server
    let inflight_fut = tokio::spawn({
        let c = client_inflight.clone();
        let u = url.clone();
        async move { c.get(&u).send().await.unwrap().json::<Value>().await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 2. Bind the NEW server onto the EXACT SAME port via SO_REUSEPORT while old is still running!
    let listener_new = bind_reuseport_listener(shared_addr).unwrap();
    let (tx_shutdown_new, rx_shutdown_new) = tokio::sync::oneshot::channel::<()>();
    let app_new = Router::new().route(
        "/work",
        get(|| async { Json(json!({ "worker": "new", "completed": true })) }),
    );
    let handle_new = tokio::spawn(async move {
        let _ = axum::serve(listener_new, app_new)
            .with_graceful_shutdown(async move {
                let _ = rx_shutdown_new.await;
            })
            .await;
    });

    // 3. Signal old server to stop accepting new connections and gracefully drain in-flight request
    let _ = tx_shutdown_old.send(());
    tokio::time::sleep(Duration::from_millis(20)).await;

    // 4. Send new requests while old is still draining — 100% must succeed on new worker!
    let fresh_res: Value = client_inflight.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(fresh_res["worker"], "new");
    assert_eq!(fresh_res["completed"], true);

    // 5. In-flight slow request on old worker must finish cleanly without reset/drop!
    let drained_res = inflight_fut.await.unwrap();
    assert_eq!(drained_res["worker"], "old");
    assert_eq!(drained_res["completed"], true);

    handle_old.await.unwrap();
    let _ = tx_shutdown_new.send(());
    handle_new.await.unwrap();
}

#[tokio::test]
async fn test_four_pillars_login_cookie_newapi_log_custom_json_and_multipool_failover() {
    use aigate::media::parse_multipart_zero_copy;
    use std::collections::HashMap;

    // -------------------------------------------------------------------------
    // Mock servers:
    //   1) Unmodified upstream New-API `GET /api/log/`
    //   2) Custom JSON vendor (`POST /v2/paint`)
    //   3) Primary OAI upstream (supports multipart inspection + switchable 503/400)
    //   4) Saturated Pool A (`available_slots: 0`) & Healthy Pool B (`available_slots: 48`)
    // -------------------------------------------------------------------------
    let newapi_calls = Arc::new(AtomicUsize::new(0));
    let newapi_calls_cl = newapi_calls.clone();
    let newapi_addr = spawn_router(
        Router::new()
            .route(
                "/api/group/",
                get(|| async {
                    Json(json!({
                        "success": true,
                        "data": ["香蕉分组", "可灵视频分组", "codex", "历史无流量分组"]
                    }))
                }),
            )
            .route(
                "/api/log/",
                get(move |req: Request| {
            let cnt = newapi_calls_cl.clone();
            async move {
                let auth = req
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let uid = req
                    .headers()
                    .get("new-api-user")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer mock_newapi_root_token" || uid != "1" {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({ "success": false, "message": "unauthorized" })),
                    )
                        .into_response();
                }
                cnt.fetch_add(1, Ordering::Relaxed);
                let page_is_1 = req
                    .uri()
                    .query()
                    .map(|q| q.contains("p=1&") || q.ends_with("p=1"))
                    .unwrap_or(true);
                if !page_is_1 {
                    return Json(json!({ "success": true, "data": { "items": [] } })).into_response();
                }
                let now_sec = chrono::Utc::now().timestamp();
                Json(json!({
                    "success": true,
                    "data": {
                        "items": [
                            {
                                "id": 1001,
                                "created_at": now_sec - 10,
                                "type": 2,
                                "group": "香蕉分组",
                                "model_name": "gemini-image-alias-3",
                                "use_time": 18,
                                "content": "request"
                            },
                            {
                                "id": 1002,
                                "created_at": now_sec - 8,
                                "type": 5,
                                "group": "香蕉分组",
                                "model_name": "gemini-image-alias-3",
                                "use_time": 2,
                                "content": "status_code=451, PROHIBITED_CONTENT"
                            },
                            {
                                "id": 1003,
                                "created_at": now_sec - 5,
                                "type": 2,
                                "group": "可灵视频分组",
                                "model_name": "kling-v2-master",
                                "use_time": 42,
                                "content": "video task completed"
                            },
                            {
                                "id": 1004,
                                "created_at": now_sec - 4,
                                "type": 2,
                                "group": "codex",
                                "model_name": "gpt-5.2-codex",
                                "use_time": 3,
                                "content": "chat completion"
                            }
                        ]
                    }
                }))
                .into_response()
            }
        }),
            ),
    )
    .await;

    let last_json_url_body: Arc<Mutex<Value>> = Arc::new(Mutex::new(Value::Null));
    let json_url_body_cl = last_json_url_body.clone();
    let json_url_vendor_addr = spawn_router(Router::new().route(
        "/v1/images/generations",
        any(move |req: Request| {
            let store = json_url_body_cl.clone();
            async move {
                let bytes = to_bytes(req.into_body(), 8 * 1024 * 1024).await.unwrap_or_default();
                let parsed = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
                *store.lock() = parsed;
                let b64 = B64.encode(make_fake_png(2048, 1152));
                Json(json!({
                    "created": 1700000099,
                    "data": [{ "b64_json": b64 }]
                }))
                .into_response()
            }
        }),
    ))
    .await;

    let oai_pri_mode = Arc::new(Mutex::new("ok".to_string()));
    let last_oai_mp_fields: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let last_oai_mp_files = Arc::new(AtomicUsize::new(0));
    let oai_pri_mode_cl = oai_pri_mode.clone();
    let mp_fields_cl = last_oai_mp_fields.clone();
    let mp_files_cl = last_oai_mp_files.clone();
    let oai_pri_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let mode_lock = oai_pri_mode_cl.clone();
        let fields_lock = mp_fields_cl.clone();
        let files_cnt = mp_files_cl.clone();
        async move {
            let ct = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
            if ct.to_ascii_lowercase().contains("multipart/form-data") {
                if let Ok(parts) = parse_multipart_zero_copy(body, &ct) {
                    let mut fmap = HashMap::new();
                    let mut fcnt = 0usize;
                    for p in parts {
                        if p.filename.is_some() {
                            fcnt += 1;
                        } else {
                            fmap.insert(p.name, String::from_utf8_lossy(&p.bytes).to_string());
                        }
                    }
                    *fields_lock.lock() = fmap;
                    files_cnt.store(fcnt, Ordering::Relaxed);
                }
            }
            let mode = mode_lock.lock().clone();
            if mode == "fail_503" {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "primary overloaded" } })),
                )
                    .into_response();
            }
            if mode == "fail_400" {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": { "message": "content_policy_violation: blocked by safety system" } })),
                )
                    .into_response();
            }
            let b64 = B64.encode(make_fake_png(1024, 1024));
            Json(json!({
                "created": 1700000100,
                "data": [{ "b64_json": b64 }]
            }))
            .into_response()
        }
    })))
    .await;

    let pool_sat_hits = Arc::new(AtomicUsize::new(0));
    let pool_sat_hits_cl = pool_sat_hits.clone();
    let pool_sat_addr = spawn_router(
        Router::new()
            .route(
                "/pool-status",
                get(|| async {
                    Json(json!({
                        "accounts": { "total": 100, "active": 90, "remaining_quota": 5000 },
                        "concurrency": { "inflight": 50, "slot_limit": 50, "available_slots": 0 },
                        "traffic_24h": { "total": 1000, "success": 990, "failed": 10 }
                    }))
                }),
            )
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({
                        "object": "list",
                        "data": [
                            { "id": "gpt-image-1.5" },
                            { "id": "gpt-image-2.6" }
                        ]
                    }))
                }),
            )
            .fallback(any(move || {
                let h = pool_sat_hits_cl.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "saturated" }))).into_response()
                }
            })),
    )
    .await;

    let pool_ok_hits = Arc::new(AtomicUsize::new(0));
    let pool_ok_auth = Arc::new(Mutex::new(String::new()));
    let pool_ok_hits_cl = pool_ok_hits.clone();
    let pool_ok_auth_cl = pool_ok_auth.clone();
    let pool_ok_addr = spawn_router(
        Router::new()
            .route(
                "/pool-status",
                get(|| async {
                    Json(json!({
                        "accounts": { "total": 200, "active": 195, "remaining_quota": 18000 },
                        "concurrency": { "inflight": 2, "slot_limit": 50, "available_slots": 48 },
                        "traffic_24h": { "total": 2000, "success": 1998, "failed": 2 }
                    }))
                }),
            )
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({
                        "object": "list",
                        "data": [
                            { "id": "gpt-image-1.5" },
                            { "id": "gpt-image-2.6" },
                            { "id": "gpt-5.2-codex" }
                        ]
                    }))
                }),
            )
            .fallback(any(move |req: Request| {
                let h = pool_ok_hits_cl.clone();
                let a = pool_ok_auth_cl.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    let path = req.uri().path().to_string();
                    *a.lock() = req
                        .headers()
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    if path.contains("/v1/chat/completions") {
                        let sse = "data: {\"id\":\"chatcmpl-fb\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"rescued stream token\"}}]}\n\ndata: [DONE]\n\n";
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }
                    if path.contains("/v1/responses") {
                        return Json(json!({
                            "id": "resp_fb_01",
                            "object": "response",
                            "status": "completed",
                            "output_text": "rescued responses output"
                        }))
                        .into_response();
                    }
                    let b64 = B64.encode(make_fake_png(1024, 1024));
                    Json(json!({
                        "created": 1700000200,
                        "data": [{ "b64_json": b64 }]
                    }))
                    .into_response()
                }
            })),
    )
    .await;

    // -------------------------------------------------------------------------
    // Write `config.toml` + `.env` using official OpenAI rules (`openai-json-url` + `openai-ext`)
    // -------------------------------------------------------------------------
    let tmp = TempDir::new().unwrap();
    let rules_dir = tmp.path().join("rules");
    std::fs::create_dir_all(&rules_dir).unwrap();

    let config_toml_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_toml_path,
        format!(
            r#"
[auth]
ops_password = "pillar_secret_password"
bridge_secret = "pillar_bridge_secret"

[branding]
title = "AIGate Pillar Console"
slug = "aigate"

[monitor]
newapi_origin = "http://{newapi_addr}"
newapi_access_token = "mock_newapi_root_token"
newapi_user_id = "1"

[fallback]
enabled = true
concurrency_limit = 30

[[pools]]
id = "pool_saturated"
name = "Saturated Backup Pool"
provider = "standard-json"
origin = "http://{pool_sat_addr}/pool-status"
relay_origin = "http://{pool_sat_addr}"
relay_key = "sk_saturated_key"
enabled = true

[[pools]]
id = "pool_healthy"
name = "Healthy Backup Pool"
provider = "standard-json"
origin = "http://{pool_ok_addr}/pool-status"
relay_origin = "http://{pool_ok_addr}"
relay_key = "sk_healthy_relay_key"
enabled = true

[[routes]]
id = "oai_json_url"
label = "OpenAI JSON URL Media Route"
prefix = "/oai-json-url"
kind = "openai"
rule = "openai-json-url"
folder = "ju"

[[routes.upstreams]]
id = "u_1"
priority = 1
weight = 1
origin = "http://{json_url_vendor_addr}"
enabled = true

[[routes]]
id = "oai_ext"
label = "OpenAI Full Multipart & Multi-Pool Route"
prefix = "/oai-ext"
kind = "openai"
rule = "openai-ext"
enable_fallback = true
folder = "ox"

[[routes.upstreams]]
id = "u_1"
priority = 1
weight = 1
origin = "http://{oai_pri_addr}"
enabled = true

[[routes.upstreams]]
id = "u_2"
priority = 2
weight = 1
pool_id = "pool_saturated"
enabled = true

[[routes.upstreams]]
id = "u_3"
priority = 2
weight = 1
pool_id = "pool_healthy"
enabled = true
"#
        ),
    )
    .unwrap();

    let env_path = tmp.path().join(".env.pillars");
    std::fs::write(
        &env_path,
        format!(
            "CONFIG_FILE={}\nRULES_DIR={}\n",
            config_toml_path.display(),
            rules_dir.display()
        ),
    )
    .unwrap();

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let cfg = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate Pillar Console".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "pillar_bridge_secret".into(),
        ops_token: "pillar_secret_password".into(),
        internal_ops_key: "pillar_internal_key".into(),
        tasks_dir: tmp.path().join("tasks"),
        data_dir: tmp.path().join("data"),
        local_storage_dir: tmp.path().join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: String::new(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: default_fallback_group_defs(),
        allowed_upstream_origins: HashSet::new(),
        gemini_primary_model_map: test_gemini_primary_model_map(),
        oai_primary_model_map: test_oai_primary_model_map(),
        self_pool_model_map: test_self_pool_model_map(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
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
            fallback_concurrency_limit: 30,
            max_image_batch_n: 10,
            upstream_timeout_sec: 600,
            hop_timeout_sec: 0,
            image_batch_fanout: true,
            size_detect_enabled: true,
            size_intercept_enabled: false,
            alerts_enabled: false,
            alerts_muted_until_ms: 0,
            alert_policy: Default::default(),
            health_exclude_codes: aigate::config::default_health_exclude_codes(),
            trusted_cdn_domains: Vec::new(),
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    cfg.reload_from_env_file(Some(&env_path)).unwrap();

    let http = Client::builder().timeout(Duration::from_secs(20)).build().unwrap();
    let ops = OpsState::new(cfg.clone(), http.clone());
    let storage = MediaStorage::new(cfg.clone(), http.clone());
    let tasks = TaskStore::new(cfg.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };

    let ops_for_test = ops.clone();
    let router = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(
            gw_listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // =========================================================================
    // PILLAR 1: Password Login UI + 30-Day HMAC-SHA256 HttpOnly Session Cookie
    // =========================================================================
    let unauth_dash = http.get(format!("{}/ops/dashboard", gw_base)).send().await.unwrap();
    assert_eq!(unauth_dash.status(), StatusCode::UNAUTHORIZED);
    let login_page = unauth_dash.text().await.unwrap();
    assert!(login_page.contains("loginForm"));
    assert!(!login_page.contains('\u{00b7}'));

    let bad_login = http
        .post(format!("{}/ops/login", gw_base))
        .json(&json!({ "password": "wrong_password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);

    let ok_login = http
        .post(format!("{}/ops/login", gw_base))
        .json(&json!({ "password": "pillar_secret_password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_login.status(), StatusCode::OK);
    let set_cookie = ok_login
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Expected Set-Cookie header on login")
        .to_string();
    assert!(set_cookie.contains("aigate_ops_session="));
    assert!(set_cookie.contains("HttpOnly"));
    let session_kv = set_cookie.split(';').next().unwrap().to_string();

    let authed_dash = http
        .get(format!("{}/ops/dashboard", gw_base))
        .header(header::COOKIE, &session_kv)
        .send()
        .await
        .unwrap();
    assert_eq!(authed_dash.status(), StatusCode::OK);

    let logout_res = http.post(format!("{}/ops/logout", gw_base)).send().await.unwrap();
    assert_eq!(logout_res.status(), StatusCode::OK);
    let logout_cookie = logout_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(logout_cookie.contains("Max-Age=0"));

    // =========================================================================
    // PILLAR 2: Unmodified Upstream New-API `GET /api/log/` Incremental Collector
    // =========================================================================
    ops_for_test.poll_native_sites(true).await;
    // Poll a second time to assert ID deduplication prevents double-counting!
    ops_for_test.poll_native_sites(false).await;
    assert!(newapi_calls.load(Ordering::Relaxed) >= 2);

    let stats_ded: Value = http
        .get(format!("{}/ops/stats?site=dedicated", gw_base))
        .header(header::COOKIE, &session_kv)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats_ded["nativeStatus"]["dedicated"], true);
    let catalog_arr = stats_ded["routeCatalog"].as_array().unwrap();
    // Active text group `codex` (total_24h > 0) IS visible by default alongside media groups,
    // whereas 0-traffic historical group `历史无流量分组` from `/api/group/` defaults to hidden!
    let codex_def = catalog_arr
        .iter()
        .find(|c| c["label"] == "codex")
        .expect("Active text group codex must default to visible");
    let codex_id = codex_def["id"].as_str().unwrap();
    let codex_models = stats_ded["windows"]["m5"]["routes"][codex_id]["models"]
        .as_array()
        .expect("Expected text models array inside codex group");
    assert!(
        codex_models.iter().any(|m| m["model"] == "gpt-5.2-codex"),
        "Text model gpt-5.2-codex must be visible inside codex group"
    );
    assert!(
        !catalog_arr.iter().any(|c| c["label"] == "历史无流量分组"),
        "Zero-traffic historical group must default to hidden"
    );
    let banana_def = catalog_arr
        .iter()
        .find(|c| c["label"] == "香蕉分组")
        .expect("Expected dynamic 香蕉分组 from New-API /api/log/");
    let banana_id = banana_def["id"].as_str().unwrap();
    let banana_grp = &stats_ded["windows"]["m5"]["routes"][banana_id];
    assert_eq!(banana_grp["total"], 2);
    assert_eq!(banana_grp["ok2xx"], 1);
    assert_eq!(banana_grp["s451"], 1);
    assert_eq!(banana_grp["validTotal"], 1);
    assert_eq!(banana_grp["validSuccessPct"], 100.0);
    assert_eq!(stats_ded["series24h"]["byGroup"][banana_id]["label"], "香蕉分组");
    let bn_tot_series = stats_ded["series24h"]["byGroup"][banana_id]["total"]
        .as_array()
        .expect("Expected per-group 24h series in series24h.byGroup");
    let bn_series_sum: u64 = bn_tot_series.iter().filter_map(|x| x.as_u64()).sum();
    assert_eq!(bn_series_sum, 2);

    let vid_def = catalog_arr
        .iter()
        .find(|c| c["label"] == "可灵视频分组")
        .expect("Expected dynamic video group from New-API /api/log/");
    assert_eq!(vid_def["family"], "video");
    let vid_id = vid_def["id"].as_str().unwrap();
    assert_eq!(stats_ded["windows"]["m5"]["routes"][vid_id]["ok2xx"], 1);

    // Toggle `codex` OFF then ON via Settings -> 站点与通知 per-site group visibility API (0ms instant rebuild!)
    let tog_codex_off: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header(header::COOKIE, &session_kv)
        .json(&json!({
            "section": "sources",
            "siteAction": "toggle_group",
            "siteId": "dedicated",
            "groupName": "codex",
            "visible": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tog_codex_off["ok"], true);

    let stats_after_off: Value = http
        .get(format!("{}/ops/stats?site=dedicated", gw_base))
        .header(header::COOKIE, &session_kv)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !stats_after_off["routeCatalog"].as_array().unwrap().iter().any(|c| c["label"] == "codex"),
        "Hiding codex in Settings must immediately remove codex from routeCatalog"
    );

    let tog_codex_on: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header(header::COOKIE, &session_kv)
        .json(&json!({
            "section": "sources",
            "siteAction": "toggle_group",
            "siteId": "dedicated",
            "groupName": "codex",
            "visible": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tog_codex_on["ok"], true);

    let stats_after_tog: Value = http
        .get(format!("{}/ops/stats?site=dedicated", gw_base))
        .header(header::COOKIE, &session_kv)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cat_after = stats_after_tog["routeCatalog"].as_array().unwrap();
    assert!(
        cat_after.iter().any(|c| c["label"] == "codex"),
        "Enabling codex in Settings must immediately expose codex in routeCatalog"
    );

    // =========================================================================
    // PILLAR 3: Official OpenAI Multipart <-> JSON URL Media Conversion & GPT-Image-2.6 Full Field Preservation
    // =========================================================================
    let (ju_ct, ju_mp_body) = build_multipart_body(
        &[
            ("model".into(), "gpt-image-1.5".into()),
            ("prompt".into(), "cyberpunk pagoda in mist".into()),
            ("aspect_ratio".into(), "16:9".into()),
        ],
        &[(
            "image".into(),
            "input.png".into(),
            "image/png".into(),
            Bytes::from(make_fake_png(640, 360)),
        )],
    );
    let ju_res: Value = http
        .post(format!("{}/oai-json-url/v1/images/edits", gw_base))
        .header("Authorization", "Bearer user_api_key")
        .header("Content-Type", ju_ct)
        .body(ju_mp_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ju_url = ju_res["data"][0]["url"]
        .as_str()
        .expect("Expected /f/ju/ URL from openai-json-url route");
    assert!(ju_url.contains("/f/ju/"));
    let vendor_received = last_json_url_body.lock().clone();
    assert_eq!(vendor_received["prompt"], "cyberpunk pagoda in mist");
    assert_eq!(vendor_received["aspect_ratio"], "16:9");
    let uploaded_ref_url = vendor_received["images"][0]["image_url"]
        .as_str()
        .expect("Multipart input file must be hosted to /f/ URL for json_url upstream");
    assert!(uploaded_ref_url.contains("/f/"));

    // Verify full scalar field preservation when JSON image reference converts to multipart/form-data
    let ref_data_uri = format!("data:image/png;base64,{}", B64.encode(make_fake_png(512, 512)));
    let oai_mp_res = http
        .post(format!("{}/oai-ext/v1/images/edits", gw_base))
        .header("Authorization", "Bearer user_oai_key")
        .json(&json!({
            "model": "gpt-image-2.6",
            "prompt": "animate sprite sheet",
            "image": ref_data_uri,
            "frame_count": 4,
            "frame_duration_ms": 250,
            "input_fidelity": "high",
            "moderation": "low",
            "complexity": 3,
            "safety_identifier": "tenant_42"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(oai_mp_res.status(), StatusCode::OK);
    assert_eq!(last_oai_mp_files.load(Ordering::Relaxed), 1);
    let mp_map = last_oai_mp_fields.lock().clone();
    assert_eq!(mp_map.get("model").map(|s| s.as_str()), Some("gpt-image-2.6"));
    assert_eq!(mp_map.get("frame_count").map(|s| s.as_str()), Some("4"));
    assert_eq!(mp_map.get("frame_duration_ms").map(|s| s.as_str()), Some("250"));
    assert_eq!(mp_map.get("input_fidelity").map(|s| s.as_str()), Some("high"));
    assert_eq!(mp_map.get("moderation").map(|s| s.as_str()), Some("low"));
    assert_eq!(mp_map.get("complexity").map(|s| s.as_str()), Some("3"));
    assert_eq!(mp_map.get("safety_identifier").map(|s| s.as_str()), Some("tenant_42"));

    // =========================================================================
    // PILLAR 4: Multi-Pool `available_slots` Smart Failover Scheduling
    // =========================================================================
    ops_for_test.refresh_all_pools().await;

    // 4a. HTTP 400 content-policy error on primary MUST NOT trigger failover pool!
    *oai_pri_mode.lock() = "fail_400".into();
    let r400 = http
        .post(format!("{}/oai-ext/v1/images/generations", gw_base))
        .header("Authorization", "Bearer user_oai_key")
        .json(&json!({ "model": "gpt-image-1.5", "prompt": "disallowed request" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r400.status(), StatusCode::BAD_REQUEST);
    assert_eq!(pool_sat_hits.load(Ordering::Relaxed), 0);
    assert_eq!(pool_ok_hits.load(Ordering::Relaxed), 0);

    // 4b. HTTP 503 on primary -> skips saturated pool (`available_slots: 0`) and rescues via `pool_healthy` (`available_slots: 48`)!
    *oai_pri_mode.lock() = "fail_503".into();
    let rescued_oai: Value = http
        .post(format!("{}/oai-ext/v1/images/generations", gw_base))
        .header("Authorization", "Bearer user_oai_key")
        .json(&json!({ "model": "gpt-image-1.5", "prompt": "golden retriever astronaut" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(rescued_oai["data"][0]["url"].as_str().unwrap().contains("/f/ox/"));
    assert_eq!(
        pool_sat_hits.load(Ordering::Relaxed),
        0,
        "Saturated pool with available_slots=0 must be skipped by smart scheduler"
    );
    assert_eq!(pool_ok_hits.load(Ordering::Relaxed), 1);
    assert_eq!(pool_ok_auth.lock().as_str(), "Bearer sk_healthy_relay_key");

    // 4c. Official OpenAI `/v1/chat/completions` SSE streaming & `/v1/responses` pre-stream failover!
    let chat_sse_res = http
        .post(format!("{}/oai-ext/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer user_oai_key")
        .json(&json!({
            "model": "gpt-5.2-codex",
            "stream": true,
            "messages": [{ "role": "user", "content": "hello streaming failover" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_sse_res.status(), StatusCode::OK);
    assert!(
        chat_sse_res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream"),
        "SSE streaming failover must stream text/event-stream directly"
    );
    let chat_sse_txt = chat_sse_res.text().await.unwrap();
    assert!(chat_sse_txt.contains("rescued stream token"));

    let responses_res: Value = http
        .post(format!("{}/oai-ext/v1/responses", gw_base))
        .header("Authorization", "Bearer user_oai_key")
        .json(&json!({
            "model": "gpt-5.2-codex",
            "input": "hello responses failover"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(responses_res["output_text"], "rescued responses output");
    assert_eq!(pool_ok_hits.load(Ordering::Relaxed), 3);

    // 4d. Model NOT supported by fallback pool's /v1/models (`gpt-image-99-unsupported`) MUST NOT fail over to `pool_healthy`!
    ops_for_test.refresh_upstream_models().await;
    let r_unsupported = http
        .post(format!("{}/oai-ext/v1/images/generations", gw_base))
        .header("Authorization", "Bearer user_oai_key")
        .json(&json!({ "model": "gpt-image-99-unsupported", "prompt": "unsupported by backup pool" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_unsupported.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        pool_ok_hits.load(Ordering::Relaxed),
        3,
        "Fallback pool lacking requested model in /v1/models must never be called"
    );

    // =========================================================================
    // PILLAR 5: 3-Tab Settings Center Auto-Discovery, Live Web Route Creation & Password Rotation
    // =========================================================================
    *oai_pri_mode.lock() = "ok".into();
    let settings_snap: Value = http
        .get(format!("{}/ops/settings", gw_base))
        .header(header::COOKIE, &session_kv)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settings_snap["ok"], true);
    assert_eq!(settings_snap["sources"]["hasDedicatedToken"], true);

    let disc_grps = settings_snap["discoveredGroups"].as_array().unwrap();
    assert!(
        disc_grps.iter().any(|g| g["label"] == "OpenAI Full Multipart & Multi-Pool Route" && g["source"] == "渠道管理"),
        "Failover-configured channel oai_ext must be auto-discovered by its label in /ops/settings, got {:?}",
        disc_grps
    );
    assert!(
        !disc_grps.iter().any(|g| g["label"] == "codex" || g["label"] == "可灵视频分组" || g["label"] == "香蕉分组"),
        "Unrouted monitoring-only New-API groups must NOT pollute failover discoveredGroups"
    );
    assert!(
        !disc_grps.iter().any(|g| g["key"] == "oai_ext" || g["key"] == "oai_json_url"),
        "Internal route IDs and non-failover channels must not pollute discoveredGroups"
    );
    let disc_mdls = settings_snap["discoveredModels"].as_array().unwrap();
    assert!(
        disc_mdls.iter().any(|m| m["key"] == "gemini-image-alias-3"),
        "Model gemini-image-alias-3 must be auto-discovered in /ops/settings"
    );

    // 5a-2. Sending live traffic via `/@香蕉分组/oai-ext/...` dynamically discovers that group and attaches New-API models!
    let grp_tag_res = http
        .post(format!("{}/@%E9%A6%99%E8%95%89%E5%88%86%E7%BB%84/oai-ext/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user-grp")
        .header("x-site", "dedicated")
        .json(&json!({ "model": "gpt-image-1", "prompt": "tagged group check" }))
        .send()
        .await
        .unwrap();
    assert_eq!(grp_tag_res.status(), StatusCode::OK);
    let settings_after_tag: Value = http
        .get(format!("{}/ops/settings", gw_base))
        .header(header::COOKIE, &session_kv)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let disc_after = settings_after_tag["discoveredGroups"].as_array().unwrap();
    assert_eq!(
        disc_after
            .iter()
            .filter(|g| g["site"] == "dedicated" && g["label"] == "香蕉分组")
            .count(),
        1,
        "Live /@香蕉分组/ traffic must register dedicated:香蕉分组 exactly once"
    );

    // 5b. Add a brand-new route `/web-added-oai` via Web Settings Center (`section: "routes"`) -> live in 0ms!
    let mut next_routes = settings_snap["routes"].as_array().unwrap().clone();
    next_routes.push(json!({
        "id": "web_added_oai",
        "label": "Web UI Live Route",
        "prefix": "/web-added-oai",
        "kind": "openai",
        "rule": "openai-ext",
        "upstreams": [
            { "id": "u_1", "priority": 1, "weight": 1, "origin": format!("http://{}", oai_pri_addr), "enabled": true },
            { "id": "u_2", "priority": 2, "weight": 1, "pool_id": "pool_healthy", "enabled": true }
        ],
        "folder": "wb",
        "enable_fallback": true
    }));
    let save_rt_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header(header::COOKIE, &session_kv)
        .json(&json!({
            "section": "routes",
            "routes": next_routes
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(save_rt_res["ok"], true);

    let live_rt_call: Value = http
        .post(format!("{}/web-added-oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer web_route_user_key")
        .json(&json!({ "model": "gpt-image-1.5", "prompt": "created from web ui without restart" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(live_rt_call["data"][0]["url"].as_str().unwrap().contains("/f/wb/"));

    // 5c. Rotate OPS_PASSWORD live via `section: "sources"` -> returns refreshed cookie & invalidates old password!
    let rot_pwd_resp = http
        .post(format!("{}/ops/settings", gw_base))
        .header(header::COOKIE, &session_kv)
        .json(&json!({
            "section": "sources",
            "newOpsPassword": "new_rotated_password_999"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rot_pwd_resp.status(), StatusCode::OK);
    let refreshed_cookie = rot_pwd_resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Expected refreshed Set-Cookie after password change")
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let old_pwd_try = http
        .post(format!("{}/ops/login", gw_base))
        .json(&json!({ "password": "pillar_secret_password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(old_pwd_try.status(), StatusCode::UNAUTHORIZED);

    let new_cookie_check = http
        .get(format!("{}/ops/stats", gw_base))
        .header(header::COOKIE, &refreshed_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(new_cookie_check.status(), StatusCode::OK);
}

#[test]
fn test_unified_per_group_model_fallback_isolation() {
    let mut ctrl = RuntimeControls {
        fallback_enabled: true,
        fallback_groups: BTreeMap::from([
            ("api:香蕉分组".into(), true),
            ("dedicated:vip-pro".into(), true),
            ("legacy_promo".into(), false),
        ]),
        fallback_models: BTreeMap::from([
            // Legacy magic buckets must never silently disable real models
            ("pro".into(), false),
        ]),
        group_models: BTreeMap::from([(
            "api:香蕉分组".into(),
            BTreeMap::from([("gemini-3-pro-image-preview".into(), false)]),
        )]),
        prefer_self_pool_sites: BTreeMap::new(),
        guest_mode_enabled: false,
        guest_hidden_sites: Vec::new(),
        video_rehost_enabled: false,
        size_detect_groups: BTreeMap::new(),
        size_intercept_groups: BTreeMap::from([("api:香蕉分组".into(), true)]),
        size_intercept_models: BTreeMap::new(),
        fallback_concurrency_limit: 60,
        max_image_batch_n: 10,
        upstream_timeout_sec: 600,
        hop_timeout_sec: 0,
        image_batch_fanout: true,
        size_detect_enabled: true,
        size_intercept_enabled: false,
        alerts_enabled: true,
        alerts_muted_until_ms: 0,
        alert_policy: Default::default(),
        health_exclude_codes: aigate::config::default_health_exclude_codes(),
        trusted_cdn_domains: Vec::new(),
    };

    // Alias key legacy_promo=false seamlessly applies to canonical dedicated:promo-flash
    assert!(!ctrl.effective_group_fallback("dedicated:promo-flash", Some("legacy_promo"), true));
    // Per-group model toggle isolates api:香蕉分组 from dedicated:vip-pro
    assert!(!ctrl.effective_group_model_fallback("api:香蕉分组", None, "gemini-3-pro-image-preview"));
    assert!(ctrl.effective_group_model_fallback(
        "dedicated:vip-pro",
        Some("ded_vip_pro"),
        "gemini-3-pro-image-preview"
    ));
    assert!(ctrl.effective_size_intercept("api:香蕉分组", None, "gemini-image-alias-3"));
    assert!(!ctrl.effective_size_intercept("dedicated:香蕉分组", None, "gemini-image-alias-3"));
    // Unlisted group on a fallback-enabled route defaults to true (matching Web UI display),
    // while explicit false overrides continue to block fallback cleanly.
    assert!(ctrl.effective_group_fallback("api:香蕉主线双协议", None, true));
    ctrl.fallback_groups.insert("api:香蕉主线双协议".into(), false);
    assert!(!ctrl.effective_group_fallback("api:香蕉主线双协议", None, true));

    // Patching groupModels merges cleanly and matches model keys case-insensitively
    aigate::config::apply_controls_patch(
        &mut ctrl,
        &json!({
            "groupModels": {
                "api:画图分组": {
                    "  gpt-image-1  ": false,
                    "gemini-3-pro-image-preview": true
                }
            }
        }),
    );
    assert!(!ctrl.effective_group_model_fallback("api:画图分组", Some("api_draw"), "GPT-IMAGE-1"));
    assert!(!ctrl.effective_group_model_fallback("api:画图分组", Some("api_draw"), "gpt-image-1"));
    assert!(ctrl.effective_group_model_fallback("api:画图分组", Some("api_draw"), "gemini-3-pro-image-preview"));
}

#[tokio::test]
async fn test_custom_rule_crud_declarative_json_mapping_and_native_async_local_storage() {
    let seen_req: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!(null)));
    let seen_req_cl = seen_req.clone();

    let vendor_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vendor_addr = vendor_listener.local_addr().unwrap();
    let vendor_origin = format!("http://{}", vendor_addr);
    let vendor_origin_cl = vendor_origin.clone();
    let png_1x1 = make_fake_png(128, 128);
    let png_cl = png_1x1.clone();

    let vendor_router = Router::new()
        .route(
            "/v2/bespoke/synthesis",
            post(move |req: Request| {
                let seen = seen_req_cl.clone();
                let vo = vendor_origin_cl.clone();
                async move {
                    let bytes = to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
                    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                    *seen.lock() = parsed;
                    Json(json!({
                        "request_id": "bespoke-001",
                        "output": {
                            "results": [
                                { "url": format!("{}/raw-out/sample.png", vo) }
                            ]
                        }
                    }))
                }
            }),
        )
        .route(
            "/raw-out/sample.png",
            get(move || {
                let b = png_cl.clone();
                async move { ([(header::CONTENT_TYPE, "image/png")], b) }
            }),
        );
    tokio::spawn(async move {
        axum::serve(vendor_listener, vendor_router).await.unwrap();
    });

    let tmp_dir = std::env::temp_dir().join(format!("aigate_v060_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_060".into(),
        ops_token: "test_ops_pwd_060".into(),
        internal_ops_key: "test_internal_060".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: String::new(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: vendor_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([vendor_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride::default());

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        axum::serve(gw_listener, app).await.unwrap();
    });

    // 1. Create a declarative custom rule via POST /ops/rules
    let save_rule_resp = http
        .post(format!("{}/ops/rules", gw_base))
        .header("Authorization", "Bearer test_ops_pwd_060")
        .json(&json!({
            "action": "save",
            "rule": {
                "id": "bespoke-vendor",
                "name": "Bespoke Vendor Rule",
                "description": "Custom dot-path JSON rule",
                "protocol": "openai",
                "compat": {
                    "upstream_input_media": "json_url",
                    "json_url_field": "image",
                    "size_mode": "passthrough",
                    "strip_fields": ["quality"],
                    "fanout_multi_n": true,
                    "delivery_mode": "r2_url",
                    "custom_endpoint": "/v2/bespoke/synthesis",
                    "size_map": { "2K": "2048*2048", "16:9": "landscape_16_9" },
                    "rename_fields": { "prompt": "input.prompt", "aspect_ratio": "parameters.ratio" },
                    "inject_fields": { "parameters.watermark": false },
                    "response_image_paths": ["output.results.*.url"]
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_rule_resp.status(), StatusCode::OK);
    assert!(cfg_arc.data_dir.join("rules/bespoke-vendor.toml").exists());

    // 2. Bind a new channel `/bespoke` to `bespoke-vendor` via POST /ops/settings
    let save_ch_resp = http
        .post(format!("{}/ops/settings", gw_base))
        .header("Authorization", "Bearer test_ops_pwd_060")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "bespoke",
                "label": "Bespoke Channel",
                "prefix": "/bespoke",
                "kind": "openai",
                "rule": "bespoke-vendor",
                "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": vendor_origin, "enabled": true }],
                "oss_origin": vendor_origin,
                "folder": "bsp"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_ch_resp.status(), StatusCode::OK);

    // 3. Submit native async image task directly to `/bespoke/v1/images/tasks` (Zero R2, pure local /f/* storage!)
    let submit_resp = http
        .post(format!("{}/bespoke/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-user-demo")
        .json(&json!({
            "model": "bespoke-v1",
            "prompt": "sunlit mountain lake",
            "size": "2K",
            "aspect_ratio": "16:9",
            "quality": "hd"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(submit_resp.status(), StatusCode::OK);
    let submit_json: Value = submit_resp.json().await.unwrap();
    let task_id = submit_json["id"].as_str().unwrap().to_string();

    // 4. Poll standard `GET /v1/images/tasks/{task_id}` until completed
    let mut completed_url = String::new();
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let poll_resp = http
            .get(format!("{}/v1/images/tasks/{}", gw_base, task_id))
            .header("Authorization", "Bearer sk-user-demo")
            .send()
            .await
            .unwrap();
        assert_eq!(poll_resp.status(), StatusCode::OK);
        let pj: Value = poll_resp.json().await.unwrap();
        if pj["status"] == "completed" {
            completed_url = pj["data"][0]["url"].as_str().unwrap_or("").to_string();
            break;
        }
    }
    assert!(completed_url.contains("/f/bsp/"), "expected local /f/bsp/ URL, got {}", completed_url);

    // Verify declarative request mapping reached the bespoke upstream
    let captured = seen_req.lock().clone();
    assert_eq!(captured["size"], "2048*2048");
    assert_eq!(captured["input"]["prompt"], "sunlit mountain lake");
    assert_eq!(captured["parameters"]["ratio"], "landscape_16_9");
    assert_eq!(captured["parameters"]["watermark"], false);
    assert!(captured.get("quality").is_none());

    // Verify local /f/* serves the stored PNG cleanly with zero R2
    let img_get = http.get(&completed_url).send().await.unwrap();
    assert_eq!(img_get.status(), StatusCode::OK);
    assert_eq!(img_get.bytes().await.unwrap().len(), png_1x1.len());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_video_24h_streaming_solidification_range_serving_and_trusted_cdn_bypass() {
    let mut fake_mp4 = vec![0x00, 0x00, 0x00, 0x18];
    fake_mp4.extend_from_slice(b"ftypisom");
    fake_mp4.extend_from_slice(&[0x00, 0x00, 0x02, 0x00]);
    fake_mp4.extend_from_slice(b"isomiso2");
    fake_mp4.extend(std::iter::repeat_n(0x42u8, 4096));
    let mp4_len = fake_mp4.len();
    let fetch_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let content_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let vendor_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vendor_origin = format!("http://{}", vendor_listener.local_addr().unwrap());
    let vo_cl = vendor_origin.clone();
    let mp4_cl = fake_mp4.clone();
    let mp4_content_cl = fake_mp4.clone();
    let hits_cl = fetch_hits.clone();
    let content_hits_cl = content_hits.clone();

    let vendor_router = axum::Router::new()
        .route(
            "/v1/videos/vid_demo_001",
            get(move || {
                let vo = vo_cl.clone();
                async move {
                    Json(json!({
                        "id": "vid_demo_001",
                        "object": "video",
                        "status": "completed",
                        "video_url": format!("{}/dl/raw_vendor_clip.mp4", vo),
                        "billing_amount": 0.25,
                        "billing_quota": 125000,
                        "vendor_trace_request": "internal_upstream_trace"
                    }))
                }
            }),
        )
        .route(
            "/dl/raw_vendor_clip.mp4",
            get(move || {
                let b = mp4_cl.clone();
                hits_cl.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                async move { ([(header::CONTENT_TYPE, "video/mp4")], b) }
            }),
        )
        .route(
            "/v1/videos/vid_demo_001/content",
            get(move || {
                let b = mp4_content_cl.clone();
                let prev = content_hits_cl.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                async move {
                    if prev == 0 {
                        (StatusCode::OK, [(header::CONTENT_TYPE, "video/mp4")], b).into_response()
                    } else {
                        // Simulate upstream deleting temporary video file after first fetch
                        (
                            StatusCode::NOT_FOUND,
                            [(header::CONTENT_TYPE, "application/json")],
                            "{\"error\":\"expired on upstream\"}",
                        )
                            .into_response()
                    }
                }
            }),
        );
    tokio::spawn(async move {
        axum::serve(vendor_listener, vendor_router).await.unwrap();
    });

    let tmp_dir = std::env::temp_dir().join(format!("aigate_v090_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let mut init_ctrl = RuntimeControls::default();
    init_ctrl.trusted_cdn_domains = vec!["cdn.official.example".into()];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_090".into(),
        ops_token: "test_ops_pwd_090".into(),
        internal_ops_key: "test_internal_090".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: String::new(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: vendor_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([vendor_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(init_ctrl),
        scrubber: UpstreamScrubber::new(&[vendor_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride::default());

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        axum::serve(gw_listener, app).await.unwrap();
    });

    // Bind `/vid-gw` OpenAI channel to mock video vendor
    let bind_resp = http
        .post(format!("{}/ops/settings", gw_base))
        .header("Authorization", "Bearer test_ops_pwd_090")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "vid_gw",
                "label": "Video Channel",
                "prefix": "/vid-gw",
                "kind": "openai",
                "rule": "openai-ext",
                "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": vendor_origin, "enabled": true }],
                "oss_origin": vendor_origin,
                "folder": "vid"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bind_resp.status(), StatusCode::OK);

    // 0. Default `videoRehostEnabled=false`: strips upstream billing leaks WITHOUT re-hosting/fetching MP4!
    let poll_default: Value = http
        .get(format!("{}/vid-gw/v1/videos/vid_demo_001", gw_base))
        .header("Authorization", "Bearer sk-user-vid")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        poll_default["video_url"].as_str().unwrap().ends_with("/dl/raw_vendor_clip.mp4"),
        "default videoRehostEnabled=false must pass through video_url without R2/local rehost, got {:?}",
        poll_default["video_url"]
    );
    assert!(poll_default.get("billing_amount").is_none(), "must still strip billing_amount in default passthrough mode");
    assert!(poll_default.get("billing_quota").is_none(), "must still strip billing_quota in default passthrough mode");
    assert!(poll_default.get("vendor_trace_request").is_none(), "must still strip vendor *_request leak");
    assert_eq!(fetch_hits.load(std::sync::atomic::Ordering::Relaxed), 0, "default passthrough must NOT fetch upstream MP4");

    // Enable `videoRehostEnabled=true` live via `/ops/settings`
    let enable_rehost_resp = http
        .post(format!("{}/ops/settings", gw_base))
        .header("Authorization", "Bearer test_ops_pwd_090")
        .json(&json!({
            "section": "policies",
            "fastPatch": true,
            "videoRehostEnabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(enable_rehost_resp.status(), StatusCode::OK);

    // 1. Poll `/vid-gw/v1/videos/vid_demo_001` -> now automatically re-hosts MP4 & strips upstream billing leak keys!
    let poll1: Value = http
        .get(format!("{}/vid-gw/v1/videos/vid_demo_001", gw_base))
        .header("Authorization", "Bearer sk-user-vid")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let solidified_url = poll1["video_url"].as_str().unwrap().to_string();
    assert!(
        solidified_url.contains("/f/vid/") && solidified_url.ends_with(".mp4"),
        "expected solidified /f/vid/*.mp4 URL, got {}",
        solidified_url
    );
    assert!(poll1.get("billing_amount").is_none(), "must strip billing_amount");
    assert!(poll1.get("billing_quota").is_none(), "must strip billing_quota");
    assert!(poll1.get("vendor_trace_request").is_none(), "must strip vendor *_request leak");
    assert_eq!(fetch_hits.load(std::sync::atomic::Ordering::Relaxed), 1);

    // 2. Second poll hits 20h deduplication cache without re-fetching upstream MP4!
    let poll2: Value = http
        .get(format!("{}/vid-gw/v1/videos/vid_demo_001", gw_base))
        .header("Authorization", "Bearer sk-user-vid")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(poll2["video_url"].as_str().unwrap(), solidified_url);
    assert_eq!(fetch_hits.load(std::sync::atomic::Ordering::Relaxed), 1);

    // 3. Verify zero-OOM 206 Partial Content byte-range video scrubbing on `/f/vid/*.mp4`
    let range_resp = http
        .get(&solidified_url)
        .header("Range", "bytes=4-11")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp.headers().get(header::CONTENT_RANGE).unwrap().to_str().unwrap(),
        format!("bytes 4-11/{}", mp4_len)
    );
    assert_eq!(&range_resp.bytes().await.unwrap()[..], b"ftypisom");

    // 4. Verify `POST /media/ingest` bypasses configured trusted official CDN (`*.cdn.official.example`) in 0ms
    let trusted_res: Value = http
        .post(format!("{}/media/ingest", gw_base))
        .header("X-Bridge-Token", "test_bridge_090")
        .json(&json!({
            "url": "https://v1-download.cdn.official.example/official_clip.mp4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trusted_res["ok"], true);
    assert_eq!(trusted_res["rehosted"], false);
    assert_eq!(trusted_res["trusted_cdn"], true);
    assert_eq!(
        trusted_res["url"],
        "https://v1-download.cdn.official.example/official_clip.mp4"
    );

    // 5. Verify binary `/vid-gw/v1/videos/vid_demo_001/content` read-through 24h solidification
    //    First GET solidifies into local/R2 storage; second GET + Range still succeed even after upstream expires (404)!
    let c1 = http
        .get(format!("{}/vid-gw/v1/videos/vid_demo_001/content?proxy=1", gw_base))
        .header("Authorization", "Bearer sk-user-vid")
        .send()
        .await
        .unwrap();
    assert_eq!(c1.status(), StatusCode::OK);
    assert_eq!(c1.bytes().await.unwrap().len(), mp4_len);
    assert_eq!(content_hits.load(std::sync::atomic::Ordering::Relaxed), 1);

    let c2_range = http
        .get(format!("{}/vid-gw/v1/videos/vid_demo_001/content?proxy=1", gw_base))
        .header("Authorization", "Bearer sk-user-vid")
        .header("Range", "bytes=4-11")
        .send()
        .await
        .unwrap();
    assert_eq!(c2_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&c2_range.bytes().await.unwrap()[..], b"ftypisom");
    assert_eq!(
        content_hits.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "second /content request must be served from solidified 24h cache without hitting expired upstream"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_upstream_ops_fault_masking_and_failover() {
    let pri_hits = Arc::new(AtomicUsize::new(0));
    let fb_hits = Arc::new(AtomicUsize::new(0));

    let pri_hits_c = pri_hits.clone();
    let pri_app = Router::new().fallback(any(move |req: Request| {
        let hits = pri_hits_c.clone();
        async move {
            hits.fetch_add(1, Ordering::Relaxed);
            let path = req.uri().path().to_string();
            if path.contains("group-deleted") {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": {
                            "code": "GROUP_DELETED",
                            "message": "所属分组已删除 (vendor-secret-group)"
                        }
                    })),
                )
                    .into_response();
            }
            (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": {
                        "message": "Not enough quota: remaining $0.93 for pre-consume"
                    }
                })),
            )
                .into_response()
        }
    }));
    let pri_addr = spawn_router(pri_app).await;
    let pri_origin = format!("http://{}", pri_addr);

    let fb_hits_c = fb_hits.clone();
    let fb_app = Router::new().fallback(any(move |req: Request| {
        let hits = fb_hits_c.clone();
        async move {
            if req.uri().path().contains("/images/generations") {
                hits.fetch_add(1, Ordering::Relaxed);
            }
            let b64 = B64.encode(make_fake_png(1024, 1024));
            Json(json!({
                "created": 1700000100,
                "data": [{ "b64_json": b64 }]
            }))
            .into_response()
        }
    }));
    let fb_addr = spawn_router(fb_app).await;
    let fb_origin = format!("http://{}", fb_addr);

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_fault_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let mut fb_groups = BTreeMap::new();
    fb_groups.insert("oai-fb-grp".to_string(), true);

    let routes = vec![
        RouteConfig {
            id: "oai_nofb".into(),
            label: "OAI Quota Masked".into(),
            prefix: "/oai-nofb".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-ext".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: pri_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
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
            force_url: false,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_nofb".into(),
            family: "gpt_image".into(),
            in_draw_group: false,
            internal_alias: false,
        },
        RouteConfig {
            id: "oai_withfb".into(),
            label: "OAI Quota Failover".into(),
            prefix: "/oai-withfb".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-ext".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: {
                let mut v = vec![RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: pri_origin.clone(),
                    max_inflight: 0,
                    circuit_breaker_enabled: false,
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                }];
                let fb_o: String = fb_origin.clone();
                if !fb_o.trim().is_empty() {
                    v.push(RouteUpstreamEntry {
                        id: "u_2".into(),
                        priority: 2,
                        weight: 1,
                        origin: fb_o,
                        self_pool_semantics: !(false),
                        enabled: true,
                        ..Default::default()
                    });
                }
                v
            },
            fallback_group: "oai-fb-grp".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "oai".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(1),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_withfb".into(),
            family: "gpt_image".into(),
            in_draw_group: false,
            internal_alias: false,
        },
        RouteConfig {
            id: "gem_nofb".into(),
            label: "Gemini Group Masked".into(),
            prefix: "/gem-nofb".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: pri_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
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
            folder: "bn".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: false,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "gem_nofb".into(),
            family: "banana".into(),
            in_draw_group: false,
            internal_alias: false,
        },
    ];

    let mut ctrl = RuntimeControls::default();
    ctrl.fallback_enabled = true;
    ctrl.fallback_groups = fb_groups;

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_fault".into(),
        ops_token: "test_ops_fault".into(),
        internal_ops_key: "test_internal_fault".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: fb_origin.clone(),
        fallback_keys: vec!["sk-fb-test".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), fb_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(ctrl),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), fb_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(routes),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. OpenAI route without fallback: 403 Not enough quota -> masked to 503 without leaking "$0.93"
    let r1 = http
        .post(format!("{}/oai-nofb/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-2.6", "prompt": "a cat" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::SERVICE_UNAVAILABLE);
    let t1 = r1.text().await.unwrap();
    assert!(t1.contains("temporarily busy"));
    assert!(!t1.contains("$0.93"));
    assert!(!t1.contains("Not enough quota"));

    // 2. Gemini route without fallback: 403 GROUP_DELETED -> masked to 503 without leaking group name
    let r2 = http
        .post(format!(
            "{}/gem-nofb/v1beta/models/group-deleted:generateContent",
            gw_base
        ))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "contents": [{ "role": "user", "parts": [{ "text": "a cat" }] }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::SERVICE_UNAVAILABLE);
    let t2 = r2.text().await.unwrap();
    assert!(t2.contains("temporarily busy"));
    assert!(!t2.contains("GROUP_DELETED"));
    assert!(!t2.contains("vendor-secret-group"));

    // 3. OpenAI route WITH fallback: primary 403 Not enough quota triggers backup failover -> 200 OK!
    let r3 = http
        .post(format!("{}/oai-withfb/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-2.6", "prompt": "a cat" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(fb_hits.load(Ordering::Relaxed), 1);

    // 4. Verify authenticated /relay SSRF guard still blocks localhost targets
    let r4 = http
        .post(format!("{}/relay", gw_base))
        .header("X-Bridge-Token", "test_bridge_fault")
        .header("X-Target-Url", format!("{}/v1/videos", pri_origin))
        .json(&json!({ "model": "seedance-2.0-fast", "prompt": "a dog" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::BAD_REQUEST);

    // Allow spawned ops alert tasks to run; 1 single hit per route must be suppressed by default faultHitThreshold=3
    tokio::time::sleep(Duration::from_millis(80)).await;
    let stats_pre: Value = http
        .get(format!("{}/ops/stats?tail=5", gw_base))
        .header("X-Ops-Token", "test_ops_fault")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events_pre = stats_pre["recentEvents"].as_array().unwrap();
    assert!(
        !events_pre.iter().any(|e| e["summary"].as_str().unwrap_or("").contains("上游账务/渠道告警")),
        "single-hit fault should be suppressed until faultHitThreshold (3) is reached: {:?}",
        events_pre
    );
    assert_eq!(stats_pre["controls"]["alertPolicy"]["faultHitThreshold"], json!(3));

    // Send 2 more 403 quota faults on /oai-nofb (total 3 hits in 5m) -> must trigger consolidated channel alert
    for _ in 0..2 {
        let rx = http
            .post(format!("{}/oai-nofb/v1/images/generations", gw_base))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-2.6", "prompt": "a cat" }))
            .send()
            .await
            .unwrap();
        assert_eq!(rx.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    let stats: Value = http
        .get(format!("{}/ops/stats?tail=5", gw_base))
        .header("X-Ops-Token", "test_ops_fault")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events = stats["recentEvents"].as_array().unwrap();
    assert!(
        events.iter().any(|e| {
            let s = e["summary"].as_str().unwrap_or("");
            s.contains("上游账务/渠道告警") && s.contains("5分命中 3 次")
        }),
        "expected consolidated 3-hit upstream ops fault alert event in dashboard events: {:?}",
        events
    );

    // 5. Verify live alertPolicy update via POST /ops/config
    let cfg_res: Value = http
        .post(format!("{}/ops/config", gw_base))
        .header("X-Ops-Token", "test_ops_fault")
        .json(&json!({
            "alertPolicy": {
                "notifyRecovery": true,
                "faultHitThreshold": 5,
                "faultCooldownMin": 120,
                "groupCooldownMin": 45
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_res["controls"]["alertPolicy"]["notifyRecovery"], json!(true));
    assert_eq!(cfg_res["controls"]["alertPolicy"]["faultHitThreshold"], json!(5));
    assert_eq!(cfg_res["controls"]["alertPolicy"]["faultCooldownMin"], json!(120));
    assert_eq!(cfg_res["controls"]["alertPolicy"]["groupCooldownMin"], json!(45));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_oai_strict_upstream_full_5_protocol_bridge_chat_responses_and_multipart() {
    let chat_hits = Arc::new(AtomicUsize::new(0));
    let resp_hits = Arc::new(AtomicUsize::new(0));
    let gen_hits = Arc::new(AtomicUsize::new(0));
    let edit_hits = Arc::new(AtomicUsize::new(0));

    let ch_c = chat_hits.clone();
    let rs_c = resp_hits.clone();
    let gn_c = gen_hits.clone();
    let ed_c = edit_hits.clone();

    let strict_upstream = Router::new().fallback(any(move |req: Request| {
        let ch = ch_c.clone();
        let rs = rs_c.clone();
        let gn = gn_c.clone();
        let ed = ed_c.clone();
        async move {
            let path = req.uri().path().to_string();
            let ct = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();

            if path.ends_with("/v1/chat/completions") {
                ch.fetch_add(1, Ordering::Relaxed);
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "type": "invalid_request_error",
                            "message": "This model is not supported on the Chat Completions endpoint"
                        }
                    })),
                )
                    .into_response();
            }
            if path.ends_with("/v1/responses") {
                rs.fetch_add(1, Ordering::Relaxed);
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "type": "invalid_request_error",
                            "message": "This model is not supported on the Responses endpoint"
                        }
                    })),
                )
                    .into_response();
            }
            if path.ends_with("/v1/images/generations") {
                gn.fetch_add(1, Ordering::Relaxed);
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if parsed.get("aspect_ratio").is_some() || parsed.get("image_size").is_some() {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": { "message": "Unknown parameter: aspect_ratio" } })),
                    )
                        .into_response();
                }
                let b64 = B64.encode(make_fake_png(1536, 1024));
                return Json(json!({
                    "created": 1700000200,
                    "data": [{ "b64_json": b64 }]
                }))
                .into_response();
            }
            if path.ends_with("/v1/images/edits") {
                ed.fetch_add(1, Ordering::Relaxed);
                if !ct.to_ascii_lowercase().contains("multipart/form-data") {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": { "message": "edits requires multipart/form-data" } })),
                    )
                        .into_response();
                }
                let parts = aigate::media::parse_multipart_zero_copy(body, &ct).unwrap_or_default();
                let has_bin_image = parts.iter().any(|p| p.name == "image" && p.filename.is_some() && !p.bytes.is_empty());
                let has_forbidden_ext = parts.iter().any(|p| matches!(p.name.as_str(), "aspect_ratio" | "image_size" | "resolution"));
                let prompt_txt = parts
                    .iter()
                    .find(|p| p.name == "prompt")
                    .map(|p| String::from_utf8_lossy(&p.bytes).to_string())
                    .unwrap_or_default();
                if !has_bin_image || has_forbidden_ext || !prompt_txt.contains("16:9") {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": {
                                "message": format!("bad edits multipart: bin={} forbidden={} prompt={}", has_bin_image, has_forbidden_ext, prompt_txt)
                            }
                        })),
                    )
                        .into_response();
                }
                let b64 = B64.encode(make_fake_png(1536, 1024));
                return Json(json!({
                    "created": 1700000201,
                    "data": [{ "b64_json": b64 }]
                }))
                .into_response();
            }
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
    }));
    let up_addr = spawn_router(strict_upstream).await;
    let up_origin = format!("http://{}", up_addr);

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_oai5_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let routes = vec![
        RouteConfig {
            id: "oai_ad".into(),
            label: "GPT-Image AD".into(),
            prefix: "/oai-ad".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-strict".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: up_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "gpt-image ad".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "ad".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: true,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: true,
            keep_ext_fields: false,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_ad".into(),
            family: "gpt_image".into(),
            in_draw_group: false,
            internal_alias: false,
        },
        RouteConfig {
            id: "oai_passthrough".into(),
            label: "OpenAI Native Passthrough".into(),
            prefix: "/oai-pass".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-ext".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: up_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "openai pass".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "ad".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: true,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_passthrough".into(),
            family: "gpt_image".into(),
            in_draw_group: false,
            internal_alias: false,
        },
    ];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_oai5".into(),
        ops_token: "test_ops_oai5".into(),
        internal_ops_key: "test_internal_oai5".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: up_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([up_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[up_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(routes),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    let ref_png_data_uri = format!("data:image/png;base64,{}", B64.encode(make_fake_png(512, 512)));

    // 1. /v1/chat/completions (text-only, non-stream) -> direct explicit bridge to /v1/images/generations (0 probes!)
    let r_chat1 = http
        .post(format!("{}/oai-ad/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .json(&json!({
            "model": "gpt-image-2.6",
            "aspect_ratio": "16:9",
            "messages": [{ "role": "user", "content": "a neon cyberpunk dinosaur" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_chat1.status(), StatusCode::OK);
    let j_chat1: Value = r_chat1.json().await.unwrap();
    assert_eq!(j_chat1["object"], "chat.completion");
    let c1_txt = j_chat1["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(c1_txt.contains("![image](") && c1_txt.contains("/f/ad/"));
    assert_eq!(chat_hits.load(Ordering::Relaxed), 0, "explicit bridge_chat_to_images=true must not probe /v1/chat/completions");

    // 2. /v1/chat/completions (multimodal image edit + stream: true) -> direct bridge to multipart /v1/images/edits!
    let r_chat2 = http
        .post(format!("{}/oai-ad/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .json(&json!({
            "model": "gpt-image-2.6",
            "stream": true,
            "aspect_ratio": "16:9",
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "change background to sunset beach" },
                    { "type": "image_url", "image_url": { "url": ref_png_data_uri } }
                ]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_chat2.status(), StatusCode::OK);
    let sse_chat2 = r_chat2.text().await.unwrap();
    assert!(sse_chat2.contains("chat.completion.chunk") && sse_chat2.contains("/f/ad/") && sse_chat2.contains("[DONE]"));
    assert_eq!(chat_hits.load(Ordering::Relaxed), 0);
    assert_eq!(edit_hits.load(Ordering::Relaxed), 1);

    // 3. /v1/responses (text-only, non-stream, with image_generation tool) -> direct explicit bridge to /v1/images/generations
    let r_resp1 = http
        .post(format!("{}/oai-ad/v1/responses", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .json(&json!({
            "model": "gpt-image-2.6",
            "input": "draw a sunny valley 16:9",
            "tools": [{ "type": "image_generation", "size": "1536x1024", "quality": "high" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_resp1.status(), StatusCode::OK);
    let j_resp1: Value = r_resp1.json().await.unwrap();
    assert_eq!(j_resp1["object"], "response");
    assert_eq!(j_resp1["output"][0]["type"], "image_generation_call");
    assert!(j_resp1["output"][0]["result"].as_str().unwrap().contains("/f/ad/"));
    assert!(j_resp1["output_text"].as_str().unwrap().contains("![image]("));
    assert_eq!(resp_hits.load(Ordering::Relaxed), 0, "explicit bridge_chat_to_images=true must not probe /v1/responses");

    // 4. /v1/responses (multimodal input_image + stream: true) -> direct bridge to multipart /v1/images/edits
    let r_resp2 = http
        .post(format!("{}/oai-ad/v1/responses", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .json(&json!({
            "model": "gpt-image-2.6",
            "stream": true,
            "aspect_ratio": "16:9",
            "input": [{
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "make it snowy" },
                    { "type": "input_image", "image_url": ref_png_data_uri }
                ]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_resp2.status(), StatusCode::OK);
    let sse_resp2 = r_resp2.text().await.unwrap();
    assert!(sse_resp2.contains("event: response.created") && sse_resp2.contains("event: response.completed") && sse_resp2.contains("/f/ad/"));
    assert_eq!(resp_hits.load(Ordering::Relaxed), 0);
    assert_eq!(edit_hits.load(Ordering::Relaxed), 2);

    // 5. /v1/images/edits multipart with text data-URI `image` field + `aspect_ratio=16:9` -> converted to binary file part + ratio prompt!
    let (mp_ct, mp_body) = build_multipart_body(
        &[
            ("model".into(), "gpt-image-2.6".into()),
            ("prompt".into(), "turn into watercolor".into()),
            ("aspect_ratio".into(), "16:9".into()),
            ("image".into(), ref_png_data_uri.clone()),
        ],
        &[],
    );
    let r_mp = http
        .post(format!("{}/oai-ad/v1/images/edits", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .header(header::CONTENT_TYPE, mp_ct)
        .body(mp_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r_mp.status(), StatusCode::OK);
    assert_eq!(edit_hits.load(Ordering::Relaxed), 3);

    // 6. /v1/images/edits JSON with NO reference image -> auto-routed to /v1/images/generations
    let r_ed_txt = http
        .post(format!("{}/oai-ad/v1/images/edits", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .json(&json!({
            "model": "gpt-image-2.6",
            "prompt": "minimalist logo",
            "aspect_ratio": "1:1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ed_txt.status(), StatusCode::OK);
    assert_eq!(gen_hits.load(Ordering::Relaxed), 3);

    // 7. Route with bridge_chat_to_images=false (`openai-ext`) must pass /v1/chat/completions through untouched (zero silent conversion)
    let r_pass = http
        .post(format!("{}/oai-pass/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-ad")
        .json(&json!({
            "model": "gpt-5.4",
            "messages": [{ "role": "user", "content": "hello" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_pass.status(), StatusCode::BAD_REQUEST);
    assert_eq!(chat_hits.load(Ordering::Relaxed), 1, "bridge_chat_to_images=false must forward directly to /v1/chat/completions");
    assert_eq!(gen_hits.load(Ordering::Relaxed), 3, "must not convert passthrough chat to /v1/images/generations");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_site_prefer_self_pool_with_reverse_fallback_and_instant_toggle() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "aigate_e2e_prefer_self_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let primary_hits = Arc::new(AtomicUsize::new(0));
    let self_hits = Arc::new(AtomicUsize::new(0));
    let self_fail_mode = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let last_primary_auth = Arc::new(parking_lot::Mutex::new(String::new()));
    let last_self_auth = Arc::new(parking_lot::Mutex::new(String::new()));
    let last_self_path = Arc::new(parking_lot::Mutex::new(String::new()));
    let last_self_body = Arc::new(parking_lot::Mutex::new(Value::Null));

    let png_b64 = B64.encode(make_fake_png(1024, 1024));

    // Mock upstream primary (e.g. external S1)
    let p_hits_c = primary_hits.clone();
    let p_auth_c = last_primary_auth.clone();
    let p_b64 = png_b64.clone();
    let primary_app = Router::new().fallback(move |headers: axum::http::HeaderMap, _body: Bytes| {
        let hits = p_hits_c.clone();
        let auth_slot = p_auth_c.clone();
        let b64 = p_b64.clone();
        async move {
            hits.fetch_add(1, Ordering::Relaxed);
            let auth_v = headers
                .get(header::AUTHORIZATION)
                .or_else(|| headers.get("x-goog-api-key"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            *auth_slot.lock() = auth_v;
            (
                StatusCode::OK,
                Json(json!({
                    "candidates": [{
                        "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }] }
                    }],
                    "data": [{ "b64_json": b64 }]
                })),
            )
                .into_response()
        }
    });
    let primary_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_origin = format!("http://127.0.0.1:{}", primary_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(primary_listener, primary_app).await;
    });

    // Mock self-hosted pool
    let s_hits_c = self_hits.clone();
    let s_fail_c = self_fail_mode.clone();
    let s_auth_c = last_self_auth.clone();
    let s_path_c = last_self_path.clone();
    let s_body_c = last_self_body.clone();
    let s_b64 = png_b64.clone();
    let self_app = Router::new().fallback(move |req: Request| {
        let hits = s_hits_c.clone();
        let fail_flag = s_fail_c.clone();
        let auth_slot = s_auth_c.clone();
        let path_slot = s_path_c.clone();
        let body_slot = s_body_c.clone();
        let b64 = s_b64.clone();
        async move {
            let path = req.uri().path().to_string();
            if path == "/v1/models" {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "data": [
                            { "id": "gemini-3-pro-image" },
                            { "id": "gemini-3.1-flash-image" },
                            { "id": "gemini-image-alias-3" },
                            { "id": "gpt-image-1" }
                        ]
                    })),
                )
                    .into_response();
            }
            hits.fetch_add(1, Ordering::Relaxed);
            *path_slot.lock() = path.clone();
            let auth_v = req
                .headers()
                .get(header::AUTHORIZATION)
                .or_else(|| req.headers().get("x-goog-api-key"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            *auth_slot.lock() = auth_v;
            let req_bytes = to_bytes(req.into_body(), 4 * 1024 * 1024).await.unwrap_or_default();
            if let Ok(jv) = serde_json::from_slice::<Value>(&req_bytes) {
                *body_slot.lock() = jv;
            }
            if fail_flag.load(Ordering::Relaxed) {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "self pool temporary overload" } })),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                Json(json!({
                    "candidates": [{
                        "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }] }
                    }],
                    "data": [{ "b64_json": b64 }]
                })),
            )
                .into_response()
        }
    });
    let self_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let self_origin = format!("http://127.0.0.1:{}", self_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(self_listener, self_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let routes = vec![
        RouteConfig {
            id: "banana_dual".into(),
            label: "Banana Dual".into(),
            prefix: "/banana-dual".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
            upstreams: {
                let mut v = vec![RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: primary_origin.clone(),
                    max_inflight: 0,
                    circuit_breaker_enabled: false,
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                }];
                let fb_o: String = self_origin.clone();
                if !fb_o.trim().is_empty() {
                    v.push(RouteUpstreamEntry {
                        id: "u_2".into(),
                        priority: 2,
                        weight: 1,
                        origin: fb_o,
                        self_pool_semantics: !(false),
                        enabled: true,
                        ..Default::default()
                    });
                }
                v
            },
            oss_origin: String::new(),
            fallback_group: "香蕉分组".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "bn".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: false,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(1),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "banana_dual".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "oai_dual".into(),
            label: "OpenAI Dual".into(),
            prefix: "/oai-dual".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-ext".into(),
        model_map: std::collections::BTreeMap::new(),
            upstreams: {
                let mut v = vec![RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: primary_origin.clone(),
                    max_inflight: 0,
                    circuit_breaker_enabled: false,
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                }];
                let fb_o: String = self_origin.clone();
                if !fb_o.trim().is_empty() {
                    v.push(RouteUpstreamEntry {
                        id: "u_2".into(),
                        priority: 2,
                        weight: 1,
                        origin: fb_o,
                        self_pool_semantics: !(false),
                        enabled: true,
                        ..Default::default()
                    });
                }
                v
            },
            oss_origin: String::new(),
            fallback_group: "oai_group".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "oa".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: false,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(1),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_dual".into(),
            family: "gpt_image".into(),
            in_draw_group: true,
            internal_alias: false,
        },
    ];

    let mut ctrl = RuntimeControls::default();
    ctrl.fallback_enabled = true;
    ctrl.fallback_concurrency_limit = 60;
    ctrl.prefer_self_pool_sites.insert("api".into(), true);

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate Test".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test-bridge".into(),
        ops_token: "test-ops-secret".into(),
        internal_ops_key: "test-internal-key".into(),
        tasks_dir: tmp_dir.join("tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: primary_origin.clone(),
        fallback_origin: self_origin.clone(),
        fallback_keys: vec!["sk-self-pool-key".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([primary_origin.clone(), self_origin.clone()]),
        gemini_primary_model_map: test_gemini_primary_model_map(),
        oai_primary_model_map: test_oai_primary_model_map(),
        self_pool_model_map: test_self_pool_model_map(),
        controls: RwLock::new(ctrl),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(routes),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    ops.refresh_upstream_models().await;
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Primary routing on GeminiDual bridges OpenAI `/v1/images/generations` directly to native Gemini `/v1beta/models/{model}:generateContent`
    //    with exact `generationConfig.imageConfig` (`aspectRatio`, `imageSize`) — zero WxH double-conversion, zero hidden site override!
    let r1 = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("x-site", "api")
        .header("Authorization", "Bearer sk-api-primary-key")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "a happy cat",
            "aspect_ratio": "4:3",
            "image_size": "8K"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(primary_hits.load(Ordering::Relaxed), 1);
    assert_eq!(self_hits.load(Ordering::Relaxed), 0);
    assert_eq!(*last_primary_auth.lock(), "Bearer sk-api-primary-key");

    // 2. OpenAI route ALSO hits primary directly regardless of site header!
    let r2_oai = http
        .post(format!("{}/oai-dual/v1/images/generations", gw_base))
        .header("x-site", "api")
        .header("Authorization", "Bearer sk-api-primary-key")
        .json(&json!({ "model": "gpt-image-1", "prompt": "oai primary check" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2_oai.status(), StatusCode::OK);
    assert_eq!(primary_hits.load(Ordering::Relaxed), 2);
    assert_eq!(self_hits.load(Ordering::Relaxed), 0);

    // 3. Dedicated site stays on primary untouched!
    let r3 = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("x-site", "dedicated")
        .header("Authorization", "Bearer sk-ded-primary-key")
        .json(&json!({ "model": "image-alias-pro", "prompt": "a mountain" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(self_hits.load(Ordering::Relaxed), 0);
    assert_eq!(primary_hits.load(Ordering::Relaxed), 3);
    assert_eq!(*last_primary_auth.lock(), "Bearer sk-ded-primary-key");

    // 5. Guest Mode (default OFF -> /status 404, /ops/dashboard 401; toggle ON -> /status 200 pure guest, /ops/dashboard STILL 401)
    let r_guest_off_status = http.get(format!("{}/status", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_off_status.status(), StatusCode::NOT_FOUND);
    let r_guest_off_dash = http.get(format!("{}/ops/dashboard", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_off_dash.status(), StatusCode::UNAUTHORIZED);
    let r_guest_off_stats = http.get(format!("{}/ops/stats", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_off_stats.status(), StatusCode::UNAUTHORIZED);

    let r_enable_guest = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({
            "section": "policies",
            "fastPatch": true,
            "guestModeEnabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_enable_guest.status(), StatusCode::OK);

    // /ops/dashboard must ALWAYS require admin login even when guest mode is ON
    let r_admin_dash_unauth = http.get(format!("{}/ops/dashboard", gw_base)).send().await.unwrap();
    assert_eq!(r_admin_dash_unauth.status(), StatusCode::UNAUTHORIZED);

    // /status returns clean guest HTML without leaking admin token (even if admin token is passed)
    let r_guest_status = http.get(format!("{}/status?token=test-ops-secret", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_status.status(), StatusCode::OK);
    let status_html = r_guest_status.text().await.unwrap();
    assert!(!status_html.contains("test-ops-secret"), "/status must never inject admin token");
    assert!(status_html.contains("guestPage: \"1\" === \"1\""), "/status must boot in guest mode");

    let r_guest_login = http.get(format!("{}/ops/login", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_login.status(), StatusCode::OK);
    let r_guest_settings = http.get(format!("{}/ops/settings", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_settings.status(), StatusCode::UNAUTHORIZED, "admin settings must remain strictly 401 in guest mode");
    let r_guest_pools = http.get(format!("{}/ops/pools", gw_base)).send().await.unwrap();
    assert_eq!(r_guest_pools.status(), StatusCode::UNAUTHORIZED, "admin pools must remain strictly 401 in guest mode");

    // Both unauthenticated /ops/stats and authenticated /ops/stats?guest=1 must be strictly sanitized
    for stats_url in [
        format!("{}/ops/stats", gw_base),
        format!("{}/ops/stats?token=test-ops-secret&guest=1", gw_base),
    ] {
        let r_guest_stats = http.get(&stats_url).send().await.unwrap();
        assert_eq!(r_guest_stats.status(), StatusCode::OK);
        let gj: Value = r_guest_stats.json().await.unwrap();
        assert_eq!(gj["guestMode"], json!(true));
        assert!(gj["windows"]["h24"]["gen"].get("validSuccessPct").is_some());
        assert!(gj["windows"]["h24"]["gen"].get("total").is_none(), "guest stats must strip total");
        assert!(gj["windows"]["h24"]["gen"].get("rpm").is_none(), "guest stats must strip rpm");
        assert!(gj["windows"]["h24"]["gen"].get("ok2xx").is_none(), "guest stats must strip ok2xx");
        assert!(gj["windows"]["h24"]["gen"].get("s5xx").is_none(), "guest stats must strip s5xx");
        assert!(gj["windows"]["h24"].get("fbRescued").is_none(), "guest stats must strip fbRescued");
        assert!(gj["concurrency"].as_object().unwrap().is_empty(), "guest stats must strip concurrency");
        assert!(gj["series24h"].get("total").is_none(), "guest series24h must strip total array");
        assert!(gj["series24h"].get("rate").is_some(), "guest series24h must keep rate array");
        assert!(gj["uptime24h"]["gen"].as_array().map_or(false, |a| a.len() == 24), "guest uptime24h must provide 24 hourly buckets");
        assert!(gj["recentEvents"].as_array().unwrap().is_empty());
    }

    // Verify gzip compression works on /ops/stats
    let r_gzip = http
        .get(format!("{}/ops/stats?guest=1", gw_base))
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(r_gzip.status(), StatusCode::OK);
    let r_gzip_json: Value = r_gzip.json().await.unwrap();
    assert_eq!(r_gzip_json["guestMode"], json!(true));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_v014_channel_prefer_backup_hot_storage_and_content_guard() {
    let tmp_dir = std::env::temp_dir().join(format!("aigate-v014-e2e-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let primary_hits = Arc::new(AtomicUsize::new(0));
    let backup_hits = Arc::new(AtomicUsize::new(0));
    let ai_guard_hits = Arc::new(AtomicUsize::new(0));

    // Mock Primary Upstream
    let p_hits_cl = primary_hits.clone();
    let primary_router = Router::new()
        .route("/v1/models", axum::routing::get(|| async { Json(json!({ "data": [{ "id": "gpt-image-1" }] })) }))
        .fallback(move |Json(body): Json<Value>| {
            let hits = p_hits_cl.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if body
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .contains("trigger_upstream_451")
                {
                    return (
                        StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                        Json(json!({ "error": { "message": "raw vendor unsafe" } })),
                    )
                        .into_response();
                }
                Json(json!({ "data": [{ "url": "https://primary.invalid/img.png", "revised_prompt": "from-primary" }] }))
                    .into_response()
            }
        });
    let p_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_origin = format!("http://127.0.0.1:{}", p_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(p_listener, primary_router).await;
    });

    // Mock Backup Upstream
    let b_hits_cl = backup_hits.clone();
    let backup_router = Router::new()
        .route("/v1/models", axum::routing::get(|| async { Json(json!({ "data": [{ "id": "gpt-image-1" }] })) }))
        .fallback(move |Json(body): Json<Value>| {
            let hits = b_hits_cl.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if body
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .contains("trigger_upstream_451")
                {
                    return (
                        StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                        Json(json!({ "error": { "message": "raw vendor unsafe" } })),
                    )
                        .into_response();
                }
                Json(json!({ "data": [{ "url": "https://backup.invalid/img.png", "revised_prompt": "from-backup" }] }))
                    .into_response()
            }
        });
    let b_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backup_origin = format!("http://127.0.0.1:{}", b_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(b_listener, backup_router).await;
    });

    // Mock External AI Guard Server (supports both /v1/chat/completions and /v1/moderations)
    let ai_hits_cl = ai_guard_hits.clone();
    let ai_router = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post({
                let hits = ai_hits_cl.clone();
                move |Json(body): Json<Value>| {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let content = body.pointer("/messages/0/content").and_then(|v| v.as_str()).unwrap_or("");
                        let reply = if content.to_lowercase().contains("ai_bad_phrase") {
                            "BLOCK: semantic safety violation"
                        } else {
                            "SAFE"
                        };
                        Json(json!({
                            "choices": [{ "message": { "role": "assistant", "content": reply } }]
                        }))
                    }
                }
            }),
        )
        .route(
            "/v1/moderations",
            axum::routing::post(move |Json(body): Json<Value>| async move {
                let inp = body.get("input").and_then(|v| v.as_str()).unwrap_or("");
                let flagged = inp.to_lowercase().contains("mod_bad_phrase");
                Json(json!({
                    "results": [{
                        "flagged": flagged,
                        "categories": { "violence": flagged }
                    }]
                }))
            }),
        );
    let ai_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ai_origin = format!("http://127.0.0.1:{}", ai_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(ai_listener, ai_router).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let route = RouteConfig {
        id: "oai_v014".into(),
        label: "OpenAI Universal".into(),
        prefix: "/oai".into(),
        kind: RouteKind::OpenAi,
        rule: "openai-ext".into(),
        model_map: std::collections::BTreeMap::new(),
        upstreams: {
            let mut v = vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: primary_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }];
            let fb_o: String = backup_origin.clone();
            if !fb_o.trim().is_empty() {
                v.push(RouteUpstreamEntry {
                    id: "u_2".into(),
                    priority: 2,
                    weight: 1,
                    origin: fb_o,
                    self_pool_semantics: !(false),
                    enabled: true,
                    ..Default::default()
                });
            }
            v
        },
        oss_origin: String::new(),
        fallback_group: "universal_img".into(),
        oai_fallback_group: String::new(),
        direct_fallback_models: Vec::new(),
        direct_fallback_sites: Vec::new(),
        asset_proxy_prefix: String::new(),
        async_model_prefixes: Vec::new(),
        folder: "oa".into(),
        is_self_pool: false,
        dual_protocol: false,
        force_base64: false,
        force_url: false,
        allow_text_modality_url: true,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: false,
        enable_fallback: true,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: Some(1),
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "oai_v014".into(),
        family: "gpt_image".into(),
        in_draw_group: true,
        internal_alias: false,
    };

    let mut ctrl = RuntimeControls::default();
    ctrl.fallback_enabled = true;
    ctrl.fallback_concurrency_limit = 60;

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate v014 Test".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test-bridge".into(),
        ops_token: "test-ops-secret".into(),
        internal_ops_key: "test-internal-key".into(),
        tasks_dir: tmp_dir.join("tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: String::new(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: primary_origin.clone(),
        fallback_origin: backup_origin.clone(),
        fallback_keys: vec!["sk-backup-key".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: vec![route.clone()],
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([primary_origin.clone(), backup_origin.clone()]),
        gemini_primary_model_map: test_gemini_primary_model_map(),
        oai_primary_model_map: test_oai_primary_model_map(),
        self_pool_model_map: test_self_pool_model_map(),
        controls: RwLock::new(ctrl),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(vec![route.clone()]),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    ops.refresh_upstream_models().await;
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Default route hits primary upstream cleanly
    let r_pri = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "a clean sunrise" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_pri.status(), StatusCode::OK);
    assert_eq!(primary_hits.load(Ordering::SeqCst), 1);
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0);

    // 2. Toggle per-route enable_fallback & size_intercept_enabled via fast `route_toggle` (preserving chain!)
    let r_tog_off = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({
            "section": "route_toggle",
            "prefix": "/oai",
            "enable_fallback": false,
            "size_intercept_enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_tog_off.status(), StatusCode::OK);
    let tog_j: Value = r_tog_off.json().await.unwrap();
    assert_eq!(tog_j["routes"][0]["enable_fallback"], json!(false));
    assert_eq!(tog_j["routes"][0]["size_intercept_enabled"], json!(true));
    assert_eq!(tog_j["routes"][0]["upstreams"][1]["origin"], json!(backup_origin));

    let r_pri2 = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "a clean mountain" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_pri2.status(), StatusCode::OK);
    assert_eq!(primary_hits.load(Ordering::SeqCst), 2, "route must continue hitting primary upstream");
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0);

    // 3. Hot-reload storage settings + online write/delete probe (/ops/storage/test)
    let r_st_probe = http
        .post(format!("{}/ops/storage/test?token=test-ops-secret", gw_base))
        .json(&json!({ "mode": "local" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_st_probe.status(), StatusCode::OK);
    let st_probe_j: Value = r_st_probe.json().await.unwrap();
    assert_eq!(st_probe_j["ok"], json!(true));
    assert_eq!(st_probe_j["mode"], json!("local"));

    let r_st_save = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({
            "section": "storage",
            "mode": "local",
            "localMediaTtlHours": 72,
            "maxVideoIngestMb": 128
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_st_save.status(), StatusCode::OK);
    let st_saved_j: Value = r_st_save.json().await.unwrap();
    assert_eq!(st_saved_j["storage"]["localMediaTtlHours"], json!(72));
    assert_eq!(st_saved_j["storage"]["maxVideoIngestMb"], json!(128));

    // 4. Online Guard Probe (/ops/guard/test) across keyword, regex, AI Chat & OpenAI Moderations
    let r_gt_mod = http
        .post(format!("{}/ops/guard/test?token=test-ops-secret", gw_base))
        .json(&json!({
            "text": "please draw mod_bad_phrase",
            "scope": "image",
            "guard": {
                "blockedKeywords": "",
                "blockedRegexes": "",
                "aiEnabled": true,
                "aiMode": "moderation",
                "aiBaseUrl": ai_origin,
                "aiApiKey": "sk-guard",
                "failOpen": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_gt_mod.status(), StatusCode::OK);
    let gt_mod_j: Value = r_gt_mod.json().await.unwrap();
    assert_eq!(gt_mod_j["allowed"], json!(false));
    assert_eq!(gt_mod_j["stage"], json!("ai_moderation"));

    // 5. Save & hot-enable Two-Stage Content Guard (local keyword + regex + mock AI Chat)
    let r_g_save = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({
            "section": "guard",
            "enabled": true,
            "scopeImage": true,
            "scopeVideo": true,
            "scopeText": false,
            "blockedKeywords": "local_banned_kw",
            "blockedRegexes": "(?i)ban-code-\\d{3}",
            "aiEnabled": true,
            "aiMode": "chat",
            "aiBaseUrl": ai_origin,
            "aiApiKey": "sk-guard",
            "aiModel": "gpt-4o-mini",
            "failOpen": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_g_save.status(), StatusCode::OK);

    // 5a. Stage 1 keyword block -> HTTP 451, ZERO upstream hits, ZERO AI guard hits
    let r_kw = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "draw LOCAL_BANNED_KW" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_kw.status(), StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS);
    assert_eq!(r_kw.headers().get("x-aigate-guard").and_then(|v| v.to_str().ok()), Some("blocked"));
    assert_eq!(primary_hits.load(Ordering::SeqCst), 2, "blocked request must not touch upstream");
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0, "blocked request must not touch backup");
    assert_eq!(ai_guard_hits.load(Ordering::SeqCst), 0, "stage-1 block must short-circuit before AI");

    // 5b. Stage 2 AI Chat block -> HTTP 451, ZERO upstream hits
    let r_ai_blk = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "draw ai_bad_phrase" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ai_blk.status(), StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS);
    assert_eq!(primary_hits.load(Ordering::SeqCst), 2, "AI-blocked request must not touch upstream");
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0, "AI-blocked request must not touch backup");
    assert_eq!(ai_guard_hits.load(Ordering::SeqCst), 1);

    // 5c. Clean prompt passes both stages -> HTTP 200 (and 2nd identical prompt hits 5m SHA-256 cache!)
    for _ in 0..2 {
        let r_ok = http
            .post(format!("{}/oai/v1/images/generations", gw_base))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-1", "prompt": "peaceful ocean waves" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
    }
    assert_eq!(primary_hits.load(Ordering::SeqCst), 4);
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0);
    assert_eq!(ai_guard_hits.load(Ordering::SeqCst), 2, "second identical clean prompt must hit 5-min AI cache");

    // 5d. Fail-Open check: dead AI guard endpoint with failOpen=true allows traffic cleanly
    let r_fo_test = http
        .post(format!("{}/ops/guard/test?token=test-ops-secret", gw_base))
        .json(&json!({
            "text": "normal landscape",
            "scope": "image",
            "guard": {
                "blockedKeywords": "",
                "blockedRegexes": "",
                "aiEnabled": true,
                "aiMode": "chat",
                "aiBaseUrl": "http://127.0.0.1:1",
                "aiTimeoutMs": 500,
                "failOpen": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_fo_test.status(), StatusCode::OK);
    let fo_j: Value = r_fo_test.json().await.unwrap();
    assert_eq!(fo_j["allowed"], json!(true));
    assert_eq!(fo_j["stage"], json!("ai_fail_open"));

    // 5e. Custom safety response status + message hot-reloads for BOTH pre-request guard AND upstream 451 (even with guard OFF!)
    let r_bad_st = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({ "section": "guard", "safetyResponseStatus": 500 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_st.status(), StatusCode::BAD_REQUEST);

    let r_custom_save = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({
            "section": "guard",
            "enabled": true,
            "safetyResponseStatus": 400,
            "safetyResponseMessage": "内容违规，请修改后重试"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_custom_save.status(), StatusCode::OK);
    let custom_cfg: Value = r_custom_save.json().await.unwrap();
    assert_eq!(custom_cfg["contentGuard"]["safetyResponseStatus"], json!(400));
    assert_eq!(custom_cfg["contentGuard"]["safetyResponseMessage"], json!("内容违规，请修改后重试"));

    let r_kw_custom = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "draw local_banned_kw again" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_kw_custom.status(), StatusCode::BAD_REQUEST);
    assert_eq!(r_kw_custom.headers().get("x-aigate-safety").and_then(|v| v.to_str().ok()), Some("blocked"));
    assert_eq!(r_kw_custom.headers().get("x-aigate-guard").and_then(|v| v.to_str().ok()), Some("blocked"));
    let kw_custom_body: Value = r_kw_custom.json().await.unwrap();
    assert_eq!(kw_custom_body["error"]["message"], json!("内容违规，请修改后重试"));

    // Turn pre-request guard OFF; upstream 451 must STILL use the custom 400 + custom message!
    let r_guard_off = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({ "section": "guard", "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_guard_off.status(), StatusCode::OK);

    let r_up_451 = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "trigger_upstream_451 please" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_up_451.status(), StatusCode::BAD_REQUEST);
    assert_eq!(r_up_451.headers().get("x-aigate-safety").and_then(|v| v.to_str().ok()), Some("blocked"));
    assert!(r_up_451.headers().get("x-aigate-guard").is_none());
    let up_451_body: Value = r_up_451.json().await.unwrap();
    assert_eq!(up_451_body["error"]["message"], json!("内容违规，请修改后重试"));

    // Blank message cleanly falls back to default "prompt or image unsafe"
    let r_reset = http
        .post(format!("{}/ops/settings?token=test-ops-secret", gw_base))
        .json(&json!({ "section": "guard", "safetyResponseStatus": 451, "safetyResponseMessage": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_reset.status(), StatusCode::OK);
    let reset_cfg: Value = r_reset.json().await.unwrap();
    assert_eq!(reset_cfg["contentGuard"]["safetyResponseStatus"], json!(451));
    assert_eq!(reset_cfg["contentGuard"]["safetyResponseMessage"], json!("prompt or image unsafe"));

    // 6. Global multi-image batch fan-out (default n=10 -> splits into 10 concurrent n=1 calls and merges!)
    let hits_before_n10 = primary_hits.load(Ordering::SeqCst);
    let r_n10 = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "batch ten cats", "n": 10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_n10.status(), StatusCode::OK);
    let n10_body: Value = r_n10.json().await.unwrap();
    assert_eq!(n10_body["data"].as_array().map(|a| a.len()), Some(10), "n=10 must merge 10 images");
    assert_eq!(
        primary_hits.load(Ordering::SeqCst) - hits_before_n10,
        10,
        "n=10 with global fan-out ON must fan out into 10 concurrent n=1 upstream calls"
    );

    // 6b. Hot-configure maxImageBatchN=3 -> clamps n=10 to 3 calls and 3 merged images
    let r_max3 = http
        .post(format!("{}/ops/config?token=test-ops-secret", gw_base))
        .json(&json!({ "maxImageBatchN": 3, "imageBatchFanout": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_max3.status(), StatusCode::OK);
    let max3_cfg: Value = r_max3.json().await.unwrap();
    assert_eq!(max3_cfg["controls"]["maxImageBatchN"], json!(3));
    assert_eq!(max3_cfg["controls"]["imageBatchFanout"], json!(true));

    let hits_before_n3 = primary_hits.load(Ordering::SeqCst);
    let r_n3 = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "batch clamped to three", "n": 10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_n3.status(), StatusCode::OK);
    let n3_body: Value = r_n3.json().await.unwrap();
    assert_eq!(n3_body["data"].as_array().map(|a| a.len()), Some(3));
    assert_eq!(primary_hits.load(Ordering::SeqCst) - hits_before_n3, 3);

    // 6c. Turn imageBatchFanout OFF -> n=5 passes through in 1 single upstream call (no fan-out split)
    let r_nofan = http
        .post(format!("{}/ops/config?token=test-ops-secret", gw_base))
        .json(&json!({ "maxImageBatchN": 10, "imageBatchFanout": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_nofan.status(), StatusCode::OK);
    let hits_before_nofan = primary_hits.load(Ordering::SeqCst);
    let r_single = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "passthrough five", "n": 5 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_single.status(), StatusCode::OK);
    assert_eq!(
        primary_hits.load(Ordering::SeqCst) - hits_before_nofan,
        1,
        "imageBatchFanout=false must forward single upstream request without splitting"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_v015_declarative_video_async_adapter_failover_and_content_stream() {
    let tmp_dir = std::env::temp_dir().join(format!("aigate-v015-vid-e2e-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let primary_submit_hits = Arc::new(AtomicUsize::new(0));
    let primary_poll_hits = Arc::new(AtomicUsize::new(0));
    let backup_submit_hits = Arc::new(AtomicUsize::new(0));
    let backup_poll_hits = Arc::new(AtomicUsize::new(0));
    let backup_last_req = Arc::new(parking_lot::Mutex::new(Value::Null));

    // Mock Primary Vendor (returns 503 on submit to prove automatic failover + pinned backup polling)
    let ps_hits = primary_submit_hits.clone();
    let pp_hits = primary_poll_hits.clone();
    let primary_router = Router::new()
        .route("/v1/models", axum::routing::get(|| async { Json(json!({ "data": [{ "id": "vendor-video-1" }] })) }))
        .route(
            "/vendor/i2v",
            axum::routing::post(move || {
                let h = ps_hits.clone();
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "error": { "message": "primary video cluster overloaded" } })),
                    )
                }
            }),
        )
        .fallback(move || {
            let h = pp_hits.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                StatusCode::INTERNAL_SERVER_ERROR
            }
        });
    let p_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_origin = format!("http://127.0.0.1:{}", p_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(p_listener, primary_router).await;
    });

    // Mock Backup Vendor (custom non-standard submit + 2-step poll + MP4 binary download)
    let b_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backup_origin = format!("http://127.0.0.1:{}", b_listener.local_addr().unwrap().port());
    let backup_origin_for_poll = backup_origin.clone();
    let bs_hits = backup_submit_hits.clone();
    let bp_hits = backup_poll_hits.clone();
    let b_req_cap = backup_last_req.clone();
    let fake_mp4: Bytes = Bytes::from_static(b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isomFAKE_VIDEO_PAYLOAD");
    let fake_mp4_cl = fake_mp4.clone();

    let backup_router = Router::new()
        .route("/v1/models", axum::routing::get(|| async { Json(json!({ "data": [{ "id": "vendor-video-1" }] })) }))
        .route(
            "/vendor/i2v",
            axum::routing::post(move |Json(body): Json<Value>| {
                let h = bs_hits.clone();
                let cap = b_req_cap.clone();
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    *cap.lock() = body;
                    Json(json!({ "code": 0, "data": { "task_id": "vjob_777" } }))
                }
            }),
        )
        .route(
            "/vendor/jobs/vjob_777",
            axum::routing::get(move || {
                let h = bp_hits.clone();
                let orig = backup_origin_for_poll.clone();
                async move {
                    let n = h.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        Json(json!({
                            "data": { "task_status": "processing", "progress": 50 }
                        }))
                    } else {
                        Json(json!({
                            "data": {
                                "task_status": "VENDOR_DONE",
                                "progress": 100,
                                "task_result": {
                                    "videos": [{ "url": format!("{}/files/out.mp4", orig) }]
                                }
                            }
                        }))
                    }
                }
            }),
        )
        .route(
            "/files/out.mp4",
            axum::routing::get(move || {
                let mp4 = fake_mp4_cl.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "video/mp4")],
                        mp4,
                    )
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(b_listener, backup_router).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let route = RouteConfig {
        id: "vid_custom".into(),
        label: "Custom Video Adapter".into(),
        prefix: "/vid".into(),
        kind: RouteKind::OpenAi,
        rule: "my-vendor-video".into(),
        model_map: std::collections::BTreeMap::new(),
        upstreams: {
            let mut v = vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: primary_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }];
            let fb_o: String = backup_origin.clone();
            if !fb_o.trim().is_empty() {
                v.push(RouteUpstreamEntry {
                    id: "u_2".into(),
                    priority: 2,
                    weight: 1,
                    origin: fb_o,
                    self_pool_semantics: !(false),
                    enabled: true,
                    ..Default::default()
                });
            }
            v
        },
        oss_origin: String::new(),
        fallback_group: "video_group".into(),
        oai_fallback_group: String::new(),
        direct_fallback_models: Vec::new(),
        direct_fallback_sites: Vec::new(),
        asset_proxy_prefix: String::new(),
        async_model_prefixes: Vec::new(),
        folder: "vid".into(),
        is_self_pool: false,
        dual_protocol: false,
        force_base64: false,
        force_url: false,
        allow_text_modality_url: true,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: false,
        enable_fallback: true,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: Some(1),
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "vid_custom".into(),
        family: "video".into(),
        in_draw_group: false,
        internal_alias: false,
    };

    let mut ctrl = RuntimeControls::default();
    ctrl.fallback_enabled = true;
    ctrl.fallback_concurrency_limit = 60;
    ctrl.video_rehost_enabled = false;

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate v015 Test".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test-bridge".into(),
        ops_token: "test-ops-secret".into(),
        internal_ops_key: "test-internal-key".into(),
        tasks_dir: tmp_dir.join("tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: String::new(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: primary_origin.clone(),
        fallback_origin: backup_origin.clone(),
        fallback_keys: vec!["sk-video-backup".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: vec![route.clone()],
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([primary_origin.clone(), backup_origin.clone()]),
        gemini_primary_model_map: test_gemini_primary_model_map(),
        oai_primary_model_map: test_oai_primary_model_map(),
        self_pool_model_map: test_self_pool_model_map(),
        controls: RwLock::new(ctrl),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(vec![route]),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    ops.refresh_upstream_models().await;
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Register declarative `[video_async]` custom rule via /ops/rules (zero Rust code needed!)
    let r_rule = http
        .post(format!("{}/ops/rules?token=test-ops-secret", gw_base))
        .json(&json!({
            "action": "save",
            "rule": {
                "id": "my-vendor-video",
                "name": "Vendor Async Video Test",
                "protocol": "openai",
                "compat": {
                    "rename_fields": { "seconds": "duration", "size": "aspect_ratio" },
                    "inject_fields": { "watermark": false }
                },
                "video_async": {
                    "enabled": true,
                    "submit_endpoint": "/vendor/t2v",
                    "i2v_submit_endpoint": "/vendor/i2v",
                    "poll_endpoint": "/vendor/jobs/{id}",
                    "poll_method": "GET",
                    "input_media_mode": "object_array",
                    "media_target_field": "input.refs",
                    "media_object_key": "img_url",
                    "status_map": { "VENDOR_DONE": "completed" }
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_rule.status(), StatusCode::OK);

    // 2. Submit standard OpenAI POST /vid/v1/videos with inline Base64 input_reference
    let tiny_png_b64 = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let r_sub = http
        .post(format!("{}/vid/v1/videos", gw_base))
        .header("Authorization", "Bearer sk-caller-a")
        .json(&json!({
            "model": "vendor-video-1",
            "prompt": "a golden retriever running on the beach",
            "seconds": "5",
            "size": "16:9",
            "input_reference": tiny_png_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_sub.status(), StatusCode::OK);
    let sub_j: Value = r_sub.json().await.unwrap();
    let vid_id = sub_j["id"].as_str().expect("standard vid_ id").to_string();
    assert!(vid_id.starts_with("vid_"));
    assert_eq!(sub_j["object"], "video");
    assert_eq!(sub_j["status"], "queued");
    assert_eq!(primary_submit_hits.load(Ordering::SeqCst), 1, "primary should have been tried first");
    assert_eq!(backup_submit_hits.load(Ordering::SeqCst), 1, "backup should have rescued failed primary");

    // Verify declarative field transforms & Base64 -> public HTTP URL materialization on backup payload
    let sent_to_backup = backup_last_req.lock().clone();
    assert_eq!(sent_to_backup["duration"], "5");
    assert_eq!(sent_to_backup["aspect_ratio"], "16:9");
    assert_eq!(sent_to_backup["watermark"], false);
    let mat_url = sent_to_backup.pointer("/input/refs/0/img_url").and_then(|v| v.as_str()).unwrap_or("");
    assert!(mat_url.starts_with(&format!("{}/f/", gw_base)), "expected materialized public URL, got {}", mat_url);

    // 3. Poll #1 -> hits pinned backup origin (0 poll hits on primary!), returns in_progress 50%
    let r_p1 = http
        .get(format!("{}/vid/v1/videos/{}", gw_base, vid_id))
        .header("Authorization", "Bearer sk-caller-a")
        .send()
        .await
        .unwrap();
    assert_eq!(r_p1.status(), StatusCode::OK);
    let p1_j: Value = r_p1.json().await.unwrap();
    assert_eq!(p1_j["status"], "in_progress");
    assert_eq!(p1_j["progress"], 50);
    assert_eq!(primary_poll_hits.load(Ordering::SeqCst), 0, "poll must stay pinned to winning backup upstream");

    // 4. Tenant isolation check: different credential gets 403
    let r_wrong = http
        .get(format!("{}/vid/v1/videos/{}", gw_base, vid_id))
        .header("Authorization", "Bearer sk-other-user")
        .send()
        .await
        .unwrap();
    assert_eq!(r_wrong.status(), StatusCode::FORBIDDEN);

    // 5. Poll #2 -> maps VENDOR_DONE -> completed, extracts nested video URL
    let r_p2 = http
        .get(format!("{}/vid/v1/videos/{}", gw_base, vid_id))
        .header("Authorization", "Bearer sk-caller-a")
        .send()
        .await
        .unwrap();
    assert_eq!(r_p2.status(), StatusCode::OK);
    let p2_j: Value = r_p2.json().await.unwrap();
    assert_eq!(p2_j["status"], "completed");
    assert_eq!(p2_j["progress"], 100);
    assert_eq!(p2_j["video_url"], format!("{}/files/out.mp4", backup_origin));

    // 6. Standard OpenAI binary download GET /vid/v1/videos/{id}/content streams exact MP4 payload
    let r_bin = http
        .get(format!("{}/vid/v1/videos/{}/content", gw_base, vid_id))
        .header("Authorization", "Bearer sk-caller-a")
        .send()
        .await
        .unwrap();
    assert_eq!(r_bin.status(), StatusCode::OK);
    assert_eq!(r_bin.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some("video/mp4"));
    let got_bytes = r_bin.bytes().await.unwrap();
    assert_eq!(got_bytes, fake_mp4);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_banana_gemini_dual_unifies_all_6_protocols_to_native_gemini() {
    let gemini_hits = Arc::new(AtomicUsize::new(0));
    let non_gemini_hits = Arc::new(AtomicUsize::new(0));
    let last_gemini_body = Arc::new(parking_lot::Mutex::new(Value::Null));

    let g_hits = gemini_hits.clone();
    let ng_hits = non_gemini_hits.clone();
    let last_gb = last_gemini_body.clone();
    let out_png_b64 = B64.encode(make_fake_png(2048, 1152));

    // Pure Gemini upstream: ONLY implements `/v1beta/models/{model}:generateContent`!
    // Rejects `/v1/chat/completions`, `/v1/responses`, `/v1/images/*` with 404.
    let pure_gemini_upstream = Router::new().fallback(any(move |req: Request| {
        let gh = g_hits.clone();
        let ngh = ng_hits.clone();
        let lgb = last_gb.clone();
        let b64 = out_png_b64.clone();
        async move {
            let path = req.uri().path().to_string();
            let body = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
            if path.contains("/models/") && path.ends_with(":generateContent") {
                gh.fetch_add(1, Ordering::Relaxed);
                let j: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                *lgb.lock() = j;
                return (
                    StatusCode::OK,
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
                            },
                            "finishReason": "STOP"
                        }],
                        "usageMetadata": {
                            "promptTokenCount": 42,
                            "candidatesTokenCount": 1290,
                            "totalTokenCount": 1332
                        }
                    })),
                )
                    .into_response();
            }
            ngh.fetch_add(1, Ordering::Relaxed);
            (StatusCode::NOT_FOUND, Json(json!({ "error": { "message": format!("unsupported path: {}", path) } }))).into_response()
        }
    }));
    let up_addr = spawn_router(pure_gemini_upstream).await;
    let up_origin = format!("http://{}", up_addr);

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_gem6_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let routes = vec![RouteConfig {
        id: "gemini_pure".into(),
        label: "Gemini 6-Protocol".into(),
        prefix: "/gemini".into(),
        kind: RouteKind::GeminiDual,
        rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
        oss_origin: String::new(),
        upstreams: vec![RouteUpstreamEntry {
            id: "u_1".into(),
            priority: 1,
            weight: 1,
            origin: up_origin.clone(),
            max_inflight: 0,
            circuit_breaker_enabled: false,
            self_pool_semantics: false,
            enabled: true,
            ..Default::default()
        }],
        fallback_group: "香蕉分组".into(),
        oai_fallback_group: String::new(),
        direct_fallback_models: Vec::new(),
        direct_fallback_sites: Vec::new(),
        asset_proxy_prefix: String::new(),
        async_model_prefixes: Vec::new(),
        folder: "gem6".into(),
        is_self_pool: false,
        dual_protocol: true,
        force_base64: false,
        force_url: false,
        allow_text_modality_url: true,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: true,
        enable_fallback: false,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: None,
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "banana_url".into(),
        family: "banana".into(),
        in_draw_group: true,
        internal_alias: false,
    }];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_gem6".into(),
        ops_token: "test_ops_gem6".into(),
        internal_ops_key: "test_internal_gem6".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: up_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([up_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[up_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(routes),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    let ref_png_data_uri = format!("data:image/png;base64,{}", B64.encode(make_fake_png(512, 512)));

    // 1. OpenAI /v1/chat/completions (non-stream + 2K 16:9) -> pure Gemini :generateContent
    let r_c1 = http
        .post(format!("{}/gemini/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-gem")
        .json(&json!({
            "model": "image-alias-2",
            "aspect_ratio": "16:9",
            "image_size": "2K",
            "messages": [{ "role": "user", "content": "a watercolor lantern festival" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_c1.status(), StatusCode::OK);
    let j_c1: Value = r_c1.json().await.unwrap();
    assert_eq!(j_c1["object"], "chat.completion");
    assert!(j_c1["choices"][0]["message"]["content"].as_str().unwrap().contains("/f/gem6/"));
    assert_eq!(j_c1["usage"]["prompt_tokens"], 42);
    assert_eq!(j_c1["usage"]["completion_tokens"], 1290);
    {
        let sent = last_gemini_body.lock().clone();
        assert_eq!(sent.pointer("/generationConfig/imageConfig/imageSize").and_then(|v| v.as_str()), Some("2K"));
        assert_eq!(sent.pointer("/generationConfig/imageConfig/aspectRatio").and_then(|v| v.as_str()), Some("16:9"));
    }

    // 2. OpenAI /v1/chat/completions (multimodal edit + stream: true SSE) -> pure Gemini :generateContent with inlineData
    let r_c2 = http
        .post(format!("{}/gemini/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-gem")
        .json(&json!({
            "model": "image-alias-3",
            "stream": true,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "turn into snow scene" },
                    { "type": "image_url", "image_url": { "url": ref_png_data_uri } }
                ]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_c2.status(), StatusCode::OK);
    let sse_c2 = r_c2.text().await.unwrap();
    assert!(sse_c2.contains("chat.completion.chunk") && sse_c2.contains("/f/gem6/") && sse_c2.contains("[DONE]"));
    {
        let sent = last_gemini_body.lock().clone();
        let parts = sent.pointer("/contents/0/parts").and_then(|v| v.as_array()).unwrap();
        assert!(parts.iter().any(|p| p.get("inlineData").is_some()), "multimodal chat edit must inline reference image into Gemini parts");
    }

    // 3. OpenAI /v1/responses (non-stream + image_generation tool) -> pure Gemini :generateContent
    let r_r1 = http
        .post(format!("{}/gemini/v1/responses", gw_base))
        .header("Authorization", "Bearer sk-gem")
        .json(&json!({
            "model": "image-alias-2.1",
            "input": "minimalist mountain sunrise 4K 16:9",
            "tools": [{ "type": "image_generation", "size": "2048x1152" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_r1.status(), StatusCode::OK);
    let j_r1: Value = r_r1.json().await.unwrap();
    assert_eq!(j_r1["object"], "response");
    assert_eq!(j_r1["output"][0]["type"], "image_generation_call");
    assert!(j_r1["output"][0]["result"].as_str().unwrap().contains("/f/gem6/"));

    // 4. OpenAI /v1/responses (multimodal + stream: true SSE) -> pure Gemini :generateContent
    let r_r2 = http
        .post(format!("{}/gemini/v1/responses", gw_base))
        .header("Authorization", "Bearer sk-gem")
        .json(&json!({
            "model": "image-alias-3",
            "stream": true,
            "input": [{
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "add aurora borealis" },
                    { "type": "input_image", "image_url": ref_png_data_uri }
                ]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_r2.status(), StatusCode::OK);
    let sse_r2 = r_r2.text().await.unwrap();
    assert!(sse_r2.contains("event: response.created") && sse_r2.contains("event: response.completed") && sse_r2.contains("/f/gem6/"));

    // 5. OpenAI /v1/images/generations + Async /v1/images/tasks + Native Gemini :generateContent
    let r_img = http
        .post(format!("{}/gemini/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-gem")
        .json(&json!({ "model": "image-alias-2", "prompt": "a tiny dragon", "aspect_ratio": "1:1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_img.status(), StatusCode::OK);

    let r_gem = http
        .post(format!("{}/gemini/v1beta/models/gemini-3.1-flash-image-preview:generateContent", gw_base))
        .header("x-goog-api-key", "sk-gem")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "a glass apple" }] }],
            "generationConfig": { "responseModalities": ["IMAGE"] }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_gem.status(), StatusCode::OK);

    let r_async = http
        .post(format!("{}/gemini/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-gem")
        .json(&json!({ "model": "image-alias-2", "prompt": "async banana", "n": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_async.status(), StatusCode::OK);
    let tid = r_async.json::<Value>().await.unwrap()["id"].as_str().unwrap().to_string();
    let mut async_done = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let q = http
            .get(format!("{}/v1/images/tasks/{}", gw_base, tid))
            .header("Authorization", "Bearer sk-gem")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if q["status"] == "completed" {
            assert!(q["data"][0]["url"].as_str().unwrap().contains("/f/gem6/"));
            async_done = true;
            break;
        }
    }
    assert!(async_done, "async image task on pure-Gemini upstream must complete");
    assert_eq!(non_gemini_hits.load(Ordering::Relaxed), 0, "ALL 6 protocols must convert strictly to Gemini :generateContent with 0 non-Gemini upstream hits");
    assert_eq!(gemini_hits.load(Ordering::Relaxed), 7);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_multi_image_fanout_matrix_and_partial_and_healthz() {
    let oai_hits = Arc::new(AtomicUsize::new(0));
    let gem_hits = Arc::new(AtomicUsize::new(0));
    let fail_every_third_oai = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let png_b64 = B64.encode(make_fake_png(512, 512));

    let oh = oai_hits.clone();
    let gh = gem_hits.clone();
    let f3 = fail_every_third_oai.clone();
    let b64_clone = png_b64.clone();
    let mock_upstream = Router::new().fallback(any(move |req: axum::extract::Request| {
        let oh = oh.clone();
        let gh = gh.clone();
        let f3 = f3.clone();
        let b64 = b64_clone.clone();
        async move {
            let path = req.uri().path().to_string();
            if path.contains(":generateContent") {
                gh.fetch_add(1, Ordering::Relaxed);
                return (
                    StatusCode::OK,
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
                            },
                            "finishReason": "STOP"
                        }]
                    })),
                )
                    .into_response();
            }
            if path.contains("/v1/images/") {
                let n = oh.fetch_add(1, Ordering::Relaxed) + 1;
                if f3.load(Ordering::Relaxed) && n % 3 == 0 {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": { "message": "slot 3 failed", "type": "invalid_request_error" } })),
                    )
                        .into_response();
                }
                return (
                    StatusCode::OK,
                    Json(json!({
                        "created": 1700000000,
                        "data": [{ "b64_json": b64 }]
                    })),
                )
                    .into_response();
            }
            (StatusCode::NOT_FOUND, Json(json!({ "error": { "message": path } }))).into_response()
        }
    }));
    let up_addr = spawn_router(mock_upstream).await;
    let up_origin = format!("http://{}", up_addr);

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_fanout_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let routes = vec![
        RouteConfig {
            id: "oai_strict_f".into(),
            label: "OAI Strict Fanout".into(),
            prefix: "/oai".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-strict".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: up_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "oai_f".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "oai_f".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_f".into(),
            family: "image".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "gem_dual_f".into(),
            label: "Gemini Dual Fanout".into(),
            prefix: "/gem".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: up_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: false,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: "gem_f".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "gem_f".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: false,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "gem_f".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
    ];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_fanout".into(),
        ops_token: "test_ops_fanout".into(),
        internal_ops_key: "test_internal_fanout".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: up_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([up_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[up_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();
    cfg_arc.apply_web_overrides_live(&aigate::config::WebSettingsOverride {
        routes: Some(routes),
        ..Default::default()
    });

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks: tasks.clone(),
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 0. /healthz exposes non-empty instanceId & buildId
    let hz: Value = http.get(format!("{}/healthz", gw_base)).send().await.unwrap().json().await.unwrap();
    assert_eq!(hz["ok"], true);
    assert!(!hz["instanceId"].as_str().unwrap_or("").is_empty());
    assert!(!hz["buildId"].as_str().unwrap_or("").is_empty());

    // 1. 12-case matrix: (OpenAI strict & Gemini) x (Images, Chat, Responses) x (fanout on / off)
    for fanout_on in [true, false] {
        cfg_arc.controls.write().image_batch_fanout = fanout_on;
        let expected_calls = if fanout_on { 3 } else { 1 };
        let expected_delivered = if fanout_on { 3 } else { 1 };

        for (prefix, hits_ctr, model) in [
            ("/oai", &oai_hits, "gpt-image-1"),
            ("/gem", &gem_hits, "image-alias-2"),
        ] {
            // Images
            hits_ctr.store(0, Ordering::Relaxed);
            let r_img: Value = http
                .post(format!("{}{}/v1/images/generations", gw_base, prefix))
                .header("Authorization", "Bearer sk-test")
                .json(&json!({ "model": model, "prompt": "a cat", "n": 3 }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(hits_ctr.load(Ordering::Relaxed), expected_calls, "images {} fanout={}", prefix, fanout_on);
            assert_eq!(r_img["data"].as_array().unwrap().len(), expected_delivered);
            assert_eq!(r_img["requested_n"], 3);
            assert_eq!(r_img["delivered_n"], expected_delivered);
            assert_eq!(r_img.get("partial").and_then(|v| v.as_bool()).unwrap_or(false), !fanout_on);
            assert!(r_img.get("usage").is_none(), "usage must not be fabricated when backfill=false");

            // Chat
            hits_ctr.store(0, Ordering::Relaxed);
            let r_chat: Value = http
                .post(format!("{}{}/v1/chat/completions", gw_base, prefix))
                .header("Authorization", "Bearer sk-test")
                .json(&json!({ "model": model, "n": 3, "messages": [{ "role": "user", "content": "a cat" }] }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(hits_ctr.load(Ordering::Relaxed), expected_calls, "chat {} fanout={}", prefix, fanout_on);
            assert_eq!(r_chat["requested_n"], 3);
            assert_eq!(r_chat["delivered_n"], expected_delivered);
            assert_eq!(r_chat.get("partial").and_then(|v| v.as_bool()).unwrap_or(false), !fanout_on);
            assert!(r_chat.get("usage").is_none(), "chat bridge must not fabricate usage when backfill=false");

            // Responses
            hits_ctr.store(0, Ordering::Relaxed);
            let r_resp: Value = http
                .post(format!("{}{}/v1/responses", gw_base, prefix))
                .header("Authorization", "Bearer sk-test")
                .json(&json!({ "model": model, "n": 3, "input": "a cat" }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(hits_ctr.load(Ordering::Relaxed), expected_calls, "responses {} fanout={}", prefix, fanout_on);
            assert_eq!(r_resp["requested_n"], 3);
            assert_eq!(r_resp["delivered_n"], expected_delivered);
            assert_eq!(r_resp.get("partial").and_then(|v| v.as_bool()).unwrap_or(false), !fanout_on);
            assert!(r_resp.get("usage").is_none(), "responses bridge must not fabricate usage when backfill=false");
        }
    }

    // 2. Partial success (2 ok, 1 HTTP 400) on sync Images AND async /v1/images/tasks
    cfg_arc.controls.write().image_batch_fanout = true;
    oai_hits.store(0, Ordering::Relaxed);
    fail_every_third_oai.store(true, Ordering::Relaxed);

    let r_part: Value = http
        .post(format!("{}/oai/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({ "model": "gpt-image-1", "prompt": "partial test", "n": 3 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r_part["data"].as_array().unwrap().len(), 2);
    assert_eq!(r_part["requested_n"], 3);
    assert_eq!(r_part["delivered_n"], 2);
    assert_eq!(r_part["partial"], true);

    oai_hits.store(0, Ordering::Relaxed);
    let r_async_sub: Value = http
        .post(format!("{}/oai/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({ "model": "gpt-image-1", "prompt": "async partial", "n": 3 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tid = r_async_sub["id"].as_str().unwrap().to_string();
    let remaining = tasks.wait_for_drain(std::time::Duration::from_secs(5)).await;
    assert_eq!(remaining, 0, "background async task must drain cleanly");
    assert_eq!(tasks.active_background_jobs(), 0);
    let r_async_poll: Value = http
        .get(format!("{}/v1/images/tasks/{}", gw_base, tid))
        .header("Authorization", "Bearer sk-test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r_async_poll["status"], "completed");
    assert_eq!(r_async_poll["requested_n"], 3);
    assert_eq!(r_async_poll["delivered_n"], 2);
    assert_eq!(r_async_poll["image_count"], 2);
    assert_eq!(r_async_poll["partial"], true);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_banana_two_tier_backup_pool_cascade_and_model_allowlist() {
    use axum::extract::Path as AxumPath;
    use axum::http::HeaderMap;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_cascade_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let pri_hits = Arc::new(AtomicUsize::new(0));
    let bk1_hits = Arc::new(AtomicUsize::new(0));
    let bk2_hits = Arc::new(AtomicUsize::new(0));
    let bk2_last_path = Arc::new(parking_lot::Mutex::new(String::new()));
    let bk2_last_auth = Arc::new(parking_lot::Mutex::new(String::new()));

    let tiny_png_b64 = B64.encode(make_fake_png(1024, 1024));

    // Mock 1: Primary (always 503)
    let pri_h = pri_hits.clone();
    let pri_app = Router::new().fallback(move || {
        let h = pri_h.clone();
        async move {
            h.fetch_add(1, Ordering::Relaxed);
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": { "message": "primary busy" } })))
        }
    });
    let pri_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://{}", pri_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(pri_listener, pri_app).await;
    });

    // Mock 2: Backup 1 (local self-pool, always 429 on generate, exposes /v1/models)
    let bk1_h = bk1_hits.clone();
    let bk1_app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "data": [
                        { "id": "gemini-image-alias-3" },
                        { "id": "image-alias-3" },
                        { "id": "image-alias-2" },
                        { "id": "gemini-3.1-flash-image-preview" }
                    ]
                }))
            }),
        )
        .fallback(move || {
            let h = bk1_h.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": { "message": "backup1 429 busy" } })))
            }
        });
    let bk1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bk1_origin = format!("http://{}", bk1_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(bk1_listener, bk1_app).await;
    });

    // Mock 3: Backup 2 (relay-only third-party New-API upstream, exposes /v1/models, returns 200 on valid Bearer)
    let bk2_h = bk2_hits.clone();
    let bk2_path_c = bk2_last_path.clone();
    let bk2_auth_c = bk2_last_auth.clone();
    let bk2_png = tiny_png_b64.clone();
    let bk2_app = Router::new()
        .route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                if auth != "Bearer sk-backup2-secret" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))).into_response();
                }
                Json(json!({
                    "data": [
                        { "id": "gemini-image-alias-3" },
                        { "id": "image-alias-3" },
                        { "id": "image-alias-2" }
                    ]
                }))
                .into_response()
            }),
        )
        .route(
            "/v1beta/models/*rest",
            post(move |AxumPath(rest): AxumPath<String>, headers: HeaderMap| {
                let h = bk2_h.clone();
                let pc = bk2_path_c.clone();
                let ac = bk2_auth_c.clone();
                let png = bk2_png.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    *pc.lock() = rest;
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    *ac.lock() = auth.clone();
                    if auth != "Bearer sk-backup2-secret" {
                        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "bad key" }))).into_response();
                    }
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "parts": [{
                                    "inlineData": {
                                        "mimeType": "image/png",
                                        "data": png
                                    }
                                }]
                            }
                        }]
                    }))
                    .into_response()
                }
            }),
        );
    let bk2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bk2_origin = format!("http://{}", bk2_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(bk2_listener, bk2_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let mut self_map = HashMap::new();
    self_map.insert("image-alias-3".into(), "gemini-image-alias-3".into());
    self_map.insert("gemini-image-alias-3".into(), "gemini-image-alias-3".into());
    self_map.insert("image-alias-2".into(), "gemini-3.1-flash-image-preview".into());

    let mut routes = vec![
        RouteConfig {
            id: "banana_dual".into(),
            label: "Banana Primary".into(),
            prefix: "/banana-dual".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
            upstreams: {
                let mut v = vec![RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: pri_origin.clone(),
                    max_inflight: 0,
                    circuit_breaker_enabled: false,
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                }];
                let fb_o: String = bk1_origin.clone();
                if !fb_o.trim().is_empty() {
                    v.push(RouteUpstreamEntry {
                        id: "u_2".into(),
                        priority: 2,
                        weight: 1,
                        origin: fb_o,
                        self_pool_semantics: !(false),
                        enabled: true,
                        ..Default::default()
                    });
                }
                v
            },
            fallback_group: String::new(),
            oai_fallback_group: String::new(),
            oss_origin: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "bn".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "banana_dual".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "banana_as_dual".into(),
            label: "Banana Self Pool".into(),
            prefix: "/banana-as-dual".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
            model_map: std::collections::BTreeMap::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: bk1_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
                self_pool_semantics: true,
                enabled: true,
                ..Default::default()
            }],
            fallback_group: String::new(),
            oai_fallback_group: String::new(),
            oss_origin: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "bn".into(),
            is_self_pool: true,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: None,
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "banana_as_dual".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
    ];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_cascade".into(),
        ops_token: "test_ops_cascade".into(),
        internal_ops_key: "test_internal_cascade".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: bk1_origin.clone(),
        fallback_keys: vec!["sk-backup1-local".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), bk1_origin.clone(), bk2_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: self_map,
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), bk1_origin.clone(), bk2_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Add relay-only Backup Channel 2 restricted to Banana 3 models only
    let add_res: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_cascade")
        .json(&json!({
            "action": "add",
            "name": "Backup Channel 2 (Banana 3)",
            "site": "shared",
            "provider": "relay-only",
            "origin": bk2_origin,
            "authKey": "sk-backup2-secret",
            "priority": 20,
            "allowedModels": ["image-alias-3", "gemini-image-alias-3"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_res["ok"], true);
    let bk2_pool_id = add_res["pools"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(add_res["pools"][0]["connected"], true);
    assert_eq!(add_res["pools"][0]["provider"], "relay-only");

    // Bind Backup Channel 2 as Priority 3 to both primary and self-pool Banana routes
    routes[0].upstreams.push(RouteUpstreamEntry {
        id: "u_3".into(),
        priority: 3,
        weight: 1,
        pool_id: bk2_pool_id.clone(),
        self_pool_semantics: true,
        enabled: true,
        ..Default::default()
    });
    routes[1].upstreams.push(RouteUpstreamEntry {
        id: "u_3".into(),
        priority: 3,
        weight: 1,
        pool_id: bk2_pool_id.clone(),
        self_pool_semantics: true,
        enabled: true,
        ..Default::default()
    });
    let save_routes_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_cascade")
        .json(&json!({ "section": "routes", "routes": routes }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(save_routes_res["ok"], true);

    // 2. Primary route + image-alias-3: Primary (503) -> Backup 1 (429) -> Backup 2 (200)
    let r_b3 = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-client")
        .json(&json!({ "model": "image-alias-3", "prompt": "a golden banana" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_b3.status(), StatusCode::OK, "image-alias-3 must cascade Primary -> Backup 1 -> Backup 2");
    assert_eq!(pri_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk1_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk2_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk2_last_path.lock().as_str(), "gemini-image-alias-3:generateContent");
    assert_eq!(bk2_last_auth.lock().as_str(), "Bearer sk-backup2-secret");

    // 3. Primary route + image-alias-2: Primary (503) -> Backup 1 (429) -> NEVER hits Backup 2
    pri_hits.store(0, Ordering::Relaxed);
    bk1_hits.store(0, Ordering::Relaxed);
    bk2_hits.store(0, Ordering::Relaxed);
    let r_b2 = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-client")
        .json(&json!({ "model": "image-alias-2", "prompt": "a green banana" }))
        .send()
        .await
        .unwrap();
    assert!(!r_b2.status().is_success());
    assert_eq!(pri_hits.load(Ordering::Relaxed), 1);
    assert!(bk1_hits.load(Ordering::Relaxed) >= 1);
    assert_eq!(bk2_hits.load(Ordering::Relaxed), 0, "image-alias-2 must NEVER hit Banana-3-only Backup 2");

    // 4. Self-pool route (/banana-as-dual) + image-alias-3: Backup 1 (429) -> Backup 2 (200), Primary untouched
    pri_hits.store(0, Ordering::Relaxed);
    bk1_hits.store(0, Ordering::Relaxed);
    bk2_hits.store(0, Ordering::Relaxed);
    let r_self_b3 = http
        .post(format!("{}/banana-as-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-backup1-local")
        .json(&json!({ "model": "image-alias-3", "prompt": "self-hosted banana 3" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_self_b3.status(), StatusCode::OK, "self-pool route must cascade image-alias-3 to Backup 2");
    assert_eq!(pri_hits.load(Ordering::Relaxed), 0);
    assert_eq!(bk1_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk2_hits.load(Ordering::Relaxed), 1);

    // 5. Self-pool route (/banana-as-dual) + image-alias-2: Backup 1 (429) -> NEVER hits Backup 2 or Primary
    pri_hits.store(0, Ordering::Relaxed);
    bk1_hits.store(0, Ordering::Relaxed);
    bk2_hits.store(0, Ordering::Relaxed);
    let r_self_b2 = http
        .post(format!("{}/banana-as-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-backup1-local")
        .json(&json!({ "model": "image-alias-2", "prompt": "self-hosted banana 2" }))
        .send()
        .await
        .unwrap();
    assert!(!r_self_b2.status().is_success());
    assert_eq!(pri_hits.load(Ordering::Relaxed), 0);
    assert_eq!(bk1_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk2_hits.load(Ordering::Relaxed), 0, "self-pool image-alias-2 must NEVER hit Backup 2");

    // 6. Fast `route_toggle`: pausing enable_fallback keeps chain intact and skips backups; re-enabling restores cascade
    let r_pause = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_cascade")
        .json(&json!({ "section": "route_toggle", "prefix": "/banana-dual", "enable_fallback": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_pause.status(), StatusCode::OK);
    pri_hits.store(0, Ordering::Relaxed);
    bk1_hits.store(0, Ordering::Relaxed);
    bk2_hits.store(0, Ordering::Relaxed);
    let r_paused_call = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-client")
        .json(&json!({ "model": "image-alias-3", "prompt": "paused failover banana 3" }))
        .send()
        .await
        .unwrap();
    assert!(!r_paused_call.status().is_success(), "enable_fallback=false must not fail over to backup");
    assert_eq!(pri_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk1_hits.load(Ordering::Relaxed), 0);
    assert_eq!(bk2_hits.load(Ordering::Relaxed), 0);

    let r_resume = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_cascade")
        .json(&json!({ "section": "route_toggle", "prefix": "/banana-dual", "enable_fallback": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_resume.status(), StatusCode::OK);
    pri_hits.store(0, Ordering::Relaxed);
    bk1_hits.store(0, Ordering::Relaxed);
    bk2_hits.store(0, Ordering::Relaxed);
    let r_resumed_call = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-client")
        .json(&json!({ "model": "image-alias-3", "prompt": "resumed failover banana 3" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_resumed_call.status(), StatusCode::OK, "re-enabling enable_fallback must restore full cascade");
    assert_eq!(pri_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk1_hits.load(Ordering::Relaxed), 1);
    assert_eq!(bk2_hits.load(Ordering::Relaxed), 1);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v017_ordered_fallback_chain_openai_and_gemini_model_map_and_status_filter() {
    use axum::extract::Path as AxumPath;
    use axum::http::HeaderMap;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_chain_v017_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let pri_status = Arc::new(Mutex::new(StatusCode::SERVICE_UNAVAILABLE));
    let s1_hits = Arc::new(AtomicUsize::new(0));
    let s1_last_auth = Arc::new(Mutex::new(String::new()));
    let s2_hits = Arc::new(AtomicUsize::new(0));
    let s2_last_model = Arc::new(Mutex::new(String::new()));
    let s3_hits = Arc::new(AtomicUsize::new(0));
    let gem_s2_last_path = Arc::new(Mutex::new(String::new()));
    let tiny_png_b64 = B64.encode(make_fake_png(1024, 1024));

    // Primary mock (returns configurable error status)
    let pri_st_c = pri_status.clone();
    let pri_app = Router::new().fallback(move || {
        let st = *pri_st_c.lock();
        async move { (st, Json(json!({ "error": { "message": format!("primary {}", st.as_u16()) } }))) }
    });
    let pri_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://{}", pri_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(pri_l, pri_app).await;
    });

    // Step 1 direct custom URL mock (requires inline sk-step1-inline, returns 502 so cascade continues)
    let s1_h = s1_hits.clone();
    let s1_a = s1_last_auth.clone();
    let s1_app = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "custom-img-pro" }, { "id": "other-model" }] })) }))
        .fallback(move |headers: HeaderMap| {
            let h = s1_h.clone();
            let a = s1_a.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                *a.lock() = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                (StatusCode::BAD_GATEWAY, Json(json!({ "error": { "message": "step1 fail" } })))
            }
        });
    let s1_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s1_origin = format!("http://{}", s1_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(s1_l, s1_app).await;
    });

    // Step 2 relay-only mock (handles OAI model-mapped requests AND Gemini custom model-mapped requests)
    let s2_h = s2_hits.clone();
    let s2_m = s2_last_model.clone();
    let gem_p = gem_s2_last_path.clone();
    let s2_png = tiny_png_b64.clone();
    let s2_png_oai = tiny_png_b64.clone();
    let s2_app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "data": [
                        { "id": "upstream-img-v2" },
                        { "id": "vendor-banana-ultra" }
                    ]
                }))
            }),
        )
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<Value>| {
                let h = s2_h.clone();
                let m = s2_m.clone();
                let p = s2_png_oai.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    *m.lock() = body.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    Json(json!({ "data": [{ "b64_json": p }] }))
                }
            }),
        )
        .route(
            "/v1beta/models/*rest",
            post(move |AxumPath(rest): AxumPath<String>| {
                let gp = gem_p.clone();
                let p = s2_png.clone();
                async move {
                    *gp.lock() = rest;
                    Json(json!({
                        "candidates": [{
                            "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": p } }] }
                        }]
                    }))
                }
            }),
        );
    let s2_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s2_origin = format!("http://{}", s2_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(s2_l, s2_app).await;
    });

    // Step 3 catch-all relay-only mock
    let s3_h = s3_hits.clone();
    let s3_png = tiny_png_b64.clone();
    let s3_app = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "other-model" }, { "id": "custom-img-pro" }] })) }))
        .route(
            "/v1/images/generations",
            post(move || {
                let h = s3_h.clone();
                let p = s3_png.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    Json(json!({ "data": [{ "b64_json": p }] }))
                }
            }),
        );
    let s3_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_origin = format!("http://{}", s3_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(s3_l, s3_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let routes = vec![
        RouteConfig {
            id: "oai_chain".into(),
            label: "OAI Ordered Chain".into(),
            prefix: "/oai-chain".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-ext".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: pri_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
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
            folder: "oa".into(),
            is_self_pool: false,
            dual_protocol: false,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: false,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(4),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "oai_chain".into(),
            family: "gpt_image".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "gem_chain".into(),
            label: "Gemini Ordered Chain".into(),
            prefix: "/gem-chain".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![RouteUpstreamEntry {
                id: "u_1".into(),
                priority: 1,
                weight: 1,
                origin: pri_origin.clone(),
                max_inflight: 0,
                circuit_breaker_enabled: false,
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
            folder: "bn".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(3),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
            metric_route_id: "gem_chain".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
    ];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_v017".into(),
        ops_token: "test_ops_v017".into(),
        internal_ops_key: "test_internal_v017".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), s1_origin.clone(), s2_origin.clone(), s3_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::from([("image-alias-3".into(), "gemini-image-alias-3".into())]),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), s1_origin.clone(), s2_origin.clone(), s3_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Add two relay-only nodes (Step 2 with node-level modelMap, Step 3 catch-all)
    let p2_res: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v017")
        .json(&json!({
            "action": "add",
            "name": "Relay Node 2",
            "site": "shared",
            "provider": "relay-only",
            "origin": s2_origin,
            "authKey": "sk-node2",
            "priority": 20,
            "modelMap": { "custom-img-pro": "upstream-img-v2" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p2_id = p2_res["pools"][0]["id"].as_str().unwrap().to_string();
    // Relay-only nodes must NOT inflate monitored account pool counts
    assert_eq!(p2_res["globalSummary"]["totalPools"], 0);
    assert_eq!(p2_res["globalSummary"]["relayUpstreams"], 1);
    assert_eq!(p2_res["globalSummary"]["onlineRelayUpstreams"], 1);

    let p3_res: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v017")
        .json(&json!({
            "action": "add",
            "name": "Relay Node 3",
            "site": "shared",
            "provider": "relay-only",
            "origin": s3_origin,
            "authKey": "sk-node3",
            "priority": 30
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p3_id = p3_res["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Relay Node 3")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Configure ordered 3-step upstreams on OAI route + model-mapped upstream on Gemini route
    let mut routes_save = routes.clone();
    routes_save[0].upstreams.extend([
        RouteUpstreamEntry {
            id: "u_2".into(),
            priority: 2,
            weight: 1,
            origin: s1_origin.clone(),
            api_key: "sk-step1-inline".into(),
            label: "RateLimit Only".into(),
            retry_status: vec![429],
            enabled: true,
            ..Default::default()
        },
        RouteUpstreamEntry {
            id: "u_3".into(),
            priority: 3,
            weight: 1,
            pool_id: p2_id.clone(),
            models: vec!["custom-img-*".into()],
            enabled: true,
            ..Default::default()
        },
        RouteUpstreamEntry {
            id: "u_4".into(),
            priority: 4,
            weight: 1,
            pool_id: p3_id.clone(),
            models: vec!["*".into()],
            enabled: true,
            ..Default::default()
        },
    ]);
    routes_save[1].upstreams.push(RouteUpstreamEntry {
        id: "u_2".into(),
        priority: 2,
        weight: 1,
        pool_id: p2_id.clone(),
        models: vec!["image-alias-3".into()],
        model_map: HashMap::from([("image-alias-3".into(), "vendor-banana-ultra".into())]),
        enabled: true,
        ..Default::default()
    });
    let sv: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_v017")
        .json(&json!({ "section": "routes", "routes": routes_save }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sv["ok"], true);

    // 3. Verify GET /ops/settings redacts inline api_key & re-saving preserves it!
    let got_set: Value = http
        .get(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_v017")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let got_routes = got_set["routes"].as_array().unwrap().clone();
    let oai_r = got_routes.iter().find(|r| r["id"] == "oai_chain").unwrap();
    assert_eq!(oai_r["upstreams"][1]["api_key"], "");
    assert_eq!(oai_r["upstreams"][1]["has_api_key"], true);
    let sv2: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_v017")
        .json(&json!({ "section": "routes", "routes": got_routes }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sv2["ok"], true);

    // 4. OAI 503 + "custom-img-pro": skips Step 1 (429-only) -> hits Step 2 with rewritten model "upstream-img-v2"!
    *pri_status.lock() = StatusCode::SERVICE_UNAVAILABLE;
    let r1 = http
        .post(format!("{}/oai-chain/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({ "model": "custom-img-pro", "prompt": "a skyline" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(s1_hits.load(Ordering::Relaxed), 0, "Step 1 retry_status=[429] must skip on 503");
    assert_eq!(s2_hits.load(Ordering::Relaxed), 1);
    assert_eq!(s2_last_model.lock().as_str(), "upstream-img-v2");
    assert_eq!(s3_hits.load(Ordering::Relaxed), 0);

    // 5. OAI 503 + "other-model": skips Step 1 (429-only) & Step 2 (custom-img-*) -> hits Step 3!
    s2_hits.store(0, Ordering::Relaxed);
    let r2 = http
        .post(format!("{}/oai-chain/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({ "model": "other-model", "prompt": "a forest" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(s1_hits.load(Ordering::Relaxed), 0);
    assert_eq!(s2_hits.load(Ordering::Relaxed), 0);
    assert_eq!(s3_hits.load(Ordering::Relaxed), 1);

    // 6. OAI 429 + "other-model": hits Step 1 (proves preserved inline secret!) -> skips Step 2 -> rescued by Step 3!
    *pri_status.lock() = StatusCode::TOO_MANY_REQUESTS;
    s3_hits.store(0, Ordering::Relaxed);
    let r3 = http
        .post(format!("{}/oai-chain/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({ "model": "other-model", "prompt": "a mountain" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(s1_hits.load(Ordering::Relaxed), 1, "Step 1 must trigger on 429");
    assert_eq!(s1_last_auth.lock().as_str(), "Bearer sk-step1-inline", "Preserved inline key must authenticate Step 1");
    assert_eq!(s2_hits.load(Ordering::Relaxed), 0);
    assert_eq!(s3_hits.load(Ordering::Relaxed), 1);

    // 7. Gemini Dual route: Step-level model_map overrides default self_pool_model_map ("image-alias-3" -> "vendor-banana-ultra")!
    *pri_status.lock() = StatusCode::SERVICE_UNAVAILABLE;
    let r4 = http
        .post(format!("{}/gem-chain/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({ "model": "image-alias-3", "prompt": "banana ultra" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK);
    assert_eq!(gem_s2_last_path.lock().as_str(), "vendor-banana-ultra:generateContent");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v018_custom_json_pool_declarative_rendering_and_v2_protocol() {
    use axum::http::HeaderMap;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_pool_v018_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Mock 1: aigate-pool-v2 declarative server
    let v2_app = Router::new().route(
        "/v2/stats",
        get(|| async {
            Json(json!({
                "schema": "aigate-pool-v2",
                "status": { "level": "ok", "badge": "Healthy 94%" },
                "dispatch": { "healthy": true, "available_slots": 85, "slot_limit": 100 },
                "progress": {
                    "label": "Cookie Pool",
                    "total": 100,
                    "segments": [
                        { "label": "Active", "value": 94, "tone": "ok" },
                        { "label": "Cooling", "value": 6, "tone": "warn" }
                    ]
                },
                "metrics": [
                    { "label": "Active Cookies", "value": "94", "sub": "of 100", "tone": "ok" },
                    { "label": "Free Slots", "value": "85 / 100", "sub": "15 busy", "tone": "info" }
                ],
                "rows": [
                    { "title": "Pro Pool", "leftSub": "50 nodes", "right": "48 ok / 2 cooling" }
                ],
                "footer": { "left": "aigate-pool-v2" }
            }))
        }),
    );
    let v2_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let v2_origin = format!("http://{}", v2_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(v2_l, v2_app).await;
    });

    // Mock 2: Arbitrary third-party JSON API (New-API /api/user/self style + queue array)
    let custom_app = Router::new().route(
        "/api/user/self",
        get(|headers: HeaderMap| async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
            let uid = headers.get("new-api-user").and_then(|v| v.to_str().ok()).unwrap_or("");
            if auth != "Bearer sk-custom-token" || uid != "42" {
                return (StatusCode::UNAUTHORIZED, Json(json!({ "success": false }))).into_response();
            }
            Json(json!({
                "success": true,
                "data": {
                    "quota": 64250000,
                    "used_quota": 6150000,
                    "request_count": 1234,
                    "group": "vip",
                    "free_slots": 32,
                    "nodes": [
                        { "name": "us-east", "state": "online" },
                        { "name": "jp-tokyo", "state": "online" }
                    ]
                }
            }))
            .into_response()
        }),
    );
    let custom_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let custom_origin = format!("http://{}", custom_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(custom_l, custom_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_v018".into(),
        ops_token: "test_ops_v018".into(),
        internal_ops_key: "test_internal_v018".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: String::new(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([v2_origin.clone(), custom_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Add aigate-pool-v2 standard-json pool
    let r_v2: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v018")
        .json(&json!({
            "action": "add",
            "name": "Cookie Pool V2",
            "site": "shared",
            "provider": "standard-json",
            "origin": format!("{}/v2/stats", v2_origin)
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p_v2 = &r_v2["pools"][0];
    assert_eq!(p_v2["connected"], true);
    assert_eq!(p_v2["concurrency"]["availableSlots"], 85);
    assert_eq!(p_v2["display"]["badge"], "Healthy 94%");
    assert_eq!(p_v2["display"]["progress"]["segments"].as_array().unwrap().len(), 2);
    assert_eq!(p_v2["display"]["metrics"][0]["label"], "Active Cookies");
    assert_eq!(p_v2["display"]["rows"][0]["title"], "Pro Pool");

    // 2. Add custom-json dot-path pool (New-API balance + array length + rows)
    let r_custom: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v018")
        .json(&json!({
            "action": "add",
            "name": "Third-Party Balance Pool",
            "site": "shared",
            "provider": "custom-json",
            "origin": format!("{}/api/user/self", custom_origin),
            "authKey": "sk-custom-token",
            "customMapping": {
                "authHeader": "Authorization",
                "extraHeaders": { "New-Api-User": "42" },
                "healthyPath": "success",
                "availableSlotsPath": "data.free_slots",
                "badgeText": "Balance OK",
                "metrics": [
                    { "label": "Balance", "path": "data.quota", "prefix": "$", "scale": 0.000002, "decimals": 2, "tone": "ok" },
                    { "label": "Used", "path": "data.used_quota", "prefix": "$", "scale": 0.000002, "decimals": 2, "tone": "purple" },
                    { "label": "Online Nodes", "path": "data.nodes.length", "decimals": 0, "tone": "info" },
                    { "label": "Calls", "path": "data.request_count", "decimals": 0, "tone": "" }
                ],
                "rowsPath": "data.nodes",
                "rowTitlePath": "name",
                "rowRightPath": "state",
                "footerLeft": "New-API Balance"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p_cus = r_custom["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Third-Party Balance Pool")
        .unwrap();
    assert_eq!(p_cus["connected"], true);
    assert_eq!(p_cus["concurrency"]["availableSlots"], 32);
    assert_eq!(p_cus["display"]["badge"], "Balance OK");
    assert_eq!(p_cus["display"]["metrics"][0]["value"], "$128.50");
    assert_eq!(p_cus["display"]["metrics"][1]["value"], "$12.30");
    assert_eq!(p_cus["display"]["metrics"][2]["value"], "2");
    assert_eq!(p_cus["display"]["metrics"][3]["value"], "1,234");
    assert_eq!(p_cus["display"]["rows"][0]["title"], "us-east");
    assert_eq!(p_cus["display"]["rows"][1]["right"], "online");
    assert_eq!(r_custom["globalSummary"]["customPools"], 2);
    assert_eq!(r_custom["globalSummary"]["onlineCustomPools"], 2);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v020_newapi_sub2api_balance_and_upstream_channel_telemetry() {
    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_v020_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Mock Primary upstream that returns 429 on /v1/chat/completions
    let pri_app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": { "message": "Service is busy" } })),
            )
        }),
    );
    let pri_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://127.0.0.1:{}", pri_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(pri_listener, pri_app).await;
    });

    // 2. Mock New-API backup node with low balance ($4.50 remaining < $10 threshold) + /v1/models + /v1/chat/completions
    let newapi_app = Router::new()
        .route(
            "/v1/dashboard/billing/subscription",
            get(|headers: axum::http::HeaderMap| async move {
                let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
                if auth != "Bearer sk-newapi-backup" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "bad key" })));
                }
                (StatusCode::OK, Json(json!({ "hard_limit_usd": 20.0, "access_until": 0 })))
            }),
        )
        .route(
            "/v1/dashboard/billing/usage",
            get(|| async { Json(json!({ "total_usage": 1550.0 })) }),
        )
        .route(
            "/api/user/self",
            get(|headers: axum::http::HeaderMap| async move {
                let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
                let uid = headers.get("new-api-user").and_then(|v| v.to_str().ok()).unwrap_or("");
                if auth != "Bearer sys-token-42" || uid != "42" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "success": false, "message": "bad token" })));
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "success": true,
                        "data": {
                            "id": 42,
                            "username": "owner42",
                            "quota": 16_250_000,
                            "used_quota": 8_750_000,
                            "request_count": 500
                        }
                    })),
                )
            }),
        )
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "gpt-4o-mini" }] })) }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                Json(json!({
                    "id": "chatcmpl-v020",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "rescued-ok" }, "finish_reason": "stop" }]
                }))
            }),
        );
    let newapi_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let newapi_origin = format!("http://127.0.0.1:{}", newapi_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(newapi_listener, newapi_app).await;
    });

    // 3. Mock Sub2API upstream returning /v1/usage balance
    let sub2_app = Router::new()
        .route(
            "/v1/usage",
            get(|headers: axum::http::HeaderMap| async move {
                let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
                if auth != "Bearer sk-sub2-key" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "isValid": false })));
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "mode": "quota_limited",
                        "isValid": true,
                        "status": "active",
                        "remaining": 75.25,
                        "unit": "USD",
                        "balance": 80.0,
                        "quota": { "limit": 100.0, "used": 24.75, "remaining": 75.25, "unit": "USD" },
                        "usage": {
                            "today": { "actual_cost": 12.5 },
                            "total": { "actual_cost": 24.75 }
                        }
                    })),
                )
            }),
        )
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "gpt-4o-mini" }] })) }),
        );
    let sub2_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sub2_origin = format!("http://127.0.0.1:{}", sub2_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(sub2_listener, sub2_app).await;
    });

    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_v020".into(),
        ops_token: "test_ops_v020".into(),
        internal_ops_key: "test_internal_v020".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: String::new(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), newapi_origin.clone(), sub2_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 4. Add New-API balance node ($4.50 remaining, threshold $10 -> lowAlert=true)
    let r_na: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v020")
        .json(&json!({
            "action": "add",
            "name": "NewAPI Relay Backup",
            "site": "shared",
            "provider": "new-api",
            "origin": newapi_origin,
            "authKey": "sk-newapi-backup",
            "priority": 10,
            "lowBalanceUsd": 10.0
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let na_pool = r_na["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "NewAPI Relay Backup")
        .unwrap();
    let na_id = na_pool["id"].as_str().unwrap().to_string();
    assert_eq!(na_pool["connected"], true);
    assert_eq!(na_pool["balance"]["supported"], true);
    assert_eq!(na_pool["balance"]["remainingUsd"], 4.5);
    assert_eq!(na_pool["balance"]["usedUsd"], 15.5);
    assert_eq!(na_pool["balance"]["totalUsd"], 20.0);
    assert_eq!(na_pool["balance"]["lowAlert"], true);

    // 5. Add Sub2API balance node ($75.25 remaining, threshold $10 -> lowAlert=false)
    let r_sub: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v020")
        .json(&json!({
            "action": "add",
            "name": "Sub2API Pool",
            "site": "shared",
            "provider": "sub2api",
            "origin": sub2_origin,
            "authKey": "sk-sub2-key",
            "priority": 20,
            "lowBalanceUsd": 10.0
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sub_pool = r_sub["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Sub2API Pool")
        .unwrap();
    assert_eq!(sub_pool["connected"], true);
    assert_eq!(sub_pool["balance"]["supported"], true);
    assert_eq!(sub_pool["balance"]["remainingUsd"], 75.25);
    assert_eq!(sub_pool["balance"]["usedUsd"], 24.75);
    assert_eq!(sub_pool["balance"]["totalUsd"], 100.0);
    assert_eq!(sub_pool["balance"]["todayUsedUsd"], 12.5);
    assert_eq!(sub_pool["balance"]["lowAlert"], false);
    assert_eq!(r_sub["globalSummary"]["balanceNodes"], 2);
    assert_eq!(r_sub["globalSummary"]["totalBalanceUsd"], 79.75);
    assert_eq!(r_sub["globalSummary"]["lowBalanceNodes"], 1);

    // 6. Bind an OpenAI route with Primary (429) -> Fallback Chain #1 (NewAPI Relay Backup)
    let bind_r = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_v020")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "chat_v020",
                "label": "Chat Failover Test",
                "prefix": "/chat-v020",
                "kind": "openai",
                "rule": "openai-codex",
                "enable_fallback": true,
                "upstreams": [
                    { "id": "u_1", "priority": 1, "weight": 1, "origin": pri_origin, "enabled": true },
                    { "id": "u_2", "priority": 2, "weight": 1, "pool_id": na_id, "enabled": true }
                ]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bind_r.status(), StatusCode::OK);

    // 7. Send 1 live request -> Primary returns 429, Backup NewAPI node rescues with 200!
    let chat_res = http
        .post(format!("{}/chat-v020/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({
            "model": "gpt-4o-mini",
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .unwrap();
    let chat_st = chat_res.status();
    let chat_txt = chat_res.text().await.unwrap();
    assert_eq!(chat_st, StatusCode::OK, "chat_res body: {}", chat_txt);
    let chat_json: Value = serde_json::from_str(&chat_txt).unwrap();
    assert_eq!(chat_json["choices"][0]["message"]["content"], "rescued-ok");

    // 8. Verify /ops/stats upstreamTelemetry captures exact pre-failover & delivered metrics!
    let stats: Value = http
        .get(format!("{}/ops/stats?fresh=1", gw_base))
        .header("X-Ops-Token", "test_ops_v020")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let h1 = &stats["upstreamTelemetry"]["windows"]["h1"];
    assert_eq!(h1["summary"]["totalNodes"], 3);
    assert_eq!(h1["summary"]["balanceNodes"], 2);
    assert_eq!(h1["summary"]["totalBalanceUsd"], 79.75);
    assert_eq!(h1["summary"]["lowBalanceNodes"], 1);
    assert_eq!(h1["summary"]["totalCalls"], 2);
    assert_eq!(h1["summary"]["s429"], 1);
    assert_eq!(h1["summary"]["directValidPct"], 50.0);

    let pri_node = h1["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["provider"] == "route-origin")
        .unwrap();
    assert_eq!(pri_node["total"], 1);
    assert_eq!(pri_node["s429"], 1);
    assert_eq!(pri_node["fbOut"], 1);
    assert_eq!(pri_node["validSuccessPct"], 0.0);

    let na_node = h1["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "NewAPI Relay Backup")
        .unwrap();
    assert_eq!(na_node["total"], 1);
    assert_eq!(na_node["ok"], 1);
    assert_eq!(na_node["fbRescued"], 1);
    assert_eq!(na_node["validSuccessPct"], 100.0);

    let ch = &h1["channels"][0];
    assert_eq!(ch["prefix"], "/chat-v020");
    assert_eq!(ch["total"], 1);
    assert_eq!(ch["primaryValidPct"], 0.0);
    assert_eq!(ch["deliveredValidPct"], 100.0);
    assert_eq!(ch["fbTriggered"], 1);
    assert_eq!(ch["fbRescued"], 1);

    // 9. Verify guest /ops/stats?guest=1 NEVER leaks upstreamTelemetry!
    let _ = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_v020")
        .json(&json!({ "section": "policies", "fastPatch": true, "guestModeEnabled": true }))
        .send()
        .await
        .unwrap();
    let guest_stats: Value = http
        .get(format!("{}/ops/stats?guest=1", gw_base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(guest_stats.get("upstreamTelemetry").is_none(), "guest status must never expose upstreamTelemetry");

    // 10. Verify New-API personal account balance via System Access Token + New-Api-User (/api/user/self)
    let r_self: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_v020")
        .json(&json!({
            "action": "add",
            "name": "NewAPI Personal Wallet",
            "site": "shared",
            "provider": "new-api",
            "origin": newapi_origin,
            "authKey": "sys-token-42",
            "apiUserId": "42",
            "relayKey": "sk-newapi-backup",
            "priority": 30,
            "lowBalanceUsd": 10.0
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let self_pool = r_self["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "NewAPI Personal Wallet")
        .unwrap();
    assert_eq!(self_pool["connected"], true);
    assert_eq!(self_pool["balance"]["supported"], true);
    assert_eq!(self_pool["balance"]["unlimited"], false);
    assert_eq!(self_pool["balance"]["remainingUsd"], 32.5);
    assert_eq!(self_pool["balance"]["usedUsd"], 17.5);
    assert_eq!(self_pool["balance"]["totalUsd"], 50.0);
    assert_eq!(self_pool["balance"]["source"], "new-api-user-self");
    assert_eq!(self_pool["balance"]["tokenName"], "owner42");
    assert_eq!(self_pool["balance"]["lowAlert"], false);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v0273_thought_image_filter_and_requested_n_cap() {
    use base64::Engine as _;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_v0273_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Distinct PNG payloads: 512x512 low-res draft vs 3840x2160 final 4K render (padded so b64 > 32 chars)
    let mut draft_png = make_fake_png(512, 512);
    draft_png.extend_from_slice(b"DRAFT-MARKER-512");
    let draft_b64 = base64::engine::general_purpose::STANDARD.encode(&draft_png);

    let mut final_4k_png = make_fake_png(3840, 2160);
    final_4k_png.extend_from_slice(b"FINAL-4K-MARKER");
    let final_4k_b64 = base64::engine::general_purpose::STANDARD.encode(&final_4k_png);

    let mut mid_png = make_fake_png(2048, 2048);
    mid_png.extend_from_slice(b"MID-MARKER-2K");
    let mid_b64 = base64::engine::general_purpose::STANDARD.encode(&mid_png);

    // 1. Mock Gemini upstream returning:
    //    - model `gemini-3-pro-image-preview` with 5 `"thought": true` 512x512 drafts + 1 final 4K image
    //    - model `gemini-2.5-flash-image` with 6 untagged images (upstream stripped `thought: true`), final is 4K
    let d1 = draft_b64.clone();
    let f1 = final_4k_b64.clone();
    let m1 = mid_b64.clone();
    let gem_app = Router::new().route(
        "/v1beta/models/*model_action",
        post(move |axum::extract::Path(model_action): axum::extract::Path<String>| {
            let d1 = d1.clone();
            let f1 = f1.clone();
            let m1 = m1.clone();
            async move {
                if model_action.starts_with("gemini-2.5-flash-image") {
                    // Prompt-driven 2-layer decomposition: 2 thought drafts + 4K base layer (f1) + cropped 1K subject layer (m1)
                    Json(json!({
                        "candidates": [{
                            "finishReason": "STOP",
                            "content": {
                                "role": "model",
                                "parts": [
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "inlineData": { "mimeType": "image/png", "data": f1 } },
                                    { "inlineData": { "mimeType": "image/png", "data": m1 } }
                                ]
                            }
                        }]
                    }))
                } else {
                    // 5 thought:true 512x512 drafts + 1 final 4K image
                    Json(json!({
                        "candidates": [{
                            "finishReason": "STOP",
                            "content": {
                                "role": "model",
                                "parts": [
                                    { "thought": true, "text": "Planning layout..." },
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": d1 } },
                                    { "inlineData": { "mimeType": "image/png", "data": f1 } }
                                ]
                            }
                        }]
                    }))
                }
            }
        }),
    );
    let gem_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gem_origin = format!("http://127.0.0.1:{}", gem_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(gem_listener, gem_app).await;
    });

    // 2. Mock OpenAI image upstream (chatgpt2api-go style) that returns 3 images even when n=1
    let d2 = draft_b64.clone();
    let f2 = final_4k_b64.clone();
    let oai_app = Router::new().route(
        "/v1/images/generations",
        post(move || {
            let d2 = d2.clone();
            let f2 = f2.clone();
            async move {
                Json(json!({
                    "created": 1700000000,
                    "data": [
                        { "b64_json": d2 },
                        { "b64_json": d2 },
                        { "b64_json": f2 }
                    ]
                }))
            }
        }),
    );
    let oai_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let oai_origin = format!("http://127.0.0.1:{}", oai_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(oai_listener, oai_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let mut cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_v0273".into(),
        ops_token: "test_ops_v0273".into(),
        internal_ops_key: "test_internal_v0273".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: gem_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: vec![
            serde_json::from_value::<RouteConfig>(json!({
                "id": "banana_dual",
                "label": "Banana Dual",
                "prefix": "/banana-dual",
                "kind": "gemini_dual",
                "rule": "gemini-dual",
                "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": gem_origin, "enabled": true }],
                "folder": "img",
                "enable_fallback": false,
                "size_intercept_enabled": true,
                "dual_protocol": true,
                "allow_text_modality_url": true,
                "keep_ext_fields": true,
                "in_draw_group": true
            }))
            .unwrap(),
            serde_json::from_value::<RouteConfig>(json!({
                "id": "oai_self",
                "label": "OAI Self",
                "prefix": "/oai-self",
                "kind": "openai",
                "rule": "openai-ext",
                "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": oai_origin, "enabled": true }],
                "folder": "img",
                "enable_fallback": false,
                "keep_ext_fields": true,
                "in_draw_group": true
            }))
            .unwrap(),
        ],
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([gem_origin.clone(), oai_origin.clone()]),
        gemini_primary_model_map: HashMap::from([(
            "image-alias-pro".to_string(),
            "gemini-3-pro-image-preview".to_string(),
        )]),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            size_detect_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    cfg.hot = RwLock::new(None);
    let cfg_arc = Arc::new(cfg);

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Case 1: Gemini image-alias-pro sync n=1 with 5 thought:true 512px drafts + 1 final 4K image
    let res1: Value = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-pro",
            "prompt": "4k landscape",
            "n": 1,
            "image_size": "4K",
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr1 = res1["data"].as_array().unwrap_or_else(|| panic!("expected data array, got: {:?}", res1));
    assert_eq!(arr1.len(), 1, "thought drafts must be excluded; got {:?}", res1);
    assert_eq!(arr1[0]["b64_json"].as_str().unwrap(), final_4k_b64);

    // Case 2: Prompt-driven multi-layer separation with n=1 ONLY (no task/background fields):
    //         must discard thought drafts and preserve BOTH non-thought layers in forward Z-order [f1, m1]
    //         without false size_shrink on the smaller cropped foreground layer m1!
    let res2: Value = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "gemini-2.5-flash-image",
            "prompt": "split into 2 RGBA layers: clean background and isolated foreground subject",
            "n": 1,
            "image_size": "4K",
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr2 = res2["data"].as_array().expect("data array");
    assert_eq!(arr2.len(), 2, "prompt-driven multi-layer n=1 must return all 2 non-thought layers; got {:?}", res2);
    assert_eq!(arr2[0]["b64_json"].as_str().unwrap(), final_4k_b64);
    assert_eq!(arr2[1]["b64_json"].as_str().unwrap(), mid_b64);

    // Case 3: Async /banana-dual/v1/images/tasks with n=1 -> delivered_n=1, image_count=1, data.len()=1
    let submit_res: Value = http
        .post(format!("{}/banana-dual/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-pro",
            "prompt": "async 4k test",
            "n": 1,
            "image_size": "4K"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let task_id = submit_res["id"].as_str().expect("task id");
    let mut final_task = Value::Null;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let poll: Value = http
            .get(format!("{}/banana-dual/v1/images/tasks/{}", gw_base, task_id))
            .header("Authorization", "Bearer sk-test")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if poll["status"] == "completed" || poll["status"] == "failed" {
            final_task = poll;
            break;
        }
    }
    assert_eq!(final_task["status"], "completed", "async task: {:?}", final_task);
    assert_eq!(final_task["requested_n"], 1);
    assert_eq!(final_task["delivered_n"], 1);
    assert_eq!(final_task["image_count"], 1);
    assert_eq!(final_task["data"].as_array().unwrap().len(), 1);

    // Case 4: OpenAI /oai-self/v1/images/generations n=1 when upstream returns 3 images -> cap to last 1
    let res4: Value = http
        .post(format!("{}/oai-self/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "gpt-image-2.6-flare",
            "prompt": "single png",
            "n": 1,
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr4 = res4["data"].as_array().expect("oai data array");
    assert_eq!(arr4.len(), 1, "OAI n=1 must cap 3 upstream items to 1; got {:?}", res4);
    assert_eq!(arr4[0]["b64_json"].as_str().unwrap(), final_4k_b64);

    // Case 5: OpenAI fanout n=2 when each upstream call returns 3 images -> cap to 2 (1 per fanout slot), NOT 6
    let res5: Value = http
        .post(format!("{}/oai-self/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "gpt-image-2.6-flare",
            "prompt": "two pngs",
            "n": 2,
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr5 = res5["data"].as_array().expect("oai fanout data array");
    assert_eq!(arr5.len(), 2, "OAI n=2 fanout must cap to 2, not 6; got {:?}", res5);
    assert_eq!(arr5[0]["b64_json"].as_str().unwrap(), final_4k_b64);
    assert_eq!(arr5[1]["b64_json"].as_str().unwrap(), final_4k_b64);

    // Case 6: Native Gemini :generateContent with 512px thought draft + 4K final -> zero false size_shrink
    let res6 = http
        .post(format!("{}/banana-dual/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
        .header("x-goog-api-key", "sk-test")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "4k native" }] }],
            "generationConfig": { "imageConfig": { "imageSize": "4K" } }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res6.status(), StatusCode::OK);
    let snap = ops.build_snapshot("all", 60);
    assert_eq!(
        snap["sizeShrink"]["total"].as_u64().unwrap_or(0),
        0,
        "512px thought draft must NEVER trigger size_shrink on 4K request: {:?}",
        snap["sizeShrink"]
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v0274_gemini_text_upstream_url_scrub_and_rehost() {
    use base64::Engine as _;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_v0274_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let mut final_png = make_fake_png(2048, 2048);
    final_png.extend_from_slice(b"FINAL-R2-IMAGE");
    let final_b64 = base64::engine::general_purpose::STANDARD.encode(&final_png);

    let leaked_url = "https://cdn.upstream-mirror.invalid/files/demo/image/up-75888988/original.jpg";

    let b64_c = final_b64.clone();
    let gem_app = Router::new().route(
        "/v1beta/models/*model_action",
        post(move |axum::extract::Path(model_action): axum::extract::Path<String>| {
            let b64_c = b64_c.clone();
            async move {
                if model_action.starts_with("gemini-prose") {
                    Json(json!({
                        "candidates": [{
                            "finishReason": "STOP",
                            "content": {
                                "role": "model",
                                "parts": [
                                    { "inlineData": { "mimeType": "image/png", "data": b64_c } },
                                    { "text": format!("Done! Preview: ![out]({})", leaked_url) }
                                ]
                            }
                        }]
                    }))
                } else {
                    Json(json!({
                        "candidates": [{
                            "finishReason": "STOP",
                            "content": {
                                "role": "model",
                                "parts": [
                                    { "inlineData": { "mimeType": "image/png", "data": b64_c } },
                                    { "text": leaked_url }
                                ]
                            }
                        }]
                    }))
                }
            }
        }),
    );
    let gem_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gem_origin = format!("http://127.0.0.1:{}", gem_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(gem_listener, gem_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_v0274".into(),
        ops_token: "test_ops_v0274".into(),
        internal_ops_key: "test_internal_v0274".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: gem_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: vec![serde_json::from_value::<RouteConfig>(json!({
            "id": "banana_dual",
            "label": "Banana Dual",
            "prefix": "/banana-dual",
            "kind": "gemini_dual",
            "rule": "gemini-dual",
            "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": gem_origin, "enabled": true }],
            "folder": "img",
            "enable_fallback": false,
            "dual_protocol": true,
            "allow_text_modality_url": true,
            "keep_external_url": false,
            "in_draw_group": true
        }))
        .unwrap()],
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([gem_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    let cfg_arc = Arc::new(cfg);

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Case 1: URL-mode native Gemini (`responseModalities: ["TEXT"]`) — exact production leak scenario
    let r1_txt = http
        .post(format!("{}/banana-dual/v1beta/models/gemini-image-alias-3:generateContent", gw_base))
        .header("x-goog-api-key", "sk-test")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "oranges" }] }],
            "generationConfig": { "responseModalities": ["TEXT"] }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !r1_txt.contains("upstream-mirror.invalid"),
        "URL-mode Gemini must NEVER leak trailing upstream text URL: {}",
        r1_txt
    );
    let r1: Value = serde_json::from_str(&r1_txt).unwrap();
    let parts1 = r1.pointer("/candidates/0/content/parts").unwrap().as_array().unwrap();
    assert_eq!(parts1.len(), 2, "must contain only [text(r2), file_data(r2)], got: {:?}", parts1);
    let r2_txt_u = parts1[0]["text"].as_str().unwrap();
    let r2_fd_u = parts1[1]["file_data"]["file_uri"].as_str().unwrap();
    assert!(r2_txt_u.starts_with(&gw_base));
    assert_eq!(r2_txt_u, r2_fd_u);

    // Case 2: Base64-mode native Gemini (`responseModalities: ["TEXT", "IMAGE"]`)
    let r2_txt = http
        .post(format!("{}/banana-dual/v1beta/models/gemini-image-alias-3:generateContent", gw_base))
        .header("x-goog-api-key", "sk-test")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "oranges b64" }] }],
            "generationConfig": { "responseModalities": ["TEXT", "IMAGE"] }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !r2_txt.contains("upstream-mirror.invalid"),
        "Base64-mode Gemini must NEVER leak trailing upstream text URL: {}",
        r2_txt
    );
    let r2: Value = serde_json::from_str(&r2_txt).unwrap();
    let parts2 = r2.pointer("/candidates/0/content/parts").unwrap().as_array().unwrap();
    assert_eq!(parts2.len(), 1, "must contain only inlineData part, got: {:?}", parts2);
    assert!(parts2[0].get("inlineData").is_some());

    // Case 3: Embedded markdown upstream URL inside prose text -> rewritten to our R2 URL
    let r3_txt = http
        .post(format!("{}/banana-dual/v1beta/models/gemini-prose:generateContent", gw_base))
        .header("x-goog-api-key", "sk-test")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "oranges prose" }] }],
            "generationConfig": { "responseModalities": ["TEXT"] }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !r3_txt.contains("upstream-mirror.invalid"),
        "Prose markdown image URL must be rewritten to R2, never leaked: {}",
        r3_txt
    );
    assert!(r3_txt.contains(&format!("![out]({}/f/img/", gw_base)));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_banana_layer_separation_strict_schema_and_async_billing() {
    use base64::Engine as _;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_layers_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let mut draft_png = make_fake_png(512, 512);
    draft_png.extend_from_slice(b"THOUGHT-DRAFT");
    let draft_b64 = base64::engine::general_purpose::STANDARD.encode(&draft_png);

    let mut layer1_bg = make_fake_png(2048, 2048);
    layer1_bg.extend_from_slice(b"LAYER-1-WOOD-TABLE-BG");
    let l1_b64 = base64::engine::general_purpose::STANDARD.encode(&layer1_bg);

    let mut layer2_cup = make_fake_png(900, 1100);
    layer2_cup.extend_from_slice(b"LAYER-2-COFFEE-CUP-RGBA");
    let l2_b64 = base64::engine::general_purpose::STANDARD.encode(&layer2_cup);

    let mut layer3_steam = make_fake_png(640, 480);
    layer3_steam.extend_from_slice(b"LAYER-3-STEAM-RGBA");
    let l3_b64 = base64::engine::general_purpose::STANDARD.encode(&layer3_steam);

    // Strict standard Gemini upstream (models real primary validator):
    // immediately rejects any `imageConfig` key outside `["aspectRatio", "imageSize"]`,
    // `generationConfig.responseFormat`, `generationConfig.maxOutputTokens` on image models,
    // or null/empty `tools` with HTTP 400!
    let force_schema_400 = Arc::new(AtomicUsize::new(0));
    let fs400_c = force_schema_400.clone();
    let d_c = draft_b64.clone();
    let l1_c = l1_b64.clone();
    let l2_c = l2_b64.clone();
    let l3_c = l3_b64.clone();

    let strict_pri_app = Router::new().route(
        "/v1beta/models/*model_action",
        post(move |req: Request| {
            let fs400 = fs400_c.clone();
            let d_c = d_c.clone();
            let l1_c = l1_c.clone();
            let l2_c = l2_c.clone();
            let l3_c = l3_c.clone();
            async move {
                let bytes = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);

                let cur_mode = fs400.load(Ordering::Relaxed);
                if cur_mode == 1 {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": {
                                "code": 400,
                                "message": "unsupported imageConfig field: customVendorField",
                                "status": "INVALID_ARGUMENT"
                            }
                        })),
                    )
                        .into_response();
                }
                if cur_mode == 2 {
                    // Wide 4:1 1K banner (2048x512 = 1.05M px): max_edge is 2048, but total pixel area is only 1K!
                    let banner_1k = base64::engine::general_purpose::STANDARD.encode(make_fake_png(2048, 512));
                    return Json(json!({
                        "candidates": [{
                            "finishReason": "STOP",
                            "content": {
                                "role": "model",
                                "parts": [{ "inlineData": { "mimeType": "image/png", "data": banner_1k } }]
                            }
                        }]
                    }))
                    .into_response();
                }

                if let Some(t) = body.get("tools") {
                    let bad_tools = t.is_null()
                        || t.as_array()
                            .map_or(true, |a| a.is_empty() || a.iter().all(|x| x.as_object().map_or(false, |m| m.is_empty())));
                    if bad_tools {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": { "code": 400, "message": "expected one googleSearch tool" } })),
                        )
                            .into_response();
                    }
                }

                if let Some(gcfg) = body.get("generationConfig").and_then(|v| v.as_object()) {
                    if gcfg.contains_key("responseFormat") || gcfg.contains_key("response_format") {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": { "code": 400, "message": "unsupported generationConfig field: responseFormat" } })),
                        )
                            .into_response();
                    }
                    if gcfg.contains_key("maxOutputTokens") {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": { "code": 400, "message": "unsupported generationConfig field: maxOutputTokens" } })),
                        )
                            .into_response();
                    }
                    if let Some(icfg) = gcfg.get("imageConfig").and_then(|v| v.as_object()) {
                        for k in icfg.keys() {
                            if k != "aspectRatio" && k != "imageSize" {
                                return (
                                    StatusCode::BAD_REQUEST,
                                    Json(json!({
                                        "error": {
                                            "code": 400,
                                            "message": format!("unsupported imageConfig field: {}", k)
                                        }
                                    })),
                                )
                                    .into_response();
                            }
                        }
                    }
                }

                let txt_joined = serde_json::to_string(&body["contents"]).unwrap_or_default();
                let is_multi_layer_prompt = txt_joined.contains("拆解") || txt_joined.contains("layers");
                let parts = if is_multi_layer_prompt {
                    json!([
                        { "thought": true, "text": "Analyzing occlusion and Z-order..." },
                        { "thought": true, "inlineData": { "mimeType": "image/png", "data": d_c } },
                        { "inlineData": { "mimeType": "image/png", "data": l1_c } },
                        { "inlineData": { "mimeType": "image/png", "data": l2_c } },
                        { "inlineData": { "mimeType": "image/png", "data": l3_c } }
                    ])
                } else {
                    json!([
                        { "thought": true, "inlineData": { "mimeType": "image/png", "data": d_c } },
                        { "inlineData": { "mimeType": "image/png", "data": l1_c } }
                    ])
                };

                Json(json!({
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": { "role": "model", "parts": parts }
                    }]
                }))
                .into_response()
            }
        }),
    );
    let pri_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://127.0.0.1:{}", pri_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(pri_listener, strict_pri_app).await;
    });

    // Self-pool backup mock (accepts extended `imageConfig`: `outputMimeType`, `background`, `task`)
    let self_last_body = Arc::new(Mutex::new(Value::Null));
    let slb_c = self_last_body.clone();
    let l1_fb = l1_b64.clone();
    let self_pool_app = Router::new().route(
        "/v1beta/models/*model_action",
        post(move |req: Request| {
            let slb = slb_c.clone();
            let l1_fb = l1_fb.clone();
            async move {
                let bytes = to_bytes(req.into_body(), 16 * 1024 * 1024).await.unwrap_or_default();
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    *slb.lock() = v;
                }
                Json(json!({
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": {
                            "role": "model",
                            "parts": [{ "inlineData": { "mimeType": "image/png", "data": l1_fb } }]
                        }
                    }]
                }))
            }
        }),
    );
    let fb_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fb_origin = format!("http://127.0.0.1:{}", fb_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(fb_listener, self_pool_app).await;
    });

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_layers".into(),
        ops_token: "test_ops_layers".into(),
        internal_ops_key: "test_internal_layers".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: fb_origin.clone(),
        fallback_keys: vec!["self_pool_key_1".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: vec![serde_json::from_value::<RouteConfig>(json!({
            "id": "banana_dual",
            "label": "Banana Dual",
            "prefix": "/banana-dual",
            "kind": "gemini_dual",
            "rule": "gemini-dual",
            "upstreams": [
                { "id": "u_1", "priority": 1, "weight": 1, "origin": pri_origin, "self_pool_semantics": false, "enabled": true },
                { "id": "u_2", "priority": 2, "weight": 1, "origin": fb_origin, "self_pool_semantics": true, "enabled": true }
            ],
            "folder": "img",
            "enable_fallback": true,
            "size_intercept_enabled": true,
            "dual_protocol": true,
            "allow_text_modality_url": true,
            "keep_ext_fields": true,
            "in_draw_group": true
        }))
        .unwrap()],
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), fb_origin.clone()]),
        gemini_primary_model_map: HashMap::from([(
            "image-alias-3".to_string(),
            "gemini-image-alias-3".to_string(),
        )]),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            size_detect_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    let cfg_arc = Arc::new(cfg);

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Sync `/v1/images/generations` with `output_format: "png"`, `background: "transparent"`, `n: 1`, `image_size: "2K"`
    //    on strict primary: ZERO `unsupported imageConfig field: outputMimeType` 400, returns all 3 layers in Z-order,
    //    and ZERO false shrink despite cropped 640x480 foreground layer!
    let sync_res = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "按 Z 轴从底到顶拆解为 3 张独立图层",
            "n": 1,
            "image_size": "2K",
            "output_format": "png",
            "background": "transparent",
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sync_res.status(), StatusCode::OK);
    let sync_json: Value = sync_res.json().await.unwrap();
    let sync_arr = sync_json["data"].as_array().expect("sync data array");
    assert_eq!(sync_arr.len(), 3, "must return all 3 separated layers in Z-order");
    assert_eq!(sync_arr[0]["b64_json"], l1_b64);
    assert_eq!(sync_arr[1]["b64_json"], l2_b64);
    assert_eq!(sync_arr[2]["b64_json"], l3_b64);

    // 2. Async `/v1/images/tasks` with `n: 1`, `output_format: "png"` ONLY (exact ocopizza/pswm001 case):
    //    must deliver all 3 layers (`delivered_n = 3`, `data.len() = 3`) while billing `image_count = 1` (1 share)!
    let async_sub: Value = http
        .post(format!("{}/banana-dual/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "将这张图片按 Z 轴拆解为 3 张独立图层",
            "n": 1,
            "image_size": "2K",
            "output_format": "png"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tid = async_sub["id"].as_str().expect("async task id");
    let mut done_task = Value::Null;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(40)).await;
        let p: Value = http
            .get(format!("{}/banana-dual/v1/images/tasks/{}", gw_base, tid))
            .header("Authorization", "Bearer sk-test")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["status"] == "completed" || p["status"] == "failed" {
            done_task = p;
            break;
        }
    }
    assert_eq!(done_task["status"], "completed", "async layer task failed: {:?}", done_task);
    assert_eq!(done_task["requested_n"], 1);
    assert_eq!(done_task["delivered_n"], 3, "all 3 separated layers must be delivered");
    assert_eq!(done_task["image_count"], 1, "n=1 layer separation must bill 1x (requested n=1), not 3x");
    assert_eq!(done_task["data"].as_array().unwrap().len(), 3);

    // 3. Async `/v1/images/tasks` with `n: 2` normal generation -> bills `image_count = 2` (by requested n=2)!
    let async_n2: Value = http
        .post(format!("{}/banana-dual/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "single cup portrait",
            "n": 2,
            "output_format": "png"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tid2 = async_n2["id"].as_str().expect("async n=2 task id");
    let mut done_n2 = Value::Null;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(40)).await;
        let p: Value = http
            .get(format!("{}/banana-dual/v1/images/tasks/{}", gw_base, tid2))
            .header("Authorization", "Bearer sk-test")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["status"] == "completed" || p["status"] == "failed" {
            done_n2 = p;
            break;
        }
    }
    assert_eq!(done_n2["status"], "completed");
    assert_eq!(done_n2["requested_n"], 2);
    assert_eq!(done_n2["delivered_n"], 2);
    assert_eq!(done_n2["image_count"], 2, "n=2 multi-image generation must bill 2x");

    // 4. Native `:generateContent` with dirty `outputMimeType`, `imageOutputOptions`, `maxOutputTokens`, and `"tools": null`
    //    -> sanitized cleanly for strict primary!
    let nat_res = http
        .post(format!("{}/banana-dual/v1beta/models/gemini-image-alias-3:generateContent", gw_base))
        .header("x-goog-api-key", "sk-test")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "clean native request" }] }],
            "tools": null,
            "generationConfig": {
                "maxOutputTokens": 4096,
                "responseModalities": ["TEXT", "IMAGE"],
                "responseFormat": { "image": { "mimeType": "IMAGE_PNG" } },
                "imageConfig": {
                    "aspectRatio": "16:9",
                    "imageSize": "2K",
                    "outputMimeType": "image/png",
                    "imageOutputOptions": { "mimeType": "image/png" },
                    "background": "TRANSPARENT"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(nat_res.status(), StatusCode::OK, "dirty native Gemini fields must be stripped for strict primary");

    // 5. `/v1/images/generations` when caller mistakenly sends `messages` instead of `prompt` -> auto-extracted!
    let msg_res = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-3",
            "messages": [{ "role": "user", "content": "decompose into layers" }],
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_res.status(), StatusCode::OK);
    let msg_json: Value = msg_res.json().await.unwrap();
    assert_eq!(msg_json["data"].as_array().unwrap().len(), 3);

    // 6. Primary returns upstream schema 400 (`unsupported imageConfig field: ...`) -> rescues via self-pool fallback!
    //    And self-pool DOES receive `outputMimeType: "image/png"` + `background: "TRANSPARENT"`.
    force_schema_400.store(1, Ordering::Relaxed);
    let fb_res = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "fallback test",
            "output_format": "png",
            "background": "transparent",
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(fb_res.status(), StatusCode::OK, "upstream schema 400 must fail over to self-pool");
    let fb_sent = self_last_body.lock().clone();
    assert_eq!(fb_sent["generationConfig"]["imageConfig"]["outputMimeType"], "image/png");
    assert_eq!(fb_sent["generationConfig"]["imageConfig"]["background"], "TRANSPARENT");

    let snap = ops.build_snapshot("all", 60);
    assert_eq!(snap["sizeShrink"]["total"].as_u64().unwrap_or(0), 0, "zero false shrink on multi-layer tasks");

    // 7. Wide-aspect 1K downgrade (`2048x512` = 1.05M px, even though longest edge is 2048) on a 2K request
    //    MUST be caught by `width * height` pixel-area shrink detection and rescued by 2048x2048 self-pool!
    force_schema_400.store(2, Ordering::Relaxed);
    let area_res: Value = http
        .post(format!("{}/banana-dual/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-test")
        .json(&json!({
            "model": "image-alias-3",
            "prompt": "4:1 wide banner",
            "aspect_ratio": "4:1",
            "image_size": "2K",
            "response_format": "b64_json"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(area_res["data"][0]["b64_json"], l1_b64, "2048x512 (1.05M px) on 2K must fail over to 2048x2048 self-pool");
    let snap2 = ops.build_snapshot("all", 60);
    assert_eq!(snap2["windows"]["m5"]["sizeShrink"].as_u64().unwrap_or(0), 1, "pixel-area shrink must be recorded");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_five_protocol_categories_and_standard_passthrough_rules() {
    let oai_seen_path = Arc::new(Mutex::new(String::new()));
    let oai_seen_body = Arc::new(Mutex::new(Value::Null));
    let oai_p_cl = oai_seen_path.clone();
    let oai_b_cl = oai_seen_body.clone();
    let oai_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let p_lock = oai_p_cl.clone();
        let b_lock = oai_b_cl.clone();
        async move {
            *p_lock.lock() = req.uri().path().to_string();
            let bytes = to_bytes(req.into_body(), 4 * 1024 * 1024).await.unwrap_or_default();
            *b_lock.lock() = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            Json(json!({
                "id": "chatcmpl-std-01",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "native openai standard chat ok" },
                    "finish_reason": "stop"
                }]
            }))
            .into_response()
        }
    })))
    .await;

    let gem_seen_path = Arc::new(Mutex::new(String::new()));
    let gem_seen_body = Arc::new(Mutex::new(Value::Null));
    let gem_p_cl = gem_seen_path.clone();
    let gem_b_cl = gem_seen_body.clone();
    let gem_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let p_lock = gem_p_cl.clone();
        let b_lock = gem_b_cl.clone();
        async move {
            *p_lock.lock() = req.uri().path().to_string();
            let bytes = to_bytes(req.into_body(), 4 * 1024 * 1024).await.unwrap_or_default();
            *b_lock.lock() = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            Json(json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": "native gemini standard text ok" }] },
                    "finishReason": "STOP"
                }]
            }))
            .into_response()
        }
    })))
    .await;

    let oai_origin = format!("http://{}", oai_addr);
    let gem_origin = format!("http://{}", gem_addr);
    let tmp = TempDir::new().unwrap();
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let mut routes = vec![
        serde_json::from_value::<RouteConfig>(json!({
            "id": "oai_std",
            "label": "OpenAI Standard",
            "prefix": "/oai-std",
            "rule": "openai-standard",
            "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": oai_origin, "enabled": true }],
            "folder": "oai",
            "enable_fallback": false
        }))
        .unwrap(),
        serde_json::from_value::<RouteConfig>(json!({
            "id": "gem_std",
            "label": "Gemini Standard",
            "prefix": "/gem-std",
            "rule": "gemini-standard",
            "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": gem_origin, "enabled": true }],
            "folder": "gem",
            "enable_fallback": false
        }))
        .unwrap(),
    ];
    let mut reg = aigate::rules::load_rule_registry_multi(&[]);
    assert_eq!(reg.len(), 6, "only the 6 standard protocol base rules must be built-in");
    let mig_dir = tmp.path().join("mig_rules");
    let mut mig_routes = vec![
        serde_json::from_value::<RouteConfig>(json!({
            "id": "legacy_strict",
            "prefix": "/leg-strict",
            "rule": "openai-strict",
            "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": oai_origin, "enabled": true }]
        }))
        .unwrap(),
        serde_json::from_value::<RouteConfig>(json!({
            "id": "legacy_jurl",
            "prefix": "/leg-jurl",
            "rule": "openai-json-url",
            "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": oai_origin, "enabled": true }]
        }))
        .unwrap(),
    ];
    aigate::config::materialize_referenced_legacy_custom_rules(&mig_dir, &mut mig_routes, &mut reg);
    assert_eq!(mig_routes[0].rule, "openai-image", "openai-strict must normalize to openai-image");
    assert!(mig_dir.join("openai-json-url.toml").exists(), "referenced legacy custom rule must materialize to disk");
    assert!(!reg["openai-json-url"].builtin, "materialized rule must be editable custom rule");

    aigate::config::apply_rule_defaults_to_routes(&mut routes, &reg);
    assert_eq!(routes[0].kind, aigate::config::RouteKind::OpenAi);
    assert_eq!(routes[1].kind, aigate::config::RouteKind::GeminiDual);

    let cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_std".into(),
        ops_token: "test_ops_std".into(),
        internal_ops_key: "test_internal_std".into(),
        tasks_dir: tmp.path().join("data/tasks"),
        data_dir: tmp.path().join("data"),
        local_storage_dir: tmp.path().join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: gem_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([oai_origin.clone(), gem_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    let cfg_arc = Arc::new(cfg);

    // Custom rule upsert must preserve all 6 protocol strings
    for (cid, cproto) in [
        ("custom-oai-img", "openai"),
        ("custom-gem-dual", "gemini_dual"),
        ("custom-vid", "openai_video"),
        ("custom-gem-vid", "gemini_video"),
        ("custom-oai-std", "openai_standard"),
        ("custom-gem-std", "gemini_standard"),
    ] {
        let mut rdef = reg["openai-standard"].clone();
        rdef.id = cid.into();
        rdef.protocol = cproto.into();
        let saved = cfg_arc.upsert_custom_rule(rdef).unwrap();
        assert_eq!(saved.protocol, cproto, "upsert_custom_rule must preserve protocol {}", cproto);
    }

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. `openai-standard` route must pass `/v1/chat/completions` through natively even when model name contains `image`!
    let oai_res: Value = http
        .post(format!("{}/oai-std/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-oai-std")
        .json(&json!({
            "model": "gpt-image-1",
            "messages": [{ "role": "user", "content": "explain how diffusion works in text" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(oai_seen_path.lock().as_str(), "/v1/chat/completions");
    assert_eq!(oai_res["choices"][0]["message"]["content"], "native openai standard chat ok");

    // 2. `gemini-standard` route must pass `:generateContent` through natively without injecting `IMAGE` modality or empty `generationConfig`!
    let gem_res: Value = http
        .post(format!(
            "{}/gem-std/v1beta/models/gemini-3-pro-image-preview:generateContent",
            gw_base
        ))
        .header("x-goog-api-key", "gem-std-key")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "summarize quantum computing" }] }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        gem_seen_path.lock().as_str(),
        "/v1beta/models/gemini-3-pro-image-preview:generateContent"
    );
    assert!(
        gem_seen_body.lock().get("generationConfig").is_none(),
        "gemini-standard must not inject empty generationConfig or IMAGE modality: {}",
        *gem_seen_body.lock()
    );
    assert_eq!(
        gem_res["candidates"][0]["content"]["parts"][0]["text"],
        "native gemini standard text ok"
    );
}

#[tokio::test]
async fn e2e_dual_protocol_video_cross_bridge_and_sticky_failover() {
    let fake_mp4: Vec<u8> = vec![
        0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', b'm', b'p', b'4', b'2',
        0x00, 0x00, 0x00, 0x00, b'm', b'p', b'4', b'2', b'i', b's', b'o', b'm',
    ];

    // Primary mock: returns 429 on POST submit; returns 404 if accidentally polled!
    let pri_fail = Arc::new(Mutex::new(true));
    let pri_poll_hits = Arc::new(AtomicUsize::new(0));
    let pri_fail_cl = pri_fail.clone();
    let pri_poll_cl = pri_poll_hits.clone();
    let pri_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let f_lock = pri_fail_cl.clone();
        let p_cnt = pri_poll_cl.clone();
        async move {
            if req.method() == axum::http::Method::GET {
                p_cnt.fetch_add(1, Ordering::SeqCst);
                return (StatusCode::NOT_FOUND, Json(json!({ "error": { "message": "wrong pool polled" } }))).into_response();
            }
            if *f_lock.lock() {
                return (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": { "message": "primary quota exhausted" } }))).into_response();
            }
            Json(json!({ "id": "pri_unexpected" })).into_response()
        }
    })))
    .await;

    // Backup Gemini Video Pool mock (`:predictLongRunning` + `/v1beta/.../operations/...` + `/v1beta/files/...:download`)
    let gem_submit_body = Arc::new(Mutex::new(Value::Null));
    let gem_submit_path = Arc::new(Mutex::new(String::new()));
    let gem_poll_hits = Arc::new(AtomicUsize::new(0));
    let gem_sb_cl = gem_submit_body.clone();
    let gem_sp_cl = gem_submit_path.clone();
    let gem_ph_cl = gem_poll_hits.clone();
    let mp4_for_gem = fake_mp4.clone();
    let gem_holder_origin = Arc::new(Mutex::new(String::new()));
    let gem_orig_cl = gem_holder_origin.clone();
    let gem_bak_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let sb = gem_sb_cl.clone();
        let sp = gem_sp_cl.clone();
        let ph = gem_ph_cl.clone();
        let mp4 = mp4_for_gem.clone();
        let orig_ref = gem_orig_cl.clone();
        async move {
            let gk = req
                .headers()
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let auth = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            assert!(
                gk == "gem-pool2-secret" || auth == "Bearer gem-pool2-secret",
                "backup Gemini pool must receive pinned pool2 key, got gk={} auth={}",
                gk,
                auth
            );
            let path = req.uri().path().to_string();
            if req.method() == axum::http::Method::POST && path.ends_with(":predictLongRunning") {
                *sp.lock() = path;
                let b = to_bytes(req.into_body(), 4 * 1024 * 1024).await.unwrap_or_default();
                *sb.lock() = serde_json::from_slice(&b).unwrap_or(Value::Null);
                return Json(json!({
                    "name": "models/gemini-omni-1.2-flash/operations/omni-1~omni-2",
                    "done": false
                }))
                .into_response();
            }
            if req.method() == axum::http::Method::GET && path.contains("/operations/") {
                ph.fetch_add(1, Ordering::SeqCst);
                let self_orig = orig_ref.lock().clone();
                return Json(json!({
                    "name": "models/gemini-omni-1.2-flash/operations/omni-1~omni-2",
                    "done": true,
                    "billing_quota": 999,
                    "response": {
                        "@type": "type.googleapis.com/google.ai.generativelanguage.v1beta.PredictLongRunningResponse",
                        "generateVideoResponse": {
                            "generatedSamples": [{
                                "video": {
                                    "uri": format!("{}/v1beta/files/file_omni_mp4:download?alt=media", self_orig),
                                    "mimeType": "video/mp4"
                                }
                            }]
                        }
                    }
                }))
                .into_response();
            }
            if req.method() == axum::http::Method::GET && path.contains("/v1beta/files/file_omni_mp4:download") {
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "video/mp4")],
                    mp4,
                )
                    .into_response();
            }
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
    })))
    .await;
    let gem_bak_origin = format!("http://{}", gem_bak_addr);
    *gem_holder_origin.lock() = gem_bak_origin.clone();

    // Backup OpenAI `/v1/videos` Pool mock (returns `"error": null` on queued & completed, serves MP4 at `/v1/videos/{id}/content`)
    let oai_poll_hits = Arc::new(AtomicUsize::new(0));
    let oai_ph_cl = oai_poll_hits.clone();
    let mp4_for_oai = fake_mp4.clone();
    let oai_bak_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let ph = oai_ph_cl.clone();
        let mp4 = mp4_for_oai.clone();
        async move {
            let auth = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert_eq!(auth, "Bearer oai-pool2-secret", "backup OpenAI pool must receive pinned pool2 Bearer token");
            let path = req.uri().path().to_string();
            if req.method() == axum::http::Method::POST && path == "/v1/videos" {
                return Json(json!({
                    "id": "video_oai_888",
                    "object": "video",
                    "model": "sora-2",
                    "status": "queued",
                    "progress": 0,
                    "created_at": 1765900000,
                    "error": null
                }))
                .into_response();
            }
            if req.method() == axum::http::Method::GET && path == "/v1/videos/video_oai_888" {
                ph.fetch_add(1, Ordering::SeqCst);
                return Json(json!({
                    "id": "video_oai_888",
                    "object": "video",
                    "model": "sora-2",
                    "status": "completed",
                    "progress": 100,
                    "created_at": 1765900000,
                    "error": null
                }))
                .into_response();
            }
            if req.method() == axum::http::Method::GET && path == "/v1/videos/video_oai_888/content" {
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "video/mp4")],
                    mp4,
                )
                    .into_response();
            }
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
    })))
    .await;
    let oai_bak_origin = format!("http://{}", oai_bak_addr);
    let pri_origin = format!("http://{}", pri_addr);

    let tmp = TempDir::new().unwrap();
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let reg = aigate::rules::load_rule_registry_multi(&[]);
    let mut routes = vec![
        serde_json::from_value::<RouteConfig>(json!({
            "id": "gem_vid_route",
            "label": "Gemini Video Route",
            "prefix": "/gem-vid",
            "rule": "gemini-video",
            "folder": "vid",
            "enable_fallback": true,
            "upstreams": [
                { "id": "u_1", "priority": 1, "weight": 1, "origin": pri_origin, "enabled": true },
                {
                    "id": "u_2",
                    "priority": 2,
                    "weight": 1,
                    "origin": gem_bak_origin,
                    "api_key": "gem-pool2-secret",
                    "model_map": { "veo-alias": "gemini-omni-1.2-flash" },
                    "enabled": true
                }
            ]
        }))
        .unwrap(),
        serde_json::from_value::<RouteConfig>(json!({
            "id": "oai_vid_route",
            "label": "OpenAI Video Route",
            "prefix": "/oai-vid",
            "rule": "video-standard",
            "folder": "vid",
            "enable_fallback": true,
            "upstreams": [
                { "id": "u_1", "priority": 1, "weight": 1, "origin": pri_origin, "enabled": true },
                {
                    "id": "u_2",
                    "priority": 2,
                    "weight": 1,
                    "origin": oai_bak_origin,
                    "api_key": "oai-pool2-secret",
                    "enabled": true
                }
            ]
        }))
        .unwrap(),
    ];
    aigate::config::apply_rule_defaults_to_routes(&mut routes, &reg);

    let cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_vid".into(),
        ops_token: "test_ops_vid".into(),
        internal_ops_key: "test_internal_vid".into(),
        tasks_dir: tmp.path().join("data/tasks"),
        data_dir: tmp.path().join("data"),
        local_storage_dir: tmp.path().join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), gem_bak_origin.clone(), oai_bak_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            video_rehost_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), gem_bak_origin.clone(), oai_bak_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    let cfg_arc = Arc::new(cfg);

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc,
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // =========================================================================
    // Case A: OpenAI `/v1/videos` Client -> Gemini `:predictLongRunning` Upstream (`gemini-video` rule)
    // =========================================================================
    let png_data_uri = format!("data:image/png;base64,{}", B64.encode(make_fake_png(64, 64)));
    let oai_sub: Value = http
        .post(format!("{}/gem-vid/v1/videos", gw_base))
        .header("Authorization", "Bearer sk-client-1")
        .json(&json!({
            "model": "veo-alias",
            "prompt": "cyberpunk rain street",
            "size": "1080x1920",
            "seconds": "6",
            "input_reference": png_data_uri
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let vid_a = oai_sub["id"].as_str().expect("vid_ id");
    assert!(vid_a.starts_with("vid_"));
    assert_eq!(oai_sub["object"], "video");
    assert_eq!(
        gem_submit_path.lock().as_str(),
        "/v1beta/models/gemini-omni-1.2-flash:predictLongRunning",
        "step model_map must rewrite fallback Gemini model path"
    );
    {
        let sent = gem_submit_body.lock();
        assert_eq!(sent["instances"][0]["prompt"], "cyberpunk rain street");
        assert!(sent["instances"][0]["image"]["inlineData"]["data"].as_str().unwrap().len() > 20);
        assert_eq!(sent["parameters"]["aspectRatio"], "9:16");
        assert_eq!(sent["parameters"]["resolution"], "1080p");
        assert_eq!(sent["parameters"]["durationSeconds"], 6);
    }

    let oai_poll: Value = http
        .get(format!("{}/gem-vid/v1/videos/{}", gw_base, vid_a))
        .header("Authorization", "Bearer sk-client-1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(oai_poll["status"], "completed");
    let rehosted_a = oai_poll["video_url"].as_str().unwrap();
    assert!(
        rehosted_a.starts_with(&format!("{}/f/", gw_base)),
        "Gemini fileUri must be solidified to gateway /f/ URL without leaking backup pool: {}",
        rehosted_a
    );
    assert!(!rehosted_a.contains(&gem_bak_origin));

    // Byte-range streaming via `/v1/videos/{id}/content`
    let range_resp = http
        .get(format!("{}/gem-vid/v1/videos/{}/content", gw_base, vid_a))
        .header("Authorization", "Bearer sk-client-1")
        .header("Range", "bytes=4-7")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"ftyp");

    // =========================================================================
    // Case B: Gemini `:predictLongRunning` Client (`?key=`) -> OpenAI `/v1/videos` Upstream (`video-standard`)
    // =========================================================================
    let gem_sub: Value = http
        .post(format!("{}/oai-vid/v1beta/models/sora-2:predictLongRunning?key=sk-gem-caller", gw_base))
        .json(&json!({
            "instances": [{ "prompt": "sunrise over snowy peaks" }],
            "parameters": { "aspectRatio": "16:9", "resolution": "720p", "durationSeconds": 5 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let op_name_b = gem_sub["name"].as_str().expect("operations/vid_...");
    assert!(op_name_b.starts_with("operations/vid_"));
    assert_eq!(gem_sub["done"], false);

    let gem_poll_b: Value = http
        .get(format!("{}/oai-vid/v1beta/{}?key=sk-gem-caller", gw_base, op_name_b))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gem_poll_b["done"], true);
    let sample_uri_b = gem_poll_b["response"]["generateVideoResponse"]["generatedSamples"][0]["video"]["uri"]
        .as_str()
        .expect("generatedSamples[0].video.uri");
    assert!(
        sample_uri_b.starts_with(&format!("{}/f/", gw_base)),
        "OpenAI /content stream must be solidified into anonymized /f/ URL for Gemini client: {}",
        sample_uri_b
    );
    assert!(!sample_uri_b.contains(&oai_bak_origin));

    // =========================================================================
    // Case C: Native Passthrough Sticky Pool Pinning (`POST /v1/videos` & `POST :predictLongRunning`)
    // =========================================================================
    let nat_oai_sub: Value = http
        .post(format!("{}/oai-vid/v1/videos", gw_base))
        .header("Authorization", "Bearer sk-nat")
        .json(&json!({ "model": "sora-2", "prompt": "native passthrough sticky test" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nat_oai_sub["id"], "video_oai_888");

    let nat_gem_sub: Value = http
        .post(format!("{}/gem-vid/v1beta/models/veo-alias:predictLongRunning", gw_base))
        .header("x-goog-api-key", "sk-nat-gem")
        .json(&json!({ "instances": [{ "prompt": "native gemini sticky test" }] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nat_gem_sub["name"], "models/gemini-omni-1.2-flash/operations/omni-1~omni-2");

    // Even if primary comes back online, polling existing task IDs MUST hit the pinned backup pools (0 primary poll hits!)
    *pri_fail.lock() = false;

    let nat_oai_poll: Value = http
        .get(format!("{}/oai-vid/v1/videos/video_oai_888", gw_base))
        .header("Authorization", "Bearer sk-nat")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nat_oai_poll["status"], "completed");

    let nat_gem_poll: Value = http
        .get(format!("{}/gem-vid/v1beta/operations/omni-1~omni-2", gw_base))
        .header("x-goog-api-key", "sk-nat-gem")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nat_gem_poll["done"], true);
    assert!(nat_gem_poll.get("billing_quota").is_none(), "internal billing_quota leak key must be stripped");
    let nat_gem_uri = nat_gem_poll["response"]["generateVideoResponse"]["generatedSamples"][0]["video"]["uri"]
        .as_str()
        .unwrap();
    assert!(nat_gem_uri.starts_with(&format!("{}/f/", gw_base)));

    assert_eq!(
        pri_poll_hits.load(Ordering::SeqCst),
        0,
        "zero polls may hit primary when tasks were created on failover backup pools"
    );
    assert!(gem_poll_hits.load(Ordering::SeqCst) >= 2);
    assert!(oai_poll_hits.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn e2e_unified_keyword_failover_and_fallback_safety_audit() {
    let pri_mode = Arc::new(Mutex::new("ok".to_string()));
    let bak_mode = Arc::new(Mutex::new("ok".to_string()));
    let bak_hits = Arc::new(AtomicUsize::new(0));

    let pm_cl = pri_mode.clone();
    let pri_addr = spawn_router(Router::new().fallback(any(move |_req: Request| {
        let pm = pm_cl.clone();
        async move {
            let mode = pm.lock().clone();
            match mode.as_str() {
                "busy_400_kw" => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": { "message": "upstream queue temporarily full, try again" } })),
                )
                    .into_response(),
                "service_busy_429" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": { "message": "Service is busy right now" } })),
                )
                    .into_response(),
                "rate_limit_429" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": { "message": "rate limit exceeded" } })),
                )
                    .into_response(),
                "unsafe_503" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "prompt or image unsafe" } })),
                )
                    .into_response(),
                "prompt_feedback_200" => (
                    StatusCode::OK,
                    Json(json!({
                        "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" }
                    })),
                )
                    .into_response(),
                "text_refusal_200" => (
                    StatusCode::OK,
                    Json(json!({
                        "candidates": [{
                            "finishReason": "STOP",
                            "content": {
                                "parts": [{
                                    "text": "I'm sorry, I cannot generate this image because it violates our content policy and safety guidelines."
                                }]
                            }
                        }]
                    })),
                )
                    .into_response(),
                _ => {
                    let b64 = B64.encode(make_fake_png(1024, 1024));
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
                            }
                        }]
                    }))
                    .into_response()
                }
            }
        }
    })))
    .await;

    let bm_cl = bak_mode.clone();
    let bh_cl = bak_hits.clone();
    let bak_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let bm = bm_cl.clone();
        let bh = bh_cl.clone();
        async move {
            let path = req.uri().path().to_string();
            if req.method() == axum::http::Method::GET && path == "/v1/models" {
                return Json(json!({ "object": "list", "data": [] })).into_response();
            }
            bh.fetch_add(1, Ordering::SeqCst);
            let mode = bm.lock().clone();
            if mode == "safety_451" {
                return (
                    StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                    Json(json!({ "error": { "message": "unsafe content blocked by backup pool" } })),
                )
                    .into_response();
            }
            let b64 = B64.encode(make_fake_png(1024, 1024));
            if path.contains("/images/") {
                return Json(json!({ "created": 1700000000, "data": [{ "b64_json": b64 }] })).into_response();
            }
            Json(json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64 } }]
                    }
                }]
            }))
            .into_response()
        }
    })))
    .await;

    let pri_origin = format!("http://{}", pri_addr);
    let bak_origin = format!("http://{}", bak_addr);

    let tmp = TempDir::new().unwrap();
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let reg = aigate::rules::load_rule_registry_multi(&[]);
    let mut routes = vec![
        serde_json::from_value::<RouteConfig>(json!({
            "id": "gem_kw_route",
            "label": "Gemini Keyword Failover",
            "prefix": "/gem-kw",
            "rule": "gemini-dual",
            "folder": "gkw",
            "enable_fallback": true,
            "upstreams": [
                { "id": "u_1", "priority": 1, "weight": 1, "origin": pri_origin, "self_pool_semantics": false, "enabled": true },
                {
                    "id": "u_2",
                    "priority": 2,
                    "weight": 1,
                    "origin": bak_origin,
                    "api_key": "bak-secret",
                    "retry_keywords": ["queue temporarily full"],
                    "abort_keywords": ["service is busy"],
                    "enabled": true
                }
            ]
        }))
        .unwrap(),
        serde_json::from_value::<RouteConfig>(json!({
            "id": "oai_kw_route",
            "label": "OpenAI Keyword Failover",
            "prefix": "/oai-kw",
            "rule": "openai-image",
            "folder": "okw",
            "enable_fallback": true,
            "upstreams": [
                { "id": "u_1", "priority": 1, "weight": 1, "origin": pri_origin, "enabled": true },
                {
                    "id": "u_2",
                    "priority": 2,
                    "weight": 1,
                    "origin": bak_origin,
                    "api_key": "bak-secret",
                    "retry_keywords": ["queue temporarily full"],
                    "abort_keywords": ["service is busy"],
                    "enabled": true
                }
            ]
        }))
        .unwrap(),
    ];
    aigate::config::apply_rule_defaults_to_routes(&mut routes, &reg);

    let cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_kw".into(),
        ops_token: "test_ops_kw".into(),
        internal_ops_key: "test_internal_kw".into(),
        tasks_dir: tmp.path().join("data/tasks"),
        data_dir: tmp.path().join("data"),
        local_storage_dir: tmp.path().join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), bak_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), bak_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    let cfg_arc = Arc::new(cfg);

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc,
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap();
    });

    // 1. Disguised safety blocks on primary (`503 prompt or image unsafe`, `200 promptFeedback`, `200 text-only refusal`)
    // MUST return 451 immediately across BOTH OpenAI Images and native Gemini `:generateContent` with ZERO hits to backup pool!
    for disguised_mode in ["unsafe_503", "prompt_feedback_200", "text_refusal_200"] {
        *pri_mode.lock() = disguised_mode.into();
        let resp_oai = http
            .post(format!("{}/gem-kw/v1/images/generations", gw_base))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gemini-3-pro-image", "prompt": "blocked test" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp_oai.status(),
            reqwest::StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
            "OpenAI->Gemini mode {} must return 451",
            disguised_mode
        );

        let resp_gem = http
            .post(format!("{}/gem-kw/v1beta/models/gemini-3-pro-image:generateContent?key=sk-user", gw_base))
            .json(&json!({
                "contents": [{ "role": "user", "parts": [{ "text": "blocked test" }] }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp_gem.status(),
            reqwest::StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
            "Native Gemini mode {} must return 451",
            disguised_mode
        );
    }
    assert_eq!(bak_hits.load(Ordering::SeqCst), 0, "disguised primary safety blocks must never touch backup pool");

    // 2. Per-step `abort_keywords = ["service is busy"]` on HTTP 429 skips backup failover on both Gemini & OpenAI routes!
    *pri_mode.lock() = "service_busy_429".into();
    let busy_gem = http
        .post(format!("{}/gem-kw/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gemini-3-pro-image", "prompt": "busy skip test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(busy_gem.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    let busy_oai = http
        .post(format!("{}/oai-kw/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "busy skip test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(busy_oai.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(bak_hits.load(Ordering::SeqCst), 0, "abort_keywords match must skip backup pool completely");

    // 3. Per-step `retry_keywords = ["queue temporarily full"]` overrides HTTP 400 and rescues via backup pool!
    *pri_mode.lock() = "busy_400_kw".into();
    *bak_mode.lock() = "ok".into();
    let rescued_gem = http
        .post(format!("{}/gem-kw/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gemini-3-pro-image", "prompt": "queue full rescue" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rescued_gem.status(), reqwest::StatusCode::OK);

    let rescued_oai = http
        .post(format!("{}/oai-kw/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "queue full rescue" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rescued_oai.status(), reqwest::StatusCode::OK);
    assert_eq!(bak_hits.load(Ordering::SeqCst), 2);

    // 4. Primary `rate_limit_429` -> Backup `safety_451` emits `fallback_safety` audit event without counting `fbFailed`!
    *pri_mode.lock() = "rate_limit_429".into();
    *bak_mode.lock() = "safety_451".into();
    let fb_safety_resp = http
        .post(format!("{}/gem-kw/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gemini-3-pro-image", "prompt": "primary 429 then backup 451" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fb_safety_resp.status(), reqwest::StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS);
    assert_eq!(bak_hits.load(Ordering::SeqCst), 3);

    let stats: Value = http
        .get(format!("{}/ops/stats?tail=6&site=all", gw_base))
        .header("X-Ops-Token", "test_ops_kw")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats["windows"]["m5"]["fbFailed"].as_u64().unwrap_or(99), 0, "backup 451 must not count as fbFailed");
    assert_eq!(stats["windows"]["m5"]["fbRescued"].as_u64().unwrap_or(0), 2);
    let events = stats["recentEvents"].as_array().expect("recentEvents array");
    let has_fb_safety = events.iter().any(|ev| {
        ev["kind"].as_str() == Some("fallback_safety")
            && ev["summary"].as_str().unwrap_or("").contains("主渠道")
            && ev["summary"].as_str().unwrap_or("").contains("451")
    });
    assert!(has_fb_safety, "expected fallback_safety event in recentEvents, got: {}", stats["recentEvents"]);
}

#[tokio::test]
async fn e2e_declarative_image_async_full_protocols_and_rehosting() {
    // External asset server simulating upstream's raw image CDN (e.g. third-party image bucket)
    let fake_quad = Bytes::from(make_fake_png(1024, 1024));
    let fake_grid = Bytes::from(make_fake_png(2048, 2048));
    let fq_cl = fake_quad.clone();
    let fg_cl = fake_grid.clone();
    let ext_cdn_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let fq = fq_cl.clone();
        let fg = fg_cl.clone();
        async move {
            let p = req.uri().path().to_string();
            if p.contains("grid") {
                return (StatusCode::OK, [(header::CONTENT_TYPE, "image/png")], fg).into_response();
            }
            (StatusCode::OK, [(header::CONTENT_TYPE, "image/png")], fq).into_response()
        }
    })))
    .await;
    let ext_cdn_origin = format!("http://{}", ext_cdn_addr);

    // Mock Async Midjourney Upstream (`POST /v1/midjourney/generations` + `GET /v1/midjourney/{id}`)
    let last_mj_submit = Arc::new(Mutex::new(Value::Null));
    let poll_counter = Arc::new(AtomicUsize::new(0));
    let sub_cl = last_mj_submit.clone();
    let pc_cl = poll_counter.clone();
    let cdn_for_mj = ext_cdn_origin.clone();
    let mj_addr = spawn_router(Router::new().fallback(any(move |req: Request| {
        let sub_ref = sub_cl.clone();
        let pc_ref = pc_cl.clone();
        let cdn_base = cdn_for_mj.clone();
        async move {
            let path = req.uri().path().to_string();
            if req.method() == axum::http::Method::POST && path == "/v1/midjourney/generations" {
                let body_bytes = to_bytes(req.into_body(), 4 * 1024 * 1024).await.unwrap_or_default();
                let parsed: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
                *sub_ref.lock() = parsed;
                pc_ref.store(0, Ordering::SeqCst);
                return Json(json!({
                    "code": 200,
                    "data": { "task_id": "mj_task_9001" }
                }))
                .into_response();
            }
            if req.method() == axum::http::Method::GET && path == "/v1/midjourney/mj_task_9001" {
                let n = pc_ref.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Json(json!({
                        "code": 200,
                        "data": {
                            "task_id": "mj_task_9001",
                            "status": "IN_PROGRESS",
                            "progress": "55%"
                        }
                    }))
                    .into_response();
                }
                return Json(json!({
                    "code": 200,
                    "data": {
                        "task_id": "mj_task_9001",
                        "status": "SUCCESS",
                        "progress": "100%",
                        "result": {
                            "grid_image_url": format!("{}/raw-secret-bucket/grid-all.png", cdn_base),
                            "images": [
                                { "url": format!("{}/raw-secret-bucket/quad-1.png", cdn_base) },
                                { "url": format!("{}/raw-secret-bucket/quad-2.png", cdn_base) },
                                { "url": format!("{}/raw-secret-bucket/quad-3.png", cdn_base) },
                                { "url": format!("{}/raw-secret-bucket/quad-4.png", cdn_base) }
                            ]
                        }
                    }
                }))
                .into_response();
            }
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
    })))
    .await;
    let mj_origin = format!("http://{}", mj_addr);

    let tmp = TempDir::new().unwrap();
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let reg = aigate::rules::load_rule_registry_multi(&[]);
    let mut routes = vec![serde_json::from_value::<RouteConfig>(json!({
        "id": "bootstrap",
        "label": "Bootstrap",
        "prefix": "/boot",
        "rule": "openai-image",
        "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": mj_origin, "enabled": true }],
        "folder": "boot"
    }))
    .unwrap()];
    aigate::config::apply_rule_defaults_to_routes(&mut routes, &reg);

    let cfg = AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_mj".into(),
        ops_token: "test_ops_mj".into(),
        internal_ops_key: "test_internal_mj".into(),
        tasks_dir: tmp.path().join("data/tasks"),
        data_dir: tmp.path().join("data"),
        local_storage_dir: tmp.path().join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: mj_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([mj_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            fallback_concurrency_limit: 24,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[mj_origin.clone(), ext_cdn_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    };
    std::fs::create_dir_all(&cfg.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::create_dir_all(&cfg.local_storage_dir).unwrap();
    let cfg_arc = Arc::new(cfg);

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc,
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap();
    });

    // Save custom declarative `[image_async]` rule via `/ops/rules` and bind `/async-art` route via `/ops/settings`
    let save_rule = http
        .post(format!("{}/ops/rules", gw_base))
        .header("X-Ops-Token", "test_ops_mj")
        .json(&json!({
            "action": "save",
            "rule": {
                "id": "custom-async-art",
                "name": "Custom Async Art Rule",
                "protocol": "openai",
                "compat": {
                    "bridge_chat_to_images": true,
                    "fanout_multi_n": false,
                    "upstream_input_media": "json_url",
                    "multi_image_field": "image_urls",
                    "size_mode": "aspect_ratio",
                    "delivery_mode": "r2_url",
                    "strip_fields": ["model", "n", "response_format", "output_format", "aspect_ratio", "aspectRatio", "user"],
                    "rename_fields": { "style": "preset_style" },
                    "inject_fields": { "version": "8.2", "speed": "relax" }
                },
                "image_async": {
                    "enabled": true,
                    "submit_endpoint": "/v1/midjourney/generations",
                    "poll_endpoint": "/v1/midjourney/{id}",
                    "poll_method": "GET",
                    "poll_interval_ms": 40,
                    "task_id_paths": ["data.task_id", "task_id"],
                    "status_paths": ["data.status", "status"],
                    "progress_paths": ["data.progress", "progress"],
                    "image_url_paths": ["data.result.images.*.url", "image_urls.*"],
                    "grid_url_paths": ["data.result.grid_image_url", "grid_image_url"],
                    "error_paths": ["data.error.message", "error.message"]
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_rule.status(), reqwest::StatusCode::OK);

    let save_ch = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_mj")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "mj_route",
                "label": "Async Art Route",
                "prefix": "/mj",
                "kind": "openai",
                "rule": "custom-async-art",
                "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "origin": mj_origin, "enabled": true }],
                "oss_origin": ext_cdn_origin,
                "folder": "mj"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_ch.status(), reqwest::StatusCode::OK);

    // 1. OpenAI `/mj/v1/images/generations`: declaratively normalizes size -> W:H, renames/injects fields, & rehosts all 4 images + grid_image_url
    let gen_res: Value = http
        .post(format!("{}/mj/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-mj-client")
        .json(&json!({
            "model": "async-art-pro",
            "prompt": "futuristic citadel",
            "size": "1792x1024",
            "style": "raw",
            "stylize": 250
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let submitted = last_mj_submit.lock().clone();
    assert!(submitted.get("model").is_none(), "submit body must strip OpenAI model field: {}", submitted);
    assert_eq!(submitted["version"], "8.2");
    assert_eq!(submitted["speed"], "relax");
    assert_eq!(submitted["size"], "16:9");
    assert_eq!(submitted["preset_style"], "raw");
    assert_eq!(submitted["stylize"], 250);

    let gen_items = gen_res["data"].as_array().expect("4 images in data");
    assert_eq!(gen_items.len(), 4);
    for it in gen_items {
        let u = it["url"].as_str().unwrap();
        assert!(u.starts_with(&format!("{}/f/", gw_base)), "image URL must be rehosted: {}", u);
        assert!(!u.contains("raw-secret-bucket") && !u.contains(&ext_cdn_origin));
    }
    let grid_u = gen_res["grid_image_url"].as_str().expect("rehosted grid_image_url");
    assert!(grid_u.starts_with(&format!("{}/f/", gw_base)), "grid URL must be rehosted: {}", grid_u);
    assert!(!grid_u.contains("raw-secret-bucket"));

    // 2. OpenAI `/mj/v1/chat/completions`: returns Markdown with 4 rehosted `/f/` URLs
    let chat_res: Value = http
        .post(format!("{}/mj/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-mj-client")
        .json(&json!({
            "model": "async-art-pro",
            "messages": [{ "role": "user", "content": "forest shrine" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let chat_md = chat_res["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(chat_md.matches(&format!("{}/f/", gw_base)).count(), 4);
    assert!(!chat_md.contains("raw-secret-bucket"));

    // 3. OpenAI `/mj/v1/responses`: returns response output with rehosted `/f/` URLs
    let resp_api: Value = http
        .post(format!("{}/mj/v1/responses", gw_base))
        .header("Authorization", "Bearer sk-mj-client")
        .json(&json!({
            "model": "async-art-pro",
            "input": "ocean lighthouse"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let resp_str = serde_json::to_string(&resp_api).unwrap();
    assert!(resp_str.contains(&format!("{}/f/", gw_base)));
    assert!(!resp_str.contains("raw-secret-bucket"));

    // 4. Google Gemini `/mj/v1beta/models/async-art-pro:generateContent` reverse bridge
    let gem_res: Value = http
        .post(format!("{}/mj/v1beta/models/async-art-pro:generateContent?key=sk-mj-client", gw_base))
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "emerald valley" }] }],
            "generationConfig": { "imageConfig": { "aspectRatio": "16:9" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let gem_parts = gem_res["candidates"][0]["content"]["parts"].as_array().expect("gemini parts");
    assert_eq!(gem_parts.len(), 4, "Gemini reverse bridge must deliver all 4 generated images");
    assert!(gem_parts[0]["inlineData"]["data"].as_str().unwrap().len() > 20);

    // 5. Async `/mj/v1/images/tasks` (unified async task contract):
    // 5a. Upfront validation rejects n=2 (when fanout_multi_n = false) and empty prompt with HTTP 400 BEFORE queueing
    let bad_n = http
        .post(format!("{}/mj/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-mj-client")
        .json(&json!({ "model": "async-art-pro", "prompt": "cat", "n": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_n.status(), reqwest::StatusCode::BAD_REQUEST);

    let bad_empty = http
        .post(format!("{}/mj/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-mj-client")
        .json(&json!({ "model": "async-art-pro", "prompt": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_empty.status(), reqwest::StatusCode::BAD_REQUEST);

    // 5b. Valid async submission preserves all 4 rehosted images + grid_image_url while billing image_count == 1
    let task_sub: Value = http
        .post(format!("{}/mj/v1/images/tasks", gw_base))
        .header("Authorization", "Bearer sk-mj-client")
        .json(&json!({
            "model": "async-art-pro",
            "prompt": "ancient library",
            "aspect_ratio": "3:2",
            "n": 1
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mj_task_id = task_sub["id"].as_str().expect("async task id").to_string();

    let mut final_mj_task = Value::Null;
    for _ in 0..40 {
        let p: Value = http
            .get(format!("{}/v1/images/tasks/{}", gw_base, mj_task_id))
            .header("Authorization", "Bearer sk-mj-client")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["status"] == "completed" || p["status"] == "failed" {
            final_mj_task = p;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(final_mj_task["status"], "completed", "final_mj_task={}", final_mj_task);
    assert_eq!(final_mj_task["data"].as_array().unwrap().len(), 4);
    assert_eq!(final_mj_task["delivered_n"], 4);
    assert_eq!(final_mj_task["image_count"], 1, "single MJ draw must bill as 1 call, not 4");
    let task_grid = final_mj_task["grid_image_url"].as_str().expect("task grid_image_url");
    assert!(task_grid.starts_with(&format!("{}/f/", gw_base)));
    assert!(!serde_json::to_string(&final_mj_task).unwrap().contains("raw-secret-bucket"));
}


fn test_gemini_primary_model_map() -> std::collections::HashMap<String, String> {
    assert!(aigate::config::default_gemini_primary_model_map().is_empty(), "open-source default map must be empty");
    std::collections::HashMap::from([
        ("image-alias2".into(), "gemini-3.1-flash-image-preview".into()),
        ("image-alias-2".into(), "gemini-3.1-flash-image-preview".into()),
        ("image-typo2".into(), "gemini-3.1-flash-image-preview".into()),
        ("image-typo-2".into(), "gemini-3.1-flash-image-preview".into()),
        ("gemini-3.1-flash-image".into(), "gemini-3.1-flash-image-preview".into()),
        ("image-alias-pro".into(), "gemini-3-pro-image-preview".into()),
        ("image-typo-pro".into(), "gemini-3-pro-image-preview".into()),
        ("gemini-3-pro-image".into(), "gemini-3-pro-image-preview".into()),
        ("image-alias-2.1".into(), "gemini-image-alias-2.1".into()),
        ("image-typo-2.1".into(), "gemini-image-alias-2.1".into()),
        ("image-alias-3".into(), "gemini-image-alias-3".into()),
        ("image-typo-3".into(), "gemini-image-alias-3".into()),
        ("image-alias3".into(), "gemini-image-alias-3".into()),
        ("image-typo3".into(), "gemini-image-alias-3".into()),
        ("image-alias".into(), "gemini-2.5-flash-image".into()),
        ("image-typo".into(), "gemini-2.5-flash-image".into()),
        ("image-alias-2-lite".into(), "gemini-3.1-flash-lite-image".into()),
        ("image-typo-2-lite".into(), "gemini-3.1-flash-lite-image".into()),
    ])
}
fn test_oai_primary_model_map() -> std::collections::HashMap<String, String> {
    assert!(aigate::config::default_oai_primary_model_map().is_empty());
    std::collections::HashMap::from([
        ("image-alias-2".into(), "image-alias2".into()),
        ("image-typo-2".into(), "image-alias2".into()),
        ("image-typo2".into(), "image-alias2".into()),
        ("gemini-3.1-flash-image".into(), "gemini-3.1-flash-image-preview".into()),
        ("gemini-3-pro-image".into(), "gemini-3-pro-image-preview".into()),
        ("image-typo-pro".into(), "image-alias-pro".into()),
        ("image-typo-2.1".into(), "image-alias-2.1".into()),
        ("gemini-image-alias-3".into(), "image-alias-3".into()),
        ("image-alias3".into(), "image-alias-3".into()),
        ("image-typo-3".into(), "image-alias-3".into()),
        ("image-typo3".into(), "image-alias-3".into()),
    ])
}
fn test_self_pool_model_map() -> std::collections::HashMap<String, String> {
    assert!(aigate::config::default_self_pool_model_map().is_empty());
    std::collections::HashMap::from([
        ("image-alias".into(), "gemini-2.5-flash-image".into()),
        ("image-typo".into(), "gemini-2.5-flash-image".into()),
        ("image-alias2".into(), "gemini-3.1-flash-image".into()),
        ("image-alias-2".into(), "gemini-3.1-flash-image".into()),
        ("image-typo2".into(), "gemini-3.1-flash-image".into()),
        ("image-typo-2".into(), "gemini-3.1-flash-image".into()),
        ("image-alias-pro".into(), "gemini-3-pro-image".into()),
        ("image-typo-pro".into(), "gemini-3-pro-image".into()),
        ("image-alias-2.1".into(), "gemini-image-alias-2.1".into()),
        ("image-typo-2.1".into(), "gemini-image-alias-2.1".into()),
        ("image-alias-3".into(), "gemini-image-alias-3".into()),
        ("image-typo-3".into(), "gemini-image-alias-3".into()),
        ("image-alias3".into(), "gemini-image-alias-3".into()),
        ("image-typo3".into(), "gemini-image-alias-3".into()),
        ("image-alias-2-lite".into(), "gemini-3.1-flash-lite-image".into()),
        ("image-typo-2-lite".into(), "gemini-3.1-flash-lite-image".into()),
        ("gemini-3-pro-image-preview".into(), "gemini-3-pro-image".into()),
        ("gemini-3.1-flash-image-preview".into(), "gemini-3.1-flash-image".into()),
        ("gemini-2.5-flash-image-preview".into(), "gemini-2.5-flash-image".into()),
    ])
}

#[tokio::test]
async fn e2e_sub2api_site_crud_polling_and_public_status() {
    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_sub2site_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let now_sec = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let ts_iso = chrono::DateTime::from_timestamp(now_sec - 15, 0)
        .unwrap()
        .to_rfc3339();
    let ts_usage = ts_iso.clone();
    let ts_err = ts_iso.clone();

    let sub2_app = Router::new()
        .route(
            "/api/v1/admin/groups/all",
            get(|headers: axum::http::HeaderMap| async move {
                if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("adm_sc_live_test_token") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "code": 401, "message": "unauthorized" })));
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "code": 0,
                        "message": "success",
                        "data": [
                            { "id": 10, "name": "claude-max", "platform": "anthropic", "status": "active" },
                            { "id": 20, "name": "gemini-image", "platform": "gemini", "status": "active" }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/api/v1/admin/ops/concurrency",
            get(|headers: axum::http::HeaderMap| async move {
                if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("adm_sc_live_test_token") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "code": 401, "message": "unauthorized" })));
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "code": 0,
                        "message": "success",
                        "data": {
                            "enabled": true,
                            "group": {
                                "10": { "group_id": 10, "group_name": "claude-max", "current_in_use": 4 },
                                "20": { "group_id": 20, "group_name": "gemini-image", "current_in_use": 3 }
                            }
                        }
                    })),
                )
            }),
        )
        .route(
            "/api/v1/admin/usage",
            get(move |headers: axum::http::HeaderMap| {
                let tu = ts_usage.clone();
                async move {
                    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("adm_sc_live_test_token") {
                        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": 401, "message": "unauthorized" })));
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "code": 0,
                            "message": "success",
                            "data": {
                                "items": [
                                    {
                                        "id": 501,
                                        "model": "claude-sonnet-4-5",
                                        "group_id": 10,
                                        "duration_ms": 2200,
                                        "created_at": tu
                                    },
                                    {
                                        "id": 502,
                                        "model": "gemini-3-pro-image-preview",
                                        "group_id": 20,
                                        "group": { "id": 20, "name": "gemini-image" },
                                        "image_count": 1,
                                        "media_type": "image",
                                        "duration_ms": 15000,
                                        "created_at": tu
                                    }
                                ],
                                "page": 1,
                                "page_size": 100,
                                "total": 2
                            }
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v1/admin/ops/errors",
            get(move |headers: axum::http::HeaderMap| {
                let te = ts_err.clone();
                async move {
                    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("adm_sc_live_test_token") {
                        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": 401, "message": "unauthorized" })));
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "code": 0,
                            "message": "success",
                            "data": {
                                "items": [
                                    {
                                        "id": 901,
                                        "created_at": te,
                                        "phase": "upstream",
                                        "error_owner": "provider",
                                        "status_code": 451,
                                        "group_id": 20,
                                        "group_name": "gemini-image",
                                        "requested_model": "gemini-3-pro-image-preview",
                                        "message": "prompt or image unsafe"
                                    },
                                    {
                                        "id": 902,
                                        "created_at": te,
                                        "phase": "auth",
                                        "error_owner": "client",
                                        "status_code": 402,
                                        "group_id": 10,
                                        "group_name": "claude-max",
                                        "requested_model": "claude-sonnet-4-5",
                                        "message": "Insufficient user balance"
                                    }
                                ],
                                "page": 1,
                                "page_size": 200,
                                "total": 2
                            }
                        })),
                    )
                }
            }),
        );

    let sub2_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sub2_origin = format!("http://127.0.0.1:{}", sub2_listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let _ = axum::serve(sub2_listener, sub2_app).await;
    });

    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = gw_listener.local_addr().unwrap().port();
    let gw_base = format!("http://127.0.0.1:{}", gw_port);

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_port,
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_sub2site".into(),
        ops_token: "test_ops_sub2site".into(),
        internal_ops_key: "test_internal_sub2site".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: String::new(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::new(),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            guest_mode_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Add Sub2API site via POST /ops/settings (same payload as SiteEditorModal.vue)
    let add_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_sub2site")
        .json(&json!({
            "section": "sources",
            "siteAction": "add",
            "siteProvider": "sub2api",
            "siteName": "Sub2API 核心站",
            "siteOrigin": sub2_origin,
            "siteAccessToken": "adm_sc_live_test_token"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_res["ok"], true);
    let site_id = add_res["monitorSites"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(add_res["monitorSites"][0]["provider"], "sub2api");

    // 2. Wait until immediate background poll completes
    let mut connected = false;
    for _ in 0..25 {
        let st: Value = http
            .get(format!("{}/ops/settings", gw_base))
            .header("X-Ops-Token", "test_ops_sub2site")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["monitorSites"][0]["connected"] == true {
            connected = true;
            let disc = st["monitorSites"][0]["discoveredSiteGroups"].as_array().unwrap();
            assert_eq!(disc.len(), 2);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
    assert!(connected, "Sub2API site must connect automatically after POST /ops/settings");

    // 3. Verify /ops/stats includes Sub2API groups, models, live concurrency, and 451 exclusion
    let stats: Value = http
        .get(format!("{}/ops/stats?site={}", gw_base, site_id))
        .header("X-Ops-Token", "test_ops_sub2site")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats["ok"], true);
    let routes_h24 = stats["windows"]["h24"]["routes"].as_object().unwrap();
    assert_eq!(routes_h24.len(), 2);

    let catalog = stats["routeCatalog"].as_array().unwrap();
    let img_key = catalog
        .iter()
        .find(|c| c["label"] == "gemini-image")
        .and_then(|c| c["id"].as_str())
        .expect("gemini-image in routeCatalog");
    let claude_key = catalog
        .iter()
        .find(|c| c["label"] == "claude-max")
        .and_then(|c| c["id"].as_str())
        .expect("claude-max in routeCatalog");

    let img_route = routes_h24.get(img_key).expect("gemini-image route present in /ops/stats");
    assert_eq!(img_route["ok2xx"], 1);
    assert_eq!(img_route["s451"], 1);
    assert_eq!(img_route["validSuccessPct"], 100.0);

    let claude_route = routes_h24.get(claude_key).expect("claude-max route present in /ops/stats");
    assert_eq!(claude_route["ok2xx"], 1);
    assert_eq!(claude_route["s400"], 1);
    assert_eq!(claude_route["validSuccessPct"], 100.0);
    assert_eq!(stats["concurrency"]["byRoute"][claude_key], 4);

    // 4. Verify isolated guest status endpoint (/ops/stats?guest=1) exposes zero secrets
    let pub_raw = http
        .get(format!("{}/ops/stats?guest=1", gw_base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !pub_raw.contains("adm_sc_live_test_token"),
        "public status must never leak Sub2API admin token"
    );
    let pub_json: Value = serde_json::from_str(&pub_raw).unwrap();
    assert_eq!(pub_json["monitorSites"][0]["provider"], "sub2api");
    assert_eq!(pub_json["monitorSites"][0]["connected"], true);

    // 5. Toggle group visibility (`toggle_group`) for Sub2API site and verify immediate rebuild
    let tog_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_sub2site")
        .json(&json!({
            "section": "sources",
            "siteAction": "toggle_group",
            "siteId": site_id,
            "groupName": "claude-max",
            "visible": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tog_res["ok"], true);
    let stats_after: Value = http
        .get(format!("{}/ops/stats?site={}", gw_base, site_id))
        .header("X-Ops-Token", "test_ops_sub2site")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let routes_after = stats_after["windows"]["h24"]["routes"].as_object().unwrap();
    assert_eq!(routes_after.len(), 1, "hidden Sub2API group must disappear immediately");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_banana_commercial_relay_semantics_and_tier1_400_cascades_to_tier2() {
    use axum::extract::Path as AxumPath;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_tier1_400_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let tiny_png_b64 = B64.encode(make_fake_png(1024, 1024));
    let t1_status = Arc::new(Mutex::new(StatusCode::BAD_REQUEST));
    let t1_hits = Arc::new(AtomicUsize::new(0));
    let t1_seen_path = Arc::new(Mutex::new(String::new()));
    let t2_hits = Arc::new(AtomicUsize::new(0));

    // Primary returns 429 rate limit
    let pri_app = Router::new().fallback(|| async {
        (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": { "message": "Service is busy. Please try again later." } })),
        )
    });
    let pri_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://{}", pri_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(pri_l, pri_app).await;
    });

    // Tier 1 commercial relay ("new-api"): records path and returns configurable 400 / 451
    let t1_st_c = t1_status.clone();
    let t1_h_c = t1_hits.clone();
    let t1_p_c = t1_seen_path.clone();
    let t1_app = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "gemini-3-pro-image-preview" }] })) }),
        )
        .route(
            "/v1beta/models/*rest",
            post(move |AxumPath(rest): AxumPath<String>| {
                let st_c = t1_st_c.clone();
                let h_c = t1_h_c.clone();
                let p_c = t1_p_c.clone();
                async move {
                    h_c.fetch_add(1, Ordering::Relaxed);
                    *p_c.lock() = rest;
                    let st = *st_c.lock();
                    (st, Json(json!({ "error": { "message": format!("tier1 error {}", st.as_u16()) } })))
                }
            }),
        );
    let t1_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let t1_origin = format!("http://{}", t1_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(t1_l, t1_app).await;
    });

    // Tier 2 local self-pool mock: rescues request with 200 image
    let t2_h_c = t2_hits.clone();
    let t2_png = tiny_png_b64.clone();
    let t2_app = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "gemini-3-pro-image" }] })) }),
        )
        .route(
            "/v1beta/models/*rest",
            post(move || {
                let h_c = t2_h_c.clone();
                let p = t2_png.clone();
                async move {
                    h_c.fetch_add(1, Ordering::Relaxed);
                    Json(json!({
                        "candidates": [{
                            "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": p } }] }
                        }]
                    }))
                }
            }),
        );
    let t2_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let t2_origin = format!("http://{}", t2_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(t2_l, t2_app).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let routes = vec![RouteConfig {
        id: "banana_chain_400".into(),
        label: "Banana Tier1 400 Cascade".into(),
        prefix: "/banana-cascade".into(),
        kind: RouteKind::GeminiDual,
        rule: "gemini-dual".into(),
        model_map: std::collections::BTreeMap::new(),
        oss_origin: String::new(),
        upstreams: vec![RouteUpstreamEntry {
            id: "u_1".into(),
            priority: 1,
            weight: 1,
            origin: pri_origin.clone(),
            max_inflight: 0,
            circuit_breaker_enabled: false,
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
        folder: "bn".into(),
        is_self_pool: false,
        dual_protocol: true,
        force_base64: false,
        force_url: false,
        allow_text_modality_url: true,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: true,
        enable_fallback: true,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: Some(2),
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "banana_chain_400".into(),
        family: "banana".into(),
        in_draw_group: true,
        internal_alias: false,
    }];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_cascade".into(),
        ops_token: "test_ops_cascade".into(),
        internal_ops_key: "test_internal_cascade".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: routes.clone(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), t1_origin.clone(), t2_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::from([("gemini-3-pro-image-preview".into(), "gemini-3-pro-image".into())]),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), t1_origin.clone(), t2_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Register Tier 1 commercial new-api relay pool and save 2-tier ordered chain
    let p1_res: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "test_ops_cascade")
        .json(&json!({
            "action": "add",
            "name": "Tier1 Commercial",
            "site": "shared",
            "provider": "new-api",
            "origin": t1_origin,
            "authKey": "sk-tier1-relay",
            "priority": 20,
            "allowedModels": ["*"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p1_id = p1_res["pools"][0]["id"].as_str().unwrap().to_string();

    let mut routes_save = routes.clone();
    routes_save[0].upstreams.extend([
        RouteUpstreamEntry {
            id: "u_2".into(),
            priority: 2,
            weight: 1,
            pool_id: p1_id,
            label: "Tier1 Commercial".into(),
            enabled: true,
            ..Default::default()
        },
        RouteUpstreamEntry {
            id: "u_3".into(),
            priority: 3,
            weight: 1,
            origin: t2_origin.clone(),
            api_key: "sk-tier2-self".into(),
            label: "Tier2 Self Pool".into(),
            enabled: true,
            ..Default::default()
        },
    ]);
    let save_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "test_ops_cascade")
        .json(&json!({ "section": "routes", "routes": routes_save }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(save_res["ok"], true);

    // 1. Primary 429 -> Tier1 commercial new-api relay returns 400 -> MUST cascade to Tier2 and succeed 200
    let r1 = http
        .post(format!("{}/banana-cascade/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&json!({ "contents": [{ "role": "user", "parts": [{ "text": "draw a cat" }] }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK, "Tier1 400 must cascade to Tier2 instead of returning primary 429");
    assert_eq!(t1_hits.load(Ordering::Relaxed), 1);
    assert_eq!(t2_hits.load(Ordering::Relaxed), 1);
    assert!(
        t1_seen_path.lock().starts_with("gemini-3-pro-image-preview:"),
        "Commercial new-api Tier1 must keep preview model name instead of self_pool_model_map rewrite; got {}",
        *t1_seen_path.lock()
    );

    // 2. Primary 429 -> Tier1 returns 451 safety block -> MUST stop immediately and NOT hit Tier2
    *t1_status.lock() = StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS;
    let r2 = http
        .post(format!("{}/banana-cascade/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&json!({ "contents": [{ "role": "user", "parts": [{ "text": "draw a cat" }] }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS);
    assert_eq!(t1_hits.load(Ordering::Relaxed), 2);
    assert_eq!(t2_hits.load(Ordering::Relaxed), 1, "451 safety block on Tier1 must stop cascade immediately");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_banana_strict_config_routing_and_model_version_restore() {
    let tmp_dir = std::env::temp_dir().join(format!("aigate_multilayer_lock_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let tiny_png_b64 = B64.encode(make_fake_png(1024, 1024));
    let pri_hits = Arc::new(AtomicUsize::new(0));
    let s1_hits = Arc::new(AtomicUsize::new(0));

    // Primary self-pool mock (:2048): serves /v1/models cleanly for background probe,
    // and always returns 503 on inference requests to test status-code failover
    let pri_h_c = pri_hits.clone();
    let pri_app = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "gemini-nano-banana-3" }] })) }))
        .fallback(move || {
            let h = pri_h_c.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "self pool temporary 503" } })),
                )
            }
        });
    let pri_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://{}", pri_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(pri_l, pri_app).await;
    });

    // Backup commercial relay mock (s1): returns mapped modelVersion "nano-banana-3" and 1 image
    let s1_h_c = s1_hits.clone();
    let s1_png = tiny_png_b64.clone();
    let s1_app = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "nano-banana-3" }] })) }))
        .route(
            "/v1beta/models/*rest",
            post(move || {
                let h = s1_h_c.clone();
                let p = s1_png.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    Json(json!({
                        "modelVersion": "nano-banana-3",
                        "candidates": [{
                            "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": p } }] }
                        }]
                    }))
                }
            }),
        );
    let s1_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s1_origin = format!("http://{}", s1_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(s1_l, s1_app).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let routes = vec![
        RouteConfig {
            id: "banana_as_dual_test".into(),
            label: "Banana Self Pool Dual".into(),
            prefix: "/banana-as-dual".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
            model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![
                RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: pri_origin.clone(),
                    self_pool_semantics: true,
                    enabled: true,
                    ..Default::default()
                },
                RouteUpstreamEntry {
                    id: "u_2".into(),
                    priority: 2,
                    weight: 1,
                    origin: s1_origin.clone(),
                    api_key: "sk-s1-relay".into(),
                    label: "Commercial Relay S1".into(),
                    self_pool_semantics: false,
                    model_map: HashMap::from([("gemini-nano-banana-3".into(), "nano-banana-3".into())]),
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
            folder: "bn".into(),
            is_self_pool: true,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(2),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "banana_as_dual_test".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
        RouteConfig {
            id: "banana_dual_comm_test".into(),
            label: "Banana Commercial Primary".into(),
            prefix: "/banana-dual".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
            model_map: std::collections::BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![
                RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: s1_origin.clone(),
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                },
                RouteUpstreamEntry {
                    id: "u_2".into(),
                    priority: 2,
                    weight: 1,
                    origin: pri_origin.clone(),
                    api_key: "sk-self-backup".into(),
                    label: "Local Self Pool".into(),
                    self_pool_semantics: true,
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
            folder: "bn".into(),
            is_self_pool: false,
            dual_protocol: true,
            force_base64: false,
            force_url: false,
            allow_text_modality_url: true,
            keep_external_url: false,
            inject_ratio_prompt: false,
            keep_ext_fields: true,
            enable_fallback: true,
            size_intercept_enabled: false,
            enable_reverse_fallback: false,
            fallback_retries: Some(2),
            timeout_sec: None,
            circuit_breaker_threshold: 5,
            circuit_breaker_cooldown_sec: 1800,
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "banana_dual_comm_test".into(),
            family: "banana".into(),
            in_draw_group: true,
            internal_alias: false,
        },
    ];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_ml".into(),
        ops_token: "test_ops_ml".into(),
        internal_ops_key: "test_internal_ml".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: s1_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), s1_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), s1_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Commercial-primary route (/banana-dual) NEVER implicitly hijacks requests based on body fields
    //    (background=AUTO, task=SVG_LAYERING, task=LAYER_DECOMPOSITION, task=UPSCALE, outputFormat=svg all stay on configured primary S1!)
    let pri_before = pri_hits.load(Ordering::Relaxed);
    for img_cfg in [
        json!({ "aspectRatio": "3:2", "background": "AUTO", "imageSize": "2K" }),
        json!({ "aspectRatio": "1:1", "imageSize": "2K", "task": "SVG_LAYERING" }),
        json!({ "aspectRatio": "1:1", "imageSize": "2K", "task": "LAYER_DECOMPOSITION" }),
        json!({ "imageSize": "2K", "task": "UPSCALE" }),
        json!({ "aspectRatio": "1:1", "outputFormat": "svg" }),
    ] {
        let r_comm = http
            .post(format!("{}/banana-dual/v1beta/models/gemini-nano-banana-3:generateContent", gw_base))
            .header("x-goog-api-key", "sk-caller")
            .json(&json!({
                "contents": [{ "role": "user", "parts": [{ "text": "test prompt" }] }],
                "generationConfig": {
                    "responseModalities": ["TEXT", "IMAGE"],
                    "imageConfig": img_cfg
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_comm.status(), StatusCode::OK);
    }
    assert_eq!(
        pri_hits.load(Ordering::Relaxed),
        pri_before,
        "body fields must never implicitly hijack traffic away from configured primary"
    );
    assert_eq!(s1_hits.load(Ordering::Relaxed), 5);

    // 2. Failover is strictly status-code driven (primary 503 -> configured backup S1 -> 200)
    //    AND modelVersion mapped by S1 ("nano-banana-3") is cleanly restored to caller's "gemini-nano-banana-3"
    let r_fb = http
        .post(format!("{}/banana-as-dual/v1beta/models/gemini-nano-banana-3:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "test fallback" }] }],
            "generationConfig": {
                "responseModalities": ["TEXT", "IMAGE"],
                "imageConfig": { "aspectRatio": "3:2", "background": "AUTO", "imageSize": "2K" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_fb.status(), StatusCode::OK);
    assert_eq!(s1_hits.load(Ordering::Relaxed), 6, "503 must failover to configured backup regardless of body params");
    let body: Value = r_fb.json().await.unwrap();
    assert_eq!(
        body["modelVersion"], "gemini-nano-banana-3",
        "modelVersion mapped by backup model_map must be restored to requested model_hint"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v019_channel_key_validation_fetch_models_primary_inheritance_and_route_timeout() {
    let seen_oai_model: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let seen_oai_auth: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let seen_gem_path: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let seen_gem_key: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));

    let m_oai = seen_oai_model.clone();
    let a_oai = seen_oai_auth.clone();
    let p_gem = seen_gem_path.clone();
    let k_gem = seen_gem_key.clone();
    let png_b64 = aigate::media::encode_base64(&make_fake_png(1024, 1024));
    let png_cl = png_b64.clone();

    let up_app = Router::new()
        .route(
            "/v1/models",
            get(|req: Request| async move {
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                if auth != "Bearer sk-clean-biz-key-01" {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "bad key" }))).into_response();
                }
                Json(json!({
                    "object": "list",
                    "data": [
                        { "id": "nano-banana-3" },
                        { "id": "gpt-5-mini" },
                        { "id": "models/gemini-3-pro-image-preview" }
                    ]
                }))
                .into_response()
            }),
        )
        .route(
            "/api/usage/token",
            get(|| async move {
                Json(json!({
                    "code": true,
                    "data": {
                        "total_available": 5_000_000i64,
                        "total_used": 1_000_000i64,
                        "total_granted": 6_000_000i64,
                        "unlimited_quota": false
                    }
                }))
            }),
        )
        .route(
            "/api/user/self",
            get(|| async move {
                Json(json!({
                    "success": true,
                    "data": {
                        "id": 7,
                        "username": "ops",
                        "quota": 25_000_000i64,
                        "used_quota": 5_000_000i64
                    }
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |req: Request| {
                let m_oai = m_oai.clone();
                let a_oai = a_oai.clone();
                async move {
                    let auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    *a_oai.lock() = auth;
                    let bytes = to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
                    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                    *m_oai.lock() = body["model"].as_str().unwrap_or("").to_string();
                    Json(json!({
                        "id": "chatcmpl-v019",
                        "object": "chat.completion",
                        "model": body["model"],
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "ok" },
                            "finish_reason": "stop"
                        }]
                    }))
                }
            }),
        )
        .fallback(move |req: Request| {
            let p_gem = p_gem.clone();
            let k_gem = k_gem.clone();
            let png = png_cl.clone();
            async move {
                *p_gem.lock() = req.uri().path().to_string();
                let gk = req
                    .headers()
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *k_gem.lock() = gk;
                Json(json!({
                    "modelVersion": "nano-banana-3",
                    "candidates": [{
                        "content": {
                            "parts": [{ "inlineData": { "mimeType": "image/png", "data": png } }]
                        },
                        "finishReason": "STOP"
                    }]
                }))
            }
        });

    let up_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_origin = format!("http://{}", up_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(up_l, up_app).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);
    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_v019_{}", uuid::Uuid::new_v4().simple()));

    let routes = vec![RouteConfig {
        id: "seed_oai".into(),
        label: "Seed".into(),
        prefix: "/seed".into(),
        kind: RouteKind::OpenAi,
        rule: "openai-standard".into(),
        model_map: BTreeMap::new(),
        oss_origin: String::new(),
        upstreams: vec![RouteUpstreamEntry {
            id: "u_1".into(),
            priority: 1,
            weight: 1,
            origin: up_origin.clone(),
            max_inflight: 0,
            circuit_breaker_enabled: false,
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
        force_url: false,
        allow_text_modality_url: false,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: false,
        enable_fallback: false,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: None,
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "seed_oai".into(),
        family: "openai".into(),
        in_draw_group: false,
        internal_alias: false,
    }];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_v019".into(),
        ops_token: "v019_ops_token".into(),
        internal_ops_key: "v019_internal_key".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: up_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 600_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([up_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            upstream_timeout_sec: 600,
            hop_timeout_sec: 310,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[up_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // 1. Strict ASCII key validator rejects non-ASCII / newline / space keys on /ops/pools add
    let bad_pool_resp = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "action": "add",
            "name": "Bad Key Channel",
            "provider": "new-api",
            "origin": up_origin,
            "authKey": "sk-clean-biz-key-01\n填入"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_pool_resp.status(), StatusCode::BAD_REQUEST);

    // 2. Add clean single-key New-API Upstream Channel with channel-level modelMap
    let add_pool_resp = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "action": "add",
            "name": "UnifiedRelay",
            "provider": "new-api",
            "origin": up_origin,
            "authKey": "sk-clean-biz-key-01",
            "modelMap": {
                "alias-chat": "gpt-5-mini",
                "alias-override": "gpt-5-mini",
                "gemini-nano-banana-3": "nano-banana-3"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_pool_resp.status(), StatusCode::OK);
    let add_body: Value = add_pool_resp.json().await.unwrap();
    let pool_id = add_body["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "UnifiedRelay")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. Safe single-key -> dual-key migration preserves existing business key in relay_key automatically!
    let mig_resp = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "action": "update",
            "id": pool_id,
            "authKey": "sys-access-token-777",
            "apiUserId": "7"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mig_resp.status(), StatusCode::OK);
    assert_eq!(
        ops.pool_auth_key_by_id(&pool_id).as_deref(),
        Some("sk-clean-biz-key-01"),
        "upgrading to system token must preserve existing business inference key"
    );

    // 4. `fetch_models` queries upstream /v1/models using the stored channel key by id
    let fm_resp = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "action": "fetch_models",
            "id": pool_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(fm_resp.status(), StatusCode::OK);
    let fm_body: Value = fm_resp.json().await.unwrap();
    let models_arr = fm_body["models"].as_array().unwrap();
    assert!(models_arr.iter().any(|v| v == "nano-banana-3"));
    assert!(models_arr.iter().any(|v| v == "gpt-5-mini"));
    assert!(models_arr.iter().any(|v| v == "gemini-3-pro-image-preview"));

    // 5. Turning off separate system token (`clearSystemToken: true`) restores single-key mode cleanly
    let clear_resp = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "action": "update",
            "id": pool_id,
            "clearSystemToken": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_resp.status(), StatusCode::OK);
    assert_eq!(
        ops.pool_auth_key_by_id(&pool_id).as_deref(),
        Some("sk-clean-biz-key-01"),
        "clearing system token must promote relay_key back to auth_key"
    );

    // 6. Save routes using `primary_pools` (empty `primary_origin`) + per-route `timeout_sec` (1200s)
    //    First verify invalid key in custom fallback step is rejected with 400
    let bad_route_resp = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "bad_step_key",
                "label": "Bad",
                "prefix": "/bad-step",
                "kind": "openai",
                "rule": "openai-standard",
                "upstreams": [
                    { "id": "u_1", "priority": 1, "weight": 1, "pool_id": pool_id, "enabled": true },
                    { "id": "u_2", "priority": 2, "weight": 1, "origin": up_origin, "api_key": "sk-bad key\n中文", "enabled": true }
                ]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_route_resp.status(), StatusCode::BAD_REQUEST);

    let save_routes_resp = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "v019_ops_token")
        .json(&json!({
            "section": "routes",
            "routes": [
                {
                    "id": "oai_via_pool",
                    "label": "OAI Via Channel",
                    "prefix": "/oai-ch",
                    "kind": "openai",
                    "rule": "openai-standard",
                    "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "pool_id": pool_id, "enabled": true }],
                    "timeout_sec": 1200,
                    "model_map": { "alias-override": "gpt-route-win" }
                },
                {
                    "id": "gem_via_pool",
                    "label": "Gem Via Channel",
                    "prefix": "/gem-ch",
                    "kind": "gemini_dual",
                    "rule": "gemini-dual",
                    "dual_protocol": true,
                    "upstreams": [{ "id": "u_1", "priority": 1, "weight": 1, "pool_id": pool_id, "enabled": true }]
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_routes_resp.status(), StatusCode::OK);
    let save_body: Value = save_routes_resp.json().await.unwrap();

    // 7. Verify zombie legacy fields are omitted from /ops/settings & /ops/stats controls payload,
    //    while legacy RuntimeControls JSON files on disk still deserialize cleanly
    let ctrl_obj = save_body["controls"].as_object().unwrap();
    for dead_k in [
        "fallbackGroups",
        "fallbackModels",
        "groupModels",
        "preferSelfPoolSites",
        "sizeDetectGroups",
        "sizeInterceptGroups",
        "sizeInterceptModels",
        "sizeInterceptEnabled",
    ] {
        assert!(!ctrl_obj.contains_key(dead_k), "zombie key `{}` must not be emitted", dead_k);
    }
    let legacy_disk: RuntimeControls = serde_json::from_str(
        r#"{"fallbackEnabled":true,"fallbackGroups":{"g1":true},"preferSelfPoolSites":{"api":true},"fallbackConcurrencyLimit":60,"sizeDetectEnabled":true,"sizeInterceptEnabled":false,"alertsEnabled":true,"alertsMutedUntilMs":0}"#,
    )
    .expect("legacy ops-monitor-config.json must still deserialize cleanly");
    assert!(legacy_disk.fallback_enabled);
    let reserialized = serde_json::to_value(&legacy_disk).unwrap();
    assert!(reserialized.get("fallbackGroups").is_none());
    assert!(reserialized.get("preferSelfPoolSites").is_none());

    // 8. Verify per-route timeout_sec helper behavior
    let active_routes = cfg_arc.active_routes();
    let oai_rc = active_routes.iter().find(|r| r.prefix == "/oai-ch").unwrap();
    let gem_rc = active_routes.iter().find(|r| r.prefix == "/gem-ch").unwrap();
    assert_eq!(cfg_arc.effective_route_upstream_timeout_ms(oai_rc), 1_200_000);
    assert_eq!(
        cfg_arc.effective_route_hop_timeout_ms(oai_rc),
        None,
        "route requesting 1200s > global 600s must not be prematurely cut at 310s global hop timeout"
    );
    assert_eq!(cfg_arc.effective_route_upstream_timeout_ms(gem_rc), 600_000);
    assert_eq!(cfg_arc.effective_route_hop_timeout_ms(gem_rc), Some(310_000));

    // 9. OpenAI route using `primary_pools` inherits key + channel modelMap, and route model_map overrides on top
    let r_oai1 = http
        .post(format!("{}/oai-ch/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({ "model": "alias-chat", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_oai1.status(), StatusCode::OK);
    assert_eq!(seen_oai_auth.lock().as_str(), "Bearer sk-clean-biz-key-01");
    assert_eq!(seen_oai_model.lock().as_str(), "gpt-5-mini");

    let r_oai2 = http
        .post(format!("{}/oai-ch/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({ "model": "alias-override", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_oai2.status(), StatusCode::OK);
    assert_eq!(seen_oai_model.lock().as_str(), "gpt-route-win");

    // 10. Gemini route using `primary_pools` inherits key + channel modelMap + commercial relay semantics
    let r_gem = http
        .post(format!("{}/gem-ch/v1beta/models/gemini-nano-banana-3:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
            "generationConfig": { "responseModalities": ["TEXT", "IMAGE"] }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_gem.status(), StatusCode::OK);
    assert_eq!(seen_gem_key.lock().as_str(), "sk-clean-biz-key-01");
    assert!(
        seen_gem_path.lock().contains("/models/nano-banana-3:generateContent"),
        "expected inherited channel model_map in path, got: {}",
        seen_gem_path.lock()
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_circuit_breaker_spillover_and_health_exclude_codes() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let pri_gem_hits = Arc::new(AtomicUsize::new(0));
    let fb_gem_hits = Arc::new(AtomicUsize::new(0));
    let pri_fail_hot = Arc::new(AtomicBool::new(true));
    let pri_oai_hits = Arc::new(AtomicUsize::new(0));
    let fb_oai_hits = Arc::new(AtomicUsize::new(0));

    let pgh = pri_gem_hits.clone();
    let pfh = pri_fail_hot.clone();
    let poh = pri_oai_hits.clone();
    let pri_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move || {
                let poh = poh.clone();
                async move {
                    poh.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "chatcmpl-pri",
                            "object": "chat.completion",
                            "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from-primary" }, "finish_reason": "stop" }]
                        })),
                    )
                }
            }),
        )
        .fallback(move |req: Request| {
            let pgh = pgh.clone();
            let pfh = pfh.clone();
            async move {
                let path = req.uri().path().to_string();
                if !path.contains(":generateContent") {
                    return (StatusCode::OK, Json(json!({ "data": [] })));
                }
                pgh.fetch_add(1, Ordering::SeqCst);
                if path.contains("model-400") {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": { "code": 400, "message": "bad param" } })),
                    );
                }
                if path.contains("model-hot") && pfh.load(Ordering::SeqCst) {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({ "error": { "code": 429, "message": "rate limit" } })),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "candidates": [{ "content": { "parts": [{ "text": "from-primary" }] } }]
                    })),
                )
            }
        });
    let pri_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pri_origin = format!("http://{}", pri_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(pri_l, pri_app).await;
    });

    let fgh = fb_gem_hits.clone();
    let foh = fb_oai_hits.clone();
    let fb_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move || {
                let foh = foh.clone();
                async move {
                    foh.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "chatcmpl-fb",
                            "object": "chat.completion",
                            "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from-backup" }, "finish_reason": "stop" }]
                        })),
                    )
                }
            }),
        )
        .fallback(move |req: Request| {
            let fgh = fgh.clone();
            async move {
                let path = req.uri().path().to_string();
                if !path.contains(":generateContent") {
                    return (StatusCode::OK, Json(json!({ "data": [] })));
                }
                fgh.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    Json(json!({
                        "candidates": [{ "content": { "parts": [{ "text": "from-backup" }] } }]
                    })),
                )
            }
        });
    let fb_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fb_origin = format!("http://{}", fb_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(fb_l, fb_app).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);
    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_cb_{}", uuid::Uuid::new_v4().simple()));

    let fb_entry = RouteUpstreamEntry {
        id: "u_2".into(),
        priority: 2,
        weight: 1,
        origin: fb_origin.clone(),
        api_key: "sk-fb-test".into(),
        has_api_key: true,
        label: "Backup".into(),
        self_pool_semantics: false,
        enabled: true,
        ..Default::default()
    };

    let routes = vec![
        RouteConfig {
            id: "cb_gem".into(),
            label: "CB Gemini".into(),
            prefix: "/cb-gem".into(),
            kind: RouteKind::GeminiDual,
            rule: "gemini-dual".into(),
            model_map: BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![
                RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: pri_origin.clone(),
                    max_inflight: 0,
                    circuit_breaker_enabled: true,
                    self_pool_semantics: true,
                    enabled: true,
                    ..Default::default()
                },
                fb_entry.clone(),
            ],
            fallback_group: "香蕉分组".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "cb".into(),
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
            circuit_breaker_threshold: 2,
            circuit_breaker_cooldown_sec: 300,
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "banana_as".into(),
            family: "banana".into(),
            in_draw_group: false,
            internal_alias: false,
        },
        RouteConfig {
            id: "cb_oai".into(),
            label: "CB OpenAI".into(),
            prefix: "/cb-oai".into(),
            kind: RouteKind::OpenAi,
            rule: "openai-standard".into(),
            model_map: BTreeMap::new(),
            oss_origin: String::new(),
            upstreams: vec![
                RouteUpstreamEntry {
                    id: "u_1".into(),
                    priority: 1,
                    weight: 1,
                    origin: pri_origin.clone(),
                    max_inflight: 1,
                    circuit_breaker_enabled: true,
                    self_pool_semantics: false,
                    enabled: true,
                    ..Default::default()
                },
                fb_entry,
            ],
            fallback_group: "oai".into(),
            oai_fallback_group: String::new(),
            direct_fallback_models: Vec::new(),
            direct_fallback_sites: Vec::new(),
            asset_proxy_prefix: String::new(),
            async_model_prefixes: Vec::new(),
            folder: "oai".into(),
            is_self_pool: false,
            dual_protocol: false,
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
            circuit_breaker_threshold: 2,
            circuit_breaker_cooldown_sec: 300,
            circuit_breaker_status: Vec::new(),
            model_resilience: Vec::new(),
            metric_route_id: "oai_self".into(),
            family: "gpt_image".into(),
            in_draw_group: false,
            internal_alias: false,
        },
    ];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_bridge_cb".into(),
        ops_token: "cb_ops_tok".into(),
        internal_ops_key: "cb_int_key".into(),
        tasks_dir: tmp_dir.join("data/tasks"),
        data_dir: tmp_dir.join("data"),
        local_storage_dir: tmp_dir.join("data/storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: pri_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([pri_origin.clone(), fb_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            upstream_timeout_sec: 15,
            hop_timeout_sec: 0,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[pri_origin.clone(), fb_origin.clone()], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::builder().no_proxy().build().unwrap();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    let gem_body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
        "generationConfig": { "responseModalities": ["TEXT"] }
    });

    // 1. Two 429s on model-hot -> both rescued by backup & trip circuit breaker Open
    for _ in 0..2 {
        let r = http
            .post(format!("{}/cb-gem/v1beta/models/model-hot:generateContent", gw_base))
            .header("x-goog-api-key", "sk-caller")
            .json(&gem_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let txt = r.text().await.unwrap();
        assert!(txt.contains("from-backup"), "expected backup rescue, got {}", txt);
    }
    assert_eq!(pri_gem_hits.load(Ordering::SeqCst), 2);
    assert_eq!(fb_gem_hits.load(Ordering::SeqCst), 2);

    // 2. 3rd request for model-hot -> circuit is OPEN -> skips primary completely (0 new primary hits!)
    let r3 = http
        .post(format!("{}/cb-gem/v1beta/models/model-hot:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&gem_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert!(r3.text().await.unwrap().contains("from-backup"));
    assert_eq!(pri_gem_hits.load(Ordering::SeqCst), 2, "open breaker must skip primary");
    assert_eq!(fb_gem_hits.load(Ordering::SeqCst), 3);

    // 3. Another model (`model-ok`) is NOT affected by `model-hot`'s breaker and hits primary directly
    let r_ok = http
        .post(format!("{}/cb-gem/v1beta/models/model-ok:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&gem_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::OK);
    assert!(r_ok.text().await.unwrap().contains("from-primary"));
    assert_eq!(pri_gem_hits.load(Ordering::SeqCst), 3);

    // 4. Client 400 errors NEVER trip the circuit breaker (even 3 consecutive 400s)
    for _ in 0..3 {
        let r400 = http
            .post(format!("{}/cb-gem/v1beta/models/model-400:generateContent", gw_base))
            .header("x-goog-api-key", "sk-caller")
            .json(&gem_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r400.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(pri_gem_hits.load(Ordering::SeqCst), 6, "400 must never trip circuit breaker");

    // 5. Inspect /ops/stats -> verify circuitBreakers & manual reset API
    let stats1: Value = http
        .get(format!("{}/ops/stats", gw_base))
        .header("X-Ops-Token", "cb_ops_tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let open_cbs = stats1["circuitBreakers"].as_array().unwrap();
    assert_eq!(open_cbs.len(), 1);
    assert_eq!(open_cbs[0]["prefix"], "/cb-gem");
    assert_eq!(open_cbs[0]["model"], "model-hot");
    assert_eq!(open_cbs[0]["skippedCount"], 1);
    let recent_events = stats1["recentEvents"].as_array().unwrap();
    assert!(
        recent_events.iter().any(|ev| ev["kind"] == "circuit_open"),
        "Tripping breaker must record a dedicated circuit_open audit event, got {:?}",
        recent_events
    );

    // Primary recovers + admin resets breaker manually -> next call hits primary again!
    pri_fail_hot.store(false, Ordering::SeqCst);
    let reset_resp: Value = http
        .post(format!("{}/ops/circuit-breaker/reset", gw_base))
        .header("X-Ops-Token", "cb_ops_tok")
        .json(&json!({ "prefix": "/cb-gem", "model": "model-hot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset_resp["ok"], true);
    assert_eq!(reset_resp["cleared"], 1);
    let r_rec = http
        .post(format!("{}/cb-gem/v1beta/models/model-hot:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&gem_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r_rec.status(), StatusCode::OK);
    assert!(r_rec.text().await.unwrap().contains("from-primary"));
    assert_eq!(pri_gem_hits.load(Ordering::SeqCst), 7);

    // 6. Primary concurrency spillover (`primary_max_inflight = 1`) on /cb-oai:
    //    2 simultaneous requests -> 1 hits primary, 1 overflows immediately to backup without tripping breaker!
    let oai_body = json!({ "model": "gpt-test", "messages": [{ "role": "user", "content": "hi" }] });
    let f1 = http
        .post(format!("{}/cb-oai/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&oai_body)
        .send();
    let f2 = http
        .post(format!("{}/cb-oai/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&oai_body)
        .send();
    let (res1, res2) = tokio::join!(f1, f2);
    let b1 = res1.unwrap().text().await.unwrap();
    let b2 = res2.unwrap().text().await.unwrap();
    assert_eq!(pri_oai_hits.load(Ordering::SeqCst), 1, "exactly 1 request should enter primary");
    assert_eq!(fb_oai_hits.load(Ordering::SeqCst), 1, "overflow request should spill directly to backup");
    assert!(
        (b1.contains("from-primary") && b2.contains("from-backup"))
            || (b2.contains("from-primary") && b1.contains("from-backup"))
    );

    // 7. Unified `healthExcludeCodes` dynamically recalculates validTotal / validSuccessPct across /ops/stats!
    let stats_default: Value = http
        .get(format!("{}/ops/stats", gw_base))
        .header("X-Ops-Token", "cb_ops_tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats_default["controls"]["healthExcludeCodes"], json!(["400", "451"]));
    let gen_def = &stats_default["windows"]["h24"]["gen"];
    assert_eq!(gen_def["s400"], 3);
    assert_eq!(gen_def["errCount"], 0);
    assert_eq!(gen_def["validSuccessPct"], 100.0);

    // Clear exclusions (`[]`) -> 400s now count as failures immediately on the SAME historical buckets!
    let cfg_strict: Value = http
        .post(format!("{}/ops/config", gw_base))
        .header("X-Ops-Token", "cb_ops_tok")
        .json(&json!({ "healthExcludeCodes": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_strict["controls"]["healthExcludeCodes"], json!([]));
    let stats_strict: Value = http
        .get(format!("{}/ops/stats", gw_base))
        .header("X-Ops-Token", "cb_ops_tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let gen_strict = &stats_strict["windows"]["h24"]["gen"];
    assert_eq!(gen_strict["s400"], 3);
    assert_eq!(gen_strict["errCount"], 3);
    assert!(gen_strict["validSuccessPct"].as_f64().unwrap() < 100.0);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_gemini_dual_rule_r2_url_forces_url_even_for_image_modality() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "aigate_r2_url_rule_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let data_dir = tmp_dir.join("data");
    let rules_dir = data_dir.join("rules");
    std::fs::create_dir_all(&rules_dir).unwrap();
    std::fs::create_dir_all(data_dir.join("tasks")).unwrap();
    std::fs::create_dir_all(data_dir.join("storage")).unwrap();

    // Custom rule cloned from gemini-dual with delivery_mode = "r2_url"
    std::fs::write(
        rules_dir.join("gemini-dual-url.toml"),
        r#"
id = "gemini-dual-url"
name = "Gemini Dual Forced R2 URL"
protocol = "gemini_dual"

[compat]
upstream_input_media = "inline_base64"
size_mode = "gemini_nested"
fanout_multi_n = true
bridge_chat_to_images = true
delivery_mode = "r2_url"
"#,
    )
    .unwrap();

    // Mock upstream returning inlineData base64 PNG
    let png_b64 = B64.encode(make_fake_png(1024, 1024));
    let png_b64_up = png_b64.clone();
    let up_app = Router::new().fallback(move || {
        let img = png_b64_up.clone();
        async move {
            (
                StatusCode::OK,
                Json(json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{
                                "inlineData": { "mimeType": "image/png", "data": img }
                            }]
                        },
                        "finishReason": "STOP"
                    }]
                })),
            )
        }
    });
    let up_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(up_l, up_app).await;
    });

    let gw_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);
    let up_origin = format!("http://{}", up_addr);

    let routes = vec![RouteConfig {
        id: "gem_url".into(),
        label: "Gemini Forced URL".into(),
        prefix: "/gem-url".into(),
        kind: RouteKind::GeminiDual,
        rule: "gemini-dual-url".into(),
        oss_origin: String::new(),
        upstreams: vec![RouteUpstreamEntry {
            id: "u_1".into(),
            priority: 1,
            weight: 1,
            origin: up_origin.clone(),
            max_inflight: 0,
            circuit_breaker_enabled: false,
            self_pool_semantics: true,
            enabled: true,
            ..Default::default()
        }],
        model_map: std::collections::BTreeMap::new(),
        fallback_group: String::new(),
        oai_fallback_group: String::new(),
        direct_fallback_models: Vec::new(),
        direct_fallback_sites: Vec::new(),
        asset_proxy_prefix: String::new(),
        async_model_prefixes: Vec::new(),
        folder: "ent".into(),
        is_self_pool: true,
        dual_protocol: true,
        force_base64: false,
        force_url: false,
        allow_text_modality_url: true,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: false,
        enable_fallback: false,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: None,
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "gem_url".into(),
        family: "banana".into(),
        in_draw_group: false,
        internal_alias: false,
    }];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_r2_url".into(),
        ops_token: "r2_url_tok".into(),
        internal_ops_key: "r2_url_int".into(),
        tasks_dir: data_dir.join("tasks"),
        data_dir: data_dir.clone(),
        local_storage_dir: data_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: up_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([up_origin]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls::default()),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    let http = Client::builder().no_proxy().build().unwrap();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Client sends standard Gemini IMAGE modality (NO TEXT modality, NO delivery: "URI")
    let resp: Value = http
        .post(format!("{}/gem-url/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
        .header("x-goog-api-key", "sk-caller")
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "a red apple" }] }],
            "generationConfig": { "responseModalities": ["IMAGE"] }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let parts = resp["candidates"][0]["content"]["parts"].as_array().unwrap();
    assert!(
        !parts.iter().any(|p| p.get("inlineData").is_some() || p.get("inline_data").is_some()),
        "r2_url rule must NEVER emit inlineData even when client sent IMAGE modality: {:?}",
        parts
    );
    let file_uri = parts
        .iter()
        .find_map(|p| p.get("file_data").and_then(|fd| fd.get("file_uri")).and_then(|v| v.as_str()))
        .expect("r2_url rule must emit hosted file_data.file_uri");
    assert!(file_uri.contains("/f/ent/"), "expected hosted URL in /f/ent/, got {}", file_uri);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_relay_only_self_pool_forwards_extended_svg_and_upscale_on_openai_bridge() {
    let last_up_body = Arc::new(Mutex::new(Value::Null));
    let last_up_c = last_up_body.clone();
    let svg_b64 = B64.encode(b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\"><circle cx=\"32\" cy=\"32\" r=\"24\"/></svg>");
    let png_b64 = B64.encode(make_fake_png(2048, 2048));
    let svg_c = svg_b64.clone();
    let png_c = png_b64.clone();

    let up_app = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "gemini-nano-banana-3" }] })) }),
        )
        .fallback(move |req: Request| {
            let last_up = last_up_c.clone();
            let svg = svg_c.clone();
            let png = png_c.clone();
            async move {
                let bytes = to_bytes(req.into_body(), 2 * 1024 * 1024).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
                *last_up.lock() = body.clone();
                let task = body
                    .pointer("/generationConfig/imageConfig/task")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if task.eq_ignore_ascii_case("SVG_LAYERING") {
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "parts": [
                                    { "inlineData": { "mimeType": "image/svg+xml", "data": svg } },
                                    { "inlineData": { "mimeType": "image/png", "data": png } }
                                ]
                            },
                            "finishReason": "STOP"
                        }]
                    }))
                } else {
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "parts": [{ "inlineData": { "mimeType": "image/png", "data": png } }]
                            },
                            "finishReason": "STOP"
                        }]
                    }))
                }
            }
        });

    let up_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_origin = format!("http://{}", up_l.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(up_l, up_app).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);
    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_relay_ext_{}", uuid::Uuid::new_v4().simple()));
    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let routes = vec![RouteConfig {
        id: "banana_as_api".into(),
        label: "Banana Self Pool".into(),
        prefix: "/banana-as-api".into(),
        kind: RouteKind::GeminiDual,
        rule: "gemini-dual".into(),
        model_map: BTreeMap::new(),
        oss_origin: String::new(),
        upstreams: vec![RouteUpstreamEntry {
            id: "u_1".into(),
            priority: 1,
            weight: 1,
            origin: up_origin.clone(),
            max_inflight: 0,
            circuit_breaker_enabled: false,
            self_pool_semantics: true,
            enabled: true,
            ..Default::default()
        }],
        fallback_group: String::new(),
        oai_fallback_group: String::new(),
        direct_fallback_models: Vec::new(),
        direct_fallback_sites: Vec::new(),
        asset_proxy_prefix: String::new(),
        async_model_prefixes: Vec::new(),
        folder: "self".into(),
        is_self_pool: true,
        dual_protocol: true,
        force_base64: false,
        force_url: false,
        allow_text_modality_url: true,
        keep_external_url: false,
        inject_ratio_prompt: false,
        keep_ext_fields: false,
        enable_fallback: false,
        size_intercept_enabled: false,
        enable_reverse_fallback: false,
        fallback_retries: None,
        timeout_sec: None,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 300,
        circuit_breaker_status: Vec::new(),
        model_resilience: Vec::new(),
        metric_route_id: "banana_as_api".into(),
        family: "banana".into(),
        in_draw_group: false,
        internal_alias: false,
    }];

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_relay_ext".into(),
        ops_token: "relay_ext_tok".into(),
        internal_ops_key: "relay_ext_int".into(),
        tasks_dir: data_dir.join("tasks"),
        data_dir: data_dir.clone(),
        local_storage_dir: data_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: up_origin.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes,
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([up_origin.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls::default()),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    let http = Client::builder().no_proxy().build().unwrap();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops.clone());
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Register the self-hosted upstream as a `relay-only` pool (just like AS2API :2048 in production)
    let add_res: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "relay_ext_tok")
        .json(&json!({
            "action": "add",
            "name": "Local AS2API Pool",
            "site": "shared",
            "provider": "relay-only",
            "origin": up_origin,
            "authKey": "sk-self-pool"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_res["ok"], true);
    assert!(
        !ops.is_commercial_relay_origin(&up_origin),
        "relay-only local self-pool must NOT be classified as a commercial new-api/sub2api relay"
    );

    // 1. OpenAI `/v1/images/generations` with `output_format: "svg"` must forward `task: "SVG_LAYERING"` and store `.svg`
    let svg_res: Value = http
        .post(format!("{}/banana-as-api/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({
            "model": "gemini-nano-banana-3",
            "prompt": "minimalist vector cat logo",
            "output_format": "svg",
            "task": "svg_layering"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        last_up_body.lock()["generationConfig"]["imageConfig"]["task"],
        "SVG_LAYERING",
        "relay-only self-pool must forward imageConfig.task = SVG_LAYERING on OpenAI bridge"
    );
    let svg_url = svg_res["data"][0]["url"].as_str().expect("expected hosted SVG URL");
    assert!(svg_url.ends_with(".svg"), "expected .svg output URL, got {}", svg_url);

    // 2. OpenAI `/v1/images/edits` with `task: "upscale"` must forward `task: "UPSCALE"` and strip aspectRatio/text
    let ref_png = format!("data:image/png;base64,{}", B64.encode(make_fake_png(512, 512)));
    let up_res: Value = http
        .post(format!("{}/banana-as-api/v1/images/edits", gw_base))
        .header("Authorization", "Bearer sk-caller")
        .json(&json!({
            "model": "gemini-nano-banana-3",
            "task": "upscale",
            "image_size": "2K",
            "image": ref_png
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(up_res["data"][0]["url"].as_str().is_some());
    let up_sent = last_up_body.lock().clone();
    assert_eq!(up_sent["generationConfig"]["imageConfig"]["task"], "UPSCALE");
    assert_eq!(up_sent["generationConfig"]["imageConfig"]["imageSize"], "2K");
    assert!(up_sent["generationConfig"]["imageConfig"].get("aspectRatio").is_none());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_route_level_weighted_and_round_robin_load_balancing() {
    let hits_a = Arc::new(AtomicUsize::new(0));
    let hits_b = Arc::new(AtomicUsize::new(0));
    let ha = hits_a.clone();
    let hb = hits_b.clone();
    let png_b64 = B64.encode(make_fake_png(1024, 1024));
    let png_a = png_b64.clone();
    let png_b = png_b64.clone();

    let app_a = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "gemini-3-pro-image-preview" }] })) }))
        .fallback(move || {
            let h = ha.clone();
            let p = png_a.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                Json(json!({
                    "candidates": [{ "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": p } }] }, "finishReason": "STOP" }]
                }))
            }
        });
    let app_b = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "gemini-3-pro-image-preview" }] })) }))
        .fallback(move || {
            let h = hb.clone();
            let p = png_b.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                Json(json!({
                    "candidates": [{ "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": p } }] }, "finishReason": "STOP" }]
                }))
            }
        });

    let la = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_a = format!("http://{}", la.local_addr().unwrap());
    tokio::spawn(async move { let _ = axum::serve(la, app_a).await; });

    let lb = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_b = format!("http://{}", lb.local_addr().unwrap());
    tokio::spawn(async move { let _ = axum::serve(lb, app_b).await; });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);
    let tmp_dir = std::env::temp_dir().join(format!("aigate_e2e_lb_{}", uuid::Uuid::new_v4().simple()));
    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_lb".into(),
        ops_token: "lb_ops_tok".into(),
        internal_ops_key: "lb_int_tok".into(),
        tasks_dir: data_dir.join("tasks"),
        data_dir: data_dir.clone(),
        local_storage_dir: data_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: orig_a.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([orig_a.clone(), orig_b.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls::default()),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    let http = Client::builder().no_proxy().build().unwrap();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move { let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await; });

    // Pool A has LOWER legacy priority (200) than Pool B (10) so we prove route-level LB overrides global pool priority!
    let add_a: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "lb_ops_tok")
        .json(&json!({ "action": "add", "name": "Pool A", "site": "shared", "provider": "relay-only", "origin": orig_a, "authKey": "sk-a", "priority": 200 }))
        .send().await.unwrap().json().await.unwrap();
    let pid_a = add_a["pools"].as_array().unwrap().iter().find(|p| p["name"] == "Pool A").unwrap()["id"].as_str().unwrap().to_string();

    let add_b: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "lb_ops_tok")
        .json(&json!({ "action": "add", "name": "Pool B", "site": "shared", "provider": "relay-only", "origin": orig_b, "authKey": "sk-b", "priority": 10 }))
        .send().await.unwrap().json().await.unwrap();
    let pid_b = add_b["pools"].as_array().unwrap().iter().find(|p| p["name"] == "Pool B").unwrap()["id"].as_str().unwrap().to_string();

    // 1. Save a route with same-priority 3:1 weighted upstreams (Pool A = 3, Pool B = 1)
    let save_w: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "lb_ops_tok")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "lb_weighted",
                "label": "Weighted LB",
                "prefix": "/lb-w",
                "kind": "gemini_dual",
                "rule": "gemini-dual",
                "dual_protocol": true,
                "upstreams": [
                    { "id": "u_a", "priority": 1, "weight": 3, "pool_id": pid_a, "enabled": true },
                    { "id": "u_b", "priority": 1, "weight": 1, "pool_id": pid_b, "enabled": true }
                ]
            }]
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(save_w["ok"], true);
    let saved_rt = &save_w["routes"][0];
    assert_eq!(saved_rt["upstreams"][0]["weight"], 3);
    assert_eq!(saved_rt["upstreams"][1]["weight"], 1);

    for _ in 0..8 {
        let r = http
            .post(format!("{}/lb-w/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
            .header("x-goog-api-key", "sk-caller")
            .json(&json!({ "contents": [{ "role": "user", "parts": [{ "text": "cat" }] }] }))
            .send().await.unwrap();
        assert_eq!(r.status(), 200);
    }
    assert_eq!(hits_a.load(Ordering::Relaxed), 6, "3:1 weighted LB over 8 requests must send 6 to Pool A");
    assert_eq!(hits_b.load(Ordering::Relaxed), 2, "3:1 weighted LB over 8 requests must send 2 to Pool B");

    // 2. Switch same route to equal weights (1:1): 6 requests must split 3:3!
    hits_a.store(0, Ordering::Relaxed);
    hits_b.store(0, Ordering::Relaxed);
    let save_rr: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "lb_ops_tok")
        .json(&json!({
            "section": "routes",
            "routes": [{
                "id": "lb_weighted",
                "label": "RR LB",
                "prefix": "/lb-w",
                "kind": "gemini_dual",
                "rule": "gemini-dual",
                "dual_protocol": true,
                "upstreams": [
                    { "id": "u_a", "priority": 1, "weight": 1, "pool_id": pid_a, "enabled": true },
                    { "id": "u_b", "priority": 1, "weight": 1, "pool_id": pid_b, "enabled": true }
                ]
            }]
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(save_rr["ok"], true);
    for _ in 0..6 {
        let r = http
            .post(format!("{}/lb-w/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
            .header("x-goog-api-key", "sk-caller")
            .json(&json!({ "contents": [{ "role": "user", "parts": [{ "text": "dog" }] }] }))
            .send().await.unwrap();
        assert_eq!(r.status(), 200);
    }
    assert_eq!(hits_a.load(Ordering::Relaxed), 3, "round_robin over 6 requests must send 3 to Pool A");
    assert_eq!(hits_b.load(Ordering::Relaxed), 3, "round_robin over 6 requests must send 3 to Pool B");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v020_unified_upstreams_tiered_overflow_breaker_and_global_pool_cap() {
    use tokio::sync::Notify;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_v020_unified_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let u1_hits = Arc::new(AtomicUsize::new(0));
    let u2_hits = Arc::new(AtomicUsize::new(0));
    let u3_hits = Arc::new(AtomicUsize::new(0));
    let u1_mode = Arc::new(parking_lot::Mutex::new("ok".to_string()));
    let u2_mode = Arc::new(parking_lot::Mutex::new("ok".to_string()));
    let u1_entered = Arc::new(Notify::new());
    let u1_release = Arc::new(Notify::new());
    let u2_entered = Arc::new(Notify::new());
    let u2_release = Arc::new(Notify::new());

    let make_mock = |tag: &'static str,
                     hits: Arc<AtomicUsize>,
                     mode: Arc<parking_lot::Mutex<String>>,
                     entered: Arc<Notify>,
                     release: Arc<Notify>| {
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({ "data": [{ "id": "gpt-image-1" }, { "id": "sora-2" }] })) }),
            )
            .route(
                "/v1/videos",
                post({
                    let h = hits.clone();
                    let m = mode.clone();
                    move || {
                        let h = h.clone();
                        let m = m.clone();
                        async move {
                            h.fetch_add(1, Ordering::Relaxed);
                            let cur = m.lock().clone();
                            if cur == "503" {
                                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": { "message": "video upstream 503" } }))).into_response();
                            }
                            Json(json!({ "id": format!("vid_{}", tag), "status": "queued" })).into_response()
                        }
                    }
                }),
            )
            .fallback(move || {
                let h = hits.clone();
                let m = mode.clone();
                let ent = entered.clone();
                let rel = release.clone();
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    let cur = m.lock().clone();
                    if cur == "hold" {
                        ent.notify_one();
                        rel.notified().await;
                    } else if cur == "503" {
                        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": { "message": format!("{} down", tag) } }))).into_response();
                    }
                    Json(json!({ "id": format!("resp_{}", tag), "upstream": tag })).into_response()
                }
            })
    };

    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_1 = format!("http://{}", l1.local_addr().unwrap());
    let app1 = make_mock("u1", u1_hits.clone(), u1_mode.clone(), u1_entered.clone(), u1_release.clone());
    tokio::spawn(async move {
        let _ = axum::serve(l1, app1).await;
    });
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_2 = format!("http://{}", l2.local_addr().unwrap());
    let app2 = make_mock("u2", u2_hits.clone(), u2_mode.clone(), u2_entered.clone(), u2_release.clone());
    tokio::spawn(async move {
        let _ = axum::serve(l2, app2).await;
    });
    let l3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_3 = format!("http://{}", l3.local_addr().unwrap());
    let dummy_n = Arc::new(Notify::new());
    let app3 = make_mock("u3", u3_hits.clone(), Arc::new(parking_lot::Mutex::new("ok".into())), dummy_n.clone(), dummy_n);
    tokio::spawn(async move {
        let _ = axum::serve(l3, app3).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::new(),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "test_v020".into(),
        ops_token: "v020_tok".into(),
        internal_ops_key: "v020_int".into(),
        tasks_dir: data_dir.join("tasks"),
        data_dir: data_dir.clone(),
        local_storage_dir: data_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: orig_1.clone(),
        fallback_origin: String::new(),
        fallback_keys: vec!["sk-fb-global".into()],
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([orig_1.clone(), orig_2.clone(), orig_3.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls {
            fallback_enabled: true,
            ..RuntimeControls::default()
        }),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Register Pool Shared (pointing to U1) with global physical maxInflight = 1
    let add_shared: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "v020_tok")
        .json(&json!({
            "action": "add",
            "name": "Pool Shared U1",
            "site": "shared",
            "provider": "relay-only",
            "origin": orig_1,
            "authKey": "sk-u1",
            "maxInflight": 1
        }))
        .send().await.unwrap().json().await.unwrap();
    let pid_shared = add_shared["pools"]
        .as_array().unwrap()
        .iter().find(|p| p["name"] == "Pool Shared U1").unwrap()["id"]
        .as_str().unwrap().to_string();

    // Configure 4 unified routes via POST /ops/settings
    let save_res: Value = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "v020_tok")
        .json(&json!({
            "section": "routes",
            "routes": [
                {
                    "id": "tier_cascade",
                    "label": "3-Tier Cascade",
                    "prefix": "/tier-cascade",
                    "kind": "openai",
                    "rule": "openai-standard",
                    "enable_fallback": true,
                    "circuit_breaker_threshold": 2,
                    "circuit_breaker_cooldown_sec": 300,
                    "upstreams": [
                        { "id": "u_1", "priority": 1, "weight": 1, "origin": orig_1, "api_key": "sk-1", "label": "T1", "max_inflight": 1, "circuit_breaker_enabled": true, "enabled": true },
                        { "id": "u_2", "priority": 2, "weight": 1, "origin": orig_2, "api_key": "sk-2", "label": "T2", "max_inflight": 1, "circuit_breaker_enabled": true, "enabled": true },
                        { "id": "u_3", "priority": 3, "weight": 1, "origin": orig_3, "api_key": "sk-3", "label": "T3", "max_inflight": 0, "circuit_breaker_enabled": false, "enabled": true }
                    ]
                },
                {
                    "id": "same_tier_w",
                    "label": "Same Tier 3:1",
                    "prefix": "/same-tier-w",
                    "kind": "openai",
                    "rule": "openai-standard",
                    "enable_fallback": true,
                    "upstreams": [
                        { "id": "w_1", "priority": 1, "weight": 3, "origin": orig_1, "api_key": "sk-1", "enabled": true },
                        { "id": "w_2", "priority": 1, "weight": 1, "origin": orig_2, "api_key": "sk-2", "enabled": true }
                    ]
                },
                {
                    "id": "shared_a",
                    "label": "Shared A",
                    "prefix": "/shared-a",
                    "kind": "openai",
                    "rule": "openai-standard",
                    "enable_fallback": true,
                    "upstreams": [
                        { "id": "sa_1", "priority": 1, "weight": 1, "pool_id": pid_shared, "enabled": true },
                        { "id": "sa_2", "priority": 2, "weight": 1, "origin": orig_3, "api_key": "sk-3", "enabled": true }
                    ]
                },
                {
                    "id": "shared_b",
                    "label": "Shared B",
                    "prefix": "/shared-b",
                    "kind": "openai",
                    "rule": "openai-standard",
                    "enable_fallback": true,
                    "upstreams": [
                        { "id": "sb_1", "priority": 1, "weight": 1, "pool_id": pid_shared, "enabled": true },
                        { "id": "sb_2", "priority": 2, "weight": 1, "origin": orig_2, "api_key": "sk-2", "enabled": true }
                    ]
                },
                {
                    "id": "vid_unified",
                    "label": "Video Unified",
                    "prefix": "/vid-unified",
                    "kind": "openai",
                    "rule": "video-standard",
                    "enable_fallback": true,
                    "circuit_breaker_threshold": 1,
                    "circuit_breaker_cooldown_sec": 300,
                    "upstreams": [
                        { "id": "v_1", "priority": 1, "weight": 1, "origin": orig_1, "api_key": "sk-1", "label": "Vid1", "circuit_breaker_enabled": true, "enabled": true },
                        { "id": "v_2", "priority": 2, "weight": 1, "origin": orig_2, "api_key": "sk-2", "label": "Vid2", "circuit_breaker_enabled": false, "enabled": true }
                    ]
                }
            ]
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(save_res["ok"], true, "save unified routes failed: {}", save_res);

    // 1. 3-tier waterfall concurrency overflow: T1(1) -> T2(1) -> T3(unlimited)
    *u1_mode.lock() = "hold".into();
    *u2_mode.lock() = "hold".into();
    let h_c1 = http.clone();
    let b1 = gw_base.clone();
    let req1 = tokio::spawn(async move {
        h_c1.post(format!("{}/tier-cascade/v1/images/generations", b1))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-1", "prompt": "r1" }))
            .send().await.unwrap().json::<Value>().await.unwrap()
    });
    u1_entered.notified().await;

    let h_c2 = http.clone();
    let b2 = gw_base.clone();
    let req2 = tokio::spawn(async move {
        h_c2.post(format!("{}/tier-cascade/v1/images/generations", b2))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-1", "prompt": "r2" }))
            .send().await.unwrap().json::<Value>().await.unwrap()
    });
    u2_entered.notified().await;

    // While T1 (cap 1) and T2 (cap 1) are both busy, Request 3 MUST spill directly to T3!
    let r3: Value = http
        .post(format!("{}/tier-cascade/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "r3" }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r3["upstream"], "u3", "3rd concurrent request must overflow T1(1)+T2(1) into T3");
    u1_release.notify_one();
    u2_release.notify_one();
    assert_eq!(req1.await.unwrap()["upstream"], "u1");
    assert_eq!(req2.await.unwrap()["upstream"], "u2");

    // 2. Same-priority weighted split 3:1 (ZERO lb_mode switch needed!)
    *u1_mode.lock() = "ok".into();
    *u2_mode.lock() = "ok".into();
    u1_hits.store(0, Ordering::Relaxed);
    u2_hits.store(0, Ordering::Relaxed);
    for _ in 0..8 {
        let r = http
            .post(format!("{}/same-tier-w/v1/images/generations", gw_base))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-1", "prompt": "w" }))
            .send().await.unwrap();
        assert_eq!(r.status(), 200);
    }
    assert_eq!(u1_hits.load(Ordering::Relaxed), 6, "same-priority 3:1 weight must hit u1 6 times");
    assert_eq!(u2_hits.load(Ordering::Relaxed), 2, "same-priority 3:1 weight must hit u2 2 times");

    // 2b. Same-priority peer rescue: when u1 returns 503, u2 rescues seamlessly!
    *u1_mode.lock() = "503".into();
    *u2_mode.lock() = "ok".into();
    let r_peer: Value = http
        .post(format!("{}/same-tier-w/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "peer-rescue" }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r_peer["upstream"], "u2", "same-priority peer u2 must rescue when u1 returns 503");

    // 3. Independent Tier 1 & Tier 2 circuit breakers: after 2 failures both T1 and T2 open, 3rd hits T3 directly!
    *u1_mode.lock() = "503".into();
    *u2_mode.lock() = "503".into();
    u1_hits.store(0, Ordering::Relaxed);
    u2_hits.store(0, Ordering::Relaxed);
    u3_hits.store(0, Ordering::Relaxed);
    for _ in 0..2 {
        let r: Value = http
            .post(format!("{}/tier-cascade/v1/images/generations", gw_base))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-1", "prompt": "trip" }))
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(r["upstream"], "u3");
    }
    assert_eq!(u1_hits.load(Ordering::Relaxed), 2);
    assert_eq!(u2_hits.load(Ordering::Relaxed), 2);
    assert_eq!(u3_hits.load(Ordering::Relaxed), 2);

    // 3rd request MUST skip BOTH T1 and T2 cleanly!
    let r_skip: Value = http
        .post(format!("{}/tier-cascade/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "skip-both" }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r_skip["upstream"], "u3");
    assert_eq!(u1_hits.load(Ordering::Relaxed), 2, "T1 breaker open -> must not hit u1");
    assert_eq!(u2_hits.load(Ordering::Relaxed), 2, "T2 breaker open -> must not hit u2");
    assert_eq!(u3_hits.load(Ordering::Relaxed), 3);

    // 4. Global PoolConfigEntry.max_inflight=1 shared across /shared-a and /shared-b!
    *u1_mode.lock() = "hold".into();
    *u2_mode.lock() = "ok".into();
    u1_hits.store(0, Ordering::Relaxed);
    u2_hits.store(0, Ordering::Relaxed);
    let h_sa = http.clone();
    let b_sa = gw_base.clone();
    let req_sa = tokio::spawn(async move {
        h_sa.post(format!("{}/shared-a/v1/images/generations", b_sa))
            .header("Authorization", "Bearer sk-user")
            .json(&json!({ "model": "gpt-image-1", "prompt": "sa" }))
            .send().await.unwrap().json::<Value>().await.unwrap()
    });
    u1_entered.notified().await;

    // While /shared-a holds the single global slot on Pool Shared U1, /shared-b MUST immediately spill to u2!
    let r_sb: Value = http
        .post(format!("{}/shared-b/v1/images/generations", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "gpt-image-1", "prompt": "sb" }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r_sb["upstream"], "u2", "global pool maxInflight=1 must spill /shared-b to u2");
    assert_eq!(u1_hits.load(Ordering::Relaxed), 1, "u1 must only receive /shared-a while capped");
    u1_release.notify_one();
    assert_eq!(req_sa.await.unwrap()["upstream"], "u1");

    // 5. Async Video submit inherits unified circuit breaker!
    *u1_mode.lock() = "503".into();
    *u2_mode.lock() = "ok".into();
    u1_hits.store(0, Ordering::Relaxed);
    u2_hits.store(0, Ordering::Relaxed);
    let v1 = http
        .post(format!("{}/vid-unified/v1/videos", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "sora-2", "prompt": "sunset" }))
        .send().await.unwrap();
    assert_eq!(v1.status(), 200);
    assert_eq!(u1_hits.load(Ordering::Relaxed), 1);
    assert_eq!(u2_hits.load(Ordering::Relaxed), 1);

    let v2 = http
        .post(format!("{}/vid-unified/v1/videos", gw_base))
        .header("Authorization", "Bearer sk-user")
        .json(&json!({ "model": "sora-2", "prompt": "sunrise" }))
        .send().await.unwrap();
    assert_eq!(v2.status(), 200);
    assert_eq!(u1_hits.load(Ordering::Relaxed), 1, "Video route T1 breaker open -> must skip u1!");
    assert_eq!(u2_hits.load(Ordering::Relaxed), 2);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_virtual_gateway_keys_inbound_auth_and_root_v1_aggregation() {
    use tokio::sync::Notify;

    let tmp_dir = std::env::temp_dir().join(format!("aigate_gk_e2e_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Mock 1: OpenAI pool upstream recording exact received auth/query
    let oai_seen: Arc<parking_lot::Mutex<Vec<(String, String, String)>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    let oai_hold = Arc::new(parking_lot::Mutex::new(false));
    let oai_entered = Arc::new(Notify::new());
    let oai_release = Arc::new(Notify::new());
    let seen_oai_cl = oai_seen.clone();
    let hold_oai_cl = oai_hold.clone();
    let ent_oai_cl = oai_entered.clone();
    let rel_oai_cl = oai_release.clone();

    let oai_mock = Router::new().fallback(move |req: axum::extract::Request| {
        let seen = seen_oai_cl.clone();
        let hold = hold_oai_cl.clone();
        let ent = ent_oai_cl.clone();
        let rel = rel_oai_cl.clone();
        async move {
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let gk = req
                .headers()
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let uri_q = req.uri().path_and_query().map(|pq| pq.as_str()).unwrap_or("").to_string();
            seen.lock().push((auth, gk, uri_q.clone()));
            if *hold.lock() {
                ent.notify_one();
                rel.notified().await;
            }
            let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
            if uri_q.contains("/chat/completions") {
                Json(json!({
                    "id": "chatcmpl-gk-1",
                    "object": "chat.completion",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "ok-from-oai" }, "finish_reason": "stop" }]
                }))
                .into_response()
            } else {
                Json(json!({
                    "created": 1700000000,
                    "upstream": "oai_pool",
                    "data": [{ "b64_json": png_b64 }]
                }))
                .into_response()
            }
        }
    });
    let l_oai = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_oai = format!("http://{}", l_oai.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l_oai, oai_mock).await;
    });

    // Mock 2: Gemini Dual pool upstream recording exact received auth/query
    let gem_seen: Arc<parking_lot::Mutex<Vec<(String, String, String)>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen_gem_cl = gem_seen.clone();
    let gem_mock = Router::new().fallback(move |req: axum::extract::Request| {
        let seen = seen_gem_cl.clone();
        async move {
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let gk = req
                .headers()
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let uri_q = req.uri().path_and_query().map(|pq| pq.as_str()).unwrap_or("").to_string();
            seen.lock().push((auth, gk, uri_q));
            let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
            Json(json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "inlineData": { "mimeType": "image/png", "data": png_b64 }
                        }]
                    }
                }]
            }))
            .into_response()
        }
    });
    let l_gem = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let orig_gem = format!("http://{}", l_gem.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l_gem, gem_mock).await;
    });

    let gw_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_l.local_addr().unwrap();
    let gw_base = format!("http://{}", gw_addr);

    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg_arc = Arc::new(AppConfig {
        run_mode: RunMode::All,
        host: "127.0.0.1".into(),
        port: gw_addr.port(),
        direct_peer_host: "127.0.0.1".into(),
        direct_peer_port: 0,
        direct_peer_allow_ips: HashSet::from(["198.51.100.10".to_string()]),
        dedicated_peer_ips: HashSet::new(),
        monitor_host: "127.0.0.1".into(),
        monitor_port: 0,
        brand_title: "AIGate".into(),
        brand_slug: "aigate".into(),
        brand_logo_path: None,
        bridge_secret: "gk_bridge_sec".into(),
        ops_token: "gk_ops_tok".into(),
        internal_ops_key: "gk_int_tok".into(),
        tasks_dir: data_dir.join("tasks"),
        data_dir: data_dir.clone(),
        local_storage_dir: data_dir.join("storage"),
        public_media_origin: gw_base.clone(),
        public_image_origin: gw_base.clone(),
        public_dashboard_base: gw_base.clone(),
        r2: R2Config {
            account_id: String::new(),
            endpoint: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            media_bucket: String::new(),
            image_bucket: String::new(),
        },
        gemini_primary_origin: orig_gem.clone(),
        fallback_origin: String::new(),
        fallback_keys: Vec::new(),
        fallback_key_cursor: AtomicUsize::new(0),
        fallback_timeout_ms: 15_000,
        routes: Vec::new(),
        fallback_group_defs: Vec::new(),
        allowed_upstream_origins: HashSet::from([orig_oai.clone(), orig_gem.clone()]),
        gemini_primary_model_map: HashMap::new(),
        oai_primary_model_map: HashMap::new(),
        self_pool_model_map: HashMap::new(),
        controls: RwLock::new(RuntimeControls::default()),
        scrubber: UpstreamScrubber::new(&[], &[], "aigate"),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            group_chat_id: String::new(),
            receive_id: String::new(),
            receive_id_type: "open_id".into(),
            webhook_url: String::new(),
            verify_token: String::new(),
            encrypt_key: String::new(),
        },
        media_bridge_poll_origin: gw_base.clone(),
        dedicated_site_origin: String::new(),
        dedicated_site_ops_key: String::new(),
        api_site_origin: String::new(),
        api_site_ops_key: String::new(),
        backfill_image_usage: false,
        hot: RwLock::new(None),
        web_overrides_cache: RwLock::new(None),
        persist_seq: std::sync::atomic::AtomicU64::new(1),
    });
    std::fs::create_dir_all(&cfg_arc.tasks_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.data_dir).unwrap();
    std::fs::create_dir_all(&cfg_arc.local_storage_dir).unwrap();

    let http = Client::new();
    let ops = OpsState::new(cfg_arc.clone(), http.clone());
    let storage = MediaStorage::new(cfg_arc.clone(), http.clone());
    let tasks = TaskStore::new(cfg_arc.tasks_dir.clone(), 3600);
    let gw_state = GatewayState {
        cfg: cfg_arc.clone(),
        http: http.clone(),
        storage,
        tasks,
        ops: ops.clone(),
    };
    let app = build_full_gateway_router(gw_state, ops);
    tokio::spawn(async move {
        let _ = axum::serve(gw_l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    // Register 2 managed upstream pools (OpenAI + Gemini) and 2 routes (/openai + /banana)
    let p_oai: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({
            "action": "add",
            "name": "Managed OAI Pool",
            "site": "shared",
            "provider": "relay-only",
            "origin": orig_oai,
            "authKey": "sk-pool-oai-real",
            "modelMap": { "gpt-image-1": "gpt-image-1", "gpt-4o-mini": "gpt-4o-mini" }
        }))
        .send().await.unwrap().json().await.unwrap();
    let p_oai_id = p_oai["pools"].as_array().unwrap()[0]["id"].as_str().unwrap().to_string();

    let p_gem: Value = http
        .post(format!("{}/ops/pools", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({
            "action": "add",
            "name": "Managed Gemini Pool",
            "site": "shared",
            "provider": "relay-only",
            "origin": orig_gem,
            "authKey": "sk-pool-gem-real",
            "modelMap": { "gemini-3-pro-image-preview": "gemini-3-pro-image-preview" }
        }))
        .send().await.unwrap().json().await.unwrap();
    let p_gem_id = p_gem["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Managed Gemini Pool")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let save_routes = http
        .post(format!("{}/ops/settings", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({
            "section": "routes",
            "routes": [
                {
                    "id": "openai",
                    "label": "OpenAI Route",
                    "prefix": "/openai",
                    "kind": "openai",
                    "rule": "openai-standard",
                    "upstreams": [{ "priority": 1, "weight": 1, "pool_id": p_oai_id, "enabled": true }]
                },
                {
                    "id": "banana",
                    "label": "Banana Gemini Route",
                    "prefix": "/banana",
                    "kind": "gemini_dual",
                    "dual_protocol": true,
                    "upstreams": [{ "priority": 1, "weight": 1, "pool_id": p_gem_id, "enabled": true }]
                }
            ]
        }))
        .send().await.unwrap();
    assert_eq!(save_routes.status(), 200);

    // 1. Untrusted public requests (even spoofing X-Forwarded-For: 127.0.0.1) MUST be rejected with 401!
    let spoof1 = http
        .post(format!("{}/openai/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer random-attacker-key")
        .header("X-Real-IP", "203.0.113.88")
        .header("X-Forwarded-For", "127.0.0.1")
        .json(&json!({ "model": "gpt-4o-mini", "messages": [{ "role": "user", "content": "hi" }] }))
        .send().await.unwrap();
    assert_eq!(spoof1.status(), StatusCode::UNAUTHORIZED);

    let spoof_loopback_hdr = http
        .post(format!("{}/banana/v1beta/models/gemini-3-pro-image-preview:generateContent", gw_base))
        .header("x-goog-api-key", "random-attacker-key")
        .header("X-Real-IP", "127.0.0.1")
        .json(&json!({ "contents": [{ "parts": [{ "text": "cat" }] }] }))
        .send().await.unwrap();
    assert_eq!(
        spoof_loopback_hdr.status(),
        StatusCode::UNAUTHORIZED,
        "127.0.0.1 inside X-Real-IP / XFF must NEVER be trusted"
    );

    let spoof_root_models = http
        .get(format!("{}/v1/models", gw_base))
        .header("X-Real-IP", "203.0.113.88")
        .send().await.unwrap();
    assert_eq!(spoof_root_models.status(), StatusCode::UNAUTHORIZED);

    // Explicitly configured peer IP (198.51.100.10) passes during trusted-peer compat window
    let peer_ok = http
        .post(format!("{}/openai/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer legacy-peer-placeholder")
        .header("X-Real-IP", "198.51.100.10")
        .json(&json!({ "model": "gpt-4o-mini", "messages": [{ "role": "user", "content": "hi" }] }))
        .send().await.unwrap();
    assert_eq!(peer_ok.status(), StatusCode::OK);

    // 2. Create an omni Gateway Key (`sk-aigate-...`) via POST /ops/keys
    let create_omni: Value = http
        .post(format!("{}/ops/keys", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({
            "action": "save",
            "generate": true,
            "keyEntry": {
                "name": "Omni Master Key",
                "site": "api",
                "allowedRoutes": ["*"],
                "allowedModels": [],
                "maxInflight": 0
            }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(create_omni["ok"], true);
    let omni_secret = create_omni["issuedKey"].as_str().expect("must return issuedKey once").to_string();
    let omni_id = create_omni["issuedKeyId"].as_str().unwrap().to_string();
    assert!(omni_secret.starts_with("sk-aigate-"), "unexpected key format: {}", omni_secret);

    // Verify GET /ops/keys and GET /ops/settings NEVER leak plaintext secret and contain zero middle dots
    let list_keys_text = http
        .get(format!("{}/ops/keys", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .send().await.unwrap().text().await.unwrap();
    assert!(!list_keys_text.contains(&omni_secret), "GET /ops/keys must never leak plaintext key!");
    assert!(!list_keys_text.contains('\u{00b7}'));
    let list_keys: Value = serde_json::from_str(&list_keys_text).unwrap();
    assert_eq!(list_keys["gatewayKeys"][0]["hasKey"], true);
    assert!(list_keys["gatewayKeys"][0]["maskedKey"].as_str().unwrap().contains("****"));

    // 3. Turn OFF trusted-peer compat -> even unproxied localhost & 198.51.100.10 MUST now require sk-aigate-...!
    let lock_down: Value = http
        .post(format!("{}/ops/keys", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({ "action": "policy", "allowTrustedPeersCompat": false }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(lock_down["gatewayAuth"]["allowTrustedPeersCompat"], false);

    let local_no_gk = http
        .post(format!("{}/openai/v1/chat/completions", gw_base))
        .header("Authorization", "Bearer legacy-peer-placeholder")
        .json(&json!({ "model": "gpt-4o-mini", "messages": [{ "role": "user", "content": "hi" }] }))
        .send().await.unwrap();
    assert_eq!(local_no_gk.status(), StatusCode::UNAUTHORIZED);

    // 4. Prefix-less Root `/v1/models` & `/v1beta/models` + smart model/protocol auto-routing with `omni_secret`
    oai_seen.lock().clear();
    gem_seen.lock().clear();

    let v1_models: Value = http
        .get(format!("{}/v1/models", gw_base))
        .header("Authorization", format!("Bearer {}", omni_secret))
        .header("X-Real-IP", "203.0.113.88")
        .send().await.unwrap().json().await.unwrap();
    let model_ids: Vec<&str> = v1_models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(model_ids.contains(&"gpt-image-1"));
    assert!(model_ids.contains(&"gemini-3-pro-image-preview"));

    // Root POST /v1/chat/completions -> auto-routes to /openai, swaps in sk-pool-oai-real, never leaks omni_secret
    let root_chat = http
        .post(format!("{}/v1/chat/completions", gw_base))
        .header("Authorization", format!("Bearer {}", omni_secret))
        .header("X-Real-IP", "203.0.113.88")
        .json(&json!({ "model": "gpt-4o-mini", "messages": [{ "role": "user", "content": "ping" }] }))
        .send().await.unwrap();
    assert_eq!(root_chat.status(), StatusCode::OK);

    // Root POST /v1/images/generations with gemini model -> auto-routes to /banana!
    let root_gem_oai = http
        .post(format!("{}/v1/images/generations", gw_base))
        .header("Authorization", format!("Bearer {}", omni_secret))
        .header("X-Real-IP", "203.0.113.88")
        .json(&json!({ "model": "gemini-3-pro-image-preview", "prompt": "a dino" }))
        .send().await.unwrap();
    assert_eq!(root_gem_oai.status(), StatusCode::OK);

    // Root POST /v1beta/models/...:generateContent?key=<omni_secret> -> auto-routes to /banana & strips ?key=
    let root_gem_native = http
        .post(format!(
            "{}/v1beta/models/gemini-3-pro-image-preview:generateContent?key={}",
            gw_base, omni_secret
        ))
        .header("X-Real-IP", "203.0.113.88")
        .json(&json!({ "contents": [{ "parts": [{ "text": "a dino" }] }] }))
        .send().await.unwrap();
    assert_eq!(root_gem_native.status(), StatusCode::OK);

    // Verify ZERO leakage of `omni_secret` in every recorded upstream request!
    for (auth, gk, uri_q) in oai_seen.lock().iter() {
        assert_eq!(auth, "Bearer sk-pool-oai-real");
        assert!(!auth.contains(&omni_secret));
        assert!(!gk.contains(&omni_secret));
        assert!(!uri_q.contains(&omni_secret));
    }
    assert_eq!(gem_seen.lock().len(), 2);
    for (auth, gk, uri_q) in gem_seen.lock().iter() {
        assert!(auth.contains("sk-pool-gem-real") || gk == "sk-pool-gem-real");
        assert!(!auth.contains(&omni_secret));
        assert!(!gk.contains(&omni_secret));
        assert!(!uri_q.contains(&omni_secret), "query key must be scrubbed: {}", uri_q);
    }

    // 5. Async image submit + poll ownership isolation with `omni_secret`
    let async_sub: Value = http
        .post(format!("{}/v1/images/tasks", gw_base))
        .header("Authorization", format!("Bearer {}", omni_secret))
        .header("X-Real-IP", "203.0.113.88")
        .json(&json!({ "model": "gpt-image-1", "prompt": "async dino" }))
        .send().await.unwrap().json().await.unwrap();
    let task_id = async_sub["id"].as_str().expect("must create async task").to_string();

    // 6. Scoped Key: route ACL (403), model allowlist (403), maxInflight=1 (429), and task ownership isolation (404)
    let create_scoped: Value = http
        .post(format!("{}/ops/keys", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({
            "action": "save",
            "generate": true,
            "keyEntry": {
                "name": "Scoped OAI Key",
                "allowedRoutes": ["/openai"],
                "allowedModels": ["gpt-*"],
                "maxInflight": 1
            }
        }))
        .send().await.unwrap().json().await.unwrap();
    let scoped_secret = create_scoped["issuedKey"].as_str().unwrap().to_string();
    let scoped_id = create_scoped["issuedKeyId"].as_str().unwrap().to_string();

    // Scoped key cannot read omni_secret's async task -> 404
    let wrong_owner_poll = http
        .get(format!("{}/v1/images/tasks/{}", gw_base, task_id))
        .header("Authorization", format!("Bearer {}", scoped_secret))
        .send().await.unwrap();
    assert_eq!(wrong_owner_poll.status(), StatusCode::NOT_FOUND);

    // Owner omni_secret CAN poll its async task -> 200
    let owner_poll = http
        .get(format!("{}/v1/images/tasks/{}", gw_base, task_id))
        .header("Authorization", format!("Bearer {}", omni_secret))
        .send().await.unwrap();
    assert_eq!(owner_poll.status(), StatusCode::OK);

    // Scoped key hitting /banana -> 403
    let forbidden_route = http
        .post(format!("{}/banana/v1/images/generations", gw_base))
        .header("Authorization", format!("Bearer {}", scoped_secret))
        .json(&json!({ "model": "gpt-image-1", "prompt": "nope" }))
        .send().await.unwrap();
    assert_eq!(forbidden_route.status(), StatusCode::FORBIDDEN);

    // Scoped key requesting non-matching model `gemini-3-pro-image-preview` on /v1 -> 403
    let forbidden_model = http
        .post(format!("{}/v1/images/generations", gw_base))
        .header("Authorization", format!("Bearer {}", scoped_secret))
        .json(&json!({ "model": "gemini-3-pro-image-preview", "prompt": "nope" }))
        .send().await.unwrap();
    assert_eq!(forbidden_model.status(), StatusCode::FORBIDDEN);

    // Scoped key `/v1/models` lists ONLY gpt-* models!
    let scoped_models: Value = http
        .get(format!("{}/v1/models", gw_base))
        .header("Authorization", format!("Bearer {}", scoped_secret))
        .send().await.unwrap().json().await.unwrap();
    let scoped_ids: Vec<&str> = scoped_models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(scoped_ids.contains(&"gpt-image-1"));
    assert!(!scoped_ids.contains(&"gemini-3-pro-image-preview"));

    // Per-key maxInflight = 1 enforcement -> 2nd concurrent call returns 429!
    *oai_hold.lock() = true;
    let h_hold = http.clone();
    let b_hold = gw_base.clone();
    let s_hold = scoped_secret.clone();
    let inflight_req = tokio::spawn(async move {
        h_hold
            .post(format!("{}/v1/images/generations", b_hold))
            .header("Authorization", format!("Bearer {}", s_hold))
            .json(&json!({ "model": "gpt-image-1", "prompt": "slot1" }))
            .send()
            .await
            .unwrap()
    });
    oai_entered.notified().await;

    let over_cap = http
        .post(format!("{}/v1/images/generations", gw_base))
        .header("Authorization", format!("Bearer {}", scoped_secret))
        .json(&json!({ "model": "gpt-image-1", "prompt": "slot2" }))
        .send().await.unwrap();
    assert_eq!(over_cap.status(), StatusCode::TOO_MANY_REQUESTS);

    *oai_hold.lock() = false;
    oai_release.notify_one();
    assert_eq!(inflight_req.await.unwrap().status(), StatusCode::OK);

    // Disable key -> 401; Rotate omni key -> old key 401, new key 200!
    http.post(format!("{}/ops/keys", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({ "action": "toggle", "id": scoped_id, "enabled": false }))
        .send().await.unwrap();
    let disabled_resp = http
        .get(format!("{}/v1/models", gw_base))
        .header("Authorization", format!("Bearer {}", scoped_secret))
        .send().await.unwrap();
    assert_eq!(disabled_resp.status(), StatusCode::UNAUTHORIZED);

    let rotated: Value = http
        .post(format!("{}/ops/keys", gw_base))
        .header("X-Ops-Token", "gk_ops_tok")
        .json(&json!({ "action": "rotate", "id": omni_id }))
        .send().await.unwrap().json().await.unwrap();
    let new_omni_secret = rotated["issuedKey"].as_str().unwrap().to_string();
    assert_ne!(new_omni_secret, omni_secret);

    let old_omni_resp = http
        .get(format!("{}/v1/models", gw_base))
        .header("Authorization", format!("Bearer {}", omni_secret))
        .send().await.unwrap();
    assert_eq!(old_omni_resp.status(), StatusCode::UNAUTHORIZED);

    let new_omni_resp = http
        .get(format!("{}/v1/models", gw_base))
        .header("Authorization", format!("Bearer {}", new_omni_secret))
        .send().await.unwrap();
    assert_eq!(new_omni_resp.status(), StatusCode::OK);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
