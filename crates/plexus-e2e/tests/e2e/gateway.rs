//! Scenarios from the gateways spec: a local gateway proxy in front of `api`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use plexus_echo::jwt::Signer;
use plexus_echo::{Behaviour, Echo, Reply};
use plexus_identity::Ca;
use plexus_proxy::GatewayLimits;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::*;

const HOST: &str = "shop.example.com";
const ISSUER: &str = "https://issuer.example.com";
const GATEWAY_ID: &str = "spiffe://cluster.local/ns/edge/sa/ingress";

/// `api` behind its own proxy, and a gateway proxy `ingress` in namespace `edge`
/// with an HTTP listener and a route for `shop.example.com` to `api`.
struct Setup {
    app: Echo,
    inbound: u16,
    http: u16,
}

impl Setup {
    async fn new() -> Self {
        Self {
            app: plexus_echo::start("api", Behaviour::default())
                .await
                .unwrap(),
            inbound: free_port(),
            http: free_port(),
        }
    }

    /// `listeners` are extra Gateway listeners; `policies` are appended as is.
    fn yaml(&self, listeners: &str, policies: &str) -> String {
        format!(
            "services:
  - name: api
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}]
proxies:
  - id: api
    namespace: demo
    labels: {{ app: api }}
    inbound: [{{ name: inbound, port: {inbound}, targetPort: {app} }}]
  - id: ingress
    namespace: edge
    serviceAccount: ingress
    gateway: true
    labels: {{ app: ingress }}
gateways:
  - name: public
    namespace: edge
    spec:
      selector: {{ matchLabels: {{ app: ingress }} }}
      routeNamespaces: [demo]
      listeners:
        - {{ name: http, port: {http}, protocol: HTTP, hosts: [{HOST}] }}
{listeners}routes:
  - name: shop
    namespace: demo
    spec:
      hosts: [{HOST}]
      gateways: [edge/public]
      http: [{{ route: [{{ host: api }}] }}]
{policies}",
            inbound = self.inbound,
            app = self.app.addr.port(),
            http = self.http,
        )
    }

    fn app_requests(&self) -> u64 {
        self.app.stats.requests.load(Ordering::Relaxed)
    }
}

async fn start(yaml: &str) -> (Mesh, Proxy, Proxy) {
    start_with(yaml, GatewayLimits::default()).await
}

async fn start_with(yaml: &str, limits: GatewayLimits) -> (Mesh, Proxy, Proxy) {
    let mesh = Mesh::start(yaml).await;
    let api = mesh.proxy("api", "api-token").await;
    let mut opts = mesh.proxy_options(
        "ingress",
        "edge",
        "ingress-token",
        Duration::from_secs(3600),
    );
    opts.gateway_limits = limits;
    let gateway = Proxy::spawn(opts);
    gateway.wait_ready().await;
    (mesh, api, gateway)
}

/// Write a TLS credential for `shop.example.com` signed by `ca`.
fn write_credential(certs: &Path, name: &str, ca: &Ca) {
    let issued = ca
        .issue_server(&[HOST.to_owned()], Duration::from_secs(3600))
        .unwrap();
    let dir = certs.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    // Write the key first and the certificate last, as a whole-file swap would.
    std::fs::write(dir.join("tls.key.tmp"), &issued.key_pem).unwrap();
    std::fs::write(dir.join("tls.crt.tmp"), &issued.cert_pem).unwrap();
    std::fs::rename(dir.join("tls.key.tmp"), dir.join("tls.key")).unwrap();
    std::fs::rename(dir.join("tls.crt.tmp"), dir.join("tls.crt")).unwrap();
}

/// One HTTPS GET for `shop.example.com` to `addr`, trusting only `root_pem`.
async fn https_get(addr: SocketAddr, root_pem: &str, path: &str) -> Result<Reply> {
    Ok(
        https_get_with(addr, root_pem, path, plexus_identity::provider())
            .await?
            .0,
    )
}

/// As [`https_get`], offering the key exchange groups of `provider`; also
/// returns the group the handshake negotiated.
async fn https_get_with(
    addr: SocketAddr,
    root_pem: &str,
    path: &str,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> Result<(Reply, &'static str)> {
    let mut cfg = tls_client(root_pem, provider)?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tcp = TcpStream::connect(addr).await?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
        .connect(rustls::pki_types::ServerName::try_from(HOST)?, tcp)
        .await?;
    let group = plexus_identity::key_exchange_group(tls.get_ref().1);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    let req = http::Request::get(path)
        .header(http::header::HOST, HOST)
        .body(Empty::<Bytes>::new())?;
    let resp = sender.send_request(req).await?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await?.to_bytes();
    let reply = Reply {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    Ok((reply, group))
}

/// Send `request` as is and return the status code of the reply.
async fn raw_status(port: u16, request: &str) -> u16 {
    let mut s = TcpStream::connect(local(port)).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    String::from_utf8_lossy(&buf)
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

/// Read from `s` until the gateway closes it. Returns what was read and how
/// long that took, or `None` if it stayed open for `limit`.
async fn read_until_closed(s: &mut TcpStream, limit: Duration) -> Option<(String, Duration)> {
    let started = tokio::time::Instant::now();
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let read = async {
        loop {
            match s.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    };
    tokio::time::timeout(limit, read).await.ok()?;
    Some((
        String::from_utf8_lossy(&buf).into_owned(),
        started.elapsed(),
    ))
}

fn https_listener(port: u16, credential: &str) -> String {
    format!(
        "        - {{ name: https, port: {port}, protocol: HTTPS, tls: {{ credentialName: {credential} }} }}\n"
    )
}

/// Scenario: Gateway routes requests by host to mesh services over mTLS
#[tokio::test]
async fn gateway_routes_requests_by_host_to_mesh_services_over_mtls() {
    let s = Setup::new().await;
    let (_mesh, api, gateway) = start(&s.yaml("", "")).await;

    let r = plexus_echo::get(local(s.http), HOST, "/a?b=1", &[])
        .await
        .unwrap();
    assert_eq!((r.status, r.body.as_str()), (200, "api"));
    let header = |r: &Reply, name: &str| {
        r.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    assert_eq!(header(&r, "x-echo-path").as_deref(), Some("/a?b=1"));
    assert_eq!(
        header(&r, "x-echo-forwarded-proto").as_deref(),
        Some("http")
    );
    assert_eq!(
        header(&r, "x-echo-forwarded-for").as_deref(),
        Some("127.0.0.1")
    );
    let chained = plexus_echo::get(
        local(s.http),
        &format!("{HOST}:{}", s.http),
        "/",
        &[("x-forwarded-for", "203.0.113.7")],
    )
    .await
    .unwrap();
    assert_eq!(chained.status, 200, "a host with a port matches too");
    assert_eq!(
        header(&chained, "x-echo-forwarded-for").as_deref(),
        Some("203.0.113.7, 127.0.0.1"),
        "the client address is appended"
    );

    let other = plexus_echo::get(local(s.http), "other.example.com", "/", &[])
        .await
        .unwrap();
    assert_eq!(other.status, 404);
    let two_hosts = plexus_echo::get(local(s.http), HOST, "/", &[("host", "other.example.com")])
        .await
        .unwrap();
    assert_eq!(two_hosts.status, 400, "two Host headers");
    assert_eq!(s.app_requests(), 2, "the unknown host never reached api");
    // An absolute-form request is routed by its authority, and api sees that host.
    let absolute = raw_status(
        s.http,
        &format!(
            "GET http://{HOST}/abs HTTP/1.1\r\nHost: other.example.com\r\nx-echo-expect-host: {HOST}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(absolute, 200, "the Host header follows the authority");

    let peer = format!("peer_identity=\"{GATEWAY_ID}\"");
    let api_metrics = api.metrics().await;
    assert!(
        metric(
            &api_metrics,
            &["plexus_tcp_connections_total", "mtls=\"true\"", &peer]
        )
        .is_some_and(|n| n >= 1.0),
        "{api_metrics}"
    );
    let gw_metrics = gateway.metrics().await;
    assert!(
        metric(
            &gw_metrics,
            &[
                "plexus_requests_total",
                "listener=\"public/http\"",
                "code=\"404\""
            ]
        )
        .is_some_and(|n| n >= 1.0),
        "{gw_metrics}"
    );
}

/// Scenario: HTTPS listener terminates TLS and picks up a rotated certificate
#[tokio::test]
async fn https_listener_terminates_tls_and_picks_up_a_rotated_certificate() {
    let s = Setup::new().await;
    let https = free_port();
    let mut mesh = Mesh::prepare(&s.yaml(&https_listener(https, "shop-cert"), ""));
    let first = Ca::generate("first.example").unwrap();
    let second = Ca::generate("second.example").unwrap();
    write_credential(&mesh.dir.join("certs"), "shop-cert", &first);
    mesh.start_control().await.unwrap();
    let _api = mesh.proxy("api", "api-token").await;
    let gateway = Proxy::spawn(mesh.proxy_options(
        "ingress",
        "edge",
        "ingress-token",
        Duration::from_secs(3600),
    ));
    gateway.wait_ready().await;

    let r = https_get(local(https), first.root_pem(), "/")
        .await
        .unwrap();
    assert_eq!((r.status, r.body.as_str()), (200, "api"));
    assert_eq!(
        r.headers
            .get("x-echo-forwarded-proto")
            .and_then(|v| v.to_str().ok()),
        Some("https")
    );
    assert!(
        https_get(local(https), second.root_pem(), "/")
            .await
            .is_err(),
        "the second CA is not used yet"
    );

    write_credential(&mesh.dir.join("certs"), "shop-cert", &second);
    let started = tokio::time::Instant::now();
    let rotated = eventually(Duration::from_secs(10), || async {
        https_get(local(https), second.root_pem(), "/")
            .await
            .is_ok_and(|r| r.status == 200)
    })
    .await;
    assert!(
        rotated,
        "new connections never presented the new certificate"
    );
    eprintln!("rotated after {:?}", started.elapsed());
    assert!(
        https_get(local(https), first.root_pem(), "/")
            .await
            .is_err(),
        "the old certificate is no longer served"
    );

    // A broken replacement keeps the current certificate.
    std::fs::write(
        mesh.dir.join("certs/shop-cert/tls.crt"),
        "not a certificate",
    )
    .unwrap();
    tokio::time::sleep(plexus_proxy::gateway::RELOAD_CHECK + Duration::from_millis(500)).await;
    let _ = https_get(local(https), second.root_pem(), "/").await;
    let r = https_get(local(https), second.root_pem(), "/")
        .await
        .unwrap();
    assert_eq!(r.status, 200);
}

/// Scenario: HTTPS gateway listeners prefer hybrid post-quantum key exchange
#[tokio::test]
async fn https_gateway_listeners_prefer_hybrid_post_quantum_key_exchange() {
    let s = Setup::new().await;
    let https = free_port();
    let mut mesh = Mesh::prepare(&s.yaml(&https_listener(https, "shop-cert"), ""));
    let ca = Ca::generate("edge.example").unwrap();
    write_credential(&mesh.dir.join("certs"), "shop-cert", &ca);
    mesh.start_control().await.unwrap();
    let _api = mesh.proxy("api", "api-token").await;
    let gateway = Proxy::spawn(mesh.proxy_options(
        "ingress",
        "edge",
        "ingress-token",
        Duration::from_secs(3600),
    ));
    gateway.wait_ready().await;

    let mut seen = Vec::new();
    for provider in [plexus_identity::provider(), classical_provider()] {
        let (r, group) = https_get_with(local(https), ca.root_pem(), "/", provider)
            .await
            .unwrap();
        println!("{group}: {} {}", r.status, r.body);
        seen.push((r.status, group));
    }
    assert_eq!(seen, [(200, "X25519MLKEM768"), (200, "X25519")]);
    let m = gateway.metrics().await;
    let lines: Vec<&str> = m
        .lines()
        .filter(|l| l.starts_with("plexus_tls_handshakes_total"))
        .collect();
    println!("{lines:#?}");
    for group in ["X25519MLKEM768", "X25519"] {
        assert_eq!(
            metric(
                &m,
                &[
                    "plexus_tls_handshakes_total",
                    "listener=\"public/https\"",
                    &format!("group=\"{group}\"")
                ]
            ),
            Some(1.0),
            "{group}"
        );
    }
}

/// Scenario: Missing credential is rejected until it appears
#[tokio::test]
async fn missing_credential_is_rejected_until_it_appears() {
    let s = Setup::new().await;
    let (mesh, _api, gateway) = start(&s.yaml("", "")).await;
    let before = gateway.version().await;

    let https = free_port();
    mesh.write_mesh(&s.yaml(&https_listener(https, "late-cert"), ""));
    let nacked = eventually(Duration::from_secs(5), || async {
        metric(&gateway.metrics().await, &["plexus_config_nacks_total"]).is_some_and(|n| n >= 1.0)
    })
    .await;
    assert!(nacked, "{}", mesh.proxies().await);
    let proxies = mesh.proxies().await;
    let nack = proxies
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "ingress")
        .map(|p| p["last_nack"]["error"].to_string())
        .unwrap_or_default();
    assert!(nack.contains("late-cert"), "{nack}");
    assert_eq!(gateway.version().await, before, "the previous config stays");
    let r = plexus_echo::get(local(s.http), HOST, "/", &[])
        .await
        .unwrap();
    assert_eq!(r.status, 200, "the HTTP listener keeps serving");

    let ca = Ca::generate("late.example").unwrap();
    write_credential(&mesh.dir.join("certs"), "late-cert", &ca);
    let applied = eventually(Duration::from_secs(10), || async {
        https_get(local(https), ca.root_pem(), "/")
            .await
            .is_ok_and(|r| r.status == 200)
    })
    .await;
    assert!(applied, "{}", mesh.proxies().await);
    assert_ne!(gateway.version().await, before);
}

/// Scenario: Gateway checks tokens and request rules
#[tokio::test]
async fn gateway_checks_tokens_and_request_rules() {
    let s = Setup::new().await;
    let signer = Signer::generate("k1").unwrap();
    let forger = Signer::generate("k1").unwrap();
    let policies = format!(
        "jwtPolicies:
  - name: users
    namespace: edge
    spec:
      selector: {{ matchLabels: {{ app: ingress }} }}
      issuers: [{{ issuer: \"{ISSUER}\", audiences: [shop], jwks: '{jwks}' }}]
accessPolicies:
  - name: edge-requests
    namespace: edge
    spec:
      selector: {{ matchLabels: {{ app: ingress }} }}
      rules:
        - paths: [\"/public/*\"]
        - from: [{{ requestPrincipals: [\"{ISSUER}/admin\"] }}]
",
        jwks = signer.jwks()
    );
    let (_mesh, _api, gateway) = start(&s.yaml("", &policies)).await;
    let admin = format!(
        "Bearer {}",
        signer.token(ISSUER, "admin", "shop", 300).unwrap()
    );
    let forged = format!(
        "Bearer {}",
        forger.token(ISSUER, "admin", "shop", 300).unwrap()
    );
    let get = |path: &'static str, auth: Option<String>| {
        let addr = local(s.http);
        async move {
            let headers: Vec<(&str, &str)> = auth
                .as_deref()
                .map(|a| vec![("authorization", a)])
                .unwrap_or_default();
            plexus_echo::get(addr, HOST, path, &headers)
                .await
                .unwrap()
                .status
        }
    };

    assert_eq!(get("/public/a", None).await, 200);
    let reached = s.app_requests();
    assert_eq!(get("/private", None).await, 403);
    assert_eq!(
        get("/public/../private", None).await,
        403,
        "normalized first"
    );
    assert_eq!(get("/private", Some(forged.clone())).await, 401);
    assert_eq!(get("/public%2F..%2Fprivate", None).await, 400);
    assert_eq!(
        s.app_requests(),
        reached,
        "refused requests never reach api"
    );
    assert_eq!(get("/private", Some(admin)).await, 200);
    let m = gateway.metrics().await;
    assert!(
        metric(
            &m,
            &["plexus_jwt_rejected_total", "listener=\"public/http\""]
        )
        .is_some_and(|n| n >= 1.0),
        "{m}"
    );
    assert!(
        metric(
            &m,
            &["plexus_authz_denied_total", "listener=\"public/http\""]
        )
        .is_some_and(|n| n >= 2.0),
        "{m}"
    );
}

/// Scenario: Gateway refuses requests that are not for a path
#[tokio::test]
async fn gateway_refuses_requests_that_are_not_for_a_path() {
    let s = Setup::new().await;
    let (_mesh, _api, _gateway) = start(&s.yaml("", "")).await;
    let host = format!("Host: {HOST}\r\nConnection: close\r\n\r\n");
    for line in [
        format!("CONNECT {HOST}:443 HTTP/1.1"),
        "OPTIONS * HTTP/1.1".to_owned(),
        "GET /public;x HTTP/1.1".to_owned(),
        "GET /public/..;/private HTTP/1.1".to_owned(),
        "GET /public%3Bx HTTP/1.1".to_owned(),
    ] {
        assert_eq!(
            raw_status(s.http, &format!("{line}\r\n{host}")).await,
            400,
            "{line}"
        );
    }
    assert_eq!(s.app_requests(), 0, "none reached api");
    assert_eq!(
        raw_status(s.http, &format!("GET /public HTTP/1.1\r\n{host}")).await,
        200
    );
}

/// Scenario: Gateway requests without a route timeout are bounded
#[tokio::test]
async fn gateway_requests_without_a_route_timeout_are_bounded() {
    let s = Setup::new().await;
    let yaml = s.yaml("", "").replace(
        "      http: [{ route: [{ host: api }] }]",
        "      http:
        - { matches: [{ path: { prefix: /patient } }], route: [{ host: api }], timeout: 3s }
        - route: [{ host: api }]",
    );
    assert!(yaml.contains("/patient"), "route rules replaced");
    let limits = GatewayLimits {
        request_timeout: Some(Duration::from_secs(1)),
        ..GatewayLimits::default()
    };
    let (_mesh, _api, _gateway) = start_with(&yaml, limits).await;
    let slow = [("x-echo-delay-ms", "2000")];

    let started = tokio::time::Instant::now();
    let r = plexus_echo::get(local(s.http), HOST, "/slow", &slow)
        .await
        .unwrap();
    let took = started.elapsed();
    println!("route without timeout: {} after {took:?}", r.status);
    assert_eq!(r.status, 504);
    assert!(
        took >= Duration::from_millis(900) && took < Duration::from_millis(1900),
        "{took:?}"
    );

    let started = tokio::time::Instant::now();
    let r = plexus_echo::get(local(s.http), HOST, "/patient", &slow)
        .await
        .unwrap();
    println!(
        "route with a 3 s timeout: {} {} after {:?}",
        r.status,
        r.body,
        started.elapsed()
    );
    assert_eq!((r.status, r.body.as_str()), (200, "api"));
}

/// Scenario: Idle gateway connections are closed
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_gateway_connections_are_closed() {
    let s = Setup::new().await;
    let limits = GatewayLimits {
        idle_timeout: Duration::from_secs(1),
        ..GatewayLimits::default()
    };
    let (_mesh, _api, _gateway) = start_with(&s.yaml("", ""), limits).await;
    let limit = Duration::from_secs(3);
    let early = Duration::from_millis(900);

    let mut silent = TcpStream::connect(local(s.http)).await.unwrap();
    let (got, after) = read_until_closed(&mut silent, limit)
        .await
        .expect("a connection that sends nothing stays open");
    assert!(got.is_empty() && after >= early, "{got:?} after {after:?}");
    eprintln!("silent connection closed after {after:?}");

    let mut partial = TcpStream::connect(local(s.http)).await.unwrap();
    partial
        .write_all(format!("GET / HTTP/1.1\r\nHost: {HOST}\r\nx-slow: ").as_bytes())
        .await
        .unwrap();
    let (got, after) = read_until_closed(&mut partial, limit)
        .await
        .expect("a connection with partial headers stays open");
    assert!(got.is_empty() && after >= early, "{got:?} after {after:?}");
    eprintln!("partial headers closed after {after:?}");

    let mut keep_alive = TcpStream::connect(local(s.http)).await.unwrap();
    keep_alive
        .write_all(format!("GET / HTTP/1.1\r\nHost: {HOST}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let (got, after) = read_until_closed(&mut keep_alive, limit)
        .await
        .expect("an idle keep-alive connection stays open");
    assert!(got.starts_with("HTTP/1.1 200"), "{got}");
    assert!(after >= early, "closed after {after:?}");
    eprintln!("keep-alive connection closed after {after:?}");

    let tcp = TcpStream::connect(local(s.http)).await.unwrap();
    let (mut h2, conn) = hyper::client::conn::http2::handshake(
        hyper_util::rt::TokioExecutor::new(),
        TokioIo::new(tcp),
    )
    .await
    .unwrap();
    let conn = tokio::spawn(conn);
    let req = http::Request::get(format!("http://{HOST}/"))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let resp = h2.send_request(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let _ = resp.into_body().collect().await.unwrap();
    let started = tokio::time::Instant::now();
    assert!(
        tokio::time::timeout(limit, conn).await.is_ok(),
        "an idle HTTP/2 connection stays open"
    );
    eprintln!("HTTP/2 connection closed after {:?}", started.elapsed());

    let slow = plexus_echo::get(local(s.http), HOST, "/", &[("x-echo-delay-ms", "2000")])
        .await
        .unwrap();
    assert_eq!(slow.status, 200, "a request in progress is not cut");
}

/// Scenario: Gateway listeners cap open connections
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gateway_listeners_cap_open_connections() {
    let s = Setup::new().await;
    let limits = GatewayLimits {
        max_connections: 2,
        ..GatewayLimits::default()
    };
    let (_mesh, _api, gateway) = start_with(&s.yaml("", ""), limits).await;
    let mut first = KeepAlive::connect(local(s.http)).await.unwrap();
    let mut second = KeepAlive::connect(local(s.http)).await.unwrap();
    assert_eq!(first.get(HOST, "/").await.unwrap().status, 200);
    assert_eq!(second.get(HOST, "/").await.unwrap().status, 200);

    let mut third = TcpStream::connect(local(s.http)).await.unwrap();
    let _ = third
        .write_all(format!("GET / HTTP/1.1\r\nHost: {HOST}\r\n\r\n").as_bytes())
        .await;
    let (got, after) = read_until_closed(&mut third, Duration::from_secs(2))
        .await
        .expect("the third connection stays open");
    assert!(got.is_empty(), "no reply: {got}");
    eprintln!("third connection closed after {after:?}");
    let m = gateway.metrics().await;
    assert_eq!(
        metric(
            &m,
            &[
                "plexus_connections_overflow_total",
                "listener=\"public/http\""
            ]
        ),
        Some(1.0),
        "{m}"
    );
    assert_eq!(
        second.get(HOST, "/").await.unwrap().status,
        200,
        "open ones keep working"
    );

    drop(first);
    let reopened = eventually(Duration::from_secs(3), || async {
        plexus_echo::get(local(s.http), HOST, "/", &[])
            .await
            .is_ok_and(|r| r.status == 200)
    })
    .await;
    assert!(reopened, "a new connection works once one closes");
}
