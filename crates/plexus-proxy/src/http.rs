//! HTTP request handling: routing, retries, timeouts and local replies.

use std::convert::Infallible;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{CONNECTION, HOST, TE, TRANSFER_ENCODING, UPGRADE};
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, Version,
};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Body as _, Frame, Incoming, SizeHint};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;

use crate::ProxyState;
use crate::cluster::{ActiveGuard, Body, BoxError, ClusterState, RequestGuard, UpstreamError};
use crate::config::{RetryPolicy, UpstreamProtocol};
use crate::metrics::{ClusterLabels, RequestLabels};
use crate::router;

/// Largest request body buffered so that it can be replayed on retry.
pub const MAX_REPLAY_BODY: u64 = 64 * 1024;
pub const OVERFLOW_HEADER: &str = "x-plexus-overflow";
const REQUEST_ID: &str = "x-request-id";

#[derive(Debug)]
pub struct HttpCtx {
    pub listener: String,
    pub route_table: String,
    /// Set on gateway listeners, whose requests come from outside the mesh.
    pub edge: Option<Edge>,
}

/// Where an edge request arrived.
#[derive(Debug, Clone, Copy)]
pub struct Edge {
    /// The listener port, as access policies see it.
    pub port: u16,
    /// Appended to `x-forwarded-for`.
    pub client: IpAddr,
    pub https: bool,
}

const FORWARDED_FOR: &str = "x-forwarded-for";
const FORWARDED_PROTO: &str = "x-forwarded-proto";

/// Use the normalized path for routing and forwarding, and record the client
/// in the forwarded headers. The request check has already made the Host header
/// match the authority that routing uses.
fn prepare_edge_request<B>(req: &mut Request<B>, path: &str, edge: Edge) -> Result<(), ()> {
    let path_and_query = match req.uri().query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    let mut parts = req.uri().clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().map_err(|_| ())?);
    *req.uri_mut() = Uri::from_parts(parts).map_err(|_| ())?;
    let headers = req.headers_mut();
    let mut chain: Vec<String> = headers
        .get_all(FORWARDED_FOR)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_owned)
        .collect();
    chain.push(edge.client.to_string());
    let chain = HeaderValue::from_str(&chain.join(", ")).map_err(|_| ())?;
    headers.insert(FORWARDED_FOR, chain);
    headers.insert(
        FORWARDED_PROTO,
        HeaderValue::from_static(if edge.https { "https" } else { "http" }),
    );
    Ok(())
}

/// Counts one request in progress on a connection, from its complete headers
/// until its response body has been sent or dropped.
struct InProgress(Arc<watch::Sender<usize>>);

impl InProgress {
    fn start(count: &Arc<watch::Sender<usize>>) -> Self {
        count.send_modify(|n| *n += 1);
        Self(count.clone())
    }
}

impl Drop for InProgress {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// Resolves once no request has been in progress for `timeout`. Watching the
/// count, a request that starts and ends between two polls still restarts the
/// timer.
async fn idle_for(mut in_progress: watch::Receiver<usize>, timeout: Duration) {
    loop {
        let idle = *in_progress.borrow_and_update() == 0;
        let changed = if idle {
            tokio::select! {
                () = tokio::time::sleep(timeout) => return,
                r = in_progress.changed() => r,
            }
        } else {
            in_progress.changed().await
        };
        if changed.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Serve HTTP/1.1 or h2c on one downstream connection. A gateway connection
/// is closed after the gateway idle timeout without a request in progress,
/// which also bounds the time to send the first request headers.
pub async fn serve<IO>(state: Arc<ProxyState>, ctx: Arc<HttpCtx>, io: IO)
where
    IO: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let idle_timeout = ctx.edge.map(|_| state.gateway_limits.idle_timeout);
    let listener = ctx.listener.clone();
    let (count, in_progress) = watch::channel(0_usize);
    let count = idle_timeout.map(|_| Arc::new(count));
    let service = service_fn(move |req: Request<Incoming>| {
        let state = state.clone();
        let ctx = ctx.clone();
        let started = count.as_ref().map(InProgress::start);
        async move {
            let resp = handle(&state, &ctx, req).await;
            Ok::<_, Infallible>(match started {
                Some(guard) => resp.map(|inner| {
                    Guarded {
                        inner,
                        _guards: guard,
                    }
                    .boxed_unsync()
                }),
                None => resp,
            })
        }
    });
    let builder = auto::Builder::new(TokioExecutor::new());
    let serving = builder.serve_connection(TokioIo::new(io), service);
    let result = match idle_timeout {
        None => serving.await,
        Some(timeout) => tokio::select! {
            r = serving => r,
            () = idle_for(in_progress, timeout) => {
                tracing::debug!(%listener, "idle gateway connection closed");
                return;
            }
        },
    };
    if let Err(e) = result {
        tracing::debug!(error = %e, "downstream connection ended with error");
    }
}

pub fn local_reply(status: StatusCode, msg: &str) -> Response<Body> {
    let mut resp = Response::new(
        Full::new(Bytes::from(format!("{msg}\n")))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain"),
    );
    resp
}

/// Whether the client accepts response trailers (`TE: trailers`).
pub(crate) fn wants_trailers(headers: &HeaderMap) -> bool {
    headers
        .get_all(TE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| {
            t.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("trailers")
        })
}

/// Tell the next hop that response trailers are accepted. HTTP/1.1 lists TE
/// as a connection option (RFC 9110, section 10.1.4); HTTP/2 hops drop
/// `Connection` before sending.
pub(crate) fn accept_trailers(headers: &mut HeaderMap, version: Version) {
    headers.insert(TE, HeaderValue::from_static("trailers"));
    if version != Version::HTTP_2 {
        headers.insert(CONNECTION, HeaderValue::from_static("te"));
    }
}

/// Remove the hop-by-hop fields. `Trailer` is end to end: it names the
/// trailer fields, which HTTP/1.1 hops only send when it lists them.
pub(crate) fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let listed: Vec<HeaderName> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|n| HeaderName::from_bytes(n.trim().as_bytes()).ok())
        .collect();
    for name in listed {
        headers.remove(name);
    }
    for name in [CONNECTION, TRANSFER_ENCODING, UPGRADE, TE] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers.remove("proxy-connection");
}

fn request_id() -> HeaderValue {
    let id = format!("{:016x}{:016x}", fastrand::u64(..), fastrand::u64(..));
    HeaderValue::from_str(&id).unwrap_or_else(|_| HeaderValue::from_static("0"))
}

/// The request as it will be sent upstream, rebuilt for every attempt.
struct Outgoing {
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
}

impl Outgoing {
    fn build(&self, body: Body) -> Request<Body> {
        let mut req = Request::new(body);
        *req.method_mut() = self.method.clone();
        *req.uri_mut() = self.uri.clone();
        *req.version_mut() = self.version;
        *req.headers_mut() = self.headers.clone();
        req
    }
}

enum ReqBody {
    Replayable(Bytes),
    Once(Option<Body>),
}

impl ReqBody {
    fn take(&mut self) -> Option<Body> {
        match self {
            Self::Replayable(b) => Some(
                Full::new(b.clone())
                    .map_err(|never| match never {})
                    .boxed_unsync(),
            ),
            Self::Once(b) => b.take(),
        }
    }
}

enum Failure {
    Upstream(UpstreamError),
    PerTryTimeout,
}

fn retriable(policy: &RetryPolicy, outcome: &Result<StatusCode, &Failure>) -> bool {
    match outcome {
        Ok(s) => {
            s.is_server_error()
                && (policy.on_5xx || (policy.on_gateway_error && (502..=504).contains(&s.as_u16())))
        }
        Err(Failure::Upstream(UpstreamError::Connect(_))) => {
            policy.on_5xx || policy.on_gateway_error || policy.on_connect_failure
        }
        Err(Failure::Upstream(UpstreamError::Reset(_))) => policy.on_5xx || policy.on_reset,
        Err(Failure::Upstream(UpstreamError::Overflow(_))) => false,
        Err(Failure::PerTryTimeout) => policy.on_5xx || policy.on_gateway_error,
    }
}

fn failure_reply(f: &Failure) -> Response<Body> {
    match f {
        Failure::Upstream(UpstreamError::Overflow(kind)) => {
            let mut r = local_reply(StatusCode::SERVICE_UNAVAILABLE, "upstream overflow");
            r.headers_mut()
                .insert(OVERFLOW_HEADER, HeaderValue::from_static(kind));
            r
        }
        Failure::Upstream(e) => local_reply(StatusCode::BAD_GATEWAY, &e.to_string()),
        Failure::PerTryTimeout => {
            local_reply(StatusCode::GATEWAY_TIMEOUT, "upstream request timeout")
        }
    }
}

pub async fn handle(
    state: &Arc<ProxyState>,
    ctx: &HttpCtx,
    req: Request<Incoming>,
) -> Response<Body> {
    let started = Instant::now();
    let (cluster_name, resp) = route_and_forward(state, ctx, req).await;
    let code = resp.status().as_u16();
    state
        .metrics
        .requests
        .get_or_create(&RequestLabels {
            listener: ctx.listener.clone(),
            cluster: cluster_name.clone(),
            code,
        })
        .inc();
    state
        .metrics
        .request_duration
        .get_or_create(&ClusterLabels {
            cluster: cluster_name,
        })
        .observe(started.elapsed().as_secs_f64());
    resp
}

async fn route_and_forward(
    state: &Arc<ProxyState>,
    ctx: &HttpCtx,
    mut req: Request<Incoming>,
) -> (String, Response<Body>) {
    let snapshot = state.config.load_full();
    let none = String::new;
    if let Some(edge) = ctx.edge {
        let caller = crate::inbound_http::Caller {
            listener: &ctx.listener,
            peer: None,
            port: edge.port,
        };
        let path =
            match crate::inbound_http::check_request(state, &snapshot.inbound, &caller, &mut req) {
                Ok(path) => path,
                Err(resp) => return (none(), resp),
            };
        if prepare_edge_request(&mut req, &path, edge).is_err() {
            return (
                none(),
                local_reply(StatusCode::BAD_REQUEST, "invalid request target"),
            );
        }
    }
    let Some(table) = snapshot.route_tables.get(&ctx.route_table) else {
        return (none(), local_reply(StatusCode::NOT_FOUND, "no route table"));
    };
    let authority = req
        .uri()
        .authority()
        .map(|a| a.as_str().to_owned())
        .or_else(|| {
            req.headers()
                .get(HOST)
                .and_then(|h| h.to_str().ok())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let Some(vh) = router::virtual_host(table, &authority) else {
        return (
            none(),
            local_reply(StatusCode::NOT_FOUND, "no matching virtual host"),
        );
    };
    let Some(route) = router::route(vh, req.uri().path(), req.headers()) else {
        return (
            none(),
            local_reply(StatusCode::NOT_FOUND, "no matching route"),
        );
    };
    let action = &route.action;
    let cluster_name =
        router::pick_cluster(action, fastrand::u32(..action.total_weight)).to_owned();
    let Some(cluster) = state.clusters.get(&cluster_name) else {
        return (
            cluster_name,
            local_reply(StatusCode::SERVICE_UNAVAILABLE, "unknown cluster"),
        );
    };
    let guard = match cluster.start_request() {
        Ok(g) => g,
        Err(e) => return (cluster_name, failure_reply(&Failure::Upstream(e))),
    };

    let (parts, body) = req.into_parts();
    let absolute = parts.uri.authority().is_some();
    let mut headers = parts.headers;
    let wants_trailers = wants_trailers(&headers);
    strip_hop_by_hop(&mut headers);
    if !headers.contains_key(REQUEST_ID) {
        headers.insert(REQUEST_ID, request_id());
    }
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_owned();
    let protocol = cluster.cfg().protocol;
    let (uri, version) = if protocol == UpstreamProtocol::Http2 {
        headers.remove(HOST);
        if wants_trailers {
            accept_trailers(&mut headers, Version::HTTP_2);
        }
        let uri = Uri::builder()
            .scheme("http")
            .authority(if authority.is_empty() {
                "upstream"
            } else {
                authority.as_str()
            })
            .path_and_query(path.as_str())
            .build()
            .map_err(|e| e.to_string());
        (uri, Version::HTTP_2)
    } else {
        // Routing used the target's authority over Host (RFC 9112, section
        // 3.2.2); HTTP/1.1 carries it in Host.
        if (absolute || !headers.contains_key(HOST))
            && let Ok(v) = HeaderValue::from_str(&authority)
        {
            headers.insert(HOST, v);
        }
        if wants_trailers {
            accept_trailers(&mut headers, Version::HTTP_11);
        }
        (
            path.parse::<Uri>().map_err(|e| e.to_string()),
            Version::HTTP_11,
        )
    };
    let Ok(uri) = uri else {
        return (
            cluster_name,
            local_reply(StatusCode::BAD_REQUEST, "invalid request target"),
        );
    };
    let out = Outgoing {
        method: parts.method,
        uri,
        version,
        headers,
    };

    let retry = action.retry.clone();
    let mut body = match body.size_hint().upper() {
        Some(n) if retry.attempts > 0 && n <= MAX_REPLAY_BODY => match body.collect().await {
            Ok(c) => ReqBody::Replayable(c.to_bytes()),
            Err(_) => {
                return (
                    cluster_name,
                    local_reply(StatusCode::BAD_REQUEST, "failed to read request body"),
                );
            }
        },
        _ => ReqBody::Once(Some(
            body.map_err(|e| Box::new(e) as BoxError).boxed_unsync(),
        )),
    };
    let attempts = if matches!(body, ReqBody::Replayable(_)) {
        retry.attempts + 1
    } else {
        1
    };

    let forward = attempt_loop(state, &cluster, &out, &mut body, &retry, attempts, guard);
    // At gateways, a route without a timeout gets the gateway request timeout.
    let timeout = action
        .timeout
        .or_else(|| ctx.edge.and(state.gateway_limits.request_timeout));
    let resp = match timeout {
        Some(t) => match tokio::time::timeout(t, forward).await {
            Ok(r) => r,
            Err(_) => local_reply(StatusCode::GATEWAY_TIMEOUT, "upstream request timeout"),
        },
        None => forward.await,
    };
    (cluster_name, resp)
}

async fn attempt_loop(
    state: &ProxyState,
    cluster: &Arc<ClusterState>,
    out: &Outgoing,
    body: &mut ReqBody,
    retry: &RetryPolicy,
    attempts: u32,
    guard: RequestGuard,
) -> Response<Body> {
    let mut last_addr = None;
    let mut guard = Some(guard);
    for attempt in 1..=attempts {
        if attempt > 1 {
            state
                .metrics
                .retries
                .get_or_create(&ClusterLabels {
                    cluster: cluster.cfg().name.clone(),
                })
                .inc();
        }
        let Some(ep) = cluster.pick(last_addr.as_ref()) else {
            return local_reply(StatusCode::SERVICE_UNAVAILABLE, "no healthy upstream");
        };
        last_addr = Some(ep.addr());
        let active = ActiveGuard::new(ep.clone());
        let Some(req_body) = body.take() else {
            return local_reply(StatusCode::BAD_GATEWAY, "request body already consumed");
        };
        let send = cluster.send(&ep, out.build(req_body));
        let result = match retry.per_try_timeout {
            Some(t) => match tokio::time::timeout(t, send).await {
                Ok(r) => r.map_err(Failure::Upstream),
                Err(_) => Err(Failure::PerTryTimeout),
            },
            None => send.await.map_err(Failure::Upstream),
        };
        let last = attempt == attempts;
        match result {
            Ok(resp) => {
                let status = resp.status();
                cluster.record(&ep, !status.is_server_error());
                if !last && retriable(retry, &Ok(status)) {
                    continue;
                }
                let (mut parts, incoming) = resp.into_parts();
                strip_hop_by_hop(&mut parts.headers);
                let guarded = Guarded {
                    inner: incoming.map_err(|e| Box::new(e) as BoxError).boxed_unsync(),
                    _guards: (guard.take(), active),
                };
                return Response::from_parts(parts, guarded.boxed_unsync());
            }
            Err(f) => {
                if !matches!(f, Failure::Upstream(UpstreamError::Overflow(_))) {
                    cluster.record(&ep, false);
                }
                tracing::debug!(endpoint = %ep.addr(), attempt, "upstream attempt failed");
                if last || !retriable(retry, &Err(&f)) {
                    return failure_reply(&f);
                }
            }
        }
    }
    local_reply(StatusCode::BAD_GATEWAY, "no attempt made")
}

/// Response body that holds guards, such as the request's circuit-breaker and
/// least-request slots, until the client is done with it.
struct Guarded<G> {
    inner: Body,
    _guards: G,
}

impl<G: Unpin> hyper::body::Body for Guarded<G> {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// An empty body, for admin replies.
pub fn empty() -> Body {
    Empty::new().map_err(|never| match never {}).boxed_unsync()
}
