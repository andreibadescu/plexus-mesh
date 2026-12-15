//! The node proxy of ambient mode. It carries the TCP connections of the
//! ambient workloads of one node, each with its own certificate, config and
//! source address, without a sidecar in the pod.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use arc_swap::ArcSwap;
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use plexus_api::v1::discovery_client::DiscoveryClient;
use plexus_api::v1::{self as pb, DiscoveryRequest, Node, ProxyRole};
use plexus_identity::{CertStore, peer_identity};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_rustls::StartHandshake;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;

use crate::cluster::Body;
use crate::config::MtlsMode;
use crate::control::{self, MAX_BACKOFF, MIN_BACKOFF, TokenSource};
use crate::dial::Source;
use crate::http::local_reply;
use crate::inbound::{Sniffed, count, relay, sniff};
use crate::metrics::{ListenerLabels, Metrics};
use crate::{PodRef, ProxyState, StateOptions};

/// Where an ambient pod's wait container connects. The address is never
/// local, so the connection goes through the node's routing; once the pod is
/// captured, the node proxy answers [`WAIT_REPLY`] when it serves the pod.
pub const WAIT_PROBE: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 7, 127)), 15008);
/// The node proxy's answer to the wait probe of a serving workload.
pub const WAIT_REPLY: &[u8] = b"serving\n";

/// Which side of a workload a listener's connections are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Connections from a workload of the node, identified by their source.
    Outbound,
    /// Connections to a workload of the node, identified by their destination.
    Inbound,
}

/// A listener of the node proxy. Every connection it accepts is treated as
/// captured on its way to `original_dst`, from the connection's source; without
/// `original_dst`, on its way to its local address (a transparent listener
/// that capture rules deliver connections to).
#[derive(Debug, Clone)]
pub struct NodeListener {
    pub name: String,
    pub addr: SocketAddr,
    pub direction: Direction,
    pub original_dst: Option<SocketAddr>,
}

/// Installs the node's capture for the addresses of its ambient workloads.
pub trait Capture: Send + Sync {
    /// Capture exactly `addresses`, replacing what was captured before.
    fn apply(&self, addresses: &[IpAddr]) -> Result<()>;
}

#[derive(Clone)]
pub struct NodeOptions {
    /// The node's name, for logs and the proxy id; the control plane takes the
    /// node from the token.
    pub node_name: String,
    /// `https://host:port` of the control plane.
    pub control_plane: String,
    /// DNS name in the control plane's serving certificate.
    pub control_plane_name: String,
    /// Root that signed the control plane's certificate and the mesh's.
    pub ca_root_pem: String,
    /// The node proxy's own token, bound to its node.
    pub token: TokenSource,
    pub trust_domain: String,
    pub admin_addr: SocketAddr,
    pub cert_ttl: Duration,
    pub listeners: Vec<NodeListener>,
    /// Listen and connect with transparent sockets, so that connections keep
    /// pod addresses that are not the node's own.
    pub transparent: bool,
    /// Applied with the addresses of each workload list, before it is served.
    pub capture: Option<Arc<dyn Capture>>,
}

impl std::fmt::Debug for NodeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeOptions")
            .field("node_name", &self.node_name)
            .field("control_plane", &self.control_plane)
            .field("listeners", &self.listeners)
            .field("transparent", &self.transparent)
            .field("capture", &self.capture.is_some())
            .finish_non_exhaustive()
    }
}

/// Aborts a task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// An ambient workload of the node, with its own proxy state.
struct Workload {
    pod: PodRef,
    service_account: String,
    state: Arc<ProxyState>,
    /// Set when the workload leaves the node: its connections close.
    retired: watch::Sender<bool>,
    _task: AbortOnDrop,
}

impl Workload {
    /// Whether the workload has a certificate and an applied config.
    fn serving(&self) -> bool {
        self.state.is_ready() && self.state.certs.cert().is_some()
    }

    fn identity(&self) -> Option<String> {
        self.state.certs.cert().map(|c| c.identity.to_string())
    }

    fn retire(&self) {
        self.retired.send_replace(true);
    }
}

/// Resolves once the workload behind `rx` has left the node.
async fn retired(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// The running node proxy.
pub struct NodeProxy {
    opts: NodeOptions,
    channel: Channel,
    metrics: Arc<Metrics>,
    /// Workloads by address.
    workloads: ArcSwap<HashMap<IpAddr, Arc<Workload>>>,
    version: ArcSwap<String>,
    /// The workload list has been received at least once.
    listed: AtomicBool,
}

impl NodeProxy {
    fn new(opts: NodeOptions) -> Result<Arc<Self>> {
        let channel = control::channel(
            &opts.control_plane,
            &opts.control_plane_name,
            &opts.ca_root_pem,
        )?;
        Ok(Arc::new(Self {
            opts,
            channel,
            metrics: Arc::new(Metrics::default()),
            workloads: ArcSwap::from_pointee(HashMap::new()),
            version: ArcSwap::from_pointee(String::new()),
            listed: AtomicBool::new(false),
        }))
    }

    /// Start a proxy state, certificate and config stream for one workload.
    fn start(&self, pod: PodRef, address: IpAddr, service_account: String) -> Result<Workload> {
        let certs = CertStore::new(&self.opts.trust_domain);
        certs.set_trust_bundle(&self.opts.ca_root_pem)?;
        let state = ProxyState::with_options(
            certs,
            StateOptions {
                metrics: Some(self.metrics.clone()),
                source: Source::bound(address, self.opts.transparent),
                pod: Some(pod.clone()),
                ..Default::default()
            },
        )?;
        let node = Node {
            id: format!("{}.{}", pod.name, pod.namespace),
            namespace: pod.namespace.clone(),
            pod_name: pod.name.clone(),
            pod_ip: address.to_string(),
            role: ProxyRole::AmbientWorkload.into(),
            ..Default::default()
        };
        let (channel, token, ttl) = (
            self.channel.clone(),
            self.opts.token.clone(),
            self.opts.cert_ttl,
        );
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            control::first_cert(&task_state, &channel, &token, ttl).await;
            let _rotate = AbortOnDrop(tokio::spawn(control::rotate(
                task_state.clone(),
                channel.clone(),
                token.clone(),
                ttl,
            )));
            control::discovery(task_state, channel, token, node).await;
        });
        tracing::info!(pod = %format!("{}/{}", pod.namespace, pod.name), %address, "ambient workload added");
        Ok(Workload {
            pod,
            service_account,
            state,
            retired: watch::channel(false).0,
            _task: AbortOnDrop(task),
        })
    }

    /// The workloads of `list`: unchanged ones kept, new ones started.
    fn prepare(&self, list: &[pb::AmbientWorkload]) -> Result<HashMap<IpAddr, Arc<Workload>>> {
        let current = self.workloads.load_full();
        let mut next = HashMap::new();
        for w in list {
            let address: IpAddr = w
                .address
                .parse()
                .with_context(|| format!("workload {}/{}: address", w.namespace, w.pod_name))?;
            let pod = PodRef {
                namespace: w.namespace.clone(),
                name: w.pod_name.clone(),
            };
            let kept = current
                .get(&address)
                .filter(|c| c.pod == pod && c.service_account == w.service_account);
            let workload = match kept {
                Some(c) => c.clone(),
                None => Arc::new(self.start(pod, address, w.service_account.clone())?),
            };
            if next.insert(address, workload).is_some() {
                return Err(anyhow!("two workloads have the address {address}"));
            }
        }
        Ok(next)
    }

    /// Serve `next`, and retire the workloads that are not in it, which
    /// closes their connections.
    fn commit(&self, next: HashMap<IpAddr, Arc<Workload>>) {
        let current = self.workloads.swap(Arc::new(next));
        let next = self.workloads.load();
        for (address, w) in current.iter() {
            if next.get(address).is_none_or(|n| !Arc::ptr_eq(n, w)) {
                w.retire();
                tracing::info!(pod = %format!("{}/{}", w.pod.namespace, w.pod.name), %address, "ambient workload removed");
            }
        }
    }

    /// Make the served workloads those of `list`: capture their addresses,
    /// keep unchanged workloads, start new ones and retire the rest.
    async fn reconcile(&self, list: &[pb::AmbientWorkload]) -> Result<()> {
        let next = self.prepare(list)?;
        if let Some(capture) = self.opts.capture.clone() {
            let mut addresses: Vec<IpAddr> = next.keys().copied().collect();
            addresses.sort_unstable();
            tokio::task::spawn_blocking(move || capture.apply(&addresses))
                .await
                .context("capture task")?
                .context("install capture")?;
        }
        self.commit(next);
        Ok(())
    }

    fn serving(&self, address: IpAddr) -> Option<Arc<Workload>> {
        self.workloads
            .load()
            .get(&address)
            .filter(|w| w.serving())
            .cloned()
    }

    fn closed(&self, listener: &str, reason: &str, src: SocketAddr, dst: SocketAddr) {
        self.metrics
            .node_unknown
            .get_or_create(&ListenerLabels {
                listener: listener.to_owned(),
            })
            .inc();
        tracing::debug!(listener, %src, %dst, reason, "connection closed");
    }

    /// Run `conn` until it ends or one of the workloads it carries leaves the
    /// node.
    async fn until_retired(
        &self,
        listener: &str,
        workloads: (&Workload, Option<&Workload>),
        conn: impl Future<Output = ()>,
    ) {
        let first = retired(workloads.0.retired.subscribe());
        let second = workloads.1.map(|w| retired(w.retired.subscribe()));
        let second = async move {
            match second {
                Some(s) => s.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = conn => {}
            () = first => self.count_retired(listener),
            () = second => self.count_retired(listener),
        }
    }

    fn count_retired(&self, listener: &str) {
        self.metrics
            .node_retired
            .get_or_create(&ListenerLabels {
                listener: listener.to_owned(),
            })
            .inc();
        tracing::debug!(listener, "connection closed: its workload left the node");
    }

    /// A connection from a workload: the wait probe, to another workload of
    /// the node in process, anything else as the workload's captured outbound
    /// traffic.
    async fn outbound(
        &self,
        listener: &str,
        src: SocketAddr,
        dst: SocketAddr,
        mut stream: TcpStream,
    ) {
        if dst == WAIT_PROBE {
            if self.serving(src.ip()).is_some() {
                let _ = stream.write_all(WAIT_REPLY).await;
                let _ = stream.shutdown().await;
            }
            return;
        }
        let Some(from) = self.serving(src.ip()) else {
            return self.closed(listener, "source is not a serving workload", src, dst);
        };
        if self.workloads.load().contains_key(&dst.ip()) {
            let (Some(to), Some(peer)) = (self.serving(dst.ip()), from.identity()) else {
                return self.closed(listener, "destination is not serving", src, dst);
            };
            let conn = deliver(
                &to.state,
                listener,
                src,
                dst,
                stream,
                Some(peer),
                self.opts.transparent,
            );
            return self.until_retired(listener, (&from, Some(&to)), conn).await;
        }
        let conn = crate::listener::route_captured(from.state.clone(), listener, dst, stream);
        self.until_retired(listener, (&from, None), conn).await;
    }

    /// A connection to a workload of the node.
    async fn inbound(&self, listener: &str, src: SocketAddr, dst: SocketAddr, stream: TcpStream) {
        let Some(to) = self.serving(dst.ip()) else {
            return self.closed(listener, "destination is not a serving workload", src, dst);
        };
        let conn = deliver(
            &to.state,
            listener,
            src,
            dst,
            stream,
            None,
            self.opts.transparent,
        );
        self.until_retired(listener, (&to, None), conn).await;
    }

    /// Follow the node's workload list, reconnecting with backoff.
    async fn watch(self: Arc<Self>) {
        let mut backoff = MIN_BACKOFF;
        loop {
            let received = match self.watch_once().await {
                Ok(received) => {
                    tracing::warn!("node stream closed");
                    received
                }
                Err((e, received)) => {
                    tracing::warn!(error = %format!("{e:#}"), "node stream failed");
                    received
                }
            };
            if received {
                backoff = MIN_BACKOFF;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// One node stream. Returns whether at least one response arrived.
    async fn watch_once(&self) -> Result<bool, (anyhow::Error, bool)> {
        let (tx, rx) = mpsc::channel(4);
        let node = Node {
            id: format!("node.{}", self.opts.node_name),
            role: ProxyRole::Node.into(),
            ..Default::default()
        };
        let first = DiscoveryRequest {
            node: Some(node),
            version_info: self.version.load().to_string(),
            ..Default::default()
        };
        tx.send(first)
            .await
            .map_err(|e| (anyhow!(e.to_string()), false))?;
        let mut req = tonic::Request::new(ReceiverStream::new(rx));
        self.opts
            .token
            .authorize(&mut req)
            .map_err(|e| (e, false))?;
        let mut stream = DiscoveryClient::new(self.channel.clone())
            .stream(req)
            .await
            .map_err(|e| (anyhow!(e), false))?
            .into_inner();
        let mut received = false;
        loop {
            let resp = match stream.message().await {
                Ok(Some(r)) => r,
                Ok(None) => return Ok(received),
                Err(e) => return Err((anyhow!(e), received)),
            };
            received = true;
            let result = match &resp.config {
                Some(cfg) => self.reconcile(&cfg.ambient_workloads).await,
                None => Err(anyhow!("node streams take complete configs")),
            };
            let reply = match result {
                Ok(()) => {
                    tracing::info!(version = %resp.version_info, "workload list applied");
                    self.version.store(Arc::new(resp.version_info.clone()));
                    self.listed.store(true, Ordering::Release);
                    DiscoveryRequest {
                        version_info: resp.version_info,
                        response_nonce: resp.nonce,
                        ..Default::default()
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "workload list rejected");
                    DiscoveryRequest {
                        version_info: self.version.load().to_string(),
                        response_nonce: resp.nonce,
                        error_detail: format!("{e:#}"),
                        ..Default::default()
                    }
                }
            };
            if tx.send(reply).await.is_err() {
                return Ok(received);
            }
        }
    }

    fn dump(&self) -> serde_json::Value {
        let mut workloads: Vec<_> = self
            .workloads
            .load()
            .iter()
            .map(|(address, w)| {
                serde_json::json!({
                    "namespace": w.pod.namespace,
                    "pod": w.pod.name,
                    "address": address.to_string(),
                    "identity": w.identity(),
                    "serial": w.state.certs.cert().map(|c| c.serial.clone()),
                    "version": w.state.version.load().as_str(),
                    "serving": w.serving(),
                })
            })
            .collect();
        workloads.sort_by_key(|w| (w["namespace"].to_string(), w["pod"].to_string()));
        serde_json::json!({
            "node": self.opts.node_name,
            "version": self.version.load().as_str(),
            "workloads": workloads,
        })
    }
}

/// Deliver a connection for `dst`, a workload of the node, after the
/// workload's checks: from another workload of the node with its identity
/// `local_peer`, or from anywhere else, sniffed for mesh mTLS. The connection
/// to the workload comes from the client's address.
async fn deliver(
    state: &Arc<ProxyState>,
    listener: &str,
    src: SocketAddr,
    dst: SocketAddr,
    mut stream: TcpStream,
    local_peer: Option<String>,
    transparent: bool,
) {
    let port = dst.port();
    // Subscribe before reading the config, so that any later change re-checks.
    let changes = state.config_changes();
    let snapshot = state.config.load_full();
    let denied = |peer: Option<&str>| match crate::authz::authorize(
        &snapshot.inbound.access_policies,
        peer,
        port,
        None,
    ) {
        Ok(()) => false,
        Err(reason) => {
            state
                .metrics
                .authz_denied
                .get_or_create(&ListenerLabels {
                    listener: listener.to_owned(),
                })
                .inc();
            tracing::debug!(listener, peer = peer.unwrap_or(""), %dst, %reason, "connection refused by policy");
            true
        }
    };
    let connect = || crate::dial::connect(Source::bound(src.ip(), transparent), dst);
    if let Some(peer) = local_peer {
        count(state, listener, "local", &peer);
        if denied(Some(&peer)) {
            return;
        }
        if let Ok(mut app) = connect().await {
            relay(
                state,
                listener,
                Some(&peer),
                (port, false),
                changes,
                &mut stream,
                &mut app,
            )
            .await;
        }
        return;
    }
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
                .into_stream(state.mesh_tls.clone())
                .await;
            let mut tls = match tls {
                Ok(t) => t,
                Err(e) => {
                    count(state, listener, "rejected", "");
                    tracing::debug!(error = %e, "inbound mTLS handshake failed");
                    return;
                }
            };
            state.metrics.handshake(listener, tls.get_ref().1);
            let peer = peer_identity(tls.get_ref().1).unwrap_or_default();
            count(state, listener, "true", &peer);
            let peer = Some(peer.as_str()).filter(|p| !p.is_empty());
            if denied(peer) {
                return;
            }
            if let Ok(mut app) = connect().await {
                relay(
                    state,
                    listener,
                    peer,
                    (port, false),
                    changes,
                    &mut tls,
                    &mut app,
                )
                .await;
            }
        }
        Sniffed::Other(_) if snapshot.inbound.mtls_mode == MtlsMode::Strict => {
            count(state, listener, "rejected", "");
            tracing::debug!(listener, %dst, "plaintext rejected in STRICT mode");
        }
        Sniffed::Other(buf) => {
            count(state, listener, "false", "");
            if denied(None) {
                return;
            }
            if let Ok(mut app) = connect().await
                && app.write_all(&buf).await.is_ok()
            {
                relay(
                    state,
                    listener,
                    None,
                    (port, false),
                    changes,
                    &mut stream,
                    &mut app,
                )
                .await;
            }
        }
    }
}

fn reply(status: StatusCode, content_type: &'static str, body: String) -> Response<Body> {
    let mut r = local_reply(status, "");
    *r.body_mut() = Full::new(Bytes::from(body))
        .map_err(|never| match never {})
        .boxed_unsync();
    r.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(content_type),
    );
    r
}

/// `/ready` once the workload list arrived, `/config_dump` with the
/// workloads, and `/stats/prometheus`.
async fn serve_admin(node: Arc<NodeProxy>, listener: TcpListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let node = node.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let node = node.clone();
                async move {
                    let resp = match req.uri().path() {
                        "/ready" if node.listed.load(Ordering::Acquire) => {
                            local_reply(StatusCode::OK, "ready")
                        }
                        "/ready" => local_reply(StatusCode::SERVICE_UNAVAILABLE, "not ready"),
                        "/config_dump" => {
                            reply(StatusCode::OK, "application/json", node.dump().to_string())
                        }
                        "/stats/prometheus" => {
                            reply(StatusCode::OK, "text/plain", node.metrics.encode())
                        }
                        _ => local_reply(StatusCode::NOT_FOUND, "not found"),
                    };
                    Ok::<_, Infallible>(resp)
                }
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}

fn spawn_listener(node: Arc<NodeProxy>, cfg: NodeListener, socket: TcpListener) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        loop {
            let (stream, src) = match socket.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let (node, cfg) = (node.clone(), cfg.clone());
            tokio::spawn(async move {
                let Some(dst) = cfg.original_dst.or_else(|| stream.local_addr().ok()) else {
                    return;
                };
                match cfg.direction {
                    Direction::Outbound => node.outbound(&cfg.name, src, dst, stream).await,
                    Direction::Inbound => node.inbound(&cfg.name, src, dst, stream).await,
                }
            });
        }
    }))
}

/// Run a node proxy until `shutdown` resolves.
pub async fn run(opts: NodeOptions, shutdown: impl Future<Output = ()>) -> Result<()> {
    let node = NodeProxy::new(opts)?;
    let admin = crate::admin::bind(node.opts.admin_addr).await?;
    let mut tasks = vec![AbortOnDrop(tokio::spawn(serve_admin(node.clone(), admin)))];
    for l in node.opts.listeners.clone() {
        let socket = crate::dial::listen(l.addr, node.opts.transparent)
            .with_context(|| format!("listener {}: bind {}", l.name, l.addr))?;
        tasks.push(spawn_listener(node.clone(), l, socket));
    }
    tasks.push(AbortOnDrop(tokio::spawn(node.clone().watch())));
    shutdown.await;
    tracing::info!(node = %node.opts.node_name, "node proxy shutting down");
    drop(tasks);
    node.workloads.store(Arc::new(HashMap::new()));
    Ok(())
}
