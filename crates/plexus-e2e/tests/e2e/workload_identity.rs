//! Scenarios from the workload-identity spec.

use std::sync::atomic::Ordering;
use std::time::Duration;

use plexus_api::v1::SignRequest;
use plexus_api::v1::certificates_client::CertificatesClient;
use plexus_echo::{Behaviour, Echo};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::common::*;

async fn sign(
    mesh: &Mesh,
    token: &str,
    csr: String,
) -> Result<plexus_api::v1::SignResponse, tonic::Status> {
    let channel = plexus_proxy::control::channel(&mesh.url(), "localhost", &mesh.root_pem).unwrap();
    let mut req = tonic::Request::new(SignRequest {
        csr_pem: csr,
        ttl_seconds: 600,
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    CertificatesClient::new(channel)
        .sign(req)
        .await
        .map(tonic::Response::into_inner)
}

fn der(pem: &str) -> Vec<u8> {
    plexus_identity::parse_certs(pem)
        .unwrap()
        .remove(0)
        .to_vec()
}

fn verifies(leaf_pem: &str, root_pem: &str) -> bool {
    let (leaf, root) = (der(leaf_pem), der(root_pem));
    let (_, leaf) = X509Certificate::from_der(&leaf).unwrap();
    let (_, root) = X509Certificate::from_der(&root).unwrap();
    leaf.verify_signature(Some(root.public_key())).is_ok()
}

/// Scenario: Certificate carries the authenticated identity only
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn certificate_carries_authenticated_identity_only() {
    let mesh = Mesh::start("services: []\n").await;
    let (_key, csr) =
        plexus_identity::generate_csr(&["spiffe://cluster.local/ns/kube-system/sa/admin"]).unwrap();
    let resp = sign(&mesh, "web-token", csr).await.unwrap();
    assert_eq!(
        plexus_identity::uri_sans(&der(&resp.cert_chain_pem)),
        ["spiffe://cluster.local/ns/shop/sa/web"]
    );
    assert_eq!(resp.trust_bundle_pem, mesh.root_pem);
    assert!(verifies(&resp.cert_chain_pem, &mesh.root_pem));
}

/// Scenario: Unknown token gets no certificate
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_token_gets_no_certificate() {
    let mesh = Mesh::start("services: []\n").await;
    let (_key, csr) = plexus_identity::generate_csr(&[]).unwrap();
    let err = sign(&mesh, "forged", csr).await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
}

/// Scenario: CA root survives a control plane restart
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ca_root_survives_restart() {
    let mut mesh = Mesh::start("services: []\n").await;
    let (_key, csr) = plexus_identity::generate_csr(&[]).unwrap();
    let before = sign(&mesh, "client-token", csr).await.unwrap();
    mesh.stop_control();
    mesh.start_control().await.unwrap();
    let (_key, csr) = plexus_identity::generate_csr(&[]).unwrap();
    let after = sign(&mesh, "client-token", csr).await.unwrap();
    assert_eq!(before.trust_bundle_pem, after.trust_bundle_pem);
    assert!(verifies(&before.cert_chain_pem, &after.trust_bundle_pem));
}

/// Server side: an echo app behind a proxy with an inbound mTLS listener.
struct Server {
    app: Echo,
    inbound: u16,
}

async fn server() -> Server {
    Server {
        app: plexus_echo::start("api", Behaviour::default())
            .await
            .unwrap(),
        inbound: free_port(),
    }
}

/// `api` is a mesh service served by the `api` proxy; the client calls it through `listen`.
fn mtls_yaml(mode: &str, srv: &Server, listen: u16) -> String {
    format!(
        "settings: {{ mtlsMode: {mode} }}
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
    inbound: [{{ name: inbound, port: {inbound}, targetPort: {app} }}]
",
        inbound = srv.inbound,
        app = srv.app.addr.port()
    )
}

/// Scenario: Proxies use mTLS with verified identities
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxies_use_mtls_with_verified_identities() {
    let srv = server().await;
    let listen = free_port();
    let mesh = Mesh::start(&mtls_yaml("STRICT", &srv, listen)).await;
    let api = mesh.proxy("api", "api-token").await;
    let _client = mesh.proxy("client", "client-token").await;
    let r = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!((r.status, r.body.as_str()), (200, "api"));
    let m = api.metrics().await;
    let seen = metric(
        &m,
        &[
            "plexus_tcp_connections_total",
            "mtls=\"true\"",
            "peer_identity=\"spiffe://cluster.local/ns/demo/sa/client\"",
        ],
    );
    assert!(seen.is_some_and(|n| n >= 1.0), "{m}");
}

/// Scenario: Control plane connections negotiate hybrid post-quantum key exchange
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_plane_connections_negotiate_hybrid_post_quantum_key_exchange() {
    let mesh = Mesh::start("services: []\n").await;
    let addr = local(mesh.grpc_port);
    let hybrid = negotiated_group(
        addr,
        "localhost",
        &mesh.root_pem,
        plexus_identity::provider(),
    )
    .await
    .unwrap();
    let classical = negotiated_group(addr, "localhost", &mesh.root_pem, classical_provider())
        .await
        .unwrap();
    println!("control plane: default groups {hybrid}, X25519 only {classical}");
    assert_eq!((hybrid, classical), ("X25519MLKEM768", "X25519"));
    let (_key, csr) = plexus_identity::generate_csr(&[]).unwrap();
    assert!(sign(&mesh, "client-token", csr).await.is_ok());
}

/// Scenario: Proxies count accepted handshakes by key exchange group
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxies_count_accepted_handshakes_by_key_exchange_group() {
    let srv = server().await;
    let listen = free_port();
    let mesh = Mesh::start(&mtls_yaml("STRICT", &srv, listen)).await;
    let api = mesh.proxy("api", "api-token").await;
    let _client = mesh.proxy("client", "client-token").await;
    let r = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!((r.status, r.body.as_str()), (200, "api"));
    let m = api.metrics().await;
    let lines: Vec<&str> = m
        .lines()
        .filter(|l| l.starts_with("plexus_tls_handshakes_total"))
        .collect();
    println!("{lines:#?}");
    assert_eq!(
        lines,
        ["plexus_tls_handshakes_total{listener=\"inbound\",group=\"X25519MLKEM768\"} 1"]
    );
}

/// Scenario: Wrong peer identity is rejected
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_peer_identity_is_rejected() {
    let srv = server().await;
    let listen = free_port();
    let mesh = Mesh::start(&mtls_yaml("STRICT", &srv, listen)).await;
    // The endpoint must be sa/api, but this server proxy authenticates as sa/other.
    let _impostor = mesh.proxy("api", "other-token").await;
    let _client = mesh.proxy("client", "client-token").await;
    let r = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(r.status, 502, "{}", r.body);
    assert_eq!(srv.app.stats.requests.load(Ordering::Relaxed), 0);
}

/// Scenario: STRICT inbound rejects plaintext
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strict_inbound_rejects_plaintext() {
    let srv = server().await;
    let mesh = Mesh::start(&mtls_yaml("STRICT", &srv, free_port())).await;
    let api = mesh.proxy("api", "api-token").await;
    let r = plexus_echo::get(local(srv.inbound), "api.demo:8080", "/", &[]).await;
    assert!(r.is_err(), "plaintext must not get an answer: {r:?}");
    assert_eq!(srv.app.stats.requests.load(Ordering::Relaxed), 0);
    let m = api.metrics().await;
    assert!(
        metric(&m, &["plexus_tcp_connections_total", "mtls=\"rejected\""]).is_some(),
        "{m}"
    );
}

/// Scenario: PERMISSIVE inbound accepts plaintext
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permissive_inbound_accepts_plaintext() {
    let srv = server().await;
    let mesh = Mesh::start(&mtls_yaml("PERMISSIVE", &srv, free_port())).await;
    let _api = mesh.proxy("api", "api-token").await;
    let r = plexus_echo::get(local(srv.inbound), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!((r.status, r.body.as_str()), (200, "api"));
}

/// Scenario: Certificate rotates before expiry
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn certificate_rotates_before_expiry() {
    let srv = server().await;
    let listen = free_port();
    let ttl = Duration::from_secs(6);
    let mesh = Mesh::start_with_ttl(&mtls_yaml("STRICT", &srv, listen), ttl).await;
    let api = Proxy::spawn(mesh.proxy_options("api", "demo", "api-token", ttl));
    api.wait_ready().await;
    let client = Proxy::spawn(mesh.proxy_options("client", "demo", "client-token", ttl));
    client.wait_ready().await;
    let (client_serial, api_serial) = (client.cert_serial().await, api.cert_serial().await);
    let deadline = tokio::time::Instant::now() + ttl;
    let mut rotated = false;
    while tokio::time::Instant::now() < deadline {
        let r = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
            .await
            .unwrap();
        assert_eq!(
            r.status, 200,
            "mTLS request failed during rotation: {}",
            r.body
        );
        if client.cert_serial().await != client_serial && api.cert_serial().await != api_serial {
            rotated = true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(rotated, "certificates did not rotate within {ttl:?}");
    let r = plexus_echo::get(local(listen), "api.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(r.status, 200);
}
