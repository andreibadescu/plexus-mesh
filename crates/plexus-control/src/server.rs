//! PXDS discovery and certificate gRPC services, plus the debug HTTP server.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use plexus_api::delta;
use plexus_api::v1::certificates_server::Certificates;
use plexus_api::v1::discovery_server::Discovery;
use plexus_api::v1::{
    self as pb, DiscoveryRequest, DiscoveryResponse, Node, SignRequest, SignResponse,
};
use plexus_identity::{Ca, SpiffeId};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;
use prost::Message;
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

use crate::auth::{Authenticator, Workload, authenticate};
use crate::model::Mesh;
use crate::translate;

const MAX_PENDING_NONCES: usize = 16;
/// How long a rejected version waits before it is sent again.
pub const NACK_RETRY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub struct ProxyStatus {
    pub id: String,
    pub namespace: String,
    pub identity: String,
    pub connected_since: u64,
    pub sent_version: String,
    pub acked_version: String,
    pub last_nack: Option<Nack>,
    pub accepts_deltas: bool,
    /// The ProxyScope that applies, as `namespace/name`.
    pub scope: Option<String>,
    /// For node and ambient workload streams: the node proxy's node.
    pub node: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Nack {
    pub version: String,
    pub error: String,
}

#[derive(Debug, Default)]
pub struct ControlMetrics {
    registry: Registry,
    pub pushes: Counter,
    pub delta_pushes: Counter,
    pub push_bytes: Counter,
    pub nacks: Counter,
    pub certificates: Counter,
    pub connected: Gauge,
}

impl ControlMetrics {
    fn new() -> Self {
        let mut m = Self::default();
        let (pushes, nacks, certs, connected) = (
            m.pushes.clone(),
            m.nacks.clone(),
            m.certificates.clone(),
            m.connected.clone(),
        );
        m.registry.register(
            "plexus_control_pushes",
            "Config versions sent to proxies",
            pushes,
        );
        m.registry.register(
            "plexus_control_delta_pushes",
            "Config versions sent to proxies as deltas",
            m.delta_pushes.clone(),
        );
        m.registry.register(
            "plexus_control_push_bytes",
            "Encoded size of the config responses sent to proxies",
            m.push_bytes.clone(),
        );
        m.registry.register(
            "plexus_control_nacks",
            "Config versions rejected by proxies",
            nacks,
        );
        m.registry.register(
            "plexus_control_certificates_issued",
            "Workload certificates issued",
            certs,
        );
        m.registry.register(
            "plexus_control_connected_proxies",
            "Proxies with an open stream",
            connected,
        );
        m
    }

    pub fn encode(&self) -> String {
        let mut out = String::new();
        let _ = prometheus_client::encoding::text::encode(&mut out, &self.registry);
        out
    }
}

pub struct ControlState {
    pub mesh: watch::Receiver<Arc<Mesh>>,
    pub auth: Arc<dyn Authenticator>,
    pub ca: Arc<Ca>,
    pub trust_domain: String,
    pub max_cert_ttl: Duration,
    pub proxies: Mutex<BTreeMap<u64, ProxyStatus>>,
    pub metrics: ControlMetrics,
    next_stream: AtomicU64,
}

impl ControlState {
    pub fn new(
        mesh: watch::Receiver<Arc<Mesh>>,
        auth: Arc<dyn Authenticator>,
        ca: Arc<Ca>,
        trust_domain: String,
        max_cert_ttl: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            mesh,
            auth,
            ca,
            trust_domain,
            max_cert_ttl,
            proxies: Mutex::new(BTreeMap::new()),
            metrics: ControlMetrics::new(),
            next_stream: AtomicU64::new(1),
        })
    }

    fn update(&self, stream: u64, f: impl FnOnce(&mut ProxyStatus)) {
        if let Some(p) = self
            .proxies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&stream)
        {
            f(p);
        }
    }

    pub fn proxy_statuses(&self) -> Vec<ProxyStatus> {
        self.proxies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone)]
pub struct DiscoveryService(pub Arc<ControlState>);

#[tonic::async_trait]
impl Discovery for DiscoveryService {
    type StreamStream = ReceiverStream<Result<DiscoveryResponse, Status>>;

    async fn stream(
        &self,
        req: Request<Streaming<DiscoveryRequest>>,
    ) -> Result<Response<Self::StreamStream>, Status> {
        let state = self.0.clone();
        let workload = authenticate(state.auth.as_ref(), &req).await?;
        let mut inbound = req.into_inner();
        let first = inbound
            .message()
            .await?
            .ok_or_else(|| Status::invalid_argument("empty stream"))?;
        let mut node: Node = first
            .node
            .ok_or_else(|| Status::invalid_argument("first request must carry the node"))?;
        let identity = bind_node(&state, &workload, &mut node)?;
        let stream_id = state.next_stream.fetch_add(1, Ordering::Relaxed);
        state
            .proxies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                stream_id,
                ProxyStatus {
                    id: node.id.clone(),
                    namespace: node.namespace.clone(),
                    identity: identity.to_string(),
                    connected_since: now_secs(),
                    sent_version: String::new(),
                    acked_version: first.version_info.clone(),
                    last_nack: None,
                    accepts_deltas: node.accepts_deltas,
                    scope: None,
                    node: Some(node.node_name.clone()).filter(|n| !n.is_empty()),
                },
            );
        state.metrics.connected.inc();
        tracing::info!(proxy = %node.id, %identity, "proxy connected");

        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            serve_stream(
                &state,
                stream_id,
                &node,
                first.version_info,
                &mut inbound,
                tx,
            )
            .await;
            state
                .proxies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&stream_id);
            state.metrics.connected.dec();
            tracing::info!(proxy = %node.id, "proxy disconnected");
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

/// The node of a node proxy: a caller authenticated as the node proxy service
/// account of the root namespace with a token bound to a node.
fn node_proxy_node(mesh: &Mesh, workload: &Workload) -> Result<String, Status> {
    match &workload.node {
        Some(node) if node_proxy_account(mesh, workload) => Ok(node.clone()),
        _ => Err(Status::permission_denied(
            "only a node proxy bound to a node may act for ambient workloads",
        )),
    }
}

/// Whether `workload` is the node proxy service account of the root namespace.
fn node_proxy_account(mesh: &Mesh, workload: &Workload) -> bool {
    workload.namespace == mesh.settings.root_namespace
        && workload.service_account == translate::NODE_PROXY_SERVICE_ACCOUNT
}

/// A node proxy acts only for its node's ambient pods, never as itself.
fn refuse_node_proxy_itself(mesh: &Mesh, workload: &Workload) -> Result<(), Status> {
    if node_proxy_account(mesh, workload) {
        return Err(Status::permission_denied(
            "a node proxy gets certificates and configs for its node's ambient pods only",
        ));
    }
    Ok(())
}

/// The ambient pod `namespace/pod` that the node proxy of `workload` may act for.
fn ambient_pod(
    mesh: &Mesh,
    workload: &Workload,
    namespace: &str,
    pod: &str,
) -> Result<(String, crate::model::Workload), Status> {
    let node = node_proxy_node(mesh, workload)?;
    let Some(w) = translate::ambient_workload(mesh, &node, namespace, pod).cloned() else {
        return Err(Status::permission_denied(format!(
            "{namespace}/{pod} is not an ambient workload of node {node}"
        )));
    };
    Ok((node, w))
}

/// Check what `node` asks for against the authenticated `workload`, fill in
/// the fields the control plane decides, and return the stream's identity.
fn bind_node(
    state: &ControlState,
    workload: &Workload,
    node: &mut Node,
) -> Result<SpiffeId, Status> {
    let role = pb::ProxyRole::try_from(node.role)
        .map_err(|_| Status::invalid_argument(format!("unknown proxy role {}", node.role)))?;
    let td = &state.trust_domain;
    match role {
        pb::ProxyRole::Unspecified => {
            refuse_node_proxy_itself(&state.mesh.borrow(), workload)?;
            // Never trust a proxy's own claim of its service account.
            node.service_account = workload.service_account.clone();
            node.node_name.clear();
            if node.namespace != workload.namespace {
                return Err(Status::permission_denied(format!(
                    "token for namespace {} cannot request config for namespace {}",
                    workload.namespace, node.namespace
                )));
            }
            Ok(SpiffeId::new(
                td,
                &workload.namespace,
                &workload.service_account,
            ))
        }
        pb::ProxyRole::Node => {
            let mesh = state.mesh.borrow().clone();
            node.node_name = node_proxy_node(&mesh, workload)?;
            node.namespace = workload.namespace.clone();
            node.service_account = workload.service_account.clone();
            // Workload lists are small and not carried by deltas.
            node.accepts_deltas = false;
            Ok(SpiffeId::new(
                td,
                &workload.namespace,
                &workload.service_account,
            ))
        }
        pb::ProxyRole::AmbientWorkload => {
            let mesh = state.mesh.borrow().clone();
            let (node_name, pod) = ambient_pod(&mesh, workload, &node.namespace, &node.pod_name)?;
            let sa = pod.service_account.unwrap_or_default();
            node.node_name = node_name;
            node.pod_ip = pod.address.map(|a| a.to_string()).unwrap_or_default();
            let identity = SpiffeId::new(td, &node.namespace, &sa);
            node.service_account = sa;
            Ok(identity)
        }
    }
}

/// Whether an ambient workload stream still names an ambient pod of its node,
/// with the service account it was opened for.
fn still_bound(mesh: &Mesh, node: &Node) -> bool {
    node.role() != pb::ProxyRole::AmbientWorkload
        || translate::ambient_workload(mesh, &node.node_name, &node.namespace, &node.pod_name)
            .is_some_and(|w| w.service_account.as_deref() == Some(node.service_account.as_str()))
}

/// A response the proxy has not answered yet.
struct Sent {
    version: String,
    /// The version a delta was built on; `None` for a complete config.
    base: Option<String>,
}

async fn serve_stream(
    state: &ControlState,
    stream_id: u64,
    node: &Node,
    proxy_version: String,
    inbound: &mut Streaming<DiscoveryRequest>,
    tx: mpsc::Sender<Result<DiscoveryResponse, Status>>,
) {
    let mut mesh = state.mesh.clone();
    // The version the proxy runs or was last sent, and one it rejected.
    let mut current = proxy_version;
    let mut rejected = String::new();
    let mut rejected_at: Option<tokio::time::Instant> = None;
    // The version and config the proxy runs once it has applied everything
    // sent: the base of the next delta. `None` sends a complete config.
    let mut base: Option<(String, pb::ProxyConfig)> = None;
    // Nonce -> response sent; bounded in case a proxy stops answering.
    let mut pending: BTreeMap<u64, Sent> = BTreeMap::new();
    let mut nonce = 0u64;
    let mut dirty = true;
    loop {
        if dirty {
            dirty = false;
            let model = mesh.borrow_and_update().clone();
            if !still_bound(&model, node) {
                tracing::info!(proxy = %node.id, node = %node.node_name, "pod is no longer an ambient workload of the node; closing its stream");
                return;
            }
            let cfg = translate::proxy_config(&model, node);
            let version = translate::version(&cfg);
            let scope = (node.role() != pb::ProxyRole::Node)
                .then(|| translate::scope_for(&model, node))
                .flatten()
                .map(|s| format!("{}/{}", s.namespace, s.name));
            state.update(stream_id, |p| p.scope = scope);
            if version == current && base.is_none() && nonce == 0 {
                // The proxy already runs this config.
                base = Some((version.clone(), cfg.clone()));
            }
            if version != current && version != rejected {
                nonce += 1;
                let (config, delta) = match &base {
                    Some((base_version, base_cfg)) if node.accepts_deltas => {
                        (None, Some(delta::diff(base_cfg, &cfg, base_version)))
                    }
                    _ => (Some(cfg.clone()), None),
                };
                pending.insert(
                    nonce,
                    Sent {
                        version: version.clone(),
                        base: delta.as_ref().map(|d| d.base_version.clone()),
                    },
                );
                while pending.len() > MAX_PENDING_NONCES {
                    pending.pop_first();
                }
                let resp = DiscoveryResponse {
                    version_info: version.clone(),
                    nonce: nonce.to_string(),
                    config,
                    delta,
                };
                let bytes = u64::try_from(resp.encoded_len()).unwrap_or(u64::MAX);
                let is_delta = resp.delta.is_some();
                if tx.send(Ok(resp)).await.is_err() {
                    return;
                }
                state.metrics.pushes.inc();
                state.metrics.push_bytes.inc_by(bytes);
                if is_delta {
                    state.metrics.delta_pushes.inc();
                }
                state.update(stream_id, |p| p.sent_version = version.clone());
                base = Some((version.clone(), cfg));
                current = version;
            }
        }
        let retry_at = rejected_at.map(|t| t + NACK_RETRY);
        tokio::select! {
            () = async { tokio::time::sleep_until(retry_at.unwrap_or_else(tokio::time::Instant::now)).await }, if retry_at.is_some() => {
                // The cause of a rejection (a busy port, say) may have cleared: try again.
                rejected.clear();
                rejected_at = None;
                dirty = true;
            }
            changed = mesh.changed() => {
                if changed.is_err() {
                    return;
                }
                dirty = true;
            }
            msg = inbound.message() => {
                let Ok(Some(req)) = msg else { return };
                let answered = req.response_nonce.parse::<u64>().ok();
                let sent = answered.and_then(|n| pending.remove(&n));
                if req.error_detail.is_empty() {
                    state.update(stream_id, |p| p.acked_version = req.version_info.clone());
                    continue;
                }
                state.metrics.nacks.inc();
                let Some(Sent { version, base: delta_base }) = sent else {
                    // A response no longer tracked is older than every tracked
                    // one, and the proxy still answers those: record it only.
                    tracing::warn!(proxy = %node.id, nonce = %req.response_nonce, error = %req.error_detail, "untracked config response rejected by proxy");
                    state.update(stream_id, |p| {
                        p.last_nack = Some(Nack { version: String::new(), error: req.error_detail.clone() });
                    });
                    continue;
                };
                tracing::warn!(proxy = %node.id, %version, error = %req.error_detail, "config rejected by proxy");
                state.update(stream_id, |p| {
                    p.acked_version = req.version_info.clone();
                    p.last_nack = Some(Nack { version: version.clone(), error: req.error_detail.clone() });
                });
                if delta_base.as_ref().is_some_and(|b| *b != req.version_info) {
                    // The proxy never had the delta's base: it rejected the
                    // response the delta was built on. Unless newer responses
                    // follow, send the complete config now.
                    if answered == Some(nonce) {
                        base = None;
                        current = req.version_info.clone();
                        dirty = true;
                    }
                } else {
                    base = None;
                    rejected = version;
                    rejected_at = Some(tokio::time::Instant::now());
                    current = req.version_info.clone();
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct CertificateService(pub Arc<ControlState>);

#[tonic::async_trait]
impl Certificates for CertificateService {
    async fn sign(&self, req: Request<SignRequest>) -> Result<Response<SignResponse>, Status> {
        let state = &self.0;
        let workload = authenticate(state.auth.as_ref(), &req).await?;
        let r = req.into_inner();
        let requested = if r.ttl_seconds == 0 {
            state.max_cert_ttl
        } else {
            Duration::from_secs(u64::from(r.ttl_seconds))
        };
        let ttl = requested.clamp(Duration::from_secs(1), state.max_cert_ttl);
        let id = if r.namespace.is_empty() && r.pod_name.is_empty() {
            refuse_node_proxy_itself(&state.mesh.borrow(), &workload)?;
            SpiffeId::new(
                &state.trust_domain,
                &workload.namespace,
                &workload.service_account,
            )
        } else {
            let mesh = state.mesh.borrow().clone();
            let (_, pod) = ambient_pod(&mesh, &workload, &r.namespace, &r.pod_name)?;
            SpiffeId::new(
                &state.trust_domain,
                &pod.namespace,
                pod.service_account.as_deref().unwrap_or_default(),
            )
        };
        let chain = state
            .ca
            .sign_workload(&r.csr_pem, &id, ttl)
            .map_err(|e| Status::invalid_argument(format!("{e:#}")))?;
        state.metrics.certificates.inc();
        tracing::debug!(%id, ?ttl, "certificate issued");
        Ok(Response::new(SignResponse {
            cert_chain_pem: chain,
            trust_bundle_pem: state.ca.root_pem().to_owned(),
        }))
    }
}

fn reply(status: u16, content_type: &str, body: String) -> hyper::Response<Full<Bytes>> {
    let mut r = hyper::Response::new(Full::new(Bytes::from(body)));
    *r.status_mut() = hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::OK);
    if let Ok(v) = content_type.parse() {
        r.headers_mut().insert(hyper::header::CONTENT_TYPE, v);
    }
    r
}

/// `/ready` and `/metrics`; with `full`, also `/debug/proxies` (bind that to localhost).
pub async fn serve_debug(state: Arc<ControlState>, listener: TcpListener, full: bool) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req: hyper::Request<Incoming>| {
                let state = state.clone();
                async move {
                    let resp = match req.uri().path() {
                        "/ready" => reply(200, "text/plain", "ready\n".into()),
                        "/debug/proxies" if full => reply(
                            200,
                            "application/json",
                            serde_json::to_string(&state.proxy_statuses()).unwrap_or_default(),
                        ),
                        "/metrics" => reply(200, "text/plain", state.metrics.encode()),
                        _ => reply(404, "text/plain", "not found\n".into()),
                    };
                    Ok::<_, Infallible>(resp)
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}
