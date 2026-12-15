//! External destinations: the host a captured connection names, tunnels to
//! egress gateways, direct connections, and the egress listener that serves
//! tunnels on gateway pods.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONNECTION, HOST};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::Empty;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::server::Acceptor;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

use crate::ProxyState;
use crate::cluster::{Body, Io};
use crate::config::{ExternalProtocol, ExternalTarget, ListenerCfg, ListenerKind, external_key};
use crate::http::{empty, local_reply};
use crate::metrics::{ExternalLabels, ListenerLabels};

/// How long to wait for the first bytes that name a host.
const SNIFF_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SNIFF: usize = 64 * 1024;
const TLS_HANDSHAKE_RECORD: u8 = 0x16;
const MAX_HEADERS: usize = 100;
/// Connecting to a destination, or opening a tunnel through a gateway.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// A host and how the connection named it.
pub type NamedHost = (ExternalProtocol, String);

/// What the bytes read so far say.
#[derive(Debug, PartialEq, Eq)]
enum Head {
    /// More bytes are needed.
    Partial,
    /// Complete, with the host if the bytes name one.
    Done(Option<NamedHost>),
}

/// The host of a Host value or URI authority, without its port, lowercase.
/// Empty values, IPv6 literals and values with an empty or non-numeric port
/// give `None`.
pub fn host_of(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.starts_with('[') {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => return None,
        None => authority,
    };
    if host.is_empty() || host.contains(|c: char| c.is_whitespace() || "/@:".contains(c)) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// The host of an HTTP/1 request: the authority of an absolute-form target,
/// else the single Host header. Two Host headers, an authority that differs
/// from the Host header and CONNECT requests name none.
fn request_host(req: &httparse::Request<'_, '_>) -> Option<String> {
    if req.method? == "CONNECT" {
        return None;
    }
    let mut lines = req
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"));
    let header = match (lines.next(), lines.next()) {
        (_, Some(_)) => return None,
        (None, None) => None,
        (Some(h), None) => Some(host_of(std::str::from_utf8(h.value).ok()?)?),
    };
    let target = req.path?;
    let absolute = if target.starts_with('/') || target == "*" {
        None
    } else {
        Some(host_of(
            target.parse::<http::Uri>().ok()?.authority()?.as_str(),
        )?)
    };
    match (absolute, header) {
        (Some(a), Some(h)) if a != h => None,
        (Some(a), _) => Some(a),
        (None, h) => h,
    }
}

fn http_head(buf: &[u8]) -> Head {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(buf) {
        Ok(httparse::Status::Partial) => Head::Partial,
        Ok(httparse::Status::Complete(_)) => {
            Head::Done(request_host(&req).map(|h| (ExternalProtocol::Http, h)))
        }
        Err(_) => Head::Done(None),
    }
}

fn tls_head(buf: &[u8]) -> Head {
    let mut acceptor = Acceptor::default();
    let mut rd = buf;
    while !rd.is_empty() {
        if !matches!(acceptor.read_tls(&mut rd), Ok(n) if n > 0) {
            return Head::Done(None);
        }
    }
    match acceptor.accept() {
        Ok(Some(accepted)) => Head::Done(
            accepted
                .client_hello()
                .server_name()
                .map(|n| (ExternalProtocol::Tls, n.to_ascii_lowercase())),
        ),
        Ok(None) => Head::Partial,
        Err(_) => Head::Done(None),
    }
}

fn head(buf: &[u8]) -> Head {
    match buf.first() {
        None => Head::Partial,
        Some(&TLS_HANDSHAKE_RECORD) => tls_head(buf),
        Some(_) => http_head(buf),
    }
}

/// Read the first bytes of `stream` until a TLS ClientHello or an HTTP/1
/// request head is complete, for at most 64 KiB and 5 seconds. Returns the
/// host they name, if any, and every byte read.
pub async fn read_host<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> std::io::Result<(Option<NamedHost>, Vec<u8>)> {
    let deadline = tokio::time::Instant::now() + SNIFF_TIMEOUT;
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Err(_) => return Ok((None, buf)),
            Ok(r) => r?,
        };
        if n == 0 {
            return Ok((None, buf));
        }
        buf.extend_from_slice(&chunk[..n]);
        match head(&buf) {
            Head::Done(host) => return Ok((host, buf)),
            Head::Partial if buf.len() < MAX_SNIFF => {}
            Head::Partial => return Ok((None, buf)),
        }
    }
}

/// Connect to `target`'s addresses, or to the addresses its host resolves to,
/// in order, within 10 seconds.
pub async fn connect_direct(
    target: &ExternalTarget,
    source: crate::dial::Source,
) -> std::io::Result<TcpStream> {
    let attempt = async {
        let addrs: Vec<SocketAddr> = if target.addresses.is_empty() {
            tokio::net::lookup_host((target.host.as_str(), target.port))
                .await?
                .collect()
        } else {
            target
                .addresses
                .iter()
                .map(|ip| SocketAddr::new(*ip, target.port))
                .collect()
        };
        let mut last = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} has no address", target.host),
        );
        for addr in addrs {
            match crate::dial::connect(source, addr).await {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    return Ok(s);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    };
    tokio::time::timeout(CONNECT_TIMEOUT, attempt)
        .await
        .unwrap_or_else(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("connect to {} timed out", target.host),
            ))
        })
}

/// Connect a captured connection to `target`: through a tunnel to its egress
/// gateway, or directly.
pub async fn connect(state: &ProxyState, target: &ExternalTarget) -> Result<Box<dyn Io>, String> {
    match &target.gateway_cluster {
        Some(cluster) => tunnel(state, cluster, target).await,
        None => connect_direct(target, state.source)
            .await
            .map(|s| Box::new(s) as Box<dyn Io>)
            .map_err(|e| e.to_string()),
    }
}

/// `CONNECT host:port` over mesh mTLS to an endpoint of the gateway cluster.
async fn tunnel(
    state: &ProxyState,
    cluster: &str,
    target: &ExternalTarget,
) -> Result<Box<dyn Io>, String> {
    let cluster = state
        .clusters
        .get(cluster)
        .ok_or_else(|| format!("unknown cluster {cluster}"))?;
    let ep = cluster
        .pick(None)
        .ok_or_else(|| "no egress gateway endpoint".to_owned())?;
    let authority = external_key(&target.host, target.port);
    // The cluster's connect timeout bounds the TCP and mTLS handshakes.
    let io = match cluster.connect(&ep).await {
        Ok(io) => io,
        Err(e) => {
            cluster.record(&ep, false);
            return Err(e.to_string());
        }
    };
    cluster.record(&ep, true);
    // A refusal by the gateway is an answer, not an endpoint failure.
    let open = async {
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(TokioIo::new(io))
                .await
                .map_err(|e| e.to_string())?;
        tokio::spawn(async move {
            let _ = conn.with_upgrades().await;
        });
        let req = Request::builder()
            .method(Method::CONNECT)
            .uri(authority.as_str())
            .header(HOST, authority.as_str())
            .body(Empty::new())
            .map_err(|e| e.to_string())?;
        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        if resp.status() != StatusCode::OK {
            return Err(format!("egress gateway answered {}", resp.status()));
        }
        hyper::upgrade::on(resp).await.map_err(|e| e.to_string())
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, open).await {
        Ok(Ok(upgraded)) => Ok(Box::new(TokioIo::new(upgraded))),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("egress gateway tunnel timed out".into()),
    }
}

fn count(state: &ProxyState, listener: &str, destination: &str, peer: &str, result: &str) {
    state
        .metrics
        .external_connections
        .get_or_create(&ExternalLabels {
            listener: listener.to_owned(),
            destination: destination.to_owned(),
            peer_identity: peer.to_owned(),
            result: result.to_owned(),
        })
        .inc();
}

/// Relay a captured connection to an external destination, writing `prefix`
/// (the bytes read to find the host) first.
pub async fn relay_captured(
    state: &ProxyState,
    listener: &str,
    target: &ExternalTarget,
    mut stream: TcpStream,
    prefix: &[u8],
) {
    let destination = external_key(&target.host, target.port);
    match connect(state, target).await {
        Ok(mut upstream) => {
            if upstream.write_all(prefix).await.is_err() {
                count(state, listener, &destination, "", "failed");
                return;
            }
            count(state, listener, &destination, "", "ok");
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
        }
        Err(e) => {
            count(state, listener, &destination, "", "failed");
            tracing::debug!(listener, %destination, error = %e, "external connection failed");
        }
    }
}

/// The destination `key` as the egress listener on `addr` lists it in the
/// applied config.
fn listed(state: &ProxyState, addr: SocketAddr, key: &str) -> Option<ExternalTarget> {
    let cfg = state.config.load();
    cfg.listeners
        .iter()
        .find(|l| l.addr == addr)
        .and_then(|l| match &l.kind {
            ListenerKind::Egress { destinations } => destinations.get(key).cloned(),
            _ => None,
        })
}

/// Whether the applied config still lists `key` on the listener and admits
/// `peer` to it.
fn admitted(
    state: &ProxyState,
    addr: SocketAddr,
    peer: &str,
    host: &str,
    port: u16,
) -> Result<ExternalTarget, (&'static str, String)> {
    let key = external_key(host, port);
    let target = listed(state, addr, &key).ok_or(("unknown", "not listed".to_owned()))?;
    crate::authz::authorize_tunnel(
        &state.config.load().inbound.access_policies,
        Some(peer),
        port,
        host,
    )
    .map_err(|reason| ("denied", reason))?;
    Ok(target)
}

/// Serve one connection on an egress listener: mesh mTLS, then one CONNECT
/// request whose request head must arrive within the gateway idle timeout.
pub async fn serve(state: Arc<ProxyState>, cfg: Arc<ListenerCfg>, stream: TcpStream) {
    let acceptor = tokio_rustls::TlsAcceptor::from(state.mesh_tls.clone());
    let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(e)) => {
            tracing::debug!(listener = %cfg.name, error = %e, "egress mTLS handshake failed");
            return;
        }
        Err(_) => {
            tracing::debug!(listener = %cfg.name, "egress mTLS handshake timed out");
            return;
        }
    };
    state.metrics.handshake(&cfg.name, tls.get_ref().1);
    let Some(peer) = plexus_identity::peer_identity(tls.get_ref().1) else {
        return;
    };
    let peer: Arc<str> = peer.into();
    let idle = state.gateway_limits.idle_timeout;
    let svc_state = state.clone();
    let listener = cfg.name.clone();
    let service = service_fn(move |req: Request<Incoming>| {
        let (state, cfg, peer) = (svc_state.clone(), cfg.clone(), peer.clone());
        async move { Ok::<_, Infallible>(open_tunnel(&state, &cfg, &peer, req).await) }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.timer(TokioTimer::new()).header_read_timeout(idle);
    if let Err(e) = builder
        .serve_connection(TokioIo::new(tls), service)
        .with_upgrades()
        .await
    {
        tracing::debug!(%listener, error = %e, "egress connection ended with error");
    }
}

async fn open_tunnel(
    state: &Arc<ProxyState>,
    cfg: &ListenerCfg,
    peer: &str,
    mut req: Request<Incoming>,
) -> Response<Body> {
    if req.method() != Method::CONNECT {
        let mut r = local_reply(
            StatusCode::METHOD_NOT_ALLOWED,
            "egress listeners accept CONNECT only",
        );
        r.headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
        return r;
    }
    let Some((host, port)) = req
        .uri()
        .authority()
        .and_then(|a| Some((a.host().to_ascii_lowercase(), a.port_u16()?)))
    else {
        return local_reply(StatusCode::BAD_REQUEST, "CONNECT needs host:port");
    };
    let key = external_key(&host, port);
    // Subscribe before checking, so any later change re-checks the tunnel.
    let changes = state.config_changes();
    let target = match admitted(state, cfg.addr, peer, &host, port) {
        Ok(t) => t,
        Err((result, reason)) => {
            count(state, &cfg.name, &key, peer, result);
            tracing::debug!(listener = %cfg.name, peer, destination = %key, %reason, "tunnel refused");
            return if result == "denied" {
                deny(state, &cfg.name);
                local_reply(StatusCode::FORBIDDEN, "access denied")
            } else {
                local_reply(StatusCode::NOT_FOUND, "destination not registered")
            };
        }
    };
    let upstream = match connect_direct(&target, state.source).await {
        Ok(s) => s,
        Err(e) => {
            count(state, &cfg.name, &key, peer, "failed");
            tracing::debug!(listener = %cfg.name, destination = %key, error = %e, "egress connect failed");
            return local_reply(StatusCode::BAD_GATEWAY, "destination unavailable");
        }
    };
    count(state, &cfg.name, &key, peer, "ok");
    let on_upgrade = hyper::upgrade::on(&mut req);
    let tunnel = Tunnel {
        state: state.clone(),
        addr: cfg.addr,
        listener: cfg.name.clone(),
        peer: peer.to_owned(),
        host,
        port,
        idle_timeout: state.gateway_limits.tunnel_idle_timeout,
    };
    tokio::spawn(async move {
        if let Ok(upgraded) = on_upgrade.await {
            tunnel
                .relay(changes, TokioIo::new(upgraded), upstream)
                .await;
        }
    });
    Response::new(empty())
}

fn deny(state: &ProxyState, listener: &str) {
    state
        .metrics
        .authz_denied
        .get_or_create(&ListenerLabels {
            listener: listener.to_owned(),
        })
        .inc();
}

/// An open tunnel at an egress listener.
struct Tunnel {
    state: Arc<ProxyState>,
    addr: SocketAddr,
    listener: String,
    peer: String,
    host: String,
    port: u16,
    idle_timeout: Option<Duration>,
}

impl Tunnel {
    /// Relay until either side closes, until no bytes have moved for the idle
    /// timeout, or until a new config no longer lists the destination or
    /// admits the peer to it.
    async fn relay<A, B>(
        self,
        mut changes: tokio::sync::watch::Receiver<u64>,
        client: A,
        upstream: B,
    ) where
        A: AsyncRead + AsyncWrite + Unpin,
        B: AsyncRead + AsyncWrite + Unpin,
    {
        let activity = Activity::new();
        let mut client = Tracked::new(client, &activity);
        let mut upstream = Tracked::new(upstream, &activity);
        let idle = async {
            match self.idle_timeout {
                Some(timeout) => activity.idle_for(timeout).await,
                None => std::future::pending().await,
            }
        };
        let revoked = async {
            while changes.changed().await.is_ok() {
                if let Err((result, reason)) =
                    admitted(&self.state, self.addr, &self.peer, &self.host, self.port)
                {
                    if result == "denied" {
                        deny(&self.state, &self.listener);
                    }
                    tracing::debug!(listener = %self.listener, peer = %self.peer, host = %self.host, port = self.port, %reason, "open tunnel closed after config change");
                    return;
                }
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
            () = revoked => {}
            () = idle => {
                tracing::debug!(listener = %self.listener, peer = %self.peer, host = %self.host, port = self.port, "idle tunnel closed");
            }
        }
    }
}

/// When bytes last moved through a tunnel, shared by both of its streams.
#[derive(Debug, Clone)]
struct Activity {
    start: tokio::time::Instant,
    /// Milliseconds after `start`.
    last: Arc<AtomicU64>,
}

impl Activity {
    fn new() -> Self {
        Self {
            start: tokio::time::Instant::now(),
            last: Arc::new(AtomicU64::new(0)),
        }
    }

    fn touch(&self) {
        let ms = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.fetch_max(ms, Ordering::Relaxed);
    }

    fn last(&self) -> tokio::time::Instant {
        self.start + Duration::from_millis(self.last.load(Ordering::Relaxed))
    }

    /// Resolves once no bytes have moved for `timeout`.
    async fn idle_for(&self, timeout: Duration) {
        loop {
            let deadline = self.last() + timeout;
            if deadline <= tokio::time::Instant::now() {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// A stream that records reads that return data in an [`Activity`].
struct Tracked<S> {
    inner: S,
    activity: Activity,
}

impl<S> Tracked<S> {
    fn new(inner: S, activity: &Activity) -> Self {
        Self {
            inner,
            activity: activity.clone(),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Tracked<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(polled, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            this.activity.touch();
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Tracked<S> {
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

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(raw: &str) -> Head {
        head(raw.as_bytes())
    }

    fn named(host: &str) -> Head {
        Head::Done(Some((ExternalProtocol::Http, host.to_owned())))
    }

    /// A ClientHello from a rustls client, with `name` as server name unless it
    /// is an IP address.
    fn client_hello(name: &str) -> Vec<u8> {
        let roots = rustls::RootCertStore::empty();
        let cfg = rustls::ClientConfig::builder_with_provider(plexus_identity::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server = rustls::pki_types::ServerName::try_from(name.to_owned()).unwrap();
        let mut conn = rustls::ClientConnection::new(Arc::new(cfg), server).unwrap();
        let mut out = Vec::new();
        while conn.wants_write() {
            conn.write_tls(&mut out).unwrap();
        }
        out
    }

    /// Scenario: Host names are read from the first request or the TLS server name
    #[test]
    fn host_names_are_read_from_the_first_request_or_the_tls_server_name() {
        assert_eq!(
            http("GET / HTTP/1.1\r\nHost: API.Example.com:8080\r\n\r\n"),
            named("api.example.com")
        );
        assert_eq!(
            http("GET http://api.example.com/a HTTP/1.1\r\nHost: api.example.com\r\n\r\n"),
            named("api.example.com")
        );
        assert_eq!(
            http("GET http://api.example.com:80/a HTTP/1.1\r\n\r\n"),
            named("api.example.com")
        );
        assert_eq!(http("GET / HTTP/1.1\r\nHost: api.exa"), Head::Partial);
        for none in [
            "GET / HTTP/1.1\r\nHost: a.example.com\r\nHost: b.example.com\r\n\r\n",
            "GET http://a.example.com/ HTTP/1.1\r\nHost: b.example.com\r\n\r\n",
            "GET / HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: [::1]:80\r\n\r\n",
            "CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\n\r\n",
            "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n",
            "SSH-2.0-OpenSSH_9.6\r\n",
        ] {
            assert_eq!(http(none), Head::Done(None), "{none:?}");
        }
        assert_eq!(
            head(&client_hello("API.example.com")),
            Head::Done(Some((ExternalProtocol::Tls, "api.example.com".into())))
        );
        assert_eq!(head(&client_hello("203.0.113.7")), Head::Done(None));
        let hello = client_hello("api.example.com");
        assert_eq!(head(&hello[..hello.len() / 2]), Head::Partial);
        assert_eq!(
            head(&[0x16, 0x03, 0x01, 0xff, 0xff, 0x00]),
            Head::Done(None),
            "a record longer than TLS allows"
        );
        assert_eq!(head(&[0x16, 0x03, 0x01]), Head::Partial);
    }

    #[test]
    fn host_values_are_normalized() {
        assert_eq!(host_of(" Example.COM:443 ").as_deref(), Some("example.com"));
        assert_eq!(host_of("example.com").as_deref(), Some("example.com"));
        assert_eq!(host_of("example.com.").as_deref(), Some("example.com."));
        for bad in ["", ":80", "[::1]", "a:b", "user@host", "a b"] {
            assert_eq!(host_of(bad), None, "{bad:?}");
        }
    }

    /// Scenario: A Host with an empty port names no host
    #[test]
    fn a_host_with_an_empty_port_names_no_host() {
        assert_eq!(host_of("api.example.com:"), None);
        assert_eq!(
            host_of("api.example.com:8080").as_deref(),
            Some("api.example.com")
        );
        assert_eq!(
            http("GET / HTTP/1.1\r\nHost: api.example.com:\r\n\r\n"),
            Head::Done(None)
        );
        assert_eq!(
            http("GET http://api.example.com:/ HTTP/1.1\r\n\r\n"),
            Head::Done(None)
        );
    }
}
