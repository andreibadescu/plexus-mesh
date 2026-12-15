//! Test-only HTTP echo server and client for the plexus-mesh demo and tests.
//!
//! The server answers with its name. Request headers change its behaviour:
//! `x-echo-delay-ms`, `x-echo-status` and `x-echo-fail-first: <key>` (503 on
//! the first request carrying that key, then 200) and `x-echo-expect-host: <host>`
//! (400 unless the Host header is exactly that). Replies carry the request
//! path and query in `x-echo-path`, and the request's `x-forwarded-for` and
//! `x-forwarded-proto` in `x-echo-forwarded-for` and `x-echo-forwarded-proto`.

pub mod jwt;

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Default)]
pub struct Stats {
    pub requests: AtomicU64,
    pub in_flight: AtomicU64,
    pub max_in_flight: AtomicU64,
    fail_keys: Mutex<HashSet<String>>,
}

#[derive(Debug, Clone)]
pub struct Echo {
    pub addr: SocketAddr,
    pub stats: Arc<Stats>,
}

/// Default behaviour for every request; headers can still override it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Behaviour {
    pub status: Option<u16>,
}

fn header_u64(req: &Request<Incoming>, name: &str) -> Option<u64> {
    req.headers().get(name)?.to_str().ok()?.parse().ok()
}

async fn respond(
    name: &str,
    behaviour: Behaviour,
    stats: &Stats,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    stats.requests.fetch_add(1, Ordering::Relaxed);
    let now = stats.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
    stats.max_in_flight.fetch_max(now, Ordering::AcqRel);
    if let Some(ms) = header_u64(&req, "x-echo-delay-ms") {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    let mut status = header_u64(&req, "x-echo-status")
        .and_then(|s| u16::try_from(s).ok())
        .or(behaviour.status)
        .unwrap_or(200);
    if let Some(key) = req
        .headers()
        .get("x-echo-fail-first")
        .and_then(|v| v.to_str().ok())
    {
        let first = stats
            .fail_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned());
        if first {
            status = 503;
        }
    }
    if let Some(want) = req.headers().get("x-echo-expect-host")
        && req.headers().get(http::header::HOST) != Some(want)
    {
        status = 400;
    }
    let forwarded: Vec<(&str, http::HeaderValue)> = [
        ("x-forwarded-for", "x-echo-forwarded-for"),
        ("x-forwarded-proto", "x-echo-forwarded-proto"),
    ]
    .into_iter()
    .filter_map(|(from, to)| Some((to, req.headers().get(from)?.clone())))
    .collect();
    let version = format!("{:?}", req.version());
    let path = req
        .uri()
        .path_and_query()
        .map_or_else(String::new, |p| p.as_str().to_owned());
    let _ = req.into_body().collect().await;
    stats.in_flight.fetch_sub(1, Ordering::AcqRel);
    let mut resp = Response::new(Full::new(Bytes::from(name.to_owned())));
    *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let h = resp.headers_mut();
    if let Ok(v) = name.parse() {
        h.insert("x-echo-name", v);
    }
    if let Ok(v) = version.parse() {
        h.insert("x-echo-protocol", v);
    }
    if let Ok(v) = path.parse() {
        h.insert("x-echo-path", v);
    }
    for (name, value) in forwarded {
        h.insert(name, value);
    }
    resp
}

/// Serve HTTP/1.1 and h2c on `listener` until the task is dropped.
pub fn serve(listener: TcpListener, name: &str, behaviour: Behaviour) -> Echo {
    let stats = Arc::new(Stats::default());
    let echo = Echo {
        addr: listener
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0))),
        stats: stats.clone(),
    };
    let name: Arc<str> = name.into();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let (name, stats) = (name.clone(), stats.clone());
            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let (name, stats) = (name.clone(), stats.clone());
                    async move { Ok::<_, Infallible>(respond(&name, behaviour, &stats, req).await) }
                });
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    echo
}

/// Start an echo server on an ephemeral loopback port.
pub async fn start(name: &str, behaviour: Behaviour) -> Result<Echo> {
    Ok(serve(
        TcpListener::bind("127.0.0.1:0").await?,
        name,
        behaviour,
    ))
}

/// A raw TCP echo server on an ephemeral loopback port.
pub async fn start_tcp_echo() -> Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok(addr)
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: http::HeaderMap,
    pub body: String,
}

/// One HTTP/1.1 GET to `addr` with the given Host and headers.
pub async fn get(
    addr: SocketAddr,
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<Reply> {
    request(addr, http::Method::GET, host, path, headers).await
}

/// One HTTP/1.1 request without a body to `addr` with the given Host and headers.
pub async fn request(
    addr: SocketAddr,
    method: http::Method,
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<Reply> {
    let stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("connect {addr}"))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(http::header::HOST, host);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = sender
        .send_request(req.body(Empty::<Bytes>::new())?)
        .await?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await?.to_bytes();
    Ok(Reply {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// Split `http://host:port/path` into the authority, path and the address to
/// connect to (`connect`, or the resolved authority).
pub async fn target(
    url: &str,
    connect: Option<SocketAddr>,
) -> Result<(String, String, SocketAddr)> {
    let uri: http::Uri = url.parse()?;
    let authority = uri
        .authority()
        .context("URL needs host:port")?
        .as_str()
        .to_owned();
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let addr = match connect {
        Some(a) => a,
        None => tokio::net::lookup_host(&authority)
            .await?
            .next()
            .with_context(|| format!("resolve {authority}"))?,
    };
    Ok((authority, path, addr))
}

/// Send `count` requests to `url` (`http://host:port/path`) and count
/// `"<status> <body>"` outcomes; connection errors count as `"error"`.
/// `connect` overrides the address while keeping the URL's Host header.
pub async fn tally(
    url: &str,
    connect: Option<SocketAddr>,
    count: u32,
    headers: &[(&str, &str)],
) -> Result<BTreeMap<String, u32>> {
    let (authority, path, addr) = target(url, connect).await?;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let key = match get(addr, &authority, &path, headers).await {
            Ok(r) => format!("{} {}", r.status, r.body.trim()),
            Err(_) => "error".to_owned(),
        };
        *out.entry(key).or_insert(0) += 1;
    }
    Ok(out)
}
