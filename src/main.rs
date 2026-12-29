use anyhow::Result;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Json;
use aigate::config::{AppConfig, SERVICE_NAME, SERVICE_VERSION};
use aigate::ops::{build_ops_router, OpsState};
use aigate::r2::MediaStorage;
use aigate::relay::GatewayState;
use aigate::tasks::TaskStore;
use aigate::{bind_reuseport_listener_checked, build_full_gateway_router};
use reqwest::Client;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[cfg(unix)]
fn raise_nofile_rlimit() {
    const TARGET_NOFILE: u64 = 524_288;
    unsafe {
        let mut rlim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) != 0 {
            return;
        }
        let prev_cur = rlim.rlim_cur as u64;
        let hard_is_inf = rlim.rlim_max == libc::RLIM_INFINITY;
        let max_cap = if hard_is_inf {
            TARGET_NOFILE
        } else {
            (rlim.rlim_max as u64).min(TARGET_NOFILE)
        };
        if max_cap <= prev_cur {
            return;
        }
        for candidate in [max_cap, 262_144, 65_536, 10_240] {
            if candidate <= prev_cur || (!hard_is_inf && candidate > rlim.rlim_max as u64) {
                continue;
            }
            let next = libc::rlimit {
                rlim_cur: candidate as libc::rlim_t,
                rlim_max: rlim.rlim_max,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &next) == 0 {
                info!(
                    "[{}] raised RLIMIT_NOFILE soft limit: {} -> {}",
                    SERVICE_NAME, prev_cur, candidate
                );
                break;
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .compact()
        .init();

    #[cfg(unix)]
    raise_nofile_rlimit();

    let cli_mode = std::env::args().nth(1);
    let cfg = AppConfig::from_env_and_args(cli_mode.as_deref())?;

    // Isolated HTTP/1.1 connection pools:
    // Forcing HTTP/1.1 (`http1_only`) avoids single-connection HTTP/2 MAX_CONCURRENT_STREAMS (100/128)
    // RST_STREAM/GOAWAY mass-502 bursts at 500+ concurrency, while 15s idle timeout prevents stale socket reuse.
    let relay_http = Client::builder()
        .http1_only()
        .no_gzip()
        .pool_idle_timeout(Duration::from_secs(8))
        .pool_max_idle_per_host(512)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(1800))
        .build()?;

    let storage_http = Client::builder()
        .http1_only()
        .no_gzip()
        .pool_idle_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(128)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(60))
        .build()?;

    let ops_http = Client::builder()
        .http1_only()
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(16)
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()?;

    let ops = OpsState::new(cfg.clone(), ops_http);
    let storage = MediaStorage::new(cfg.clone(), storage_http);
    storage.spawn_local_media_sweeper();
    let tasks = TaskStore::new(cfg.tasks_dir.clone(), 86_400);
    tasks.spawn_sweeper();

    let gw_state = GatewayState {
        cfg: cfg.clone(),
        http: relay_http,
        storage,
        tasks,
        ops: ops.clone(),
    };

    #[cfg(unix)]
    {
        let ops_hup = ops.clone();
        tokio::spawn(async move {
            if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
                while sig.recv().await.is_some() {
                    match ops_hup.reload_runtime_env() {
                        Ok(res) => info!("[{}] SIGHUP hot-reload applied: {}", SERVICE_NAME, res),
                        Err(err) => warn!("[{}] SIGHUP hot-reload failed: {}", SERVICE_NAME, err),
                    }
                }
            }
        });
    }

    let mut join_handles = Vec::new();

    if cfg.run_mode.runs_gateway() {
        let main_router = build_full_gateway_router(gw_state.clone(), ops.clone());

        let main_addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse()?;
        let (main_listener, main_rp) = bind_reuseport_listener_checked(main_addr)?;
        info!(
            "[{}] v{} main gateway listening on http://{} (mode={:?}, reuseport={})",
            SERVICE_NAME, SERVICE_VERSION, main_addr, cfg.run_mode, main_rp
        );

        join_handles.push(tokio::spawn(async move {
            let _ = axum::serve(
                main_listener,
                main_router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await;
        }));

        if cfg.direct_peer_port > 0 && cfg.direct_peer_port != cfg.port {
            let peer_router = build_full_gateway_router(gw_state.clone(), ops.clone())
                .layer(middleware::from_fn_with_state(cfg.clone(), direct_peer_guard_middleware));

            let peer_addr: SocketAddr = format!("{}:{}", cfg.direct_peer_host, cfg.direct_peer_port).parse()?;
            let (peer_listener, peer_rp) = bind_reuseport_listener_checked(peer_addr)?;
            info!(
                "[{}] v{} direct-peer gateway listening on http://{} (reuseport={})",
                SERVICE_NAME, SERVICE_VERSION, peer_addr, peer_rp
            );

            join_handles.push(tokio::spawn(async move {
                let _ = axum::serve(
                    peer_listener,
                    peer_router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(shutdown_signal())
                .await;
            }));
        }
    }

    if cfg.run_mode.runs_monitor() && cfg.monitor_port > 0 && (!cfg.run_mode.runs_gateway() || cfg.monitor_port != cfg.port) {
        let mon_router = build_ops_router(ops.clone());
        let mon_addr: SocketAddr = format!("{}:{}", cfg.monitor_host, cfg.monitor_port).parse()?;
        let (mon_listener, mon_rp) = bind_reuseport_listener_checked(mon_addr)?;
        info!(
            "[{}] v{} ops-monitor listening on http://{} (reuseport={})",
            SERVICE_NAME, SERVICE_VERSION, mon_addr, mon_rp
        );

        join_handles.push(tokio::spawn(async move {
            let _ = axum::serve(
                mon_listener,
                mon_router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await;
        }));
    }

    for h in join_handles {
        let _ = h.await;
    }

    // Wait for all accepted background async image tasks to complete & flush to disk before exiting
    let in_flight_bg = gw_state.tasks.active_background_jobs();
    if in_flight_bg > 0 {
        info!(
            "[{}] Draining {} in-flight background async task(s) before exit (timeout 600s)...",
            SERVICE_NAME, in_flight_bg
        );
        let remaining = gw_state
            .tasks
            .wait_for_drain(std::time::Duration::from_secs(600))
            .await;
        if remaining == 0 {
            info!("[{}] All background async tasks drained cleanly.", SERVICE_NAME);
        } else {
            tracing::warn!(
                "[{}] Shutdown timeout reached with {} background async task(s) still running.",
                SERVICE_NAME,
                remaining
            );
        }
    }

    ops.save_runtime_snapshots();
    Ok(())
}

async fn direct_peer_guard_middleware(
    State(cfg): State<Arc<AppConfig>>,
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let ip = remote_addr.ip();
    if !cfg.is_allowed_direct_peer_ip(ip) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": { "message": "Forbidden direct peer IP" } })),
        )
            .into_response();
    }
    req.extensions_mut().insert(aigate::relay::TrustedDirectPeer(ip));
    let site_hdr = cfg.header_site();
    if !req.headers().contains_key(site_hdr.as_str()) && !req.headers().contains_key("x-site") {
        let site_tag = cfg.classify_peer_site(ip);
        if let Ok(hn) = axum::http::header::HeaderName::from_bytes(site_hdr.as_bytes()) {
            req.headers_mut().insert(hn, HeaderValue::from_static(site_tag));
        }
        req.headers_mut()
            .insert("x-site", HeaderValue::from_static(site_tag));
    }
    next.run(req).await
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
