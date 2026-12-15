//! Listener accept loops and per-connection dispatch.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use crate::config::{Config, ListenerCfg, ListenerKind, OutboundTarget};
use crate::http::{self, HttpCtx};
use crate::metrics::{ListenerLabels, TcpLabels};
use crate::{ProxyState, inbound};

pub fn spawn(
    state: Arc<ProxyState>,
    listener: TcpListener,
    cfg: Arc<ArcSwap<ListenerCfg>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // Gateway connections each hold a slot for their whole life.
        let slots = Arc::new(Semaphore::new(state.gateway_limits.max_connections));
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    let cfg = cfg.load_full();
                    let slot = if matches!(cfg.kind, ListenerKind::Gateway { .. }) {
                        let Ok(slot) = slots.clone().try_acquire_owned() else {
                            state
                                .metrics
                                .connections_overflow
                                .get_or_create(&ListenerLabels {
                                    listener: cfg.name.clone(),
                                })
                                .inc();
                            tracing::debug!(listener = %cfg.name, %peer, "connection cap reached; closing");
                            continue;
                        };
                        Some(slot)
                    } else {
                        None
                    };
                    let _ = stream.set_nodelay(true);
                    let state = state.clone();
                    tokio::spawn(async move {
                        dispatch(state, cfg, stream, peer).await;
                        drop(slot);
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    })
}

async fn dispatch(
    state: Arc<ProxyState>,
    cfg: Arc<ListenerCfg>,
    stream: TcpStream,
    peer: SocketAddr,
) {
    match &cfg.kind {
        ListenerKind::Http { route_table } => {
            let ctx = Arc::new(HttpCtx {
                listener: cfg.name.clone(),
                route_table: route_table.clone(),
                edge: None,
            });
            http::serve(state, ctx, stream).await;
        }
        ListenerKind::Tcp { cluster } => tcp_to_cluster(&state, &cfg.name, cluster, stream).await,
        ListenerKind::OutboundCapture => outbound(state, &cfg, stream).await,
        ListenerKind::Inbound { target_port } => {
            inbound::handle(&state, &cfg, *target_port, stream).await
        }
        ListenerKind::Gateway { route_table, tls } => {
            crate::gateway::serve(
                state.clone(),
                &cfg,
                route_table,
                tls.as_deref(),
                stream,
                peer,
            )
            .await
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

/// Where a captured connection goes.
#[derive(Debug, PartialEq, Eq)]
pub enum CaptureRoute {
    Service(OutboundTarget),
    MeshEndpoint(Vec<String>),
    Passthrough,
}

/// Service VIPs first, then meshed pod addresses, then plain passthrough.
pub fn capture_route(cfg: &Config, dst: SocketAddr) -> CaptureRoute {
    if let Some(t) = cfg.outbound.get(&dst) {
        CaptureRoute::Service(t.clone())
    } else if let Some(ids) = cfg.mesh_endpoints.get(&dst) {
        CaptureRoute::MeshEndpoint(ids.clone())
    } else {
        CaptureRoute::Passthrough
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
    let route = capture_route(&state.config.load(), dst);
    match route {
        CaptureRoute::Service(OutboundTarget::Http { route_table }) => {
            let ctx = Arc::new(HttpCtx {
                listener: cfg.name.clone(),
                route_table,
                edge: None,
            });
            http::serve(state, ctx, stream).await;
        }
        CaptureRoute::Service(OutboundTarget::Tcp { cluster }) => {
            tcp_to_cluster(&state, &cfg.name, &cluster, stream).await
        }
        CaptureRoute::MeshEndpoint(ids) => {
            mesh_endpoint(&state, &cfg.name, dst, &ids, stream).await
        }
        CaptureRoute::Passthrough => passthrough(&state, &cfg.name, dst, stream).await,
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

/// L4 mesh mTLS to a meshed pod the client dialled directly.
async fn mesh_endpoint(
    state: &ProxyState,
    listener: &str,
    dst: SocketAddr,
    ids: &[String],
    mut stream: TcpStream,
) {
    let tls = match state.client_tls(ids) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "no client TLS config");
            return;
        }
    };
    let connect = async {
        let tcp = TcpStream::connect(dst).await?;
        let _ = tcp.set_nodelay(true);
        tokio_rustls::TlsConnector::from(tls)
            .connect(
                rustls::pki_types::ServerName::IpAddress(dst.ip().into()),
                tcp,
            )
            .await
    };
    match tokio::time::timeout(Duration::from_secs(10), connect).await {
        Ok(Ok(mut upstream)) => {
            count(state, listener, true, "");
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
        }
        Ok(Err(e)) => tracing::debug!(%dst, error = %e, "mesh endpoint connect failed"),
        Err(_) => tracing::debug!(%dst, "mesh endpoint connect timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_order_service_then_mesh_endpoint_then_passthrough() {
        let vip: SocketAddr = "10.96.0.10:8080".parse().unwrap();
        let pod: SocketAddr = "10.244.0.8:8080".parse().unwrap();
        let mut cfg = Config::default();
        let svc = OutboundTarget::Http {
            route_table: "outbound|8080".into(),
        };
        cfg.outbound.insert(vip, svc.clone());
        let ids = vec!["spiffe://cluster.local/ns/demo/sa/echo".to_string()];
        cfg.mesh_endpoints.insert(pod, ids.clone());
        assert_eq!(capture_route(&cfg, vip), CaptureRoute::Service(svc));
        assert_eq!(
            capture_route(&cfg, pod),
            CaptureRoute::MeshEndpoint(ids.clone())
        );
        assert_eq!(
            capture_route(&cfg, "1.1.1.1:443".parse().unwrap()),
            CaptureRoute::Passthrough
        );
        // A VIP wins even if the same address were also listed as an endpoint.
        cfg.mesh_endpoints.insert(vip, ids);
        assert!(matches!(capture_route(&cfg, vip), CaptureRoute::Service(_)));
    }
}
