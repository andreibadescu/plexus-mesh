//! Inbound HTTP serving for ports checked per request: path normalization, JWT
//! authentication, access policy per request and forwarding to the application.

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use http::header::{AUTHORIZATION, HOST, WWW_AUTHENTICATE};
use http::{HeaderValue, Method, Request, Response, StatusCode, Uri, Version};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

use crate::ProxyState;
use crate::authz::{RequestAttrs, authorize};
use crate::cluster::{Body, BoxError};
use crate::config::{InboundCfg, MtlsMode};
use crate::http::{accept_trailers, local_reply, strip_hop_by_hop, wants_trailers};
use crate::metrics::{ClusterLabels, ListenerLabels, RequestLabels};

/// One accepted inbound connection whose requests are checked one by one.
#[derive(Debug, Clone)]
pub struct Conn {
    pub listener: String,
    /// The peer's SPIFFE ID, or `None` for plaintext.
    pub peer: Option<String>,
    /// The workload port the connection is for.
    pub port: u16,
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Normalize a request path: decode percent-encoded unreserved characters,
/// merge repeated slashes and remove `.` and `..` segments. Returns `None` for
/// what applications read differently: a target that is not a path (such as
/// `*` or the authority of a CONNECT request), an encoded `/` or `\`, a raw
/// `\`, and `;` or `%3B`, which some servers treat as the start of path
/// parameters and others as part of the segment.
pub fn normalize_path(raw: &str) -> Option<String> {
    if !raw.starts_with('/') {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut decoded = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' || b == b';' {
            return None;
        }
        if b == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            let c = hi * 16 + lo;
            if matches!(c, b'/' | b'\\' | b';') {
                return None;
            }
            if is_unreserved(c) {
                decoded.push(char::from(c));
            } else {
                decoded.push('%');
                decoded.push(char::from(bytes[i + 1].to_ascii_uppercase()));
                decoded.push(char::from(bytes[i + 2].to_ascii_uppercase()));
            }
            i += 3;
            continue;
        }
        // The path came from a valid URI, so every byte is ASCII.
        decoded.push(char::from(b));
        i += 1;
    }
    let mut segments: Vec<&str> = Vec::new();
    let mut trailing = false;
    for seg in decoded[1..].split('/') {
        trailing = false;
        match seg {
            "" => trailing = true,
            "." => trailing = true,
            ".." => {
                segments.pop();
                trailing = true;
            }
            s => segments.push(s),
        }
    }
    let mut out = String::with_capacity(decoded.len());
    out.push('/');
    out.push_str(&segments.join("/"));
    if trailing && !segments.is_empty() {
        out.push('/');
    }
    Some(out)
}

/// A stream that first yields bytes already read from `inner`.
pub struct Rewind<S> {
    prefix: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> Rewind<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Rewind<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.pos < this.prefix.len() {
            let n = buf.remaining().min(this.prefix.len() - this.pos);
            buf.put_slice(&this.prefix[this.pos..this.pos + n]);
            this.pos += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Rewind<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Connections to the application for one downstream connection.
struct AppClient {
    addr: SocketAddr,
    h1_idle: Mutex<Vec<http1::SendRequest<Body>>>,
    h2: tokio::sync::Mutex<Option<http2::SendRequest<Body>>>,
}

impl AppClient {
    fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            h1_idle: Mutex::new(Vec::new()),
            h2: tokio::sync::Mutex::new(None),
        }
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<http1::SendRequest<Body>>> {
        self.h1_idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn connect(&self) -> Result<TokioIo<TcpStream>, String> {
        let tcp = TcpStream::connect(self.addr)
            .await
            .map_err(|e| format!("application {}: {e}", self.addr))?;
        let _ = tcp.set_nodelay(true);
        Ok(TokioIo::new(tcp))
    }

    async fn send(&self, req: Request<Body>) -> Result<Response<Incoming>, String> {
        if req.version() == Version::HTTP_2 {
            let mut sender = {
                let mut h2 = self.h2.lock().await;
                match h2.as_ref().filter(|s| !s.is_closed()) {
                    Some(s) => s.clone(),
                    None => {
                        let (s, conn) =
                            http2::handshake(TokioExecutor::new(), self.connect().await?)
                                .await
                                .map_err(|e| e.to_string())?;
                        tokio::spawn(conn);
                        *h2 = Some(s.clone());
                        s
                    }
                }
            };
            sender.ready().await.map_err(|e| e.to_string())?;
            return sender.send_request(req).await.map_err(|e| e.to_string());
        }
        let idle = {
            let mut idle = self.idle();
            idle.retain(|s| !s.is_closed());
            idle.iter()
                .position(http1::SendRequest::is_ready)
                .map(|i| idle.swap_remove(i))
        };
        let mut sender = match idle {
            Some(s) => s,
            None => {
                let (s, conn) = http1::handshake(self.connect().await?)
                    .await
                    .map_err(|e| e.to_string())?;
                tokio::spawn(conn);
                s
            }
        };
        let fut = sender.send_request(req);
        self.idle().push(sender);
        fut.await.map_err(|e| e.to_string())
    }
}

struct Ctx {
    conn: Conn,
    app: AppClient,
    /// Requests reach the application over HTTP/1.1 whatever their version.
    app_http1: bool,
}

/// How a connection served here speaks HTTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// HTTP/1.1 or h2c, passed to the application in the same version.
    Auto,
    /// HTTP/2 between proxies, passed to the application as HTTP/1.1.
    BetweenProxies,
}

/// Serve `io` request by request. On a port checked per request each request
/// gets the full check; on another port, the connection's access check. A
/// connection is closed when a new config refuses it: plaintext once the mode
/// is STRICT, or a peer that the policies of a port not checked per request no
/// longer admit.
pub async fn serve<IO>(
    state: Arc<ProxyState>,
    conn: Conn,
    io: IO,
    protocol: Protocol,
    mut changes: tokio::sync::watch::Receiver<u64>,
) where
    IO: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (listener, peer, port) = (conn.listener.clone(), conn.peer.clone(), conn.port);
    let h2_limits = state.h2_limits;
    let ctx = Arc::new(Ctx {
        app: AppClient::new(SocketAddr::from((Ipv4Addr::LOCALHOST, conn.port))),
        conn,
        app_http1: protocol == Protocol::BetweenProxies,
    });
    let svc_state = state.clone();
    let service = service_fn(move |req: Request<Incoming>| {
        let state = svc_state.clone();
        let ctx = ctx.clone();
        async move { Ok::<_, Infallible>(handle(&state, &ctx, req).await) }
    });
    let io = TokioIo::new(io);
    let serving: Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>> = match protocol {
        Protocol::Auto => Box::pin(async move {
            auto::Builder::new(TokioExecutor::new())
                .serve_connection(io, service)
                .await
        }),
        Protocol::BetweenProxies => Box::pin(async move {
            let limits = h2_limits;
            hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .timer(hyper_util::rt::TokioTimer::new())
                .max_header_list_size(crate::cluster::MAX_HEADER_LIST_SIZE)
                .max_concurrent_streams(limits.max_concurrent_streams)
                .keep_alive_interval(Some(limits.keep_alive_interval))
                .keep_alive_timeout(limits.keep_alive_timeout)
                .serve_connection(io, service)
                .await
                .map_err(Into::into)
        }),
    };
    let revoked = async {
        while changes.changed().await.is_ok() {
            let snapshot = state.config.load();
            if peer.is_none() && snapshot.inbound.mtls_mode == MtlsMode::Strict {
                tracing::debug!("plaintext connection closed: mode is STRICT");
                return;
            }
            if snapshot.inbound.checks_requests(port) {
                continue;
            }
            if let Err(reason) = authorize(
                &snapshot.inbound.access_policies,
                peer.as_deref(),
                port,
                None,
            ) {
                state
                    .metrics
                    .authz_denied
                    .get_or_create(&ListenerLabels {
                        listener: listener.clone(),
                    })
                    .inc();
                tracing::debug!(%listener, peer = peer.as_deref().unwrap_or(""), port, %reason, "open connection closed after config change");
                return;
            }
        }
        std::future::pending::<()>().await;
    };
    tokio::select! {
        r = serving => if let Err(e) = r {
            tracing::debug!(error = %e, "inbound HTTP connection ended with error");
        },
        () = revoked => {}
    }
}

async fn handle(state: &ProxyState, ctx: &Ctx, req: Request<Incoming>) -> Response<Body> {
    let started = Instant::now();
    let cluster = format!("inbound|{}", ctx.conn.port);
    let resp = check_and_forward(state, ctx, req).await;
    state
        .metrics
        .requests
        .get_or_create(&RequestLabels {
            listener: ctx.conn.listener.clone(),
            cluster: cluster.clone(),
            code: resp.status().as_u16(),
        })
        .inc();
    state
        .metrics
        .request_duration
        .get_or_create(&ClusterLabels { cluster })
        .observe(started.elapsed().as_secs_f64());
    resp
}

/// What an `Authorization` header carries.
#[derive(Debug, PartialEq, Eq)]
enum Credential<'a> {
    /// Another scheme, such as `Basic`; left to the application.
    Other,
    Bearer(&'a str),
    /// A `Bearer` header that is not `Bearer <token>`.
    Malformed,
}

fn credential(v: &HeaderValue) -> Credential<'_> {
    let bytes = v.as_bytes();
    let is_bearer = bytes
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"bearer"));
    if !is_bearer {
        return Credential::Other;
    }
    let Ok(text) = v.to_str() else {
        return Credential::Malformed;
    };
    let rest = &text[6..];
    let token = rest.trim_start_matches([' ', '\t']);
    if token.len() == rest.len() || token.is_empty() || token.contains([' ', '\t']) {
        return Credential::Malformed;
    }
    Credential::Bearer(token)
}

/// Who sent a request, and where: for the access policies, metrics and logs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caller<'a> {
    pub listener: &'a str,
    /// The peer's SPIFFE ID; `None` for plaintext and for requests at a gateway.
    pub peer: Option<&'a str>,
    pub port: u16,
}

fn reject_token(state: &ProxyState, caller: &Caller<'_>, reason: &str) -> Response<Body> {
    state
        .metrics
        .jwt_rejected
        .get_or_create(&ListenerLabels {
            listener: caller.listener.to_owned(),
        })
        .inc();
    tracing::debug!(
        listener = caller.listener,
        port = caller.port,
        reason,
        "request with an invalid token"
    );
    let mut r = local_reply(StatusCode::UNAUTHORIZED, "invalid token");
    r.headers_mut().insert(
        WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer error=\"invalid_token\""),
    );
    r
}

async fn check_and_forward(
    state: &ProxyState,
    ctx: &Ctx,
    mut req: Request<Incoming>,
) -> Response<Body> {
    let snapshot = state.config.load_full();
    let caller = Caller {
        listener: &ctx.conn.listener,
        peer: ctx.conn.peer.as_deref(),
        port: ctx.conn.port,
    };
    let path = if snapshot.inbound.checks_requests(caller.port) {
        match check_request(state, &snapshot.inbound, &caller, &mut req) {
            Ok(path) => path,
            Err(resp) => return resp,
        }
    } else {
        // The connection's check, against the current policies.
        if let Err(reason) = authorize(
            &snapshot.inbound.access_policies,
            caller.peer,
            caller.port,
            None,
        ) {
            state
                .metrics
                .authz_denied
                .get_or_create(&ListenerLabels {
                    listener: caller.listener.to_owned(),
                })
                .inc();
            tracing::debug!(listener = caller.listener, peer = caller.peer.unwrap_or(""), port = caller.port, %reason, "request refused by policy");
            return local_reply(StatusCode::FORBIDDEN, "access denied");
        }
        req.uri().path().to_owned()
    };
    drop(snapshot);
    forward(ctx, req, &path).await
}

/// Refuse more than one Host header, which another hop could read differently,
/// and set Host to the URI authority of an absolute-form or HTTP/2 request,
/// which routing uses (RFC 9112, section 3.2.2).
fn unify_host<B>(req: &mut Request<B>) -> Result<(), Response<Body>> {
    if req.headers().get_all(HOST).iter().nth(1).is_some() {
        return Err(local_reply(
            StatusCode::BAD_REQUEST,
            "more than one Host header",
        ));
    }
    if let Some(authority) = req.uri().authority() {
        let Ok(host) = HeaderValue::from_str(authority.as_str()) else {
            return Err(local_reply(
                StatusCode::BAD_REQUEST,
                "invalid request target",
            ));
        };
        req.headers_mut().insert(HOST, host);
    }
    Ok(())
}

/// Refuse requests that the application could read differently, make the Host
/// header unambiguous, normalize the path, verify a bearer token against the
/// JWT issuers and apply the access policies. Returns the normalized path, or
/// the reply for a request that is refused.
pub(crate) fn check_request<B>(
    state: &ProxyState,
    inbound: &InboundCfg,
    caller: &Caller<'_>,
    req: &mut Request<B>,
) -> Result<String, Response<Body>> {
    if req.method() == Method::CONNECT {
        return Err(local_reply(
            StatusCode::BAD_REQUEST,
            "invalid request target",
        ));
    }
    let Some(path) = normalize_path(req.uri().path()) else {
        return Err(local_reply(StatusCode::BAD_REQUEST, "invalid request path"));
    };
    unify_host(req)?;

    let mut verified = None;
    if !inbound.jwt_issuers.is_empty() {
        let mut values = req.headers().get_all(AUTHORIZATION).iter();
        match (values.next(), values.next()) {
            (None, _) => {}
            (Some(_), Some(_)) => {
                return Err(reject_token(
                    state,
                    caller,
                    "more than one Authorization header",
                ));
            }
            (Some(v), None) => match credential(v) {
                Credential::Other => {}
                Credential::Malformed => {
                    return Err(reject_token(state, caller, "malformed bearer credential"));
                }
                Credential::Bearer(token) => {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    match plexus_identity::jwt::verify(&inbound.jwt_issuers, token, now) {
                        Ok(v) => verified = Some(v),
                        Err(e) => return Err(reject_token(state, caller, &e.to_string())),
                    }
                }
            },
        }
    }

    let host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(crate::egress::host_of)
        .unwrap_or_default();
    let attrs = RequestAttrs {
        method: req.method().as_str(),
        path: &path,
        host: &host,
        headers: req.headers(),
        principal: verified.as_ref().and_then(|v| {
            Some(crate::authz::RequestPrincipal {
                issuer: &v.issuer,
                subject: v.subject.as_deref()?,
            })
        }),
    };
    if let Err(reason) = authorize(
        &inbound.access_policies,
        caller.peer,
        caller.port,
        Some(&attrs),
    ) {
        state
            .metrics
            .authz_denied
            .get_or_create(&ListenerLabels {
                listener: caller.listener.to_owned(),
            })
            .inc();
        tracing::debug!(listener = caller.listener, peer = caller.peer.unwrap_or(""), port = caller.port, path, %reason, "request refused by policy");
        return Err(local_reply(StatusCode::FORBIDDEN, "access denied"));
    }
    Ok(path)
}

async fn forward(ctx: &Ctx, req: Request<Incoming>, path: &str) -> Response<Body> {
    let (mut parts, body) = req.into_parts();
    let wants_trailers = wants_trailers(&parts.headers);
    strip_hop_by_hop(&mut parts.headers);
    let path_and_query = match parts.uri.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    let uri = if parts.version == Version::HTTP_2 && !ctx.app_http1 {
        if wants_trailers {
            accept_trailers(&mut parts.headers, Version::HTTP_2);
        }
        let authority = parts
            .uri
            .authority()
            .map(|a| a.as_str().to_owned())
            .or_else(|| {
                parts
                    .headers
                    .get(HOST)
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "localhost".into());
        // HTTP/2 carries the host in `:authority` only.
        parts.headers.remove(HOST);
        Uri::builder()
            .scheme("http")
            .authority(authority)
            .path_and_query(path_and_query)
            .build()
    } else {
        // HTTP/1.1 carries the authority of an HTTP/2 or absolute-form request in Host.
        if let Some(authority) = parts.uri.authority() {
            let Ok(host) = HeaderValue::from_str(authority.as_str()) else {
                return local_reply(StatusCode::BAD_REQUEST, "invalid request target");
            };
            parts.headers.insert(HOST, host);
        }
        if wants_trailers {
            accept_trailers(&mut parts.headers, Version::HTTP_11);
        }
        parts.version = Version::HTTP_11;
        path_and_query.parse::<Uri>().map_err(Into::into)
    };
    let Ok(uri) = uri else {
        return local_reply(StatusCode::BAD_REQUEST, "invalid request target");
    };
    parts.uri = uri;
    let req = Request::from_parts(
        parts,
        body.map_err(|e| Box::new(e) as BoxError).boxed_unsync(),
    );
    match ctx.app.send(req).await {
        Ok(resp) => {
            let (mut parts, body) = resp.into_parts();
            strip_hop_by_hop(&mut parts.headers);
            Response::from_parts(
                parts,
                body.map_err(|e| Box::new(e) as BoxError).boxed_unsync(),
            )
        }
        Err(e) => {
            tracing::debug!(error = %e, "application request failed");
            local_reply(StatusCode::BAD_GATEWAY, "application unavailable")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scenario: Paths are normalized before matching
    #[test]
    fn paths_are_normalized() {
        let n = |p: &str| normalize_path(p);
        assert_eq!(n("/public/../admin").as_deref(), Some("/admin"));
        assert_eq!(n("//admin").as_deref(), Some("/admin"));
        assert_eq!(n("/%61dmin").as_deref(), Some("/admin"));
        assert_eq!(n("/a/./b/%2e%2E/c").as_deref(), Some("/a/c"));
        assert_eq!(n("/a/b/").as_deref(), Some("/a/b/"));
        assert_eq!(n("/a/b/..").as_deref(), Some("/a/"));
        assert_eq!(n("/../../x").as_deref(), Some("/x"));
        assert_eq!(n("/").as_deref(), Some("/"));
        assert_eq!(n("/%7euser/a%20b").as_deref(), Some("/~user/a%20b"));
        assert_eq!(n("/a%2fb"), None, "encoded slash");
        assert_eq!(n("/a%5Cb"), None, "encoded backslash");
        assert_eq!(n("/a\\b"), None, "raw backslash");
        assert_eq!(n("/50%").as_deref(), Some("/50%"));
    }

    /// Scenario: Ambiguous requests get 400 on ports checked per request
    #[test]
    fn paths_with_parameters_and_other_targets_are_refused() {
        let n = |p: &str| normalize_path(p);
        for p in [
            "/admin;x",
            "/public/..;/admin",
            "/a%3Bb",
            "/a%3bb",
            "*",
            "",
            "a",
        ] {
            assert_eq!(n(p), None, "{p:?}");
        }
        assert_eq!(
            n("/a%3Ab").as_deref(),
            Some("/a%3Ab"),
            "other reserved characters stay"
        );
    }

    #[test]
    fn bearer_credentials_are_parsed_strictly() {
        let ok = HeaderValue::from_static("Bearer abc.def.ghi");
        assert_eq!(credential(&ok), Credential::Bearer("abc.def.ghi"));
        let tab = HeaderValue::from_static("bearer \tabc");
        assert_eq!(credential(&tab), Credential::Bearer("abc"));
        let basic = HeaderValue::from_static("Basic dXNlcjpwYXNz");
        assert_eq!(credential(&basic), Credential::Other);
        for v in ["Bearer", "Bearer ", "Bearerabc", "Bearer a b"] {
            assert_eq!(
                credential(&HeaderValue::from_static(v)),
                Credential::Malformed,
                "{v:?}"
            );
        }
        let obs = HeaderValue::from_bytes(b"Bearer abc\xff").unwrap();
        assert_eq!(credential(&obs), Credential::Malformed);
    }
}
