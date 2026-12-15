//! Scenarios for external services: a local egress gateway proxy, client
//! proxies whose capture listeners stand in for iptables, and echo servers
//! outside the mesh over HTTP and TLS.

use std::sync::atomic::Ordering;
use std::time::Duration;

use plexus_echo::{Behaviour, Echo};
use plexus_identity::{Ca, CertStore, SpiffeId, WorkloadCert};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::*;

const API: &str = "api.example.com";
const DIRECT: &str = "direct.example.com";
const CLIENT_ID: &str = "spiffe://cluster.local/ns/demo/sa/client";
const OTHER_ID: &str = "spiffe://cluster.local/ns/demo/sa/other";
const EGRESS_ID: &str = "spiffe://cluster.local/ns/egress/sa/egress";

/// Echo servers outside the mesh, and the ports of the gateway's egress
/// listener and of the client proxies' capture listeners.
struct Setup {
    http: Echo,
    tls: Echo,
    /// The CA that signed the TLS server's certificate for `api.example.com`.
    tls_root: String,
    egress: u16,
    client_http: u16,
    client_tls: u16,
    other_http: u16,
}

impl Setup {
    async fn new() -> Self {
        let ca = Ca::generate("external.example").unwrap();
        let issued = ca
            .issue_server(&[API.to_owned()], Duration::from_secs(3600))
            .unwrap();
        let tls =
            plexus_echo::server_tls(issued.cert_pem.as_bytes(), issued.key_pem.as_bytes()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self {
            http: plexus_echo::start("external", Behaviour::default())
                .await
                .unwrap(),
            tls: plexus_echo::serve_tls(listener, "external-tls", Behaviour::default(), tls),
            tls_root: ca.root_pem().to_owned(),
            egress: free_port(),
            client_http: free_port(),
            client_tls: free_port(),
            other_http: free_port(),
        }
    }

    /// `rules` are the rules of the AccessPolicy on the gateway; `extra` is
    /// appended as is.
    fn yaml(&self, rules: &str, extra: &str) -> String {
        let (http, tls) = (self.http.addr.port(), self.tls.addr.port());
        format!(
            r#"gateways:
  - name: egress
    namespace: egress
    spec:
      selector: {{ matchLabels: {{ app: egress }} }}
      routeNamespaces: [demo]
      listeners: [{{ name: tunnels, port: {egress}, protocol: EGRESS }}]
externalServices:
  - name: api
    namespace: demo
    spec:
      hosts: [{API}]
      addresses: [127.0.0.1]
      ports: [{{ name: http, port: {http}, protocol: HTTP }}, {{ name: https, port: {tls}, protocol: TLS }}]
      egressGateway: egress/egress
  - name: direct
    namespace: demo
    spec: {{ hosts: [{DIRECT}], addresses: [127.0.0.1], ports: [{{ port: {http}, protocol: HTTP }}] }}
workloads:
  - {{ namespace: egress, name: egress-1, serviceAccount: egress, labels: {{ app: egress }}, address: 127.0.0.1, gateway: true }}
proxies:
  - {{ id: egress, namespace: egress, serviceAccount: egress, gateway: true, labels: {{ app: egress }} }}
  - id: client
    namespace: demo
    serviceAccount: client
    captures:
      - {{ name: to-http, port: {client_http}, originalDestination: "127.0.0.1:{http}" }}
      - {{ name: to-tls, port: {client_tls}, originalDestination: "127.0.0.1:{tls}" }}
  - id: other
    namespace: demo
    serviceAccount: other
    captures: [{{ name: to-http, port: {other_http}, originalDestination: "127.0.0.1:{http}" }}]
accessPolicies:
  - name: egress-callers
    namespace: egress
    spec:
      selector: {{ matchLabels: {{ app: egress }} }}
      rules:
{rules}{extra}"#,
            egress = self.egress,
            client_http = self.client_http,
            client_tls = self.client_tls,
            other_http = self.other_http,
        )
    }

    fn external_requests(&self) -> u64 {
        self.http.stats.requests.load(Ordering::Relaxed)
            + self.tls.stats.requests.load(Ordering::Relaxed)
    }
}

/// The policy rule that admits `sa/client` to `api.example.com`.
const CLIENT_RULE: &str = "        - { from: [{ principals: [\"spiffe://cluster.local/ns/demo/sa/client\"] }], hosts: [api.example.com] }\n";

async fn start(yaml: &str) -> (Mesh, Proxy, Proxy, Proxy) {
    let mesh = Mesh::start(yaml).await;
    let spawn = |id: &str, ns: &str, token: &str| {
        Proxy::spawn(mesh.proxy_options(id, ns, token, Duration::from_secs(3600)))
    };
    let gateway = spawn("egress", "egress", "egress-token");
    let client = spawn("client", "demo", "client-token");
    let other = spawn("other", "demo", "other-token");
    for p in [&gateway, &client, &other] {
        p.wait_ready().await;
    }
    (mesh, gateway, client, other)
}

fn external(destination: &str, peer: &str, result: &str) -> String {
    format!("destination=\"{destination}\",peer_identity=\"{peer}\",result=\"{result}\"")
}

/// A TLS connection to the egress listener as `sa/client`, or without a
/// certificate when `with_cert` is false.
async fn mesh_client(
    mesh: &Mesh,
    port: u16,
    with_cert: bool,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let store = CertStore::new("cluster.local");
    store.set_trust_bundle(&mesh.root_pem).unwrap();
    if with_cert {
        let ca = Ca::load_or_create_dir(&mesh.dir.join("ca"), "cluster.local").unwrap();
        let (key, csr) = plexus_identity::generate_csr(&[]).unwrap();
        let id = SpiffeId::new("cluster.local", "demo", "client");
        let chain = ca
            .sign_workload(&csr, &id, Duration::from_secs(600))
            .unwrap();
        store.set_cert(WorkloadCert::from_pem(&chain, &key.serialize_pem()).unwrap());
    }
    let cfg = plexus_identity::client_config(&store, vec![EGRESS_ID.to_owned()]).unwrap();
    let tcp = TcpStream::connect(local(port)).await?;
    let name = rustls::pki_types::ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
    let mut tls = tokio_rustls::TlsConnector::from(cfg)
        .connect(name, tcp)
        .await?;
    // TLS 1.3 reports a refused client certificate after the handshake.
    tls.write_all(b"").await?;
    tls.flush().await?;
    Ok(tls)
}

/// Send `request` on `stream` and return the status line of the reply, or
/// an empty string when the connection closes without one.
async fn status_line<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    request: &str,
) -> String {
    if stream.write_all(request.as_bytes()).await.is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 1024];
    let read = async {
        while !buf.windows(2).any(|w| w == b"\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), read).await;
    String::from_utf8_lossy(&buf)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Scenario: Egress gateway tunnels admitted destinations
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn egress_gateway_tunnels_admitted_destinations() {
    let s = Setup::new().await;
    let (_mesh, gateway, client, _other) = start(&s.yaml(CLIENT_RULE, "")).await;
    let (http, tls) = (s.http.addr.port(), s.tls.addr.port());

    let r = plexus_echo::get(local(s.client_http), &format!("{API}:{http}"), "/a", &[])
        .await
        .unwrap();
    println!("HTTP: {} {}", r.status, r.body);
    assert_eq!((r.status, r.body.as_str()), (200, "external"));

    let roots = plexus_echo::client_tls(&s.tls_root).unwrap();
    let r = plexus_echo::get_tls(local(s.client_tls), API, API, "/", &[], roots)
        .await
        .unwrap();
    println!("TLS: {} {}", r.status, r.body);
    assert_eq!((r.status, r.body.as_str()), (200, "external-tls"));

    let gw = gateway.metrics().await;
    for port in [http, tls] {
        let line = external(&format!("{API}:{port}"), CLIENT_ID, "ok");
        let n = metric(&gw, &["plexus_external_connections_total", &line]);
        println!("gateway {line}: {n:?}");
        assert_eq!(n, Some(1.0));
    }
    let sidecar = client.metrics().await;
    let line = external(&format!("{API}:{http}"), "", "ok");
    assert_eq!(
        metric(
            &sidecar,
            &[
                "plexus_external_connections_total",
                "listener=\"to-http\"",
                &line
            ]
        ),
        Some(1.0)
    );
    assert_eq!(s.external_requests(), 2);
}

/// Scenario: Egress gateway refuses other tunnels
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn egress_gateway_refuses_other_tunnels() {
    let s = Setup::new().await;
    let (mesh, gateway, _client, _other) = start(&s.yaml(CLIENT_RULE, "")).await;
    let http = s.http.addr.port();

    let refused = plexus_echo::get(local(s.other_http), &format!("{API}:{http}"), "/", &[]).await;
    println!("sa/other: {:?}", refused.as_ref().map(|r| r.status));
    assert!(refused.is_err(), "the connection is closed");
    let gw = gateway.metrics().await;
    let line = external(&format!("{API}:{http}"), OTHER_ID, "denied");
    assert_eq!(
        metric(&gw, &["plexus_external_connections_total", &line]),
        Some(1.0)
    );
    assert_eq!(
        metric(
            &gw,
            &["plexus_authz_denied_total", "listener=\"egress/tunnels\""]
        ),
        Some(1.0)
    );

    let mut tls = mesh_client(&mesh, s.egress, true).await.unwrap();
    let unlisted = status_line(
        &mut tls,
        "CONNECT unlisted.example.com:443 HTTP/1.1\r\nHost: unlisted.example.com:443\r\n\r\n",
    )
    .await;
    println!("CONNECT unlisted.example.com:443: {unlisted}");
    assert!(unlisted.starts_with("HTTP/1.1 404"), "{unlisted}");
    let mut tls = mesh_client(&mesh, s.egress, true).await.unwrap();
    let get = status_line(&mut tls, &format!("GET / HTTP/1.1\r\nHost: {API}\r\n\r\n")).await;
    println!("GET: {get}");
    assert!(get.starts_with("HTTP/1.1 405"), "{get}");

    let without_cert = match mesh_client(&mesh, s.egress, false).await {
        Ok(mut tls) => {
            status_line(
                &mut tls,
                &format!("CONNECT {API}:{http} HTTP/1.1\r\nHost: {API}:{http}\r\n\r\n"),
            )
            .await
        }
        Err(e) => {
            println!("without a certificate: {e}");
            String::new()
        }
    };
    assert_eq!(without_cert, "", "no reply without a mesh certificate");
    assert_eq!(s.external_requests(), 0, "the external server saw nothing");

    // An open tunnel is closed once the policy no longer admits it.
    let mut open = KeepAlive::connect(local(s.client_http)).await.unwrap();
    let r = open.get(&format!("{API}:{http}"), "/").await.unwrap();
    assert_eq!(r.status, 200);
    let version = gateway.version().await;
    mesh.write_mesh(&s.yaml(
        "        - { from: [{ principals: [\"spiffe://cluster.local/ns/demo/sa/client\"] }], hosts: [other.example.com] }\n",
        "",
    ));
    assert!(
        eventually(Duration::from_secs(10), || async {
            gateway.version().await != version
        })
        .await,
        "the gateway applied the new policy"
    );
    let after = tokio::time::timeout(
        Duration::from_secs(5),
        open.get(&format!("{API}:{http}"), "/"),
    )
    .await;
    println!(
        "open tunnel after the policy change: {:?}",
        after.as_ref().map(|r| r.as_ref().map(|r| r.status))
    );
    assert!(matches!(after, Ok(Err(_))), "the tunnel was closed");
}

/// Scenario: Idle egress tunnels are closed
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_egress_tunnels_are_closed() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml(CLIENT_RULE, "")).await;
    let mut opts = mesh.proxy_options(
        "egress",
        "egress",
        "egress-token",
        Duration::from_secs(3600),
    );
    opts.gateway_limits.tunnel_idle_timeout = Some(Duration::from_secs(1));
    let gateway = Proxy::spawn(opts);
    let client = Proxy::spawn(mesh.proxy_options(
        "client",
        "demo",
        "client-token",
        Duration::from_secs(3600),
    ));
    gateway.wait_ready().await;
    client.wait_ready().await;
    let host = format!("{API}:{}", s.http.addr.port());

    // The silent tunnel answers one request, then moves no bytes.
    let mut silent = TcpStream::connect(local(s.client_http)).await.unwrap();
    silent
        .write_all(format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let watch_silent = tokio::spawn(async move {
        let mut reply = Vec::new();
        let mut chunk = [0_u8; 4096];
        let mut last = tokio::time::Instant::now();
        let read = async {
            loop {
                match silent.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        reply.extend_from_slice(&chunk[..n]);
                        last = tokio::time::Instant::now();
                    }
                }
            }
        };
        let closed = tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .is_ok();
        (
            String::from_utf8_lossy(&reply).into_owned(),
            closed,
            last.elapsed(),
        )
    });

    let mut busy = KeepAlive::connect(local(s.client_http)).await.unwrap();
    let started = tokio::time::Instant::now();
    let mut answered = 0;
    while started.elapsed() < Duration::from_millis(2500) {
        let r = busy.get(&host, "/").await.unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "external"));
        answered += 1;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let r = busy.get(&host, "/").await.unwrap();
    println!(
        "busy tunnel: {answered} answers in {:?}, then {}",
        started.elapsed(),
        r.status
    );
    assert_eq!(r.status, 200);

    let (reply, closed, after) = watch_silent.await.unwrap();
    println!(
        "silent tunnel: {:?}, closed {closed} {after:?} after its last bytes",
        reply.lines().next()
    );
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(closed, "the silent tunnel was closed");
    assert!(
        after >= Duration::from_millis(900) && after < Duration::from_millis(2500),
        "{after:?}"
    );
    // Each tunnel came over its own mesh mTLS connection.
    let handshakes = metric(
        &gateway.metrics().await,
        &[
            "plexus_tls_handshakes_total",
            "listener=\"egress/tunnels\"",
            "group=\"X25519MLKEM768\"",
        ],
    );
    println!("gateway handshakes on egress/tunnels: {handshakes:?}");
    assert_eq!(handshakes, Some(2.0));
}

/// Scenario: External services without a gateway are reached directly
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_services_without_a_gateway_are_reached_directly() {
    let s = Setup::new().await;
    let (_mesh, gateway, client, _other) = start(&s.yaml(CLIENT_RULE, "")).await;
    let http = s.http.addr.port();
    let r = plexus_echo::get(local(s.client_http), DIRECT, "/", &[])
        .await
        .unwrap();
    println!("{DIRECT}: {} {}", r.status, r.body);
    assert_eq!((r.status, r.body.as_str()), (200, "external"));
    let line = external(&format!("{DIRECT}:{http}"), "", "ok");
    assert_eq!(
        metric(
            &client.metrics().await,
            &["plexus_external_connections_total", &line]
        ),
        Some(1.0)
    );
    assert!(
        !gateway.metrics().await.contains(DIRECT),
        "the gateway is not involved"
    );
}

/// Scenario: Registry-only sidecars refuse unregistered destinations
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_only_sidecars_refuse_unregistered_destinations() {
    let s = Setup::new().await;
    let unknown = plexus_echo::start_tcp_echo().await.unwrap();
    let endpoint = plexus_echo::start_tcp_echo().await.unwrap();
    let (to_unknown, to_endpoint) = (free_port(), free_port());
    let extra = |policy: &str| {
        format!(
            "settings: {{ outboundPolicy: {policy} }}
services:
  - name: db
    namespace: demo
    ports: [{{ name: tcp, port: 5432, protocol: tcp }}]
    endpoints: [{{ address: 127.0.0.1, port: {} }}]
",
            endpoint.port()
        )
    };
    let yaml = |policy: &str| {
        s.yaml(CLIENT_RULE, &extra(policy)).replace(
            "    captures:\n      - { name: to-http",
            &format!(
                "    captures:
      - {{ name: to-unknown, port: {to_unknown}, originalDestination: \"{unknown}\" }}
      - {{ name: to-endpoint, port: {to_endpoint}, originalDestination: \"127.0.0.1:{}\" }}
      - {{ name: to-http",
                endpoint.port()
            ),
        )
    };
    assert!(yaml("ALLOW_ANY").contains("to-unknown"));
    let (mesh, _gateway, client, _other) = start(&yaml("ALLOW_ANY")).await;

    /// Whether bytes sent through `port` come back from a TCP echo server.
    async fn echoes(port: u16) -> bool {
        let Ok(mut s) = TcpStream::connect(local(port)).await else {
            return false;
        };
        if s.write_all(b"ping").await.is_err() {
            return false;
        }
        let mut buf = [0_u8; 4];
        matches!(
            tokio::time::timeout(Duration::from_secs(3), s.read_exact(&mut buf)).await,
            Ok(Ok(_))
        ) && &buf == b"ping"
    }
    let unregistered = || async move {
        plexus_echo::get(local(s.client_http), "unregistered.example.com", "/", &[])
            .await
            .map(|r| r.status)
    };
    assert!(echoes(to_unknown).await, "ALLOW_ANY passes through");
    assert_eq!(unregistered().await.ok(), Some(200));

    let version = client.version().await;
    mesh.write_mesh(&yaml("REGISTRY_ONLY"));
    assert!(
        eventually(Duration::from_secs(10), || async {
            client.version().await != version
        })
        .await
    );
    let unknown_ok = echoes(to_unknown).await;
    let host_status = unregistered().await;
    let direct = plexus_echo::get(local(s.client_http), DIRECT, "/", &[])
        .await
        .map(|r| (r.status, r.body));
    let endpoint_ok = echoes(to_endpoint).await;
    println!(
        "REGISTRY_ONLY: unknown address echoed {unknown_ok}, unregistered host {host_status:?}, {DIRECT} {direct:?}, service endpoint echoed {endpoint_ok}"
    );
    assert!(!unknown_ok);
    assert!(host_status.is_err());
    assert_eq!(direct.unwrap(), (200, "external".to_owned()));
    assert!(endpoint_ok);
    let m = client.metrics().await;
    for listener in ["to-unknown", "to-http"] {
        assert_eq!(
            metric(
                &m,
                &[
                    "plexus_outbound_blocked_total",
                    &format!("listener=\"{listener}\"")
                ]
            ),
            Some(1.0),
            "{listener}"
        );
    }
}
