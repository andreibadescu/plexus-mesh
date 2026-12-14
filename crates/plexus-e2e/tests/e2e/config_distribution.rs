//! Scenarios from the config-distribution spec.

use std::time::Duration;

use plexus_api::v1::discovery_client::DiscoveryClient;
use plexus_api::v1::{DiscoveryRequest, Node};
use plexus_echo::{Behaviour, Echo};

use crate::common::*;

async fn two_versions() -> (Echo, Echo) {
    (
        plexus_echo::start("v1", Behaviour::default())
            .await
            .unwrap(),
        plexus_echo::start("v2", Behaviour::default())
            .await
            .unwrap(),
    )
}

/// Mesh where `echo` sends all traffic to `subset`, plus optional extra client listeners.
fn mesh_yaml(
    v1: &Echo,
    v2: &Echo,
    subset: &str,
    listen: u16,
    extra_listener: Option<u16>,
) -> String {
    let extra = extra_listener
        .map(|p| {
            format!("      - {{ name: extra, port: {p}, protocol: http, servicePort: 8080 }}\n")
        })
        .unwrap_or_default();
    format!(
        "services:\n{}routes:
  - name: echo
    namespace: demo
    spec:
      hosts: [echo]
      http:
        - route: [{{ host: echo, subset: {subset} }}]
policies:
  - name: echo
    namespace: demo
    spec:
      host: echo
{SUBSETS}proxies:
  - id: client
    namespace: demo
    listeners:
      - {{ name: out, port: {listen}, protocol: http, servicePort: 8080 }}
{extra}",
        http_service("echo", &[(v1.addr.port(), "v1"), (v2.addr.port(), "v2")]),
    )
}

/// Scenario: Proxy receives initial config and becomes ready
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxy_receives_initial_config_and_becomes_ready() {
    let (v1, v2) = two_versions().await;
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&v1, &v2, "v1", listen, None)).await;
    let client = mesh.proxy("client", "client-token").await;
    let version = client.version().await;
    assert!(!version.is_empty());
    let acked = eventually(Duration::from_secs(5), || async {
        let p = mesh.proxies().await;
        p[0]["acked_version"] == version.as_str() && p[0]["sent_version"] == version.as_str()
    })
    .await;
    assert!(acked, "{}", mesh.proxies().await);
    assert_eq!(
        mesh.proxies().await[0]["identity"],
        "spiffe://cluster.local/ns/demo/sa/client"
    );
}

/// Scenario: Route change is applied without restart
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn route_change_is_applied_without_restart() {
    let (v1, v2) = two_versions().await;
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&v1, &v2, "v1", listen, None)).await;
    let client = mesh.proxy("client", "client-token").await;
    let before = client.version().await;
    // A keep-alive connection opened before the change must survive it.
    let mut conn = KeepAlive::connect(local(listen)).await.unwrap();
    assert_eq!(conn.get("echo.demo:8080", "/").await.unwrap().body, "v1");
    mesh.write_mesh(&mesh_yaml(&v1, &v2, "v2", listen, None));
    let mut switched = false;
    for _ in 0..100 {
        if conn.get("echo.demo:8080", "/").await.unwrap().body == "v2" {
            switched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(switched, "new weights not applied within 5 s");
    assert_ne!(client.version().await, before);
}

/// Scenario: Unappliable config is NACKed and last good config kept
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unappliable_config_is_nacked() {
    let (v1, v2) = two_versions().await;
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&v1, &v2, "v1", listen, None)).await;
    let client = mesh.proxy("client", "client-token").await;
    let good = client.version().await;
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    mesh.write_mesh(&mesh_yaml(&v1, &v2, "v2", listen, Some(busy_port)));
    let nacked = eventually(Duration::from_secs(5), || async {
        mesh.proxies().await[0]["last_nack"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("bind"))
    })
    .await;
    assert!(nacked, "{}", mesh.proxies().await);
    assert_eq!(client.version().await, good, "previous config kept");
    let r = plexus_echo::get(local(listen), "echo.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(
        (r.status, r.body.as_str()),
        (200, "v1"),
        "old routes still serve"
    );
    assert_eq!(
        metric(&client.metrics().await, &["plexus_config_nacks_total"]),
        Some(1.0)
    );
    drop(busy);
}

/// Scenario: Control plane outage keeps traffic flowing
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_plane_outage_keeps_traffic_flowing() {
    let (v1, v2) = two_versions().await;
    let listen = free_port();
    let mut mesh = Mesh::start(&mesh_yaml(&v1, &v2, "v1", listen, None)).await;
    let _client = mesh.proxy("client", "client-token").await;
    mesh.stop_control();
    for _ in 0..20 {
        let r = plexus_echo::get(local(listen), "echo.demo:8080", "/", &[])
            .await
            .unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "v1"));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    mesh.write_mesh(&mesh_yaml(&v1, &v2, "v2", listen, None));
    mesh.start_control().await.unwrap();
    let recovered = eventually(Duration::from_secs(15), || async {
        plexus_echo::get(local(listen), "echo.demo:8080", "/", &[])
            .await
            .is_ok_and(|r| r.body == "v2")
    })
    .await;
    assert!(
        recovered,
        "proxy did not pick up the new config after the control plane returned"
    );
}

/// Scenario: Unauthenticated proxy is refused
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unauthenticated_proxy_is_refused() {
    let mesh = Mesh::start("services: []\n").await;
    let channel = plexus_proxy::control::channel(&mesh.url(), "localhost", &mesh.root_pem).unwrap();
    let first = || {
        tokio_stream::iter(vec![DiscoveryRequest {
            node: Some(Node {
                id: "intruder".into(),
                namespace: "demo".into(),
                ..Default::default()
            }),
            ..Default::default()
        }])
    };
    let no_token = DiscoveryClient::new(channel.clone())
        .stream(first())
        .await
        .unwrap_err();
    assert_eq!(no_token.code(), tonic::Code::Unauthenticated);
    let mut req = tonic::Request::new(first());
    req.metadata_mut()
        .insert("authorization", "Bearer not-a-token".parse().unwrap());
    let bad_token = DiscoveryClient::new(channel.clone())
        .stream(req)
        .await
        .unwrap_err();
    assert_eq!(bad_token.code(), tonic::Code::Unauthenticated);
    // A valid token for another namespace may not ask for this one.
    let mut req = tonic::Request::new(first());
    req.metadata_mut()
        .insert("authorization", "Bearer web-token".parse().unwrap());
    let wrong_ns = DiscoveryClient::new(channel).stream(req).await.unwrap_err();
    assert_eq!(wrong_ns.code(), tonic::Code::PermissionDenied);
    assert!(mesh.proxies().await.as_array().unwrap().is_empty());
}

/// Scenario: Proxy list is served only on the admin port
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxy_list_is_served_only_on_admin_port() {
    let mesh = Mesh::start("services: []\n").await;
    let _client = mesh.proxy("client", "client-token").await;
    let debug = |path: &'static str| async move {
        plexus_echo::get(mesh.debug, "localhost", path, &[])
            .await
            .unwrap()
    };
    assert_eq!(debug("/debug/proxies").await.status, 404);
    assert_eq!(debug("/ready").await.status, 200);
    let metrics = debug("/metrics").await;
    assert!(
        metrics.body.contains("plexus_control_connected_proxies"),
        "{}",
        metrics.body
    );
    let list = mesh.proxies().await;
    assert_eq!(
        list[0]["identity"],
        "spiffe://cluster.local/ns/demo/sa/client"
    );
}

/// Scenario: NACKed config is applied after its cause clears
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nacked_config_is_applied_after_cause_clears() {
    let (v1, v2) = two_versions().await;
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&v1, &v2, "v1", listen, None)).await;
    let client = mesh.proxy("client", "client-token").await;
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    mesh.write_mesh(&mesh_yaml(&v1, &v2, "v2", listen, Some(busy_port)));
    let nacked = eventually(Duration::from_secs(5), || async {
        !mesh.proxies().await[0]["last_nack"].is_null()
    })
    .await;
    assert!(nacked, "{}", mesh.proxies().await);
    let rejected = mesh.proxies().await[0]["last_nack"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(busy);
    let applied = eventually(Duration::from_secs(15), || async {
        client.version().await == rejected
    })
    .await;
    assert!(
        applied,
        "rejected version was not retried: {}",
        mesh.proxies().await
    );
    let extra = plexus_echo::get(local(busy_port), "echo.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(
        (extra.status, extra.body.as_str()),
        (200, "v2"),
        "the new listener serves"
    );
}
