//! Scenarios from the access-policy spec and the scoped mTLS modes.

use std::sync::atomic::Ordering;
use std::time::Duration;

use plexus_echo::{Behaviour, Echo};

use crate::common::*;

const CLIENT: &str = "spiffe://cluster.local/ns/demo/sa/client";
const OTHER: &str = "spiffe://cluster.local/ns/demo/sa/other";

/// `api` (labels app=api) behind its own proxy; clients `client` and `other`
/// call it through their own listeners.
struct Setup {
    app: Echo,
    inbound: u16,
    client_port: u16,
    other_port: u16,
}

impl Setup {
    async fn new() -> Self {
        Self {
            app: plexus_echo::start("api", Behaviour::default())
                .await
                .unwrap(),
            inbound: free_port(),
            client_port: free_port(),
            other_port: free_port(),
        }
    }

    fn yaml(&self, settings: &str, policies: &str) -> String {
        format!(
            "settings: {{ {settings} }}
services:
  - name: api
    namespace: demo
    ports: [{{ name: http, port: 8080, protocol: http }}]
    endpoints: [{{ address: 127.0.0.1, port: {inbound}, serviceAccount: api, mesh: true }}]
proxies:
  - id: client
    namespace: demo
    listeners: [{{ name: out, port: {client}, protocol: http, servicePort: 8080 }}]
  - id: other
    namespace: demo
    listeners: [{{ name: out, port: {other}, protocol: http, servicePort: 8080 }}]
  - id: api
    namespace: demo
    labels: {{ app: api }}
    inbound: [{{ name: inbound, port: {inbound}, targetPort: {app} }}]
{policies}",
            inbound = self.inbound,
            client = self.client_port,
            other = self.other_port,
            app = self.app.addr.port(),
        )
    }

    async fn call(&self, port: u16) -> u16 {
        plexus_echo::get(local(port), "api.demo:8080", "/", &[])
            .await
            .unwrap()
            .status
    }

    async fn plaintext(&self) -> Option<u16> {
        plexus_echo::get(local(self.inbound), "api.demo:8080", "/", &[])
            .await
            .ok()
            .map(|r| r.status)
    }
}

async fn start(setup: &Setup, yaml: &str) -> (Mesh, Proxy, Proxy, Proxy) {
    let mesh = Mesh::start(yaml).await;
    let api = mesh.proxy("api", "api-token").await;
    let client = mesh.proxy("client", "client-token").await;
    let other = mesh.proxy("other", "other-token").await;
    let _ = setup;
    (mesh, api, client, other)
}

/// Scenario: ALLOW policy admits only the listed identity
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allow_policy_admits_only_listed_identity() {
    let s = Setup::new().await;
    let policies = format!(
        "accessPolicies:
  - name: api-callers
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules: [{{ from: [{{ principals: [\"{CLIENT}\"] }}] }}]
"
    );
    let (_mesh, api, _c, _o) = start(&s, &s.yaml("mtlsMode: STRICT", &policies)).await;
    assert_eq!(s.call(s.client_port).await, 200);
    assert_eq!(s.call(s.other_port).await, 502);
    assert_eq!(
        s.app.stats.requests.load(Ordering::Relaxed),
        1,
        "only sa/client reached the app"
    );
    let m = api.metrics().await;
    assert!(
        metric(&m, &["plexus_authz_denied_total", "listener=\"inbound\""])
            .is_some_and(|n| n >= 1.0),
        "{m}"
    );
}

/// Scenario: DENY policy overrides ALLOW
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deny_policy_overrides_allow() {
    let s = Setup::new().await;
    let policies = format!(
        "accessPolicies:
  - name: allow-demo
    namespace: demo
    spec:
      rules: [{{ from: [{{ namespaces: [demo] }}] }}]
  - name: deny-other
    namespace: demo
    spec:
      action: DENY
      rules: [{{ from: [{{ principals: [\"{OTHER}\"] }}] }}]
"
    );
    let (_mesh, _api, _c, _o) = start(&s, &s.yaml("mtlsMode: STRICT", &policies)).await;
    assert_eq!(s.call(s.client_port).await, 200);
    assert_eq!(s.call(s.other_port).await, 502);
}

/// Scenario: Policies apply only to selected workloads and ports
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policies_apply_only_to_selected_workloads_and_ports() {
    let s = Setup::new().await;
    let unrelated = "accessPolicies:
  - name: lock-other
    namespace: demo
    spec:
      selector: { matchLabels: { app: other } }
";
    let (mesh, api, _c, _o) = start(&s, &s.yaml("mtlsMode: STRICT", unrelated)).await;
    assert_eq!(
        s.call(s.client_port).await,
        200,
        "a policy for app=other leaves api open"
    );

    let version = api.version().await;
    let ports = |port: u16| {
        format!(
            "accessPolicies:
  - name: api-port
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules: [{{ ports: [{port}] }}]
"
        )
    };
    mesh.write_mesh(&s.yaml("mtlsMode: STRICT", &ports(9999)));
    assert!(
        eventually(Duration::from_secs(5), || async {
            api.version().await != version
        })
        .await
    );
    assert_eq!(
        s.call(s.client_port).await,
        502,
        "the app port is not listed"
    );

    let version = api.version().await;
    mesh.write_mesh(&s.yaml("mtlsMode: STRICT", &ports(s.app.addr.port())));
    assert!(
        eventually(Duration::from_secs(5), || async {
            api.version().await != version
        })
        .await
    );
    assert_eq!(
        s.call(s.client_port).await,
        200,
        "the listed port is admitted"
    );
}

/// Scenario: Namespace STRICT overrides a PERMISSIVE mesh default
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn namespace_strict_overrides_permissive_default() {
    let s = Setup::new().await;
    let base = s.yaml("mtlsMode: PERMISSIVE", "");
    let mesh = Mesh::start(&base).await;
    let api = mesh.proxy("api", "api-token").await;
    assert_eq!(s.plaintext().await, Some(200), "PERMISSIVE by default");
    let version = api.version().await;
    mesh.write_mesh(&s.yaml(
        "mtlsMode: PERMISSIVE",
        "mtlsPolicies:\n  - { name: strict, namespace: demo, spec: { mode: STRICT } }\n",
    ));
    assert!(
        eventually(Duration::from_secs(5), || async {
            api.version().await != version
        })
        .await
    );
    assert_eq!(
        s.plaintext().await,
        None,
        "plaintext refused once demo is STRICT"
    );
}

/// Scenario: Workload PERMISSIVE overrides a STRICT namespace
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workload_permissive_overrides_strict_namespace() {
    let s = Setup::new().await;
    let policies = "mtlsPolicies:
  - { name: strict, namespace: demo, spec: { mode: STRICT } }
  - { name: api-legacy, namespace: demo, spec: { selector: { matchLabels: { app: api } }, mode: PERMISSIVE } }
";
    let mesh = Mesh::start(&s.yaml("mtlsMode: STRICT", policies)).await;
    let _api = mesh.proxy("api", "api-token").await;
    assert_eq!(s.plaintext().await, Some(200));
}

/// Scenario: Policy changes apply to open connections
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_changes_apply_to_open_connections() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("mtlsMode: PERMISSIVE", "")).await;
    let api = mesh.proxy("api", "api-token").await;
    let mut conn = KeepAlive::connect(local(s.inbound)).await.unwrap();
    assert_eq!(conn.get("api.demo:8080", "/").await.unwrap().status, 200);
    let version = api.version().await;
    // Admit only sa/client: this plaintext connection has no identity any more.
    let policies = format!(
        "accessPolicies:
  - name: api-callers
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules: [{{ from: [{{ principals: [\"{CLIENT}\"] }}] }}]
"
    );
    mesh.write_mesh(&s.yaml("mtlsMode: PERMISSIVE", &policies));
    assert!(
        eventually(Duration::from_secs(5), || async {
            api.version().await != version
        })
        .await
    );
    let mut closed = false;
    for _ in 0..40 {
        if conn.get("api.demo:8080", "/").await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        closed,
        "the open connection survived a policy that refuses it"
    );
}
