//! Inbound listener: mesh mTLS termination with ALPN detection, STRICT or PERMISSIVE.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use plexus_identity::{MESH_ALPN, peer_identity};
use rustls::server::{Accepted, Acceptor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::StartHandshake;

use crate::ProxyState;
use crate::config::{ListenerCfg, MtlsMode};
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

fn count(state: &ProxyState, listener: &str, mtls: &str, peer: &str) {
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
    state: &ProxyState,
    cfg: &ListenerCfg,
    target_port: Option<u16>,
    mut stream: TcpStream,
) {
    let Some(port) = target_port.or_else(|| original_dst(&stream).map(|a| a.port())) else {
        tracing::debug!(listener = %cfg.name, "no target port; closing");
        return;
    };
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mode = state.config.load().inbound.mtls_mode;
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
            let peer = peer_identity(tls.get_ref().1).unwrap_or_default();
            count(state, &cfg.name, "true", &peer);
            if let Ok(mut app) = TcpStream::connect(target).await {
                let _ = tokio::io::copy_bidirectional(&mut tls, &mut app).await;
            }
        }
        Sniffed::Other(_) if mode == MtlsMode::Strict => {
            count(state, &cfg.name, "rejected", "");
            tracing::debug!(listener = %cfg.name, "plaintext rejected in STRICT mode");
        }
        Sniffed::Other(buf) => {
            count(state, &cfg.name, "false", "");
            if let Ok(mut app) = TcpStream::connect(target).await
                && app.write_all(&buf).await.is_ok()
            {
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut app).await;
            }
        }
    }
}
