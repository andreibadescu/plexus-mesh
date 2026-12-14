//! Admin (localhost) and health (pod-reachable) HTTP servers.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::net::{TcpListener, TcpStream};

use crate::ProxyState;
use crate::cluster::Body;
use crate::http::local_reply;

/// An application probe that kubelet runs through the proxy health port.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AppProbe {
    pub port: u16,
    #[serde(default)]
    pub path: Option<String>,
    /// Only check that the port accepts connections.
    #[serde(default)]
    pub tcp: bool,
    /// Host header to send; defaults to the probed address.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub headers: Vec<ProbeHeader>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ProbeHeader {
    pub name: String,
    pub value: String,
}

pub type AppProbes = HashMap<String, AppProbe>;

const APP_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Run an application probe against 127.0.0.1. The proxy's own traffic is not
/// captured, so this reaches the application directly.
async fn app_probe(p: &AppProbe) -> StatusCode {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, p.port));
    let check = async {
        let stream = TcpStream::connect(addr).await.ok()?;
        if p.tcp {
            return Some(StatusCode::OK);
        }
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .ok()?;
        tokio::spawn(conn);
        let mut req = Request::get(p.path.as_deref().unwrap_or("/")).header(
            http::header::HOST,
            p.host.clone().unwrap_or_else(|| addr.to_string()),
        );
        for h in &p.headers {
            req = req.header(h.name.as_str(), h.value.as_str());
        }
        let req = req.body(http_body_util::Empty::<Bytes>::new()).ok()?;
        Some(sender.send_request(req).await.ok()?.status())
    };
    match tokio::time::timeout(APP_PROBE_TIMEOUT, check).await {
        Ok(Some(status)) => status,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn json(value: &serde_json::Value) -> Response<Body> {
    let mut r = Response::new(
        Full::new(Bytes::from(value.to_string()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    r.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    r
}

fn ready(state: &ProxyState) -> Response<Body> {
    if state.is_ready() {
        local_reply(StatusCode::OK, "ready")
    } else {
        local_reply(StatusCode::SERVICE_UNAVAILABLE, "not ready")
    }
}

fn secs(t: std::time::SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn admin_route(state: &ProxyState, req: &Request<Incoming>) -> Response<Body> {
    match req.uri().path() {
        "/ready" | "/healthz/ready" => ready(state),
        "/stats/prometheus" => {
            let mut r = local_reply(StatusCode::OK, "");
            *r.body_mut() = Full::new(Bytes::from(state.metrics.encode()))
                .map_err(|never| match never {})
                .boxed_unsync();
            r
        }
        "/config_dump" => json(&serde_json::json!({
            "version": state.version.load().as_str(),
            "config": &**state.config.load(),
        })),
        "/certs" => json(&state.certs.cert().map_or(serde_json::Value::Null, |c| {
            serde_json::json!({
                "identity": c.identity,
                "serial": c.serial,
                "not_before": secs(c.not_before),
                "not_after": secs(c.not_after),
            })
        })),
        _ => local_reply(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Serve `listener`. `full` exposes every admin path; otherwise only readiness
/// and application probes.
pub async fn serve(
    state: Arc<ProxyState>,
    listener: TcpListener,
    full: bool,
    probes: Arc<AppProbes>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let (state, probes) = (state.clone(), probes.clone());
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let (state, probes) = (state.clone(), probes.clone());
                async move {
                    let path = req.uri().path();
                    let resp = if let Some(p) = probes.get(path) {
                        let status = app_probe(p).await;
                        local_reply(status, status.canonical_reason().unwrap_or(""))
                    } else if full || path == "/healthz/ready" {
                        admin_route(&state, &req)
                    } else {
                        local_reply(StatusCode::NOT_FOUND, "not found")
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

pub async fn bind(addr: SocketAddr) -> anyhow::Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .map_err(|e| anyhow::anyhow!("bind admin {addr}: {e}"))
}
