//! HTTP/2 between proxies, from the proxy-traffic spec.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use plexus_api::v1::SignRequest;
use plexus_api::v1::certificates_client::CertificatesClient;
use plexus_echo::{Behaviour, Echo, Reply};
use plexus_identity::CertStore;
use tokio::net::{TcpListener, TcpStream};

use crate::common::*;

const CLIENT_ID: &str = "spiffe://cluster.local/ns/demo/sa/client";
const API_ID: &str = "spiffe://cluster.local/ns/demo/sa/api";
const GATEWAY_ID: &str = "spiffe://cluster.local/ns/edge/sa/ingress";
const API_CLUSTER: &str = "outbound|8080||api.demo.svc.cluster.local";
const SLOW: (&str, &str) = ("x-echo-delay-ms", "300");

/// `api` behind its own proxy in STRICT mode; the client proxy calls it
/// through `listen`.
struct Setup {
    app: Echo,
    inbound: u16,
    listen: u16,
}

impl Setup {
    async fn new() -> Self {
        Self {
            app: plexus_echo::start("api", Behaviour::default())
                .await
                .unwrap(),
            inbound: free_port(),
            listen: free_port(),
        }
    }

    /// `http` declares the inbound target port HTTP; `extra` is appended as is.
    fn yaml(&self, http: bool, extra: &str) -> String {
        format!(
            "settings: {{ mtlsMode: STRICT }}
services:
  - name: api
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}]
proxies:
  - id: client
    namespace: demo
    listeners: [{{ name: out, port: {listen}, protocol: http, servicePort: 8080 }}]
  - id: api
    namespace: demo
    labels: {{ app: api }}
    inbound: [{{ name: inbound, port: {inbound}, targetPort: {app}{protocol} }}]
{extra}",
            inbound = self.inbound,
            listen = self.listen,
            app = self.app.addr.port(),
            protocol = if http { ", protocol: http" } else { "" },
        )
    }

    fn app_requests(&self) -> u64 {
        self.app.stats.requests.load(Ordering::Relaxed)
    }
}

/// `n` GETs for `host` sent to `addr` at once, each on its own connection.
async fn concurrent_gets(
    addr: SocketAddr,
    host: &'static str,
    n: usize,
    headers: &[(&'static str, &'static str)],
) -> Vec<Reply> {
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..n {
        let headers = headers.to_vec();
        tasks.spawn(async move { plexus_echo::get(addr, host, "/", &headers).await.unwrap() });
    }
    let mut out = Vec::new();
    while let Some(r) = tasks.join_next().await {
        out.push(r.unwrap());
    }
    out
}

fn ok_count(replies: &[Reply], body: &str) -> usize {
    replies
        .iter()
        .filter(|r| r.status == 200 && r.body == body)
        .count()
}

/// The `x-echo-protocol` values the application reported.
fn app_protocols(replies: &[Reply]) -> BTreeSet<String> {
    replies
        .iter()
        .filter_map(|r| r.headers.get("x-echo-protocol"))
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect()
}

fn upstream(metrics: &str, protocol: &str) -> Option<f64> {
    metric(
        metrics,
        &[
            "plexus_upstream_connections_total",
            &format!("cluster=\"{API_CLUSTER}\""),
            &format!("protocol=\"{protocol}\""),
        ],
    )
}

fn accepted_from(metrics: &str, peer: &str) -> Option<f64> {
    metric(
        metrics,
        &[
            "plexus_tcp_connections_total",
            "mtls=\"true\"",
            &format!("peer_identity=\"{peer}\""),
        ],
    )
}

/// A workload certificate for `token`, as a proxy would hold it.
pub(crate) async fn workload_store(mesh: &Mesh, token: &str) -> Arc<CertStore> {
    let (key, csr) = plexus_identity::generate_csr(&[]).unwrap();
    let channel = plexus_proxy::control::channel(&mesh.url(), "localhost", &mesh.root_pem).unwrap();
    let mut req = tonic::Request::new(SignRequest {
        csr_pem: csr,
        ttl_seconds: 600,
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let resp = CertificatesClient::new(channel)
        .sign(req)
        .await
        .unwrap()
        .into_inner();
    let store = CertStore::new("cluster.local");
    store.set_cert(
        plexus_identity::WorkloadCert::from_pem(&resp.cert_chain_pem, &key.serialize_pem())
            .unwrap(),
    );
    store.set_trust_bundle(&resp.trust_bundle_pem).unwrap();
    store
}

/// The protocols an inbound listener of a proxy built before HTTP/2 between
/// proxies negotiated, one per connection.
type Negotiated = Arc<Mutex<Vec<Vec<u8>>>>;

/// An inbound listener on `port` as proxies built before HTTP/2 between
/// proxies ran it: mesh mTLS accepting `plexus-mesh` only, relayed to `app`.
async fn old_inbound(store: Arc<CertStore>, port: u16, app: SocketAddr) -> Negotiated {
    let acceptor = tokio_rustls::TlsAcceptor::from(plexus_identity::server_config(&store).unwrap());
    let listener = TcpListener::bind(local(port)).await.unwrap();
    let seen = Negotiated::default();
    let record = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, record) = (acceptor.clone(), record.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let alpn = tls.get_ref().1.alpn_protocol().unwrap_or_default().to_vec();
                record.lock().unwrap().push(alpn);
                if let Ok(mut upstream) = TcpStream::connect(app).await {
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
                }
            });
        }
    });
    seen
}

/// Scenario: Concurrent requests share one HTTP/2 connection
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_share_one_http2_connection() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml(false, "")).await;
    let api = mesh.proxy("api", "api-token").await;
    let client = mesh.proxy("client", "client-token").await;
    let replies = concurrent_gets(
        local(s.listen),
        "api.demo:8080",
        20,
        &[SLOW, ("x-echo-expect-host", "api.demo:8080")],
    )
    .await;
    let (cm, am) = (client.metrics().await, api.metrics().await);
    let served = metric(
        &am,
        &[
            "plexus_requests_total",
            "listener=\"inbound\"",
            "code=\"200\"",
        ],
    );
    let in_flight = s.app.stats.max_in_flight.load(Ordering::Relaxed);
    println!(
        "20 at once: {} answered 200 api, application saw {:?} with at most {in_flight} in flight; server accepted {:?} mTLS connections from the client and served {served:?} requests; client opened http2 {:?}, http1 {:?}",
        ok_count(&replies, "api"),
        app_protocols(&replies),
        accepted_from(&am, CLIENT_ID),
        upstream(&cm, "http2"),
        upstream(&cm, "http1"),
    );
    assert_eq!(ok_count(&replies, "api"), 20);
    assert_eq!(
        app_protocols(&replies),
        BTreeSet::from(["HTTP/1.1".to_owned()])
    );
    assert_eq!(accepted_from(&am, CLIENT_ID), Some(1.0));
    assert_eq!(served, Some(20.0));
    assert_eq!(upstream(&cm, "http2"), Some(1.0));
    assert_eq!(upstream(&cm, "http1"), None);
    assert!(in_flight > 1, "the requests overlapped: {in_flight}");
}

/// Scenario: A server proxy without HTTP/2 gets HTTP/1.1
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_proxy_without_http2_gets_http1() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml(false, "")).await;
    let seen = old_inbound(
        workload_store(&mesh, "api-token").await,
        s.inbound,
        s.app.addr,
    )
    .await;
    let client = mesh.proxy("client", "client-token").await;
    let replies = concurrent_gets(local(s.listen), "api.demo:8080", 10, &[SLOW]).await;
    let more = concurrent_gets(local(s.listen), "api.demo:8080", 10, &[SLOW]).await;
    let cm = client.metrics().await;
    let negotiated: BTreeSet<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    let connections = seen.lock().unwrap().len();
    println!(
        "old server: {} and {} of 10 answered 200 api over {connections} connections negotiating {negotiated:?}; client opened http1 {:?}, http2 {:?}",
        ok_count(&replies, "api"),
        ok_count(&more, "api"),
        upstream(&cm, "http1"),
        upstream(&cm, "http2"),
    );
    assert_eq!(ok_count(&replies, "api") + ok_count(&more, "api"), 20);
    assert_eq!(negotiated, BTreeSet::from(["plexus-mesh".to_owned()]));
    assert!(
        connections > 1,
        "HTTP/1.1 needs a connection per request in flight"
    );
    assert_eq!(
        upstream(&cm, "http1"),
        Some(f64::from(u32::try_from(connections).unwrap()))
    );
    assert_eq!(upstream(&cm, "http2"), None);
}

/// Scenario: A client proxy without HTTP/2 is still served
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_proxy_without_http2_is_still_served() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml(false, "")).await;
    let api = mesh.proxy("api", "api-token").await;
    // Mesh mTLS as client proxies built before HTTP/2 between proxies offer it.
    let old = plexus_identity::client_config(
        &workload_store(&mesh, "client-token").await,
        vec![API_ID.to_owned()],
    )
    .unwrap();
    let mut answers = Vec::new();
    for _ in 0..3 {
        let r = plexus_echo::get_tls(
            local(s.inbound),
            "api",
            "api.demo:8080",
            "/",
            &[],
            old.clone(),
        )
        .await
        .unwrap();
        answers.push(r);
    }
    let am = api.metrics().await;
    println!(
        "old client: {} of 3 answered 200 api, application saw {:?}, server accepted {:?} mTLS connections from sa/client",
        ok_count(&answers, "api"),
        app_protocols(&answers),
        accepted_from(&am, CLIENT_ID),
    );
    assert_eq!(ok_count(&answers, "api"), 3);
    assert_eq!(
        app_protocols(&answers),
        BTreeSet::from(["HTTP/1.1".to_owned()])
    );
    assert_eq!(accepted_from(&am, CLIENT_ID), Some(3.0));
}

/// Scenario: Requests between proxies are checked one by one over HTTP/2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_between_proxies_are_checked_one_by_one_over_http2() {
    let s = Setup::new().await;
    let policy = format!(
        "accessPolicies:
  - name: api-requests
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      action: ALLOW
      rules: [{{ from: [{{ principals: [\"{CLIENT_ID}\"] }}], paths: [\"/public/*\"] }}]
"
    );
    let mesh = Mesh::start(&s.yaml(true, &policy)).await;
    let api = mesh.proxy("api", "api-token").await;
    let client = mesh.proxy("client", "client-token").await;
    let get = |path: &'static str| async move {
        plexus_echo::get(local(s.listen), "api.demo:8080", path, &[])
            .await
            .unwrap()
    };
    let (allowed, refused) = (get("/public/a").await, get("/private").await);
    let (cm, am) = (client.metrics().await, api.metrics().await);
    println!(
        "GET /public/a: {} {}, GET /private: {} {}; application requests {}; client opened http2 {:?}, http1 {:?}; server accepted {:?}",
        allowed.status,
        allowed.body.trim(),
        refused.status,
        refused.body.trim(),
        s.app_requests(),
        upstream(&cm, "http2"),
        upstream(&cm, "http1"),
        accepted_from(&am, CLIENT_ID),
    );
    assert_eq!((allowed.status, allowed.body.as_str()), (200, "api"));
    assert_eq!(refused.status, 403);
    assert_eq!(s.app_requests(), 1);
    assert_eq!(upstream(&cm, "http2"), Some(1.0));
    assert_eq!(upstream(&cm, "http1"), None);
    assert_eq!(accepted_from(&am, CLIENT_ID), Some(1.0));
}

/// Scenario: Revoked access closes HTTP/2 connections between proxies
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoked_access_closes_http2_connections_between_proxies() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml(false, "")).await;
    let api = mesh.proxy("api", "api-token").await;
    let client = mesh.proxy("client", "client-token").await;
    let listen = s.listen;
    let first = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(first.status, 200);
    let slow = tokio::spawn(async move {
        plexus_echo::get(
            local(listen),
            "api.demo:8080",
            "/",
            &[("x-echo-delay-ms", "5000")],
        )
        .await
        .map(|r| (r.status, Instant::now()))
    });
    assert!(
        eventually(Duration::from_secs(5), || async { s.app_requests() == 2 }).await,
        "the slow request reached the application"
    );
    let version = api.version().await;
    let deny = format!(
        "accessPolicies:
  - name: no-client
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      action: DENY
      rules: [{{ from: [{{ principals: [\"{CLIENT_ID}\"] }}] }}]
"
    );
    let written = Instant::now();
    mesh.write_mesh(&s.yaml(false, &deny));
    assert!(
        eventually(Duration::from_secs(10), || async {
            api.version().await != version
        })
        .await
    );
    let open = slow.await.unwrap();
    let after = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    let (cm, am) = (client.metrics().await, api.metrics().await);
    let denied = metric(&am, &["plexus_authz_denied_total", "listener=\"inbound\""]);
    println!(
        "open request answered {:?}; request after the change: {} {}; application requests {}; denied {denied:?}; client opened http2 {:?}",
        open.as_ref().map(|(status, _)| *status).ok(),
        after.status,
        after.body.trim(),
        s.app_requests(),
        upstream(&cm, "http2"),
    );
    let (status, ended) = open.unwrap();
    assert_ne!(status, 200);
    // Cut by the change, well before the application would have answered.
    let open_after_change = ended.checked_duration_since(written);
    println!("open request ended {open_after_change:?} after the policy was written");
    assert!(open_after_change.is_some_and(|d| d < Duration::from_secs(3)));
    assert_ne!(after.status, 200);
    assert_eq!(s.app_requests(), 2);
    assert!(denied.is_some_and(|n| n >= 1.0));
}

/// Scenario: Gateways reach sidecars over HTTP/2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gateways_reach_sidecars_over_http2() {
    let app = plexus_echo::start("api", Behaviour::default())
        .await
        .unwrap();
    let (inbound, http) = (free_port(), free_port());
    let yaml = format!(
        "settings: {{ mtlsMode: STRICT }}
services:
  - name: api
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}]
proxies:
  - id: api
    namespace: demo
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
      listeners: [{{ name: http, port: {http}, protocol: HTTP, hosts: [shop.example.com] }}]
routes:
  - name: shop
    namespace: demo
    spec: {{ hosts: [shop.example.com], gateways: [edge/public], http: [{{ route: [{{ host: api }}] }}] }}
",
        app = app.addr.port()
    );
    let mesh = Mesh::start(&yaml).await;
    let api = mesh.proxy("api", "api-token").await;
    let gateway = Proxy::spawn(mesh.proxy_options(
        "ingress",
        "edge",
        "ingress-token",
        Duration::from_secs(3600),
    ));
    gateway.wait_ready().await;
    let replies = concurrent_gets(local(http), "shop.example.com", 10, &[SLOW]).await;
    let (gm, am) = (gateway.metrics().await, api.metrics().await);
    println!(
        "gateway, 10 at once: {} answered 200 api, application saw {:?}; gateway opened http2 {:?}, http1 {:?}; server accepted {:?} from the gateway",
        ok_count(&replies, "api"),
        app_protocols(&replies),
        upstream(&gm, "http2"),
        upstream(&gm, "http1"),
        accepted_from(&am, GATEWAY_ID),
    );
    assert_eq!(ok_count(&replies, "api"), 10);
    assert_eq!(
        app_protocols(&replies),
        BTreeSet::from(["HTTP/1.1".to_owned()])
    );
    assert_eq!(upstream(&gm, "http2"), Some(1.0));
    assert_eq!(upstream(&gm, "http1"), None);
    assert_eq!(accepted_from(&am, GATEWAY_ID), Some(1.0));
}
