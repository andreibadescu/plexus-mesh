//! Listener accept loops and per-connection dispatch.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::config::{ListenerCfg, ListenerKind, OutboundTarget};
use crate::http::{self, HttpCtx};
use crate::metrics::TcpLabels;
use crate::{ProxyState, inbound};

pub fn spawn(
    state: Arc<ProxyState>,
    listener: TcpListener,
    cfg: Arc<ArcSwap<ListenerCfg>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    let _ = stream.set_nodelay(true);
                    let state = state.clone();
                    let cfg = cfg.load_full();
                    tokio::spawn(async move { dispatch(state, cfg, stream).await });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    })
}

async fn dispatch(state: Arc<ProxyState>, cfg: Arc<ListenerCfg>, stream: TcpStream) {
    match &cfg.kind {
        ListenerKind::Http { route_table } => {
            let ctx = Arc::new(HttpCtx {
                listener: cfg.name.clone(),
                route_table: route_table.clone(),
            });
            http::serve(state, ctx, stream).await;
        }
        ListenerKind::Tcp { cluster } => tcp_to_cluster(&state, &cfg.name, cluster, stream).await,
        ListenerKind::OutboundCapture => outbound(state, &cfg, stream).await,
        ListenerKind::Inbound { target_port } => {
            inbound::handle(&state, &cfg, *target_port, stream).await
        }
    }
}

/// Destination before iptables REDIRECT (Linux only).
pub fn original_dst(stream: &TcpStream) -> Option<SocketAddr> {
    #[cfg(target_os = "linux")]
    {
        let sock = socket2::SockRef::from(stream);
        let addr = if stream.local_addr().ok()?.is_ipv6() {
            sock.original_dst_v6()
        } else {
            sock.original_dst_v4()
        };
        addr.ok()?.as_socket()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = stream;
        None
    }
}

async fn outbound(state: Arc<ProxyState>, cfg: &ListenerCfg, stream: TcpStream) {
    let Some(dst) = original_dst(&stream) else {
        tracing::debug!(listener = %cfg.name, "no original destination; closing");
        return;
    };
    if stream.local_addr().ok() == Some(dst) {
        // Connected straight to the capture port: forwarding would loop.
        return;
    }
    let target = state.config.load().outbound.get(&dst).cloned();
    match target {
        Some(OutboundTarget::Http { route_table }) => {
            let ctx = Arc::new(HttpCtx {
                listener: cfg.name.clone(),
                route_table,
            });
            http::serve(state, ctx, stream).await;
        }
        Some(OutboundTarget::Tcp { cluster }) => {
            tcp_to_cluster(&state, &cfg.name, &cluster, stream).await
        }
        None => passthrough(&state, &cfg.name, dst, stream).await,
    }
}

fn count(state: &ProxyState, listener: &str, mtls: bool, peer: &str) {
    state
        .metrics
        .tcp_connections
        .get_or_create(&TcpLabels {
            listener: listener.to_owned(),
            mtls: mtls.to_string(),
            peer_identity: peer.to_owned(),
        })
        .inc();
}

async fn tcp_to_cluster(state: &ProxyState, listener: &str, cluster: &str, mut stream: TcpStream) {
    let Some(cluster) = state.clusters.get(cluster) else {
        return;
    };
    let Some(ep) = cluster.pick(None) else {
        return;
    };
    match cluster.connect(&ep).await {
        Ok(mut upstream) => {
            cluster.record(&ep, true);
            count(state, listener, ep.is_mtls(), "");
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
        }
        Err(e) => {
            cluster.record(&ep, false);
            tracing::debug!(error = %e, "tcp upstream connect failed");
        }
    }
}

async fn passthrough(state: &ProxyState, listener: &str, dst: SocketAddr, mut stream: TcpStream) {
    let connect = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(dst)).await;
    match connect {
        Ok(Ok(mut upstream)) => {
            count(state, listener, false, "");
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
        }
        _ => tracing::debug!(%dst, "passthrough connect failed"),
    }
}
