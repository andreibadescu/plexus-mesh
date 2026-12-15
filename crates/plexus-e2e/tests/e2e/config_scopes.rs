//! ProxyScope scenarios from the config-distribution spec.

use std::time::Duration;

use plexus_api::delta;
use plexus_echo::Behaviour;
use prost::Message;

use crate::common::*;
use crate::config_deltas::{ECHO_CLUSTER, Pxds, complete, delta_of, names, service};

const SCOPE: &str =
    "proxyScopes:\n  - { name: client, namespace: demo, spec: { hosts: [\"./echo\"] } }\n";

/// `echo` on `echo_port` and 50 other services, the client proxy listening
/// on `listen` for port 8080, and `extra` (top-level YAML) at the end.
fn mesh_yaml(echo_port: u16, listen: u16, extra: &str) -> String {
    let mut yaml = String::from("services:\n");
    yaml += &service("echo", "10.96.0.10", &[echo_port]);
    for i in 0..50u16 {
        yaml += &service(&format!("svc{i}"), &format!("10.96.1.{i}"), &[10_000 + i]);
    }
    yaml + "proxies:\n" + &client_proxy(listen) + extra
}

fn config_names(cfg: &plexus_api::v1::ProxyConfig) -> (Vec<String>, Vec<String>, Vec<String>) {
    (
        names(&cfg.clusters, delta::cluster_key),
        cfg.route_tables
            .iter()
            .flat_map(|t| t.virtual_hosts.iter().map(|v| v.name.clone()))
            .collect(),
        names(&cfg.outbound_services, delta::outbound_service_key),
    )
}

async fn body(listen: u16, path: &str) -> Option<String> {
    plexus_echo::get(local(listen), "echo.demo:8080", path, &[])
        .await
        .ok()
        .filter(|r| r.status == 200)
        .map(|r| r.body)
}

/// Scenario: A scoped proxy gets only the services in its scope
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_proxy_gets_only_the_services_in_its_scope() {
    let echo = plexus_echo::start("v1", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(echo.addr.port(), listen, "")).await;
    let mut whole = Pxds::connect(&mesh, "", false).await;
    let unscoped = whole.next(Duration::from_secs(5)).await.unwrap();
    assert!(complete(&unscoped));
    whole.ack(&unscoped).await;

    mesh.write_mesh(&mesh_yaml(echo.addr.port(), listen, SCOPE));
    let scoped = whole.next(Duration::from_secs(5)).await.unwrap();
    assert!(complete(&scoped));
    let client = mesh.proxy("client", "client-token").await;
    let cfg = scoped.config.as_ref().unwrap();
    assert_eq!(
        config_names(cfg),
        (
            vec![ECHO_CLUSTER.to_owned()],
            vec!["echo.demo.svc.cluster.local:8080".to_owned()],
            vec!["10.96.0.10:8080".to_owned()],
        )
    );
    let (scoped_bytes, unscoped_bytes) = (scoped.encoded_len(), unscoped.encoded_len());
    println!(
        "scoped config {scoped_bytes} bytes with {} clusters, unscoped {unscoped_bytes} bytes with {} clusters",
        cfg.clusters.len(),
        unscoped.config.as_ref().unwrap().clusters.len()
    );
    assert!(
        scoped_bytes * 10 < unscoped_bytes,
        "{scoped_bytes} vs {unscoped_bytes}"
    );
    assert_eq!(client.version().await, scoped.version_info);
    assert_eq!(body(listen, "/").await.as_deref(), Some("v1"));

    let proxies = mesh.proxies().await;
    let scopes: Vec<&serde_json::Value> = proxies
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["scope"])
        .collect();
    println!("/debug/proxies scopes: {scopes:?}");
    assert!(
        !scopes.is_empty() && scopes.iter().all(|s| *s == "demo/client"),
        "{proxies}"
    );
}

/// Scenario: A route to a service outside the scope keeps working
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_to_a_service_outside_the_scope_keeps_working() {
    let echo = plexus_echo::start("v1", Behaviour::default())
        .await
        .unwrap();
    let backup = plexus_echo::start("backup", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let extra = format!(
        "{SCOPE}routes:
  - name: echo
    namespace: demo
    spec: {{ hosts: [echo], http: [{{ matches: [{{ path: {{ prefix: /backup }} }}], route: [{{ host: backup }}] }}] }}
"
    );
    let yaml = mesh_yaml(echo.addr.port(), listen, &extra).replacen(
        "services:\n",
        &format!(
            "services:\n{}",
            service("backup", "10.96.0.11", &[backup.addr.port()])
        ),
        1,
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let mut raw = Pxds::connect(&mesh, "", false).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    let (clusters, hosts, outbound) = config_names(first.config.as_ref().unwrap());
    println!("clusters {clusters:?}, virtual hosts {hosts:?}, service addresses {outbound:?}");
    assert_eq!(
        clusters,
        ["outbound|8080||backup.demo.svc.cluster.local", ECHO_CLUSTER]
    );
    assert_eq!(hosts, ["echo.demo.svc.cluster.local:8080"]);
    assert_eq!(outbound, ["10.96.0.10:8080"]);
    let (to_backup, to_echo) = (body(listen, "/backup/x").await, body(listen, "/").await);
    println!("GET /backup/x: {to_backup:?}, GET /: {to_echo:?}");
    assert_eq!(to_backup.as_deref(), Some("backup"));
    assert_eq!(to_echo.as_deref(), Some("v1"));
}

/// Scenario: A route target outside the scope keeps mTLS to its pods
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_target_outside_the_scope_keeps_mtls_to_its_pods() {
    let echo = plexus_echo::start("v1", Behaviour::default())
        .await
        .unwrap();
    let backup = plexus_echo::start("backup", Behaviour::default())
        .await
        .unwrap();
    let (listen, to_pod, pod) = (free_port(), free_port(), free_port());
    // backup's pod is meshed behind the `api` proxy; the client captures a
    // connection to the pod's address.
    let yaml = format!(
        "settings: {{ mtlsMode: PERMISSIVE }}
services:
{}  - name: backup
    namespace: demo
    vip: 10.96.0.11
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {pod}, serviceAccount: api, mesh: true }}]
proxies:
{}    captures: [{{ name: to-pod, port: {to_pod}, originalDestination: \"127.0.0.1:{pod}\" }}]
  - id: api
    namespace: demo
    inbound: [{{ name: inbound, port: {pod}, targetPort: {backup} }}]
{SCOPE}routes:
  - name: echo
    namespace: demo
    spec: {{ hosts: [echo], http: [{{ matches: [{{ path: {{ prefix: /backup }} }}], route: [{{ host: backup }}] }}] }}
",
        service("echo", "10.96.0.10", &[echo.addr.port()]),
        client_proxy(listen),
        backup = backup.addr.port(),
    );
    let mesh = Mesh::start(&yaml).await;
    let api = mesh.proxy("api", "api-token").await;
    let client = mesh.proxy("client", "client-token").await;
    let dump: serde_json::Value =
        serde_json::from_str(&client.admin("/config_dump").await.body).unwrap();
    let identities = dump["config"]["mesh_endpoints"][format!("127.0.0.1:{pod}")].clone();
    let r = plexus_echo::get(local(to_pod), "backup.demo:8080", "/", &[])
        .await
        .unwrap();
    let m = api.metrics().await;
    let mtls = metric(
        &m,
        &[
            "plexus_tcp_connections_total",
            "mtls=\"true\"",
            "peer_identity=\"spiffe://cluster.local/ns/demo/sa/client\"",
        ],
    );
    let plaintext = metric(&m, &["plexus_tcp_connections_total", "mtls=\"false\""]);
    println!(
        "mesh endpoint 127.0.0.1:{pod} in the client's config: {identities}; captured GET: {} {}; server connections: mTLS from sa/client {mtls:?}, plaintext {plaintext:?}",
        r.status,
        r.body.trim()
    );
    assert_eq!(
        identities,
        serde_json::json!(["spiffe://cluster.local/ns/demo/sa/api"])
    );
    assert_eq!((r.status, r.body.as_str()), (200, "backup"));
    assert_eq!(mtls, Some(1.0));
    assert_eq!(plaintext, None);
}

/// Scenario: A registry-only proxy refuses services outside its scope
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registry_only_proxy_refuses_services_outside_its_scope() {
    let echo = plexus_echo::start("v1", Behaviour::default())
        .await
        .unwrap();
    let other = plexus_echo::start("other", Behaviour::default())
        .await
        .unwrap();
    let (listen, to_echo, to_other) = (free_port(), free_port(), free_port());
    let yaml = |scope: &str| {
        format!(
            "settings: {{ outboundPolicy: REGISTRY_ONLY }}
services:
{}{}proxies:
{}    captures:
      - {{ name: to-echo, port: {to_echo}, originalDestination: \"10.96.0.10:8080\" }}
      - {{ name: to-other, port: {to_other}, originalDestination: \"10.96.1.0:8080\" }}
{scope}",
            service("echo", "10.96.0.10", &[echo.addr.port()]),
            service("other", "10.96.1.0", &[other.addr.port()]),
            client_proxy(listen),
        )
    };
    let mesh = Mesh::start(&yaml("")).await;
    let client = mesh.proxy("client", "client-token").await;
    let get = |port: u16, host: &'static str| async move {
        plexus_echo::get(local(port), host, "/", &[])
            .await
            .map(|r| (r.status, r.body))
            .ok()
    };
    let before = get(to_other, "other.demo:8080").await;
    assert_eq!(before, Some((200, "other".to_owned())), "unscoped");

    let version = client.version().await;
    mesh.write_mesh(&yaml(SCOPE));
    assert!(
        eventually(Duration::from_secs(10), || async {
            client.version().await != version
        })
        .await
    );
    let (in_scope, outside) = (
        get(to_echo, "echo.demo:8080").await,
        get(to_other, "other.demo:8080").await,
    );
    let blocked = metric(
        &client.metrics().await,
        &["plexus_outbound_blocked_total", "listener=\"to-other\""],
    );
    println!("scoped: in scope {in_scope:?}, outside {outside:?}, blocked on to-other {blocked:?}");
    assert_eq!(in_scope, Some((200, "v1".to_owned())));
    assert_eq!(outside, None);
    assert_eq!(blocked, Some(1.0));
}

/// Scenario: A scope change is sent as a delta
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scope_change_is_sent_as_a_delta() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(9001, listen, "")).await;
    let client = mesh.proxy("client", "client-token").await;
    let dump = || async {
        let d: serde_json::Value =
            serde_json::from_str(&client.admin("/config_dump").await.body).unwrap();
        let has_cluster =
            !d["config"]["clusters"]["outbound|8080||svc0.demo.svc.cluster.local"].is_null();
        let has_service = !d["config"]["outbound"]["10.96.1.0:8080"].is_null();
        (has_cluster, has_service)
    };
    assert_eq!(dump().await, (true, true));
    let mut raw = Pxds::connect(&mesh, "", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    raw.ack(&first).await;

    mesh.write_mesh(&mesh_yaml(9001, listen, SCOPE));
    let second = raw.next(Duration::from_secs(5)).await.unwrap();
    let d = delta_of(&second);
    println!(
        "delta on {}: {} clusters and {} service addresses removed, route tables {:?}, {} bytes",
        d.base_version,
        d.removed_clusters.len(),
        d.removed_outbound_services.len(),
        names(&d.route_tables, delta::route_table_key),
        second.encoded_len()
    );
    assert_eq!(d.base_version, first.version_info);
    assert_eq!(d.removed_clusters.len(), 50);
    assert!(
        d.removed_clusters
            .iter()
            .all(|c| c.contains(".svc") && c != ECHO_CLUSTER)
    );
    assert_eq!(d.removed_outbound_services.len(), 50);
    assert_eq!(
        names(&d.route_tables, delta::route_table_key),
        ["outbound|8080"]
    );
    assert!(d.clusters.is_empty() && d.outbound_services.is_empty() && d.listeners.is_empty());
    let removed = eventually(Duration::from_secs(5), || async {
        dump().await == (false, false)
    })
    .await;
    assert!(removed, "the proxy still lists services outside its scope");
    assert_eq!(client.version().await, second.version_info);
}
