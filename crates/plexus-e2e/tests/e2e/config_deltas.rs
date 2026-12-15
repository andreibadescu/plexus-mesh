//! Delta scenarios from the config-distribution spec.

use std::time::{Duration, Instant};

use plexus_api::delta;
use plexus_api::v1::discovery_client::DiscoveryClient;
use plexus_api::v1::{ConfigDelta, DiscoveryRequest, DiscoveryResponse, Node};
use plexus_echo::Behaviour;
use prost::Message;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Streaming;

use crate::common::*;

pub(crate) const ECHO_CLUSTER: &str = "outbound|8080||echo.demo.svc.cluster.local";

pub(crate) fn service(name: &str, vip: &str, ports: &[u16]) -> String {
    let eps: String = ports
        .iter()
        .map(|p| format!("      - {{ address: 127.0.0.1, port: {p} }}\n"))
        .collect();
    format!(
        "  - name: {name}\n    namespace: demo\n    vip: {vip}\n    ports: [{{ name: http, port: 8080, protocol: http }}]\n    endpoints:\n{eps}"
    )
}

/// `echo` with the given endpoint ports, 50 other services, optionally `gone`,
/// and the client proxy listening on `listen` for port 8080.
fn mesh_yaml(echo: &[u16], gone: bool, listen: u16) -> String {
    let mut yaml = String::from("services:\n");
    yaml += &service("echo", "10.96.0.10", echo);
    for i in 0..50u16 {
        yaml += &service(&format!("svc{i}"), &format!("10.96.1.{i}"), &[10_000 + i]);
    }
    if gone {
        yaml += &service("gone", "10.96.2.1", &[9999]);
    }
    yaml + "proxies:\n" + &client_proxy(listen)
}

/// A PXDS stream opened by the test as the client proxy's node.
pub(crate) struct Pxds {
    tx: mpsc::Sender<DiscoveryRequest>,
    rx: Streaming<DiscoveryResponse>,
}

impl Pxds {
    pub(crate) async fn connect(mesh: &Mesh, version: &str, accepts_deltas: bool) -> Self {
        let channel =
            plexus_proxy::control::channel(&mesh.url(), "localhost", &mesh.root_pem).unwrap();
        let (tx, rx) = mpsc::channel(8);
        tx.send(DiscoveryRequest {
            node: Some(Node {
                id: "client".into(),
                namespace: "demo".into(),
                accepts_deltas,
                ..Default::default()
            }),
            version_info: version.into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let mut req = tonic::Request::new(ReceiverStream::new(rx));
        req.metadata_mut()
            .insert("authorization", "Bearer client-token".parse().unwrap());
        let rx = DiscoveryClient::new(channel)
            .stream(req)
            .await
            .unwrap()
            .into_inner();
        Self { tx, rx }
    }

    /// The next response, if one arrives within `within`.
    pub(crate) async fn next(&mut self, within: Duration) -> Option<DiscoveryResponse> {
        tokio::time::timeout(within, self.rx.message())
            .await
            .ok()
            .map(|r| r.unwrap().expect("stream open"))
    }

    pub(crate) async fn ack(&self, r: &DiscoveryResponse) {
        self.reply(&r.version_info, &r.nonce, "").await;
    }

    /// Reject `r` while running `running`.
    pub(crate) async fn nack(&self, r: &DiscoveryResponse, running: &str) {
        self.reply(running, &r.nonce, "rejected by the test").await;
    }

    async fn reply(&self, version: &str, nonce: &str, error: &str) {
        self.tx
            .send(DiscoveryRequest {
                version_info: version.into(),
                response_nonce: nonce.into(),
                error_detail: error.into(),
                ..Default::default()
            })
            .await
            .unwrap();
    }
}

pub(crate) fn complete(r: &DiscoveryResponse) -> bool {
    r.config.is_some() && r.delta.is_none()
}

pub(crate) fn delta_of(r: &DiscoveryResponse) -> &ConfigDelta {
    assert!(
        r.config.is_none(),
        "expected a delta, got a complete config"
    );
    r.delta.as_ref().expect("delta")
}

pub(crate) fn names<T>(items: &[T], key: fn(&T) -> String) -> Vec<String> {
    items.iter().map(key).collect()
}

async fn control_metrics(mesh: &Mesh) -> String {
    plexus_echo::get(mesh.debug, "localhost", "/metrics", &[])
        .await
        .unwrap()
        .body
}

/// Scenario: An endpoint change is sent as a delta
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_endpoint_change_is_sent_as_a_delta() {
    let v1 = plexus_echo::start("v1", Behaviour::default())
        .await
        .unwrap();
    let v2 = plexus_echo::start("v2", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[v1.addr.port()], false, listen)).await;
    let client = mesh.proxy("client", "client-token").await;
    let mut raw = Pxds::connect(&mesh, "", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    assert!(
        complete(&first),
        "a new stream starts with a complete config"
    );
    raw.ack(&first).await;

    mesh.write_mesh(&mesh_yaml(&[v1.addr.port(), v2.addr.port()], false, listen));
    let second = raw.next(Duration::from_secs(5)).await.unwrap();
    let d = delta_of(&second);
    assert_eq!(
        *d,
        ConfigDelta {
            base_version: first.version_info.clone(),
            clusters: d.clusters.clone(),
            ..Default::default()
        },
        "only clusters changed"
    );
    assert_eq!(names(&d.clusters, delta::cluster_key), vec![ECHO_CLUSTER]);
    assert_eq!(d.clusters[0].endpoints.len(), 2);

    let mut full = Pxds::connect(&mesh, "", false).await;
    let complete_second = full.next(Duration::from_secs(5)).await.unwrap();
    assert_eq!(complete_second.version_info, second.version_info);
    let rebuilt = delta::apply(first.config.as_ref().unwrap(), d).unwrap();
    assert_eq!(
        rebuilt,
        delta::canonical(complete_second.config.clone().unwrap())
    );
    let (delta_bytes, full_bytes) = (second.encoded_len(), complete_second.encoded_len());
    println!("delta response {delta_bytes} bytes, complete response {full_bytes} bytes");
    assert!(
        delta_bytes * 10 < full_bytes,
        "{delta_bytes} vs {full_bytes}"
    );

    let both = eventually(Duration::from_secs(5), || async {
        let mut seen = (false, false);
        for _ in 0..20 {
            match plexus_echo::get(local(listen), "echo.demo:8080", "/", &[])
                .await
                .map(|r| r.body)
                .as_deref()
            {
                Ok("v1") => seen.0 = true,
                Ok("v2") => seen.1 = true,
                _ => {}
            }
        }
        seen == (true, true)
    })
    .await;
    assert!(both, "requests did not reach the new endpoint");
    assert_eq!(client.version().await, second.version_info);

    let metrics = control_metrics(&mesh).await;
    let deltas = metric(&metrics, &["plexus_control_delta_pushes_total"]).unwrap();
    let bytes = metric(&metrics, &["plexus_control_push_bytes_total"]).unwrap();
    let pushes = metric(&metrics, &["plexus_control_pushes_total"]).unwrap();
    println!("control plane: {pushes} pushes, {deltas} deltas, {bytes} bytes");
    assert!(deltas >= 2.0, "the proxy and the test stream got deltas");
    assert!(bytes >= (full_bytes + delta_bytes) as f64);
    let proxies = mesh.proxies().await;
    assert!(
        proxies
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["accepts_deltas"] == true),
        "{proxies}"
    );
}

/// Scenario: A removed service is sent as a removal
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_service_is_sent_as_a_removal() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[9001], true, listen)).await;
    let client = mesh.proxy("client", "client-token").await;
    let dump = || async {
        let d: serde_json::Value =
            serde_json::from_str(&client.admin("/config_dump").await.body).unwrap();
        let has_cluster =
            !d["config"]["clusters"]["outbound|8080||gone.demo.svc.cluster.local"].is_null();
        let has_service = !d["config"]["outbound"]["10.96.2.1:8080"].is_null();
        (has_cluster, has_service)
    };
    assert_eq!(dump().await, (true, true));
    let mut raw = Pxds::connect(&mesh, "", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    raw.ack(&first).await;

    mesh.write_mesh(&mesh_yaml(&[9001], false, listen));
    let second = raw.next(Duration::from_secs(5)).await.unwrap();
    let d = delta_of(&second);
    assert_eq!(
        d.removed_clusters,
        vec!["outbound|8080||gone.demo.svc.cluster.local"]
    );
    assert_eq!(d.removed_outbound_services, vec!["10.96.2.1:8080"]);
    assert_eq!(
        names(&d.route_tables, delta::route_table_key),
        vec!["outbound|8080"]
    );
    assert!(d.clusters.is_empty() && d.outbound_services.is_empty() && d.listeners.is_empty());
    let removed = eventually(Duration::from_secs(5), || async {
        dump().await == (false, false)
    })
    .await;
    assert!(removed, "the proxy still lists the removed service");
    assert_eq!(client.version().await, second.version_info);
}

/// Scenario: Proxies that do not ask for deltas get complete configs
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxies_that_do_not_ask_for_deltas_get_complete_configs() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[9001], false, listen)).await;
    let mut raw = Pxds::connect(&mesh, "", false).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    assert!(complete(&first));
    raw.ack(&first).await;
    for echo in [&[9001, 9002][..], &[9002]] {
        mesh.write_mesh(&mesh_yaml(echo, false, listen));
        let r = raw.next(Duration::from_secs(5)).await.unwrap();
        assert!(complete(&r), "expected a complete config");
        raw.ack(&r).await;
    }
}

/// Scenario: After a rejection the next config is complete
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_rejection_the_next_config_is_complete() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[9001], false, listen)).await;
    let mut raw = Pxds::connect(&mesh, "", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    raw.ack(&first).await;

    // Rejected for its content, while running its base.
    mesh.write_mesh(&mesh_yaml(&[9001, 9002], false, listen));
    let second = raw.next(Duration::from_secs(5)).await.unwrap();
    assert_eq!(delta_of(&second).base_version, first.version_info);
    raw.nack(&second, &first.version_info).await;
    let rejected_at = Instant::now();
    let retried = raw.next(Duration::from_secs(10)).await.unwrap();
    let waited = rejected_at.elapsed();
    println!("rejected version resent after {waited:?}");
    assert!(complete(&retried), "the retry is a complete config");
    assert_eq!(retried.version_info, second.version_info);
    assert!(waited >= Duration::from_secs(4), "{waited:?}");
    raw.ack(&retried).await;

    // Rejected because the proxy does not run the delta's base.
    mesh.write_mesh(&mesh_yaml(&[9002], false, listen));
    let third = raw.next(Duration::from_secs(5)).await.unwrap();
    assert_eq!(delta_of(&third).base_version, retried.version_info);
    raw.nack(&third, "another-version").await;
    let rejected_at = Instant::now();
    let replaced = raw.next(Duration::from_secs(1)).await.unwrap();
    println!(
        "delta on another base replaced after {:?}",
        rejected_at.elapsed()
    );
    assert!(complete(&replaced));
    assert_eq!(replaced.version_info, third.version_info);
}

/// Scenario: A reconnecting proxy on the current version gets deltas
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reconnecting_proxy_on_the_current_version_gets_deltas() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[9001], false, listen)).await;
    let mut raw = Pxds::connect(&mesh, "", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    raw.ack(&first).await;
    drop(raw);

    let mut again = Pxds::connect(&mesh, &first.version_info, true).await;
    assert!(
        again.next(Duration::from_secs(1)).await.is_none(),
        "nothing is sent to a proxy on the current version"
    );
    mesh.write_mesh(&mesh_yaml(&[9001, 9002], false, listen));
    let second = again.next(Duration::from_secs(5)).await.unwrap();
    let d = delta_of(&second);
    assert_eq!(d.base_version, first.version_info);
    assert_eq!(names(&d.clusters, delta::cluster_key), vec![ECHO_CLUSTER]);
}

/// Scenario: A proxy on an old-style version gets a complete config
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_on_an_old_style_version_gets_a_complete_config() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[9001], false, listen)).await;
    let mut raw = Pxds::connect(&mesh, "0123456789abcdef", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    println!(
        "reported 0123456789abcdef, got version {} ({} characters)",
        first.version_info,
        first.version_info.len()
    );
    assert!(complete(&first), "a complete config, not a delta");
    assert_eq!(first.version_info.len(), 32);
    assert!(first.version_info.bytes().all(|b| b.is_ascii_hexdigit()));
}

/// Scenario: A rejection of an evicted response changes nothing else
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejection_of_an_evicted_response_changes_nothing_else() {
    let listen = free_port();
    let mesh = Mesh::start(&mesh_yaml(&[9001], false, listen)).await;
    let mut raw = Pxds::connect(&mesh, "", true).await;
    let first = raw.next(Duration::from_secs(5)).await.unwrap();
    // 17 more responses, none answered: the control plane tracks the last 16.
    let mut ports = vec![9001];
    let mut newest = first.clone();
    for i in 1..=17u16 {
        ports.push(9001 + i);
        mesh.write_mesh(&mesh_yaml(&ports, false, listen));
        newest = raw.next(Duration::from_secs(5)).await.unwrap();
        assert!(!delta_of(&newest).base_version.is_empty());
    }
    assert_eq!(newest.nonce, "18");
    let nacks_before = control_metrics(&mesh).await;

    raw.nack(&first, "").await;
    // Longer than the retry delay of a tracked rejection.
    let after_nack = raw.next(Duration::from_secs(7)).await;
    let nacks = metric(
        &control_metrics(&mesh).await,
        &["plexus_control_nacks_total"],
    );
    let proxies = mesh.proxies().await;
    let last_nack = proxies
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["last_nack"].clone())
        .find(|n| !n.is_null());
    println!(
        "nonce 1 rejected after nonce 18: response within 7 s {:?}, nacks {:?} (before {:?}), last_nack {last_nack:?}",
        after_nack.as_ref().map(|r| (&r.nonce, complete(r))),
        nacks,
        metric(&nacks_before, &["plexus_control_nacks_total"]),
    );
    assert!(after_nack.is_none(), "nothing is resent");
    assert_eq!(nacks, Some(1.0));
    let last_nack = last_nack.expect("last_nack");
    assert_eq!(last_nack["version"], "");
    assert_eq!(last_nack["error"], "rejected by the test");

    raw.ack(&newest).await;
    ports.push(9100);
    mesh.write_mesh(&mesh_yaml(&ports, false, listen));
    let next = raw.next(Duration::from_secs(5)).await.unwrap();
    let d = delta_of(&next);
    println!(
        "next change: delta on {} (newest {})",
        d.base_version, newest.version_info
    );
    assert_eq!(d.base_version, newest.version_info);
    assert_eq!(names(&d.clusters, delta::cluster_key), vec![ECHO_CLUSTER]);
}
