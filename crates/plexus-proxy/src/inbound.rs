//! Inbound listener: mesh mTLS termination with ALPN detection, STRICT or PERMISSIVE.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use plexus_identity::{MESH_ALPN, MESH_H2_ALPN, peer_identity};
use rustls::server::{Accepted, Acceptor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::StartHandshake;

use crate::ProxyState;
use crate::config::{ListenerCfg, MtlsMode};
use crate::inbound_http::Protocol;
use crate::listener::original_dst;
use crate::metrics::TcpLabels;

/// How long to wait for the client's first bytes before treating the
/// connection as plaintext (server-first protocols in PERMISSIVE mode).
const SNIFF_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SNIFF: usize = 64 * 1024;
const TLS_HANDSHAKE_RECORD: u8 = 0x16;

pub enum Sniffed {
    /// A TLS ClientHello offering the mesh ALPN.
    Mesh(Box<Accepted>),
    /// Anything else; `.0` holds the bytes already read.
    Other(Vec<u8>),
}

/// Read until the ClientHello is complete or the traffic is clearly not mesh TLS.
pub async fn sniff(stream: &mut TcpStream) -> std::io::Result<Sniffed> {
    let deadline = tokio::time::Instant::now() + SNIFF_TIMEOUT;
    let mut buf = Vec::new();
    let mut acceptor = Acceptor::default();
    let mut chunk = [0u8; 4096];
    loop {
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Err(_) => return Ok(Sniffed::Other(buf)),
            Ok(r) => r?,
        };
        if n == 0 {
            return Ok(Sniffed::Other(buf));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf[0] != TLS_HANDSHAKE_RECORD {
            return Ok(Sniffed::Other(buf));
        }
        let mut rd = &chunk[..n];
        while !rd.is_empty() {
            // Not parseable as TLS records: relay it as other traffic.
            if !matches!(acceptor.read_tls(&mut rd), Ok(n) if n > 0) {
                return Ok(Sniffed::Other(buf));
            }
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => {
                let mesh = accepted
                    .client_hello()
                    .alpn()
                    .is_some_and(|mut protos| protos.any(|p| p == MESH_ALPN));
                return Ok(if mesh {
                    Sniffed::Mesh(Box::new(accepted))
                } else {
                    Sniffed::Other(buf)
                });
            }
            Ok(None) if buf.len() < MAX_SNIFF => {}
            _ => return Ok(Sniffed::Other(buf)),
        }
    }
}

pub(crate) fn count(state: &ProxyState, listener: &str, mtls: &str, peer: &str) {
    state
        .metrics
        .tcp_connections
        .get_or_create(&TcpLabels {
            listener: listener.to_owned(),
            mtls: mtls.to_owned(),
            peer_identity: peer.to_owned(),
        })
        .inc();
}

pub async fn handle(
    state: &Arc<ProxyState>,
    cfg: &ListenerCfg,
    target_port: Option<u16>,
    mut stream: TcpStream,
) {
    let Some(port) = target_port.or_else(|| original_dst(&stream).map(|a| a.port())) else {
        tracing::debug!(listener = %cfg.name, "no target port; closing");
        return;
    };
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // Subscribe before reading the config, so a change made after this point
    // always triggers a re-check of the connection.
    let changes = state.config_changes();
    let snapshot = state.config.load_full();
    let mode = snapshot.inbound.mtls_mode;
    let policies = &snapshot.inbound.access_policies;
    // HTTP ports with request-level rules or JWT issuers are checked per request.
    let per_request = snapshot.inbound.checks_requests(port);
    let conn = |peer: Option<&str>| crate::inbound_http::Conn {
        listener: cfg.name.clone(),
        peer: peer.map(str::to_owned),
        port,
    };
    let denied = |peer: Option<&str>| match crate::authz::authorize(policies, peer, port, None) {
        Ok(()) => false,
        Err(reason) => {
            state
                .metrics
                .authz_denied
                .get_or_create(&crate::metrics::ListenerLabels {
                    listener: cfg.name.clone(),
                })
                .inc();
            tracing::debug!(listener = %cfg.name, peer = peer.unwrap_or(""), port, %reason, "connection refused by policy");
            true
        }
    };
    let sniffed = match sniff(&mut stream).await {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(error = %e, "inbound sniff failed");
            return;
        }
    };
    match sniffed {
        Sniffed::Mesh(accepted) => {
            let tls = StartHandshake::from_parts(*accepted, stream)
                .into_stream(state.inbound_tls.clone())
                .await;
            let mut tls = match tls {
                Ok(t) => t,
                Err(e) => {
                    count(state, &cfg.name, "rejected", "");
                    tracing::debug!(error = %e, "inbound mTLS handshake failed");
                    return;
                }
            };
            state.metrics.handshake(&cfg.name, tls.get_ref().1);
            let peer = peer_identity(tls.get_ref().1).unwrap_or_default();
            count(state, &cfg.name, "true", &peer);
            let peer = Some(peer.as_str()).filter(|p| !p.is_empty());
            let between_proxies = tls.get_ref().1.alpn_protocol() == Some(MESH_H2_ALPN);
            if !per_request && denied(peer) {
                return;
            }
            if per_request || between_proxies {
                let protocol = if between_proxies {
                    Protocol::BetweenProxies
                } else {
                    Protocol::Auto
                };
                crate::inbound_http::serve(state.clone(), conn(peer), tls, protocol, changes).await;
                return;
            }
            if let Ok(mut app) = TcpStream::connect(target).await {
                let at_accept = (port, per_request);
                relay(
                    state, &cfg.name, peer, at_accept, changes, &mut tls, &mut app,
                )
                .await;
            }
        }
        Sniffed::Other(_) if mode == MtlsMode::Strict => {
            count(state, &cfg.name, "rejected", "");
            tracing::debug!(listener = %cfg.name, "plaintext rejected in STRICT mode");
        }
        Sniffed::Other(buf) => {
            count(state, &cfg.name, "false", "");
            // Application TLS cannot be parsed, so it gets the per-connection check.
            if per_request && buf.first() != Some(&TLS_HANDSHAKE_RECORD) {
                let io = crate::inbound_http::Rewind::new(buf, stream);
                crate::inbound_http::serve(state.clone(), conn(None), io, Protocol::Auto, changes)
                    .await;
                return;
            }
            if denied(None) {
                return;
            }
            if let Ok(mut app) = TcpStream::connect(target).await
                && app.write_all(&buf).await.is_ok()
            {
                let at_accept = (port, per_request);
                relay(
                    state,
                    &cfg.name,
                    None,
                    at_accept,
                    changes,
                    &mut stream,
                    &mut app,
                )
                .await;
            }
        }
    }
}

/// Relay until either side closes, or until a new config no longer admits this
/// connection (an access policy now refuses it, or plaintext under STRICT), or
/// its port is now checked per request, so the client reconnects and gets that.
pub(crate) async fn relay<A, B>(
    state: &ProxyState,
    listener: &str,
    peer: Option<&str>,
    (port, checked_per_request): (u16, bool),
    mut changes: tokio::sync::watch::Receiver<u64>,
    a: &mut A,
    b: &mut B,
) where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let revoked = async {
        while changes.changed().await.is_ok() {
            let snapshot = state.config.load();
            if !checked_per_request && snapshot.inbound.checks_requests(port) {
                tracing::debug!(
                    listener,
                    port,
                    "open connection closed: requests are now checked"
                );
                return;
            }
            let plaintext_refused =
                peer.is_none() && snapshot.inbound.mtls_mode == MtlsMode::Strict;
            let refused =
                crate::authz::authorize(&snapshot.inbound.access_policies, peer, port, None).err();
            if plaintext_refused || refused.is_some() {
                state
                    .metrics
                    .authz_denied
                    .get_or_create(&crate::metrics::ListenerLabels {
                        listener: listener.to_owned(),
                    })
                    .inc();
                tracing::debug!(
                    listener,
                    peer = peer.unwrap_or(""),
                    port,
                    "open connection closed after config change"
                );
                return;
            }
        }
        std::future::pending::<()>().await;
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(a, b) => {}
        () = revoked => {}
    }
}
