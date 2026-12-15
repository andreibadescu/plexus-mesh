//! Scenarios from the access-policy spec for request conditions and JWT authentication.

use std::sync::atomic::Ordering;
use std::time::Duration;

use http::Method;
use plexus_echo::jwt::Signer;
use plexus_echo::{Behaviour, Echo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::common::*;

const ISSUER: &str = "https://issuer.example.com";

/// `api` (labels app=api) behind its own proxy, whose inbound target port is
/// declared HTTP; clients `client` and `other` call it through their proxies.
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
    inbound: [{{ name: inbound, port: {inbound}, targetPort: {app}, protocol: http }}]
{policies}",
            inbound = self.inbound,
            client = self.client_port,
            other = self.other_port,
            app = self.app.addr.port(),
        )
    }

    async fn send(&self, port: u16, method: Method, path: &str, headers: &[(&str, &str)]) -> u16 {
        plexus_echo::request(local(port), method, "api.demo:8080", path, headers)
            .await
            .unwrap()
            .status
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> u16 {
        self.send(self.client_port, Method::GET, path, headers)
            .await
    }

    fn app_requests(&self) -> u64 {
        self.app.stats.requests.load(Ordering::Relaxed)
    }
}

async fn start(yaml: &str) -> (Mesh, Proxy, Proxy, Proxy) {
    let mesh = Mesh::start(yaml).await;
    let api = mesh.proxy("api", "api-token").await;
    let client = mesh.proxy("client", "client-token").await;
    let other = mesh.proxy("other", "other-token").await;
    (mesh, api, client, other)
}

fn access_policy(action: &str, rule: &str) -> String {
    format!(
        "accessPolicies:
  - name: api-requests
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      action: {action}
      rules: [{rule}]
"
    )
}

fn jwt_policy(signer: &Signer, audiences: &str) -> String {
    format!(
        "jwtPolicies:
  - name: api-users
    namespace: demo
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      issuers: [{{ issuer: \"{ISSUER}\", audiences: [{audiences}], jwks: '{jwks}' }}]
",
        jwks = signer.jwks()
    )
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// Send a raw HTTP/1.1 request line, so the path reaches the proxy byte for byte.
/// Returns the status and the path the application saw.
async fn raw_get(port: u16, path: &str) -> (u16, Option<String>) {
    raw(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: api.demo:8080\r\nConnection: close\r\n\r\n"),
    )
    .await
}

/// Send `req` as is. Returns the status and the path the application saw.
async fn raw(port: u16, req: &str) -> (u16, Option<String>) {
    let mut s = tokio::net::TcpStream::connect(local(port)).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let seen = text
        .lines()
        .find_map(|l| l.strip_prefix("x-echo-path: "))
        .map(str::to_owned);
    (status, seen)
}

async fn wait_for_new_version(api: &Proxy, version: &str) {
    assert!(
        eventually(Duration::from_secs(5), || async {
            api.version().await != version
        })
        .await,
        "the api proxy did not apply the new config"
    );
}

/// Scenario: Path and method conditions admit only matching requests
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn path_and_method_conditions_admit_only_matching_requests() {
    let s = Setup::new().await;
    let yaml = s.yaml(
        "mtlsMode: STRICT",
        &access_policy("ALLOW", r#"{ methods: [GET], paths: ["/public/*"] }"#),
    );
    let (_mesh, api, _c, _o) = start(&yaml).await;
    assert_eq!(s.get("/public/a", &[]).await, 200);
    assert_eq!(
        s.send(s.client_port, Method::POST, "/public/a", &[]).await,
        403
    );
    assert_eq!(s.get("/private", &[]).await, 403);
    assert_eq!(s.app_requests(), 1, "refused requests never reach the app");
    let m = api.metrics().await;
    assert!(
        metric(&m, &["plexus_authz_denied_total", "listener=\"inbound\""])
            .is_some_and(|n| n >= 2.0),
        "{m}"
    );
    assert!(
        metric(
            &m,
            &[
                "plexus_requests_total",
                "cluster=\"inbound|",
                "code=\"403\""
            ]
        )
        .is_some_and(|n| n >= 2.0),
        "{m}"
    );
}

/// Scenario: Header conditions match request headers
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn header_conditions_match_request_headers() {
    let s = Setup::new().await;
    let yaml = s.yaml(
        "mtlsMode: STRICT",
        &access_policy("ALLOW", r#"{ headers: { x-tenant: [a, "b*"] } }"#),
    );
    let (_mesh, _api, _c, _o) = start(&yaml).await;
    assert_eq!(s.get("/", &[("x-tenant", "a")]).await, 200);
    assert_eq!(s.get("/", &[("x-tenant", "bx")]).await, 200);
    assert_eq!(s.get("/", &[("x-tenant", "c")]).await, 403);
    assert_eq!(s.get("/", &[]).await, 403);
}

/// Scenario: DENY with a path condition refuses only matching requests
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deny_with_path_condition_refuses_only_matching_requests() {
    let s = Setup::new().await;
    let yaml = s.yaml(
        "mtlsMode: STRICT",
        &access_policy("DENY", r#"{ paths: ["/admin*"] }"#),
    );
    let (_mesh, _api, _c, _o) = start(&yaml).await;
    assert_eq!(s.get("/admin/users", &[]).await, 403);
    assert_eq!(s.get("/", &[]).await, 200);
    assert_eq!(
        s.send(s.other_port, Method::GET, "/", &[]).await,
        200,
        "another identity is not refused either"
    );
}

/// Scenario: Paths are normalized before matching
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paths_are_normalized_before_matching() {
    let s = Setup::new().await;
    let yaml = s.yaml(
        "mtlsMode: PERMISSIVE",
        &access_policy("DENY", r#"{ paths: ["/admin*"] }"#),
    );
    let mesh = Mesh::start(&yaml).await;
    let _api = mesh.proxy("api", "api-token").await;
    for path in ["/public/../admin", "//admin", "/%61dmin"] {
        assert_eq!(raw_get(s.inbound, path).await.0, 403, "{path}");
    }
    assert_eq!(raw_get(s.inbound, "/public%2F..%2Fadmin").await.0, 400);
    assert_eq!(
        raw_get(s.inbound, "/public/./%7Euser//a?x=1").await,
        (200, Some("/public/~user/a?x=1".to_owned())),
        "the app sees the normalized path and the original query"
    );
    assert_eq!(s.app_requests(), 1);
}

/// Scenario: Ambiguous requests get 400 on ports checked per request
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ambiguous_requests_get_400_on_ports_checked_per_request() {
    let s = Setup::new().await;
    let yaml = s.yaml(
        "mtlsMode: PERMISSIVE",
        &access_policy(
            "DENY",
            r#"{ paths: ["/admin*"] }, { headers: { host: [blocked.example] } }"#,
        ),
    );
    let mesh = Mesh::start(&yaml).await;
    let _api = mesh.proxy("api", "api-token").await;
    for path in ["/admin;x", "/public/..;/admin", "/a%3Bb"] {
        assert_eq!(raw_get(s.inbound, path).await.0, 400, "{path}");
    }
    let close = "Connection: close\r\n\r\n";
    let host = "Host: api.demo:8080\r\n";
    for req in [
        format!("OPTIONS * HTTP/1.1\r\n{host}{close}"),
        format!("CONNECT api.demo:8080 HTTP/1.1\r\n{host}{close}"),
        format!("GET / HTTP/1.1\r\n{host}Host: other.example\r\n{close}"),
    ] {
        assert_eq!(raw(s.inbound, &req).await.0, 400, "{req:?}");
    }
    assert_eq!(s.app_requests(), 0, "none reached the application");

    // An absolute-form request is checked and forwarded with its authority as Host.
    let blocked = format!("GET http://blocked.example/ HTTP/1.1\r\n{host}{close}");
    assert_eq!(raw(s.inbound, &blocked).await.0, 403);
    let admitted = format!(
        "GET http://api.demo:8080/a HTTP/1.1\r\nHost: blocked.example\r\nx-echo-expect-host: api.demo:8080\r\n{close}"
    );
    assert_eq!(
        raw(s.inbound, &admitted).await,
        (200, Some("/a".to_owned()))
    );
    assert_eq!(s.app_requests(), 1);
}

/// Scenario: Open connections are re-checked when request checks start
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_connections_are_rechecked_when_request_checks_start() {
    let s = Setup::new().await;
    let mesh = Mesh::start(&s.yaml("mtlsMode: PERMISSIVE", "")).await;
    let api = mesh.proxy("api", "api-token").await;
    let mut conn = KeepAlive::connect(local(s.inbound)).await.unwrap();
    assert_eq!(
        conn.get("api.demo:8080", "/blocked").await.unwrap().status,
        200
    );
    let version = api.version().await;
    mesh.write_mesh(&s.yaml(
        "mtlsMode: PERMISSIVE",
        &access_policy("DENY", r#"{ paths: ["/blocked"] }"#),
    ));
    wait_for_new_version(&api, &version).await;
    let mut closed = false;
    for _ in 0..40 {
        if conn.get("api.demo:8080", "/blocked").await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(closed, "the per-connection relay survived the switch");
    let mut fresh = KeepAlive::connect(local(s.inbound)).await.unwrap();
    assert_eq!(
        fresh.get("api.demo:8080", "/blocked").await.unwrap().status,
        403
    );
    assert_eq!(fresh.get("api.demo:8080", "/").await.unwrap().status, 200);
}

/// Scenario: Valid token sets the request principal
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn valid_token_sets_the_request_principal() {
    let s = Setup::new().await;
    let signer = Signer::generate("k1").unwrap();
    let policies = format!(
        "{}{}",
        jwt_policy(&signer, "api"),
        access_policy(
            "ALLOW",
            &format!(r#"{{ from: [{{ requestPrincipals: ["{ISSUER}/alice"] }}] }}"#)
        )
    );
    let (_mesh, _api, _c, _o) = start(&s.yaml("mtlsMode: STRICT", &policies)).await;
    let alice = bearer(&signer.token(ISSUER, "alice", "api", 600).unwrap());
    let bob = bearer(&signer.token(ISSUER, "bob", "api", 600).unwrap());
    assert_eq!(s.get("/", &[("authorization", &alice)]).await, 200);
    assert_eq!(s.get("/", &[("authorization", &bob)]).await, 403);
    assert_eq!(s.get("/", &[]).await, 403);
}

/// Scenario: Invalid tokens are rejected with 401
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_tokens_are_rejected_with_401() {
    let s = Setup::new().await;
    let signer = Signer::generate("k1").unwrap();
    let other_key = Signer::generate("k1").unwrap();
    let yaml = s.yaml("mtlsMode: STRICT", &jwt_policy(&signer, "api"));
    let (_mesh, api, _c, _o) = start(&yaml).await;
    let tokens = [
        signer.token(ISSUER, "alice", "api", -3600).unwrap(),
        other_key.token(ISSUER, "alice", "api", 600).unwrap(),
        signer.token(ISSUER, "alice", "web", 600).unwrap(),
        signer
            .token("https://unknown.example.com", "alice", "api", 600)
            .unwrap(),
    ];
    for t in &tokens {
        let r = plexus_echo::get(
            local(s.client_port),
            "api.demo:8080",
            "/",
            &[("authorization", &bearer(t))],
        )
        .await
        .unwrap();
        assert_eq!(r.status, 401);
        assert!(r.headers.contains_key("www-authenticate"));
    }
    assert_eq!(s.app_requests(), 0);
    let m = api.metrics().await;
    assert_eq!(
        metric(&m, &["plexus_jwt_rejected_total", "listener=\"inbound\""]),
        Some(4.0),
        "{m}"
    );
}

/// Scenario: Requests without a token pass unless a rule requires one
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_without_a_token_pass_unless_a_rule_requires_one() {
    let s = Setup::new().await;
    let signer = Signer::generate("k1").unwrap();
    let yaml = s.yaml("mtlsMode: STRICT", &jwt_policy(&signer, ""));
    let (_mesh, _api, _c, _o) = start(&yaml).await;
    let valid = bearer(&signer.token(ISSUER, "alice", "any", 600).unwrap());
    let invalid = bearer(
        &Signer::generate("k2")
            .unwrap()
            .token(ISSUER, "alice", "any", 600)
            .unwrap(),
    );
    assert_eq!(s.get("/", &[]).await, 200);
    assert_eq!(s.get("/", &[("authorization", &valid)]).await, 200);
    assert_eq!(s.get("/", &[("authorization", &invalid)]).await, 401);
    assert_eq!(
        s.get("/", &[("authorization", "Basic dXNlcjpwYXNz")]).await,
        200,
        "other schemes are left to the application"
    );
    assert_eq!(s.app_requests(), 3);
}
