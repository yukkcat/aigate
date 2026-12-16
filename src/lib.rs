pub mod config;
pub mod media;
pub mod moderation;
pub mod ops;
pub mod r2;
pub mod relay;
pub mod rules;
pub mod tasks;

use anyhow::Result;
use axum::extract::DefaultBodyLimit;
use axum::Router;
use ops::{build_ops_router, OpsState};
use relay::{handle_gateway_entry, GatewayState, MAX_BODY_BYTES};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tower_http::limit::RequestBodyLimitLayer;

pub fn build_full_gateway_router(gw_state: GatewayState, ops: Arc<OpsState>) -> Router {
    Router::new()
        .fallback(handle_gateway_entry)
        .with_state(gw_state)
        .merge(build_ops_router(ops))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
}

/// Binds a non-blocking TCP listener with `SO_REUSEADDR` and (on Unix for fixed ports) `SO_REUSEPORT`
/// plus a 4096 accept backlog, returning both the listener and whether `SO_REUSEPORT` was actually enabled.
pub fn bind_reuseport_listener_checked(addr: SocketAddr) -> Result<(TcpListener, bool)> {
    let domain = if addr.is_ipv4() {
        socket2::Domain::IPV4
    } else {
        socket2::Domain::IPV6
    };
    let socket = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    socket.set_reuse_address(true)?;
    #[allow(unused_mut)]
    let mut reuseport_enabled = false;
    #[cfg(unix)]
    if addr.port() != 0 {
        match socket.set_reuse_port(true) {
            Ok(()) => reuseport_enabled = true,
            Err(e) => tracing::warn!("[net] SO_REUSEPORT unavailable on {}: {}", addr, e),
        }
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    socket.listen(4096)?;
    let std_listener: std::net::TcpListener = socket.into();
    Ok((TcpListener::from_std(std_listener)?, reuseport_enabled))
}

pub fn bind_reuseport_listener(addr: SocketAddr) -> Result<TcpListener> {
    bind_reuseport_listener_checked(addr).map(|(l, _)| l)
}

