//! Ambient mode: node proxies and the control plane, from the ambient-mode
//! spec. Pods are loopback aliases: 127.0.0.11 and 127.0.0.12 on node a,
//! 127.0.0.21 on node b. Node listeners have a fixed original destination, as
//! local-mode capture listeners do.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use plexus_api::v1::certificates_client::CertificatesClient;
use plexus_api::v1::discovery_client::DiscoveryClient;
use plexus_api::v1::{DiscoveryRequest, Node, ProxyRole, SignRequest};
use plexus_echo::Behaviour;
use plexus_proxy::TokenSource;
use plexus_proxy::node::{Capture, Direction, NodeListener, NodeOptions, WAIT_PROBE, WAIT_REPLY};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::oneshot;

use crate::common::*;

const CLIENT_ID: &str = "spiffe://cluster.local/ns/demo/sa/client";
const OTHER_ID: &str = "spiffe://cluster.local/ns/demo/sa/other";
const API_ID: &str = "spiffe://cluster.local/ns/demo/sa/api";
const CLIENT_IP: [u8; 4] = [127, 0, 0, 11];
const OTHER_IP: [u8; 4] = [127, 0, 0, 12];
const API_IP: [u8; 4] = [127, 0, 0, 21];
const VIP: &str = "10.96.0.21:80";

fn ip(a: [u8; 4]) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(a))
}

/// A line server on `addr`: for each connection it reads one line and answers
/// `<name> <peer address> <line>`, then echoes.
struct PeerApp {
    addr: SocketAddr,
    connections: Arc<AtomicU32>,
}

impl PeerApp {
    async fn start(at: [u8; 4], name: &'static str) -> Self {
        let listener = TcpListener::bind((ip(at), 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicU32::new(0));
        let count = connections.clone();
        tokio::spawn(async move {
            while let Ok((s, peer)) = listener.accept().await {
                count.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let mut s = BufReader::new(s);
                    let mut line = String::new();
                    if s.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let reply = format!("{name} {} {}\n", peer.ip(), line.trim_end());
                    if s.get_mut().write_all(reply.as_bytes()).await.is_err() {
                        return;
                    }
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 || s.get_mut().write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Self { addr, connections }
    }

    fn connections(&self) -> u32 {
        self.connections.load(Ordering::Relaxed)
    }
}

/// A connection from `from` (or the default address) to `to`.
async fn connect_from(from: Option<[u8; 4]>, to: SocketAddr) -> TcpStream {
    let socket = TcpSocket::new_v4().unwrap();
    if let Some(from) = from {
        socket.bind(SocketAddr::new(ip(from), 0)).unwrap();
    }
    socket.connect(to).await.unwrap()
}

/// Send `hi` and read the answer line; empty when the connection closes first.
async fn hello(stream: &mut BufReader<TcpStream>) -> String {
    if stream.get_mut().write_all(b"hi\n").await.is_err() {
        return String::new();
    }
    let mut line = String::new();
    match tokio::time::timeout(Duration::from_secs(8), stream.read_line(&mut line)).await {
        Ok(Ok(_)) => line.trim_end().to_owned(),
        _ => String::new(),
    }
}

/// One `hi` exchange from `from` to `to`.
async fn call(from: Option<[u8; 4]>, to: SocketAddr) -> String {
    hello(&mut BufReader::new(connect_from(from, to).await)).await
}

/// A raw HTTP/1.1 GET from `from` through `to`; the whole response.
async fn http_get(from: [u8; 4], to: SocketAddr, host: &str) -> String {
    let mut s = connect_from(Some(from), to).await;
    let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(8), s.read_to_string(&mut out)).await;
    out
}

/// Whether the peer closes `stream` within `within`.
async fn closed(stream: &mut BufReader<TcpStream>, within: Duration) -> bool {
    let mut buf = [0u8; 64];
    matches!(
        tokio::time::timeout(within, stream.read(&mut buf)).await,
        Ok(Ok(0) | Err(_))
    )
}

struct NodeHandle {
    admin: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
}

impl Drop for NodeHandle {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
    }
}

impl NodeHandle {
    fn spawn(mesh: &Mesh, name: &str, token: &str, listeners: Vec<NodeListener>) -> Self {
        Self::spawn_with(mesh, name, token, listeners, None)
    }

    fn spawn_with(
        mesh: &Mesh,
        name: &str,
        token: &str,
        listeners: Vec<NodeListener>,
        capture: Option<Arc<dyn Capture>>,
    ) -> Self {
        let admin = local(free_port());
        let opts = NodeOptions {
            node_name: name.into(),
            control_plane: mesh.url(),
            control_plane_name: "localhost".into(),
            ca_root_pem: mesh.root_pem.clone(),
            token: TokenSource::Static(token.into()),
            trust_domain: "cluster.local".into(),
            admin_addr: admin,
            cert_ttl: Duration::from_secs(3600),
            listeners,
            transparent: false,
            capture,
        };
        let (stop, rx) = oneshot::channel();
        tokio::spawn(plexus_proxy::node::run(opts, async {
            let _ = rx.await;
        }));
        Self {
            admin,
            stop: Some(stop),
        }
    }

    async fn dump(&self) -> serde_json::Value {
        match plexus_echo::get(self.admin, "localhost", "/config_dump", &[]).await {
            Ok(r) => serde_json::from_str(&r.body).unwrap_or_default(),
            Err(_) => serde_json::Value::Null,
        }
    }

    /// The pods it serves, as `namespace/pod`.
    async fn serving(&self) -> Vec<String> {
        let dump = self.dump().await;
        dump["workloads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["serving"] == true)
            .map(|w| {
                format!(
                    "{}/{}",
                    w["namespace"].as_str().unwrap_or(""),
                    w["pod"].as_str().unwrap_or("")
                )
            })
            .collect()
    }

    async fn wait_serving(&self, pods: &[&str]) {
        let ok = eventually(Duration::from_secs(15), || async {
            self.serving().await == pods
        })
        .await;
        assert!(
            ok,
            "node serves {:?}, wanted {pods:?}",
            self.serving().await
        );
    }

    async fn metrics(&self) -> String {
        plexus_echo::get(self.admin, "localhost", "/stats/prometheus", &[])
            .await
            .map(|r| r.body)
            .unwrap_or_default()
    }

    async fn metric(&self, fragments: &[&str]) -> f64 {
        metric(&self.metrics().await, fragments).unwrap_or(0.0)
    }
}

fn listener(name: &str, direction: Direction, original_dst: SocketAddr) -> NodeListener {
    NodeListener {
        name: name.into(),
        addr: local(free_port()),
        direction,
        original_dst: Some(original_dst),
    }
}

/// Node a (client-0 and other-0) and node b (api-0), each with its proxy.
struct Setup {
    api: PeerApp,
    other: PeerApp,
    ext: PeerApp,
    /// Node b's inbound listener, the mesh endpoint of `api`.
    api_endpoint: NodeListener,
    /// Node a's outbound listeners by destination.
    to_api: NodeListener,
    to_vip: NodeListener,
    to_other: NodeListener,
    to_ext: NodeListener,
    /// Node b's inbound listener for an address that is no workload.
    to_nobody: NodeListener,
}

impl Setup {
    async fn new() -> Self {
        let api = PeerApp::start(API_IP, "api").await;
        let other = PeerApp::start(OTHER_IP, "other").await;
        let ext = PeerApp::start([127, 0, 0, 31], "ext").await;
        let api_endpoint = listener("inbound", Direction::Inbound, api.addr);
        Self {
            to_api: listener("outbound", Direction::Outbound, api_endpoint.addr),
            to_vip: listener("outbound-vip", Direction::Outbound, VIP.parse().unwrap()),
            to_other: listener("outbound-other", Direction::Outbound, other.addr),
            to_ext: listener("outbound-ext", Direction::Outbound, ext.addr),
            to_nobody: listener(
                "inbound-nobody",
                Direction::Inbound,
                "127.0.0.98:9".parse().unwrap(),
            ),
            api_endpoint,
            api,
            other,
            ext,
        }
    }

    /// `settings` and `extra` are inserted as is.
    fn yaml(&self, settings: &str, extra: &str) -> String {
        format!(
            "settings: {{ mtlsMode: STRICT{settings} }}
services:
  - name: api
    namespace: demo
    vip: 10.96.0.21
    ports: [{{ name: http, port: 80, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {ep}, serviceAccount: api, mesh: true }}]
workloads:
  - {{ namespace: demo, name: client-0, serviceAccount: client, address: 127.0.0.11, node: a, ambient: true }}
  - {{ namespace: demo, name: other-0, serviceAccount: other, address: 127.0.0.12, node: a, ambient: true, labels: {{ app: other }} }}
  - {{ namespace: demo, name: web-0, serviceAccount: web, address: 127.0.0.13, node: a }}
  - {{ namespace: demo, name: api-0, serviceAccount: api, address: 127.0.0.21, node: b, ambient: true, labels: {{ app: api }} }}
{extra}",
            ep = self.api_endpoint.addr.port(),
        )
    }

    async fn start(&self, mesh: &Mesh) -> (NodeHandle, NodeHandle) {
        let a = NodeHandle::spawn(
            mesh,
            "a",
            "node-a-token",
            vec![
                self.to_api.clone(),
                self.to_vip.clone(),
                self.to_other.clone(),
                self.to_ext.clone(),
            ],
        );
        let b = NodeHandle::spawn(
            mesh,
            "b",
            "node-b-token",
            vec![self.api_endpoint.clone(), self.to_nobody.clone()],
        );
        a.wait_serving(&["demo/client-0", "demo/other-0"]).await;
        b.wait_serving(&["demo/api-0"]).await;
        (a, b)
    }
}

/// Scenario: A node proxy gets its node's ambient workloads
#[tokio::test]
async fn a_node_proxy_gets_its_node_s_ambient_workloads() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (a, _b) = s.start(&mesh).await;
    let dump = a.dump().await;
    let ids: Vec<_> = dump["workloads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["address"].as_str().unwrap().to_owned(),
                w["identity"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        ids,
        [
            ("127.0.0.11".to_owned(), CLIENT_ID.to_owned()),
            ("127.0.0.12".to_owned(), OTHER_ID.to_owned())
        ]
    );
    let proxies = mesh.proxies().await;
    let on_a: Vec<_> = proxies
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["node"] == "a")
        .map(|p| p["identity"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        on_a.len(),
        3,
        "node stream and two workload streams: {proxies}"
    );
    assert!(on_a.contains(&CLIENT_ID.to_owned()) && on_a.contains(&OTHER_ID.to_owned()));

    assert_eq!(
        call(Some(OTHER_IP), s.to_api.addr).await,
        "api 127.0.0.12 hi"
    );
    mesh.write_mesh(&s.yaml("", "").replace(
        "  - { namespace: demo, name: other-0, serviceAccount: other, address: 127.0.0.12, node: a, ambient: true, labels: { app: other } }\n",
        "",
    ));
    a.wait_serving(&["demo/client-0"]).await;
    assert_eq!(
        call(Some(OTHER_IP), s.to_api.addr).await,
        "",
        "a removed workload is not served"
    );
    assert_eq!(
        a.metric(&[
            "plexus_node_unknown_connections_total",
            "listener=\"outbound\""
        ])
        .await,
        1.0
    );
    let gone = eventually(Duration::from_secs(5), || async {
        !mesh.proxies().await.to_string().contains(OTHER_ID)
    })
    .await;
    assert!(gone, "the removed workload's stream is closed");
}

async fn sign(mesh: &Mesh, token: &str, namespace: &str, pod: &str) -> Result<String, tonic::Code> {
    let (_key, csr) = plexus_identity::generate_csr(&[]).unwrap();
    let channel = plexus_proxy::control::channel(&mesh.url(), "localhost", &mesh.root_pem).unwrap();
    let mut req = tonic::Request::new(SignRequest {
        csr_pem: csr,
        ttl_seconds: 600,
        namespace: namespace.into(),
        pod_name: pod.into(),
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let resp = CertificatesClient::new(channel)
        .sign(req)
        .await
        .map_err(|s| s.code())?
        .into_inner();
    let cert = plexus_identity::parse_certs(&resp.cert_chain_pem).unwrap();
    let (_, x509) = x509_parser::parse_x509_certificate(cert[0].as_ref()).unwrap();
    let san = x509.subject_alternative_name().unwrap().unwrap();
    Ok(format!("{:?}", san.value.general_names))
}

async fn open_stream(
    mesh: &Mesh,
    token: &str,
    role: ProxyRole,
    namespace: &str,
    pod: &str,
) -> Result<(), tonic::Code> {
    let channel = plexus_proxy::control::channel(&mesh.url(), "localhost", &mesh.root_pem).unwrap();
    let first = DiscoveryRequest {
        node: Some(Node {
            id: format!("{pod}.{namespace}"),
            namespace: namespace.into(),
            pod_name: pod.into(),
            role: role.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut req = tonic::Request::new(tokio_stream::iter(vec![first]));
    req.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let mut stream = DiscoveryClient::new(channel)
        .stream(req)
        .await
        .map_err(|s| s.code())?
        .into_inner();
    match stream.message().await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(tonic::Code::Ok),
        Err(s) => Err(s.code()),
    }
}

/// Scenario: Only the node proxy of a pod's node acts for it
#[tokio::test]
async fn only_the_node_proxy_of_a_pod_s_node_acts_for_it() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    const DENIED: tonic::Code = tonic::Code::PermissionDenied;
    let workload = ProxyRole::AmbientWorkload;
    assert!(
        sign(&mesh, "node-a-token", "demo", "client-0")
            .await
            .unwrap()
            .contains("spiffe://cluster.local/ns/demo/sa/client")
    );
    assert_eq!(
        open_stream(&mesh, "node-a-token", workload, "demo", "client-0").await,
        Ok(())
    );
    assert_eq!(
        open_stream(&mesh, "node-a-token", ProxyRole::Node, "", "").await,
        Ok(())
    );
    for (token, ns, pod, why) in [
        ("node-b-token", "demo", "client-0", "another node"),
        ("node-a-token", "demo", "web-0", "not ambient"),
        ("node-a-token", "demo", "missing-0", "unknown pod"),
        ("client-token", "demo", "client-0", "a workload token"),
        (
            "unbound-node-token",
            "demo",
            "client-0",
            "a token without a node",
        ),
        (
            "demo-node-token",
            "demo",
            "client-0",
            "plexus-node outside the root namespace",
        ),
    ] {
        assert_eq!(
            sign(&mesh, token, ns, pod).await,
            Err(DENIED),
            "certificate: {why}"
        );
        assert_eq!(
            open_stream(&mesh, token, workload, ns, pod).await,
            Err(DENIED),
            "config: {why}"
        );
    }
    assert_eq!(
        open_stream(&mesh, "client-token", ProxyRole::Node, "", "").await,
        Err(DENIED)
    );
    assert_eq!(
        open_stream(
            &mesh,
            "node-a-token",
            ProxyRole::Unspecified,
            "demo",
            "client-0"
        )
        .await,
        Err(DENIED),
        "a sidecar stream keeps its namespace check"
    );
}

/// Scenario: A node proxy gets nothing for itself
#[tokio::test]
async fn a_node_proxy_gets_nothing_for_itself() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    const DENIED: tonic::Code = tonic::Code::PermissionDenied;
    for token in ["node-a-token", "unbound-node-token"] {
        assert_eq!(
            sign(&mesh, token, "", "").await,
            Err(DENIED),
            "certificate for itself with {token}"
        );
        assert_eq!(
            open_stream(
                &mesh,
                token,
                ProxyRole::Unspecified,
                "plexus-system",
                "plexus-node-x"
            )
            .await,
            Err(DENIED),
            "sidecar stream with {token}"
        );
    }
    assert!(
        sign(&mesh, "client-token", "", "")
            .await
            .unwrap()
            .contains("spiffe://cluster.local/ns/demo/sa/client"),
        "workload tokens still get their own certificate"
    );
    assert!(
        sign(&mesh, "node-a-token", "demo", "client-0")
            .await
            .unwrap()
            .contains("spiffe://cluster.local/ns/demo/sa/client"),
        "and the node proxy its pods'"
    );
}

/// Scenario: An ambient workload reaches a sidecar over mTLS
#[tokio::test]
async fn an_ambient_workload_reaches_a_sidecar_over_mtls() {
    let app = plexus_echo::start("side", Behaviour::default())
        .await
        .unwrap();
    let inbound = free_port();
    let to_side = listener("outbound", Direction::Outbound, local(inbound));
    let yaml = format!(
        "settings: {{ mtlsMode: STRICT }}
services:
  - name: side
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {inbound}, serviceAccount: other, mesh: true }}]
proxies:
  - {{ id: side, namespace: demo, inbound: [{{ name: inbound, port: {inbound}, targetPort: {app} }}] }}
workloads:
  - {{ namespace: demo, name: client-0, serviceAccount: client, address: 127.0.0.11, node: a, ambient: true }}
",
        app = app.addr.port()
    );
    let mesh = Mesh::start(&yaml).await;
    let side = mesh.proxy("side", "other-token").await;
    let a = NodeHandle::spawn(&mesh, "a", "node-a-token", vec![to_side.clone()]);
    a.wait_serving(&["demo/client-0"]).await;
    let resp = http_get(CLIENT_IP, to_side.addr, "side.demo:8080").await;
    assert!(
        resp.starts_with("HTTP/1.1 200") && resp.ends_with("side"),
        "{resp}"
    );
    let m = side.metrics().await;
    assert_eq!(
        metric(
            &m,
            &[
                "plexus_tcp_connections_total",
                "listener=\"inbound\"",
                "mtls=\"true\"",
                CLIENT_ID
            ]
        ),
        Some(1.0),
        "{m}"
    );
    assert_eq!(
        metric(&m, &["plexus_tcp_connections_total", "mtls=\"false\""]),
        None
    );
}

/// Scenario: A sidecar reaches an ambient workload over mTLS
#[tokio::test]
async fn a_sidecar_reaches_an_ambient_workload_over_mtls() {
    let app = plexus_echo::serve(
        TcpListener::bind((ip(API_IP), 0)).await.unwrap(),
        "api",
        Behaviour::default(),
    );
    let endpoint = listener("inbound", Direction::Inbound, app.addr);
    let listen = free_port();
    let yaml = format!(
        "settings: {{ mtlsMode: STRICT }}
services:
  - name: api
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {ep}, serviceAccount: api, mesh: true }}]
proxies:
{client}workloads:
  - {{ namespace: demo, name: api-0, serviceAccount: api, address: 127.0.0.21, node: b, ambient: true }}
",
        ep = endpoint.addr.port(),
        client = client_proxy(listen),
    );
    let mesh = Mesh::start(&yaml).await;
    let client = mesh.proxy("client", "client-token").await;
    let b = NodeHandle::spawn(&mesh, "b", "node-b-token", vec![endpoint]);
    b.wait_serving(&["demo/api-0"]).await;
    for _ in 0..3 {
        let r = plexus_echo::get(local(listen), "api", "/", &[])
            .await
            .unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "api"));
        assert_eq!(r.headers["x-echo-protocol"], "HTTP/1.1");
    }
    assert!(
        b.metric(&[
            "plexus_tcp_connections_total",
            "listener=\"inbound\"",
            "mtls=\"true\"",
            CLIENT_ID
        ])
        .await
            >= 1.0,
        "{}",
        b.metrics().await
    );
    let m = client.metrics().await;
    assert_eq!(
        metric(
            &m,
            &["plexus_upstream_connections_total", "protocol=\"http2\""]
        ),
        None,
        "{m}"
    );
    assert!(
        metric(
            &m,
            &["plexus_upstream_connections_total", "protocol=\"http1\""]
        )
        .unwrap_or(0.0)
            >= 1.0
    );
}

/// Scenario: Ambient workloads on two nodes keep the client address
#[tokio::test]
async fn ambient_workloads_on_two_nodes_keep_the_client_address() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (_a, b) = s.start(&mesh).await;
    assert_eq!(
        call(Some(CLIENT_IP), s.to_api.addr).await,
        "api 127.0.0.11 hi"
    );
    assert_eq!(
        b.metric(&[
            "plexus_tcp_connections_total",
            "listener=\"inbound\"",
            "mtls=\"true\"",
            CLIENT_ID
        ])
        .await,
        1.0
    );
    assert_eq!(
        b.metric(&["plexus_tcp_connections_total", "mtls=\"false\""])
            .await,
        0.0
    );
}

/// Scenario: Ambient workloads on one node connect without TLS
#[tokio::test]
async fn ambient_workloads_on_one_node_connect_without_tls() {
    let s = Setup::new().await;
    let policy = |principal: &str| {
        format!(
            "accessPolicies:
  - name: other
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: other }} }}
      rules: [{{ from: [{{ principals: [\"{principal}\"] }}] }}]
"
        )
    };
    let mesh = Mesh::start(&s.yaml("", &policy(API_ID))).await;
    let (a, _b) = s.start(&mesh).await;
    assert_eq!(
        call(Some(CLIENT_IP), s.to_other.addr).await,
        "",
        "only api is admitted"
    );
    assert_eq!(s.other.connections(), 0);
    mesh.write_mesh(&s.yaml("", &policy(CLIENT_ID)));
    let admitted = eventually(Duration::from_secs(5), || async {
        call(Some(CLIENT_IP), s.to_other.addr).await == "other 127.0.0.11 hi"
    })
    .await;
    assert!(
        admitted,
        "the application read the plaintext line from the client's address"
    );
    let m = a.metrics().await;
    assert!(
        metric(
            &m,
            &[
                "plexus_tcp_connections_total",
                "listener=\"outbound-other\"",
                "mtls=\"local\"",
                CLIENT_ID
            ]
        )
        .unwrap_or(0.0)
            >= 2.0,
        "{m}"
    );
    assert_eq!(
        metric(&m, &["plexus_tls_handshakes_total"]),
        None,
        "no TLS on the node: {m}"
    );
}

/// Scenario: Access policies apply at the node proxy
#[tokio::test]
async fn access_policies_apply_at_the_node_proxy() {
    let s = Setup::new().await;
    let port = s.api.addr.port();
    let allow_client = format!(
        "accessPolicies:
  - name: api
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules: [{{ from: [{{ principals: [\"{CLIENT_ID}\"] }}], ports: [{port}] }}]
  - name: api-paths
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules: [{{ paths: [\"/public/*\"] }}]
"
    );
    let mesh = Mesh::start(&s.yaml("", &allow_client)).await;
    let (_a, b) = s.start(&mesh).await;
    assert_eq!(
        call(Some(CLIENT_IP), s.to_api.addr).await,
        "api 127.0.0.11 hi"
    );
    assert_eq!(
        call(Some(OTHER_IP), s.to_api.addr).await,
        "",
        "other is not admitted"
    );
    assert_eq!(
        s.api.connections(),
        1,
        "the refused connection never reached the application"
    );
    assert_eq!(
        b.metric(&["plexus_authz_denied_total", "listener=\"inbound\""])
            .await,
        1.0
    );

    let paths_only = allow_client.replace(
        &format!("{{ from: [{{ principals: [\"{CLIENT_ID}\"] }}], ports: [{port}] }}"),
        "{ paths: [\"/x\"] }",
    );
    mesh.write_mesh(&s.yaml("", &paths_only));
    let refused = eventually(Duration::from_secs(5), || async {
        call(Some(CLIENT_IP), s.to_api.addr).await.is_empty()
    })
    .await;
    assert!(refused, "rules with request fields admit nobody at L4");
    let before = s.api.connections();
    assert_eq!(call(Some(CLIENT_IP), s.to_api.addr).await, "");
    assert_eq!(
        s.api.connections(),
        before,
        "nothing reached the application"
    );
}

/// Scenario: Plaintext to an ambient workload follows its mTLS mode
#[tokio::test]
async fn plaintext_to_an_ambient_workload_follows_its_mtls_mode() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (_a, b) = s.start(&mesh).await;
    assert_eq!(call(None, s.api_endpoint.addr).await, "", "STRICT");
    assert_eq!(s.api.connections(), 0);
    assert_eq!(
        b.metric(&["plexus_tcp_connections_total", "mtls=\"rejected\""])
            .await,
        1.0
    );
    mesh.write_mesh(
        &s.yaml("", "")
            .replace("mtlsMode: STRICT", "mtlsMode: PERMISSIVE"),
    );
    let admitted = eventually(Duration::from_secs(5), || async {
        call(None, s.api_endpoint.addr).await == "api 127.0.0.1 hi"
    })
    .await;
    assert!(admitted, "PERMISSIVE");
    assert!(
        b.metric(&["plexus_tcp_connections_total", "mtls=\"false\""])
            .await
            >= 1.0
    );
}

/// Scenario: Revoked access closes connections at the node proxy
#[tokio::test]
async fn revoked_access_closes_connections_at_the_node_proxy() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (_a, b) = s.start(&mesh).await;
    let mut open = BufReader::new(connect_from(Some(CLIENT_IP), s.to_api.addr).await);
    assert_eq!(hello(&mut open).await, "api 127.0.0.11 hi");
    let deny = format!(
        "accessPolicies:
  - name: deny-client
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      action: DENY
      rules: [{{ from: [{{ principals: [\"{CLIENT_ID}\"] }}] }}]
"
    );
    mesh.write_mesh(&s.yaml("", &deny));
    assert!(
        closed(&mut open, Duration::from_secs(5)).await,
        "the open connection is closed"
    );
    assert!(
        b.metric(&["plexus_authz_denied_total", "listener=\"inbound\""])
            .await
            >= 1.0
    );
    assert_eq!(call(Some(CLIENT_IP), s.to_api.addr).await, "");
}

/// Scenario: Unknown sources and destinations are closed
#[tokio::test]
async fn unknown_sources_and_destinations_are_closed() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (a, b) = s.start(&mesh).await;
    assert_eq!(
        call(Some([127, 0, 0, 99]), s.to_api.addr).await,
        "",
        "not a workload"
    );
    assert_eq!(
        call(Some([127, 0, 0, 13]), s.to_api.addr).await,
        "",
        "a pod that is not ambient"
    );
    assert_eq!(
        a.metric(&[
            "plexus_node_unknown_connections_total",
            "listener=\"outbound\""
        ])
        .await,
        2.0
    );
    assert_eq!(call(Some(CLIENT_IP), s.to_nobody.addr).await, "");
    assert_eq!(
        b.metric(&[
            "plexus_node_unknown_connections_total",
            "listener=\"inbound-nobody\""
        ])
        .await,
        1.0
    );
    assert_eq!(s.api.connections(), 0);
    assert_eq!(
        b.metric(&["plexus_tcp_connections_total"]).await,
        0.0,
        "node b connected nowhere"
    );
}

/// Scenario: Services and unknown destinations from an ambient workload
#[tokio::test]
async fn services_and_unknown_destinations_from_an_ambient_workload() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (a, b) = s.start(&mesh).await;
    assert_eq!(
        call(Some(CLIENT_IP), s.to_vip.addr).await,
        "api 127.0.0.11 hi",
        "the VIP"
    );
    assert_eq!(
        b.metric(&["plexus_tcp_connections_total", "mtls=\"true\"", CLIENT_ID])
            .await,
        1.0
    );
    assert_eq!(
        a.metric(&[
            "plexus_tcp_connections_total",
            "listener=\"outbound-vip\"",
            "mtls=\"true\""
        ])
        .await,
        1.0
    );
    assert_eq!(
        call(Some(CLIENT_IP), s.to_ext.addr).await,
        "ext 127.0.0.11 hi",
        "passthrough"
    );
    mesh.write_mesh(&s.yaml(", outboundPolicy: REGISTRY_ONLY", ""));
    let blocked = eventually(Duration::from_secs(5), || async {
        call(Some(CLIENT_IP), s.to_ext.addr).await.is_empty()
    })
    .await;
    assert!(blocked, "REGISTRY_ONLY");
    let before = s.ext.connections();
    assert_eq!(call(Some(CLIENT_IP), s.to_ext.addr).await, "");
    assert_eq!(s.ext.connections(), before, "nothing reached the address");
    assert!(
        a.metric(&["plexus_outbound_blocked_total", "listener=\"outbound-ext\""])
            .await
            >= 1.0
    );
}

/// Records the address lists a node proxy captures.
#[derive(Default)]
struct RecordingCapture(std::sync::Mutex<Vec<Vec<IpAddr>>>);

impl Capture for RecordingCapture {
    fn apply(&self, addresses: &[IpAddr]) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(addresses.to_vec());
        Ok(())
    }
}

impl RecordingCapture {
    fn applied(&self) -> Vec<Vec<IpAddr>> {
        self.0.lock().unwrap().clone()
    }
}

/// Scenario: The capture table follows the workload list
#[tokio::test]
async fn the_capture_table_follows_the_workload_list() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let refused = Arc::new(RecordingCapture::default());
    let _nobody = NodeHandle::spawn_with(&mesh, "a", "client-token", vec![], Some(refused.clone()));
    let recorded = Arc::new(RecordingCapture::default());
    let a = NodeHandle::spawn_with(
        &mesh,
        "a",
        "node-a-token",
        vec![s.to_api.clone()],
        Some(recorded.clone()),
    );
    a.wait_serving(&["demo/client-0", "demo/other-0"]).await;
    assert_eq!(recorded.applied(), [vec![ip(CLIENT_IP), ip(OTHER_IP)]]);
    mesh.write_mesh(&s.yaml("", "").replace(
        "  - { namespace: demo, name: other-0, serviceAccount: other, address: 127.0.0.12, node: a, ambient: true, labels: { app: other } }\n",
        "",
    ));
    a.wait_serving(&["demo/client-0"]).await;
    assert_eq!(
        recorded.applied(),
        [vec![ip(CLIENT_IP), ip(OTHER_IP)], vec![ip(CLIENT_IP)]]
    );
    assert!(
        refused.applied().is_empty(),
        "a node proxy without a workload list installs nothing"
    );
}

/// Scenario: The node proxy answers the wait probe of serving workloads only
#[tokio::test]
async fn the_node_proxy_answers_the_wait_probe_of_serving_workloads_only() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let probe = listener("outbound", Direction::Outbound, WAIT_PROBE);
    let a = NodeHandle::spawn(&mesh, "a", "node-a-token", vec![probe.clone()]);
    a.wait_serving(&["demo/client-0", "demo/other-0"]).await;
    let answer = |from: [u8; 4]| async move {
        let mut s = connect_from(Some(from), probe.addr).await;
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
        buf
    };
    assert_eq!(answer(CLIENT_IP).await, WAIT_REPLY, "a serving workload");
    assert_eq!(
        answer(OTHER_IP).await,
        WAIT_REPLY,
        "another serving workload"
    );
    assert_eq!(answer([127, 0, 0, 13]).await, b"", "web-0 is not ambient");
    assert_eq!(answer([127, 0, 0, 99]).await, b"", "an unknown address");
    assert_eq!(
        a.metric(&["plexus_node_unknown_connections_total"]).await,
        0.0,
        "probes are not counted as unknown connections"
    );
}

/// Scenario: A removed workload's connections are closed
#[tokio::test]
async fn a_removed_workload_s_connections_are_closed() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("", "")).await;
    let (a, _b) = s.start(&mesh).await;
    let mut from_other = BufReader::new(connect_from(Some(OTHER_IP), s.to_api.addr).await);
    assert_eq!(hello(&mut from_other).await, "api 127.0.0.12 hi");
    let mut to_other = BufReader::new(connect_from(Some(CLIENT_IP), s.to_other.addr).await);
    assert_eq!(hello(&mut to_other).await, "other 127.0.0.11 hi");
    let mut kept = BufReader::new(connect_from(Some(CLIENT_IP), s.to_api.addr).await);
    assert_eq!(hello(&mut kept).await, "api 127.0.0.11 hi");
    mesh.write_mesh(&s.yaml("", "").replace(
        "  - { namespace: demo, name: other-0, serviceAccount: other, address: 127.0.0.12, node: a, ambient: true, labels: { app: other } }\n",
        "",
    ));
    assert!(
        closed(&mut from_other, Duration::from_secs(5)).await,
        "the connection from the removed workload is closed"
    );
    assert!(
        closed(&mut to_other, Duration::from_secs(5)).await,
        "the connection to the removed workload is closed"
    );
    assert_eq!(
        a.metric(&[
            "plexus_node_retired_connections_total",
            "listener=\"outbound\""
        ])
        .await,
        1.0
    );
    assert_eq!(
        a.metric(&[
            "plexus_node_retired_connections_total",
            "listener=\"outbound-other\""
        ])
        .await,
        1.0
    );
    kept.get_mut().write_all(b"still\n").await.unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), kept.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(line, "still\n", "client-0's own connection stays open");
}
