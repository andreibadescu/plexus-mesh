//! Trailers, absolute-form authorities and the limits of HTTP/2 between
//! proxies, from the proxy-traffic spec.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use plexus_echo::Behaviour;
use plexus_proxy::Http2Limits;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::common::*;
use crate::http2_between_proxies::workload_store;

const API_ID: &str = "spiffe://cluster.local/ns/demo/sa/api";

type FrameBody =
    StreamBody<tokio_stream::Iter<std::vec::IntoIter<Result<Frame<Bytes>, Infallible>>>>;

/// `data`, then `name: value` as trailers.
fn with_trailer(data: &'static str, name: &'static str, value: &'static str) -> FrameBody {
    let mut trailers = HeaderMap::new();
    trailers.insert(name, HeaderValue::from_static(value));
    StreamBody::new(tokio_stream::iter(vec![
        Ok(Frame::data(Bytes::from_static(data.as_bytes()))),
        Ok(Frame::trailers(trailers)),
    ]))
}

/// An HTTP/1.1 application that answers with the value of the request trailer
/// `x-req` and the response trailer `x-resp: ok`.
async fn trailer_app() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let svc = service_fn(|req: Request<Incoming>| async move {
                    let te = req.headers().get(http::header::TE).cloned();
                    let collected = req.into_body().collect().await.unwrap();
                    let value = collected
                        .trailers()
                        .and_then(|t| t.get("x-req"))
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("none")
                        .to_owned();
                    let body = format!("x-req={value} te={te:?}");
                    let mut trailers = HeaderMap::new();
                    trailers.insert("x-resp", HeaderValue::from_static("ok"));
                    let frames = vec![
                        Ok::<_, Infallible>(Frame::data(Bytes::from(body))),
                        Ok(Frame::trailers(trailers)),
                    ];
                    let mut resp = Response::new(StreamBody::new(tokio_stream::iter(frames)));
                    resp.headers_mut()
                        .insert(http::header::TRAILER, HeaderValue::from_static("x-resp"));
                    Ok::<_, Infallible>(resp)
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(s), svc)
                    .await;
            });
        }
    });
    addr
}

/// A chunked POST with trailer `x-req: 1` and `TE: trailers` to `addr`;
/// the response body and its `x-resp` trailer.
async fn post_with_trailer(addr: SocketAddr) -> (u16, String, Option<String>) {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::post("/upload")
        .header(http::header::HOST, "api")
        .header(http::header::TE, "trailers")
        .header(http::header::TRAILER, "x-req")
        .body(with_trailer("abc", "x-req", "1"))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status().as_u16();
    let collected = resp.into_body().collect().await.unwrap();
    let trailer = collected
        .trailers()
        .and_then(|t| t.get("x-resp"))
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = String::from_utf8_lossy(&collected.to_bytes()).into_owned();
    (status, body, trailer)
}

fn mesh_yaml(endpoint: &str, inbound: Option<(u16, u16)>, listen: u16) -> String {
    let server = inbound.map_or(String::new(), |(port, app)| {
        format!("  - {{ id: api, namespace: demo, inbound: [{{ name: inbound, port: {port}, targetPort: {app} }}] }}\n")
    });
    format!(
        "settings: {{ mtlsMode: STRICT }}
services:
  - name: api
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{endpoint}]
proxies:
{client}{server}",
        client = client_proxy(listen),
    )
}

/// Scenario: Trailers cross HTTP/2 between proxies to an HTTP/1.1 application
#[tokio::test]
async fn trailers_cross_http2_between_proxies_to_an_http1_application() {
    let app = trailer_app().await;
    let (inbound, listen) = (free_port(), free_port());
    let endpoint =
        format!("{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}");
    let mesh = Mesh::start(&mesh_yaml(&endpoint, Some((inbound, app.port())), listen)).await;
    let client = mesh.proxy("client", "client-token").await;
    let _api = mesh.proxy("api", "api-token").await;
    let (status, body, trailer) = post_with_trailer(local(listen)).await;
    assert_eq!(status, 200);
    assert_eq!(body, "x-req=1 te=Some(\"trailers\")");
    assert_eq!(trailer.as_deref(), Some("ok"));
    let m = client.metrics().await;
    assert_eq!(
        metric(
            &m,
            &["plexus_upstream_connections_total", "protocol=\"http2\""]
        ),
        Some(1.0),
        "{m}"
    );
}

/// Scenario: Trailers cross an HTTP/1.1 upstream
#[tokio::test]
async fn trailers_cross_an_http1_upstream() {
    let app = trailer_app().await;
    let listen = free_port();
    let endpoint = format!("{{ address: 127.0.0.1, port: {} }}", app.port());
    let mesh = Mesh::start(
        &mesh_yaml(&endpoint, None, listen).replace("mtlsMode: STRICT", "mtlsMode: PERMISSIVE"),
    )
    .await;
    let client = mesh.proxy("client", "client-token").await;
    let (status, body, trailer) = post_with_trailer(local(listen)).await;
    assert_eq!(status, 200);
    assert_eq!(body, "x-req=1 te=Some(\"trailers\")");
    assert_eq!(trailer.as_deref(), Some("ok"));
    let m = client.metrics().await;
    assert_eq!(
        metric(
            &m,
            &["plexus_upstream_connections_total", "protocol=\"http1\""]
        ),
        Some(1.0),
        "{m}"
    );
}

/// Scenario: An absolute-form request keeps its authority over HTTP/2
#[tokio::test]
async fn an_absolute_form_request_keeps_its_authority_over_http2() {
    let app = plexus_echo::start("api", Behaviour::default())
        .await
        .unwrap();
    let (inbound, listen) = (free_port(), free_port());
    let endpoint =
        format!("{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}");
    let mesh = Mesh::start(&mesh_yaml(
        &endpoint,
        Some((inbound, app.addr.port())),
        listen,
    ))
    .await;
    let client = mesh.proxy("client", "client-token").await;
    let _api = mesh.proxy("api", "api-token").await;
    for host in [None, Some("other.example:9")] {
        let mut s = TcpStream::connect(local(listen)).await.unwrap();
        let host = host.map_or(String::new(), |h| format!("Host: {h}\r\n"));
        let req = format!(
            "GET http://api.demo:8080/x HTTP/1.1\r\n{host}x-echo-expect-host: api.demo:8080\r\nConnection: close\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{host:?}: {out}");
    }
    let m = client.metrics().await;
    assert_eq!(
        metric(
            &m,
            &["plexus_upstream_connections_total", "protocol=\"http2\""]
        ),
        Some(1.0),
        "{m}"
    );
}

/// Scenario: Streams between proxies are limited per connection
#[tokio::test]
async fn streams_between_proxies_are_limited_per_connection() {
    let app = plexus_echo::start("api", Behaviour::default())
        .await
        .unwrap();
    let (inbound, listen) = (free_port(), free_port());
    let endpoint =
        format!("{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}");
    let mesh = Mesh::start(&mesh_yaml(
        &endpoint,
        Some((inbound, app.addr.port())),
        listen,
    ))
    .await;
    let client = mesh.proxy("client", "client-token").await;
    let mut opts = mesh.proxy_options("api", "demo", "api-token", Duration::from_secs(3600));
    opts.h2_limits = Http2Limits {
        max_concurrent_streams: 4,
        ..Default::default()
    };
    let api = Proxy::spawn(opts);
    api.wait_ready().await;
    // Until the server's SETTINGS arrive, a client may open up to 100 streams
    // (hyper's default, below the default limit): open the connection first.
    let first = plexus_echo::get(local(listen), "api", "/", &[])
        .await
        .unwrap();
    assert_eq!(first.status, 200);
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        tasks.spawn(async move {
            plexus_echo::get(local(listen), "api", "/", &[("x-echo-delay-ms", "300")])
                .await
                .map(|r| r.status)
                .unwrap_or(0)
        });
    }
    let statuses: Vec<u16> = tasks.join_all().await;
    assert_eq!(statuses, vec![200; 12]);
    let max = app.stats.max_in_flight.load(Ordering::Relaxed);
    assert!((1..=4).contains(&max), "at most 4 in flight, saw {max}");
    let m = client.metrics().await;
    assert_eq!(
        metric(
            &m,
            &["plexus_upstream_connections_total", "protocol=\"http2\""]
        ),
        Some(1.0),
        "{m}"
    );
}

/// Complete the HTTP/2 handshake between proxies with `inbound` as sa/client,
/// send the client preface and SETTINGS, then answer nothing. Returns how long
/// the server took to close the connection, or `None` within `wait`.
async fn silent_peer(mesh: &Mesh, inbound: u16, wait: Duration) -> Option<Duration> {
    let store = workload_store(mesh, "client-token").await;
    let tls = plexus_identity::http_client_config(&store, vec![API_ID.into()]).unwrap();
    let tcp = TcpStream::connect(local(inbound)).await.unwrap();
    let name = rustls::pki_types::ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new((*tls).clone()))
        .connect(name, tcp)
        .await
        .unwrap();
    assert_eq!(
        tls.get_ref().1.alpn_protocol(),
        Some(plexus_identity::MESH_H2_ALPN)
    );
    tls.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
        .await
        .unwrap();
    // An empty SETTINGS frame: length 0, type 4, no flags, stream 0.
    tls.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.unwrap();
    let start = tokio::time::Instant::now();
    let mut buf = [0u8; 4096];
    let read_until_closed = async {
        while let Ok(n) = tls.read(&mut buf).await {
            if n == 0 {
                break;
            }
        }
    };
    tokio::time::timeout(wait, read_until_closed)
        .await
        .ok()
        .map(|()| start.elapsed())
}

/// Scenario: A silent peer is disconnected
#[tokio::test]
async fn a_silent_peer_is_disconnected() {
    let app = plexus_echo::start("api", Behaviour::default())
        .await
        .unwrap();
    let (inbound, listen) = (free_port(), free_port());
    let endpoint =
        format!("{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}");
    let mesh = Mesh::start(&mesh_yaml(
        &endpoint,
        Some((inbound, app.addr.port())),
        listen,
    ))
    .await;
    let mut opts = mesh.proxy_options("api", "demo", "api-token", Duration::from_secs(3600));
    opts.h2_limits = Http2Limits {
        keep_alive_interval: Duration::from_millis(300),
        keep_alive_timeout: Duration::from_millis(300),
        ..Default::default()
    };
    let api = Proxy::spawn(opts);
    api.wait_ready().await;
    let closed = silent_peer(&mesh, inbound, Duration::from_secs(5)).await;
    assert!(
        closed.is_some_and(|t| t < Duration::from_secs(3)),
        "closed after {closed:?}"
    );
    drop(api);

    // With the default 30 seconds, the same peer stays connected.
    let inbound = free_port();
    let endpoint =
        format!("{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}");
    mesh.write_mesh(&mesh_yaml(
        &endpoint,
        Some((inbound, app.addr.port())),
        listen,
    ));
    let api = mesh.proxy("api", "api-token").await;
    let wait_applied = eventually(Duration::from_secs(5), || async {
        TcpStream::connect(local(inbound)).await.is_ok()
    })
    .await;
    assert!(wait_applied);
    assert_eq!(
        silent_peer(&mesh, inbound, Duration::from_secs(2)).await,
        None
    );
    drop(api);
}
