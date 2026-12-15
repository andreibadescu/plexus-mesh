//! Upstream clusters: endpoint selection, outlier ejection, circuit breaking,
//! connection pools and plain or mesh-mTLS connections.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use bytes::Bytes;
use http::header::HOST;
use http::uri::Authority;
use http::{Method, Uri, Version};
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use plexus_identity::CertStore;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;

use crate::config::{ClusterCfg, EndpointCfg, LbPolicy, UpstreamProtocol};
use crate::dial::Source;
use crate::metrics::{ClusterLabels, Metrics, OverflowLabels, UpstreamConnectionLabels};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = UnsyncBoxBody<Bytes, BoxError>;

pub trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

/// Longest header list on HTTP/2 between proxies: hyper's HTTP/1.1 read
/// buffer, so that what passes over HTTP/1.1 passes here too.
pub const MAX_HEADER_LIST_SIZE: u32 = 8192 + 4096 * 100;
/// Longest ejection, whatever the multiplier.
const MAX_EJECTION: Duration = Duration::from_secs(300);

/// A connection to send one request on.
enum Upstream {
    H1(http1::SendRequest<Body>),
    H2(http2::SendRequest<Body>),
}

/// The HTTP/2 target of an HTTP/1.1 request for HTTP/2 between proxies:
/// `http://<authority><path>`, where the authority is that of an absolute-form
/// target (RFC 9112, section 3.2.2), else the Host, else `upstream`. `None`
/// for what HTTP/2 cannot carry the same way: CONNECT, a target that is not a
/// path, more than one Host or a Host that is not a valid authority.
fn h2_target<B>(req: &Request<B>) -> Option<Uri> {
    if req.method() == Method::CONNECT {
        return None;
    }
    let path = req.uri().path_and_query()?;
    if !path.as_str().starts_with('/') {
        return None;
    }
    let mut hosts = req.headers().get_all(HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (_, Some(_)) => return None,
        _ if req.uri().authority().is_some() => req.uri().authority()?.as_str(),
        (None, None) => "upstream",
        (Some(h), None) => match h.to_str().ok()? {
            "" => "upstream",
            h => h,
        },
    };
    // HTTP/2 authorities carry no user information (RFC 9113, section 8.3.1).
    let authority: Authority = host.parse().ok().filter(|_| !host.contains('@'))?;
    Uri::builder()
        .scheme("http")
        .authority(authority)
        .path_and_query(path.clone())
        .build()
        .ok()
}

/// Rewrite an HTTP/1.1 request for HTTP/2 between proxies with `uri` from [`h2_target`].
fn into_h2<B>(req: Request<B>, uri: Uri) -> Request<B> {
    let (mut parts, body) = req.into_parts();
    parts.headers.remove(HOST);
    // HTTP/2 has no connection options; TE: trailers stays (RFC 9113, 8.2.2).
    parts.headers.remove(http::header::CONNECTION);
    parts.uri = uri;
    parts.version = Version::HTTP_2;
    Request::from_parts(parts, body)
}
/// How often a request waiting for a connection re-checks the idle pool.
const PENDING_POLL: Duration = Duration::from_millis(5);

#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    #[error("upstream connect failed: {0}")]
    Connect(String),
    #[error("circuit breaker open: {0}")]
    Overflow(&'static str),
    #[error("upstream reset: {0}")]
    Reset(String),
}

#[derive(Debug, Default)]
struct Ejection {
    until: Option<Instant>,
    times: u32,
}

pub struct EndpointState {
    pub cfg: EndpointCfg,
    /// Mesh mTLS offering [`plexus_identity::MESH_ALPN`] only.
    tls: Option<Arc<ClientConfig>>,
    /// Mesh mTLS also offering HTTP/2 between proxies, for HTTP/1.1 requests.
    http_tls: Option<Arc<ClientConfig>>,
    /// The endpoint's proxy answered an offer of HTTP/2 with HTTP/1.1.
    h1_peer: AtomicBool,
    active: AtomicU32,
    failures: AtomicU32,
    ejection: Mutex<Ejection>,
    h1_idle: Mutex<Vec<http1::SendRequest<Body>>>,
    h2: tokio::sync::Mutex<Option<http2::SendRequest<Body>>>,
}

impl std::fmt::Debug for EndpointState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointState")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl EndpointState {
    fn new(cfg: EndpointCfg, certs: &Arc<CertStore>) -> anyhow::Result<Self> {
        let (tls, http_tls) = if cfg.identities.is_empty() {
            (None, None)
        } else {
            (
                Some(plexus_identity::client_config(
                    certs,
                    cfg.identities.clone(),
                )?),
                Some(plexus_identity::http_client_config(
                    certs,
                    cfg.identities.clone(),
                )?),
            )
        };
        Ok(Self {
            cfg,
            tls,
            http_tls,
            h1_peer: AtomicBool::new(false),
            active: AtomicU32::new(0),
            failures: AtomicU32::new(0),
            ejection: Mutex::new(Ejection::default()),
            h1_idle: Mutex::new(Vec::new()),
            h2: tokio::sync::Mutex::new(None),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.cfg.addr
    }

    pub fn is_mtls(&self) -> bool {
        self.tls.is_some()
    }

    fn is_ejected(&self, now: Instant) -> bool {
        lock(&self.ejection).until.is_some_and(|u| u > now)
    }

    fn take_idle_h1(&self) -> Option<http1::SendRequest<Body>> {
        let mut idle = lock(&self.h1_idle);
        idle.retain(|s| !s.is_closed());
        let i = idle.iter().position(http1::SendRequest::is_ready)?;
        Some(idle.swap_remove(i))
    }
}

/// Counts in-flight requests on an endpoint for least-request balancing.
#[derive(Debug)]
pub struct ActiveGuard(Arc<EndpointState>);

impl ActiveGuard {
    pub fn new(ep: Arc<EndpointState>) -> Self {
        ep.active.fetch_add(1, Ordering::Relaxed);
        Self(ep)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Counters that survive config updates of the same cluster.
#[derive(Debug, Default)]
struct Shared {
    requests: AtomicU32,
    connections: AtomicU32,
    pending: AtomicU32,
    released: Notify,
}

/// Holds one of the cluster's `max_requests` slots.
#[derive(Debug)]
pub struct RequestGuard(Arc<Shared>);

impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.0.requests.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Holds one of the cluster's `max_connections` slots for a connection's lifetime.
#[derive(Debug)]
struct ConnSlot(Arc<Shared>);

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::AcqRel);
        self.0.released.notify_waiters();
    }
}

pub struct ClusterState {
    cfg: ArcSwap<ClusterCfg>,
    endpoints: ArcSwap<Vec<Arc<EndpointState>>>,
    rr: AtomicUsize,
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
    source: Source,
}

impl std::fmt::Debug for ClusterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterState")
            .field("cfg", &self.cfg.load())
            .finish_non_exhaustive()
    }
}

fn try_increment(counter: &AtomicU32, max: u32) -> bool {
    counter
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (max == 0 || n < max).then_some(n + 1)
        })
        .is_ok()
}

impl ClusterState {
    pub fn cfg(&self) -> Arc<ClusterCfg> {
        self.cfg.load_full()
    }

    fn name(&self) -> String {
        self.cfg.load().name.clone()
    }

    fn overflow(&self, kind: &'static str) -> UpstreamError {
        self.metrics
            .overflow
            .get_or_create(&OverflowLabels {
                cluster: self.name(),
                kind: kind.to_owned(),
            })
            .inc();
        UpstreamError::Overflow(kind)
    }

    /// Reserve a `max_requests` slot for one downstream request.
    pub fn start_request(&self) -> Result<RequestGuard, UpstreamError> {
        if try_increment(
            &self.shared.requests,
            self.cfg.load().circuit_breaker.max_requests,
        ) {
            Ok(RequestGuard(self.shared.clone()))
        } else {
            Err(self.overflow("requests"))
        }
    }

    /// Choose an endpoint, avoiding ejected ones and, if possible, `exclude`.
    pub fn pick(&self, exclude: Option<&SocketAddr>) -> Option<Arc<EndpointState>> {
        let all = self.endpoints.load();
        if all.is_empty() {
            return None;
        }
        let now = Instant::now();
        let healthy: Vec<&Arc<EndpointState>> = all.iter().filter(|e| !e.is_ejected(now)).collect();
        let preferred: Vec<&Arc<EndpointState>> = healthy
            .iter()
            .copied()
            .filter(|e| Some(&e.cfg.addr) != exclude)
            .collect();
        let candidates: Vec<&Arc<EndpointState>> = if !preferred.is_empty() {
            preferred
        } else if !healthy.is_empty() {
            healthy
        } else {
            // Panic mode: every endpoint is ejected, so use them all.
            all.iter().collect()
        };
        let n = candidates.len();
        let chosen = match self.cfg.load().lb {
            LbPolicy::RoundRobin => candidates[self.rr.fetch_add(1, Ordering::Relaxed) % n],
            LbPolicy::Random => candidates[fastrand::usize(..n)],
            LbPolicy::LeastRequest => {
                let a = candidates[fastrand::usize(..n)];
                let b = candidates[fastrand::usize(..n)];
                if b.active.load(Ordering::Relaxed) < a.active.load(Ordering::Relaxed) {
                    b
                } else {
                    a
                }
            }
        };
        Some(chosen.clone())
    }

    /// Feed an attempt's outcome to outlier detection.
    pub fn record(&self, ep: &EndpointState, success: bool) {
        let Some(o) = self.cfg.load().outlier else {
            return;
        };
        if success {
            ep.failures.store(0, Ordering::Relaxed);
            let mut ej = lock(&ep.ejection);
            if ej.until.is_some_and(|u| u <= Instant::now()) {
                *ej = Ejection::default();
            }
            return;
        }
        if ep.failures.fetch_add(1, Ordering::Relaxed) + 1 < o.consecutive_errors {
            return;
        }
        let now = Instant::now();
        let all = self.endpoints.load();
        let ejected = all.iter().filter(|e| e.is_ejected(now)).count();
        // Always allow at least one ejection, even when the percentage rounds down to zero.
        let max = (all.len() * o.max_ejection_percent as usize / 100).max(1);
        if ejected >= max || ep.is_ejected(now) {
            return;
        }
        let mut ej = lock(&ep.ejection);
        ej.times += 1;
        ej.until = Some(now + (o.base_ejection * ej.times).min(MAX_EJECTION));
        ep.failures.store(0, Ordering::Relaxed);
        self.metrics
            .ejections
            .get_or_create(&ClusterLabels {
                cluster: self.name(),
            })
            .inc();
        tracing::info!(cluster = %self.name(), endpoint = %ep.cfg.addr, "endpoint ejected");
    }

    /// Wait for a connection slot, honouring `max_connections` and `max_pending_requests`.
    /// Returns `Ok(Err(sender))` when an idle HTTP/1.1 connection became available instead.
    async fn connection_slot(
        &self,
        ep: &EndpointState,
    ) -> Result<Result<ConnSlot, http1::SendRequest<Body>>, UpstreamError> {
        let cfg = self.cfg.load_full();
        let cb = cfg.circuit_breaker;
        if try_increment(&self.shared.connections, cb.max_connections) {
            return Ok(Ok(ConnSlot(self.shared.clone())));
        }
        if !try_increment(&self.shared.pending, cb.max_pending_requests) {
            return Err(self.overflow("pending"));
        }
        let deadline = Instant::now() + cfg.connect_timeout;
        let result = loop {
            if cfg.protocol == UpstreamProtocol::Http1
                && let Some(s) = ep.take_idle_h1()
            {
                break Ok(Err(s));
            }
            if try_increment(&self.shared.connections, cb.max_connections) {
                break Ok(Ok(ConnSlot(self.shared.clone())));
            }
            if Instant::now() >= deadline {
                break Err(self.overflow("pending"));
            }
            tokio::select! {
                () = self.shared.released.notified() => {}
                () = tokio::time::sleep(PENDING_POLL) => {}
            }
        };
        self.shared.pending.fetch_sub(1, Ordering::AcqRel);
        result
    }

    /// Open a transport connection to `ep`, with mesh mTLS when the endpoint requires it.
    pub async fn connect(&self, ep: &EndpointState) -> Result<Box<dyn Io>, UpstreamError> {
        Ok(self.connect_with(ep, ep.tls.as_ref()).await?.0)
    }

    /// Open a transport connection to `ep`, with mesh mTLS from `tls` when the
    /// endpoint requires it. The flag says whether the peer chose HTTP/2
    /// between proxies.
    async fn connect_with(
        &self,
        ep: &EndpointState,
        tls: Option<&Arc<ClientConfig>>,
    ) -> Result<(Box<dyn Io>, bool), UpstreamError> {
        let timeout = self.cfg.load().connect_timeout;
        let addr = ep.cfg.addr;
        let tcp = tokio::time::timeout(timeout, crate::dial::connect(self.source, addr))
            .await
            .map_err(|_| UpstreamError::Connect(format!("{addr}: timed out")))?
            .map_err(|e| UpstreamError::Connect(format!("{addr}: {e}")))?;
        let _ = tcp.set_nodelay(true);
        let Some(tls) = tls else {
            return Ok((Box::new(tcp), false));
        };
        let connector = tokio_rustls::TlsConnector::from(tls.clone());
        let name = ServerName::IpAddress(addr.ip().into());
        let stream = tokio::time::timeout(timeout, connector.connect(name, tcp))
            .await
            .map_err(|_| UpstreamError::Connect(format!("{addr}: TLS handshake timed out")))?
            .map_err(|e| UpstreamError::Connect(format!("{addr}: TLS: {e}")))?;
        let h2 = stream.get_ref().1.alpn_protocol() == Some(plexus_identity::MESH_H2_ALPN);
        Ok((Box::new(stream), h2))
    }

    fn count_connection(&self, protocol: &str) {
        self.metrics
            .upstream_connections
            .get_or_create(&UpstreamConnectionLabels {
                cluster: self.name(),
                protocol: protocol.to_owned(),
            })
            .inc();
    }

    /// Send one HTTP request to `ep` over a pooled connection. HTTP/1.1
    /// requests to a meshed endpoint go over HTTP/2 between proxies when the
    /// endpoint's proxy accepts it and the request can be carried that way.
    pub async fn send(
        &self,
        ep: &Arc<EndpointState>,
        req: Request<Body>,
    ) -> Result<Response<Incoming>, UpstreamError> {
        let reset = |e: hyper::Error| UpstreamError::Reset(e.to_string());
        match self.cfg.load().protocol {
            UpstreamProtocol::Http2 => {
                let mut sender = self.h2_sender(ep).await?;
                sender.ready().await.map_err(reset)?;
                sender.send_request(req).await.map_err(reset)
            }
            _ => {
                let target = ep.http_tls.as_ref().and_then(|_| h2_target(&req));
                let mut sender = match target {
                    Some(uri) => match self.mesh_sender(ep).await? {
                        Upstream::H2(mut sender) => {
                            sender.ready().await.map_err(reset)?;
                            let mut resp = sender
                                .send_request(into_h2(req, uri))
                                .await
                                .map_err(reset)?;
                            // For the downstream connection, which may be HTTP/1.1.
                            *resp.version_mut() = Version::HTTP_11;
                            return Ok(resp);
                        }
                        Upstream::H1(sender) => sender,
                    },
                    None => self.h1_sender(ep).await?,
                };
                let fut = sender.send_request(req);
                lock(&ep.h1_idle).push(sender);
                fut.await.map_err(reset)
            }
        }
    }

    /// An idle or new HTTP/1.1 connection offering [`plexus_identity::MESH_ALPN`] only.
    async fn h1_sender(
        &self,
        ep: &EndpointState,
    ) -> Result<http1::SendRequest<Body>, UpstreamError> {
        if let Some(s) = ep.take_idle_h1() {
            return Ok(s);
        }
        let slot = match self.connection_slot(ep).await? {
            Err(idle) => return Ok(idle),
            Ok(slot) => slot,
        };
        let io = self.connect(ep).await?;
        self.h1_handshake(io, slot).await
    }

    async fn h1_handshake(
        &self,
        io: Box<dyn Io>,
        slot: ConnSlot,
    ) -> Result<http1::SendRequest<Body>, UpstreamError> {
        let (sender, conn) = http1::handshake(TokioIo::new(io))
            .await
            .map_err(|e| UpstreamError::Connect(e.to_string()))?;
        self.count_connection("http1");
        tokio::spawn(async move {
            let _slot = slot;
            let _ = conn.await;
        });
        Ok(sender)
    }

    /// The connection for an HTTP/1.1 request to a meshed endpoint: its open
    /// HTTP/2 connection, an idle HTTP/1.1 one, or a new one offering both.
    /// Until the endpoint has answered with HTTP/1.1, new connections are
    /// opened under its HTTP/2 lock, so concurrent first requests share one.
    async fn mesh_sender(&self, ep: &EndpointState) -> Result<Upstream, UpstreamError> {
        if ep.h1_peer.load(Ordering::Relaxed) {
            if let Some(s) = ep.take_idle_h1() {
                return Ok(Upstream::H1(s));
            }
            return self.open_mesh(ep, None).await;
        }
        let mut h2 = ep.h2.lock().await;
        if let Some(s) = h2.as_ref().filter(|s| !s.is_closed()) {
            return Ok(Upstream::H2(s.clone()));
        }
        if let Some(s) = ep.take_idle_h1() {
            return Ok(Upstream::H1(s));
        }
        self.open_mesh(ep, Some(&mut h2)).await
    }

    /// Open a mesh connection offering HTTP/2 between proxies and use the
    /// protocol the peer chose. `h2` is the endpoint's HTTP/2 slot when the
    /// caller holds its lock.
    async fn open_mesh(
        &self,
        ep: &EndpointState,
        h2: Option<&mut Option<http2::SendRequest<Body>>>,
    ) -> Result<Upstream, UpstreamError> {
        let slot = match self.connection_slot(ep).await? {
            Err(idle) => return Ok(Upstream::H1(idle)),
            Ok(slot) => slot,
        };
        let (io, negotiated_h2) = self.connect_with(ep, ep.http_tls.as_ref()).await?;
        if !negotiated_h2 {
            ep.h1_peer.store(true, Ordering::Relaxed);
            return Ok(Upstream::H1(self.h1_handshake(io, slot).await?));
        }
        let (sender, conn) = http2::Builder::new(TokioExecutor::new())
            .max_header_list_size(MAX_HEADER_LIST_SIZE)
            .handshake(TokioIo::new(io))
            .await
            .map_err(|e| UpstreamError::Connect(e.to_string()))?;
        self.count_connection("http2");
        tokio::spawn(async move {
            let _slot = slot;
            let _ = conn.await;
        });
        ep.h1_peer.store(false, Ordering::Relaxed);
        match h2 {
            Some(h2) => *h2 = Some(sender.clone()),
            None => *ep.h2.lock().await = Some(sender.clone()),
        }
        Ok(Upstream::H2(sender))
    }

    async fn h2_sender(
        &self,
        ep: &EndpointState,
    ) -> Result<http2::SendRequest<Body>, UpstreamError> {
        let mut h2 = ep.h2.lock().await;
        if let Some(s) = h2.as_ref().filter(|s| !s.is_closed()) {
            return Ok(s.clone());
        }
        let slot = match self.connection_slot(ep).await? {
            Ok(slot) => slot,
            Err(_) => return Err(UpstreamError::Overflow("connections")),
        };
        let io = self.connect(ep).await?;
        let (sender, conn) = http2::handshake(TokioExecutor::new(), TokioIo::new(io))
            .await
            .map_err(|e| UpstreamError::Connect(e.to_string()))?;
        self.count_connection("http2");
        tokio::spawn(async move {
            let _slot = slot;
            let _ = conn.await;
        });
        *h2 = Some(sender.clone());
        Ok(sender)
    }
}

type ClusterUpdate = (Arc<ClusterState>, Arc<ClusterCfg>, Vec<Arc<EndpointState>>);

#[derive(Default)]
pub struct PreparedClusters {
    next: HashMap<String, Arc<ClusterState>>,
    updates: Vec<ClusterUpdate>,
}

/// All clusters, updated in place so that pools and outlier state survive config pushes.
pub struct ClusterManager {
    clusters: ArcSwap<HashMap<String, Arc<ClusterState>>>,
    certs: Arc<CertStore>,
    metrics: Arc<Metrics>,
    source: Source,
}

impl std::fmt::Debug for ClusterManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterManager").finish_non_exhaustive()
    }
}

impl ClusterManager {
    pub fn new(certs: Arc<CertStore>, metrics: Arc<Metrics>) -> Self {
        Self::with_source(certs, metrics, Source::default())
    }

    /// Clusters whose connections come from `source`.
    pub fn with_source(certs: Arc<CertStore>, metrics: Arc<Metrics>, source: Source) -> Self {
        Self {
            clusters: ArcSwap::from_pointee(HashMap::new()),
            certs,
            metrics,
            source,
        }
    }

    pub fn get(&self, name: &str) -> Option<Arc<ClusterState>> {
        self.clusters.load().get(name).cloned()
    }

    /// Build the next cluster map without changing anything that serves traffic.
    pub fn prepare(
        &self,
        cfgs: &HashMap<String, Arc<ClusterCfg>>,
    ) -> anyhow::Result<PreparedClusters> {
        let current = self.clusters.load();
        let mut prepared = PreparedClusters::default();
        for (name, cfg) in cfgs {
            let old = current.get(name);
            let mut old_eps = HashMap::new();
            if let Some(c) = old {
                for e in c.endpoints.load().iter() {
                    old_eps.insert(e.cfg.clone(), e.clone());
                }
            }
            let endpoints = cfg
                .endpoints
                .iter()
                .map(|e| match old_eps.get(e) {
                    Some(existing) => Ok(existing.clone()),
                    None => Ok(Arc::new(EndpointState::new(e.clone(), &self.certs)?)),
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            let state = match old {
                Some(existing) => {
                    prepared
                        .updates
                        .push((existing.clone(), cfg.clone(), endpoints));
                    existing.clone()
                }
                None => Arc::new(ClusterState {
                    cfg: ArcSwap::new(cfg.clone()),
                    endpoints: ArcSwap::from_pointee(endpoints),
                    rr: AtomicUsize::new(0),
                    shared: Arc::new(Shared::default()),
                    metrics: self.metrics.clone(),
                    source: self.source,
                }),
            };
            prepared.next.insert(name.clone(), state);
        }
        Ok(prepared)
    }

    /// Make a prepared cluster map live. Existing clusters keep their pools,
    /// counters and outlier state.
    pub fn publish(&self, prepared: PreparedClusters) {
        for (state, cfg, endpoints) in prepared.updates {
            state.cfg.store(cfg);
            state.endpoints.store(Arc::new(endpoints));
        }
        self.clusters.store(Arc::new(prepared.next));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: Method, target: &str, hosts: &[&str]) -> Request<()> {
        let mut b = Request::builder().method(method).uri(target);
        for h in hosts {
            b = b.header(HOST, *h);
        }
        b.body(()).unwrap()
    }

    /// Scenario: Requests that HTTP/2 cannot carry use HTTP/1.1
    /// Scenario: An absolute-form request keeps its authority over HTTP/2
    #[test]
    fn requests_that_http2_cannot_carry_keep_http1() {
        let target =
            |m: Method, t: &str, h: &[&str]| h2_target(&request(m, t, h)).map(|u| u.to_string());
        assert_eq!(
            target(Method::GET, "/a?b=1", &["echo.demo:8080"]).as_deref(),
            Some("http://echo.demo:8080/a?b=1")
        );
        assert_eq!(
            target(Method::POST, "/", &[]).as_deref(),
            Some("http://upstream/")
        );
        assert_eq!(
            target(Method::GET, "/", &[""]).as_deref(),
            Some("http://upstream/")
        );
        assert_eq!(target(Method::CONNECT, "echo:443", &["echo:443"]), None);
        assert_eq!(target(Method::OPTIONS, "*", &["echo"]), None);
        assert_eq!(
            target(Method::GET, "/", &["a", "b"]),
            None,
            "two Host headers"
        );
        assert_eq!(target(Method::GET, "/", &["bad host"]), None);
        assert_eq!(target(Method::GET, "/", &["user@echo"]), None);
        assert_eq!(
            target(Method::GET, "http://echo.demo:8080/a", &[]).as_deref(),
            Some("http://echo.demo:8080/a"),
            "absolute form without Host"
        );
        assert_eq!(
            target(Method::GET, "http://echo.demo/a?b", &["other:9"]).as_deref(),
            Some("http://echo.demo/a?b"),
            "absolute form with another Host"
        );

        let req = request(Method::GET, "/x", &["echo.demo:8080"]);
        let uri = h2_target(&req).unwrap();
        let mut req = req;
        req.headers_mut()
            .insert("x-keep", http::HeaderValue::from_static("1"));
        let h2 = into_h2(req, uri);
        assert_eq!(h2.version(), Version::HTTP_2);
        assert_eq!(
            h2.uri().authority().map(Authority::as_str),
            Some("echo.demo:8080")
        );
        assert!(h2.headers().get(HOST).is_none());
        assert_eq!(h2.headers()["x-keep"], "1");
    }
}
