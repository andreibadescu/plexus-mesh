//! Scenarios from the proxy-traffic spec.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::{TokioExecutor, TokioIo};
use plexus_echo::Behaviour;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::common::*;

/// Scenario: Route by path prefix and header
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn route_by_path_prefix_and_header() {
    let a = plexus_echo::start("a", Behaviour::default()).await.unwrap();
    let b = plexus_echo::start("b", Behaviour::default()).await.unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}{}routes:
  - name: a
    namespace: demo
    spec:
      hosts: [a]
      http:
        - matches: [{{ path: {{ prefix: /api }}, headers: {{ x-version: {{ exact: v2 }} }} }}]
          route: [{{ host: b }}]
proxies:\n{}",
        http_service("a", &[(a.addr.port(), "v1")]),
        http_service("b", &[(b.addr.port(), "v1")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let get = |headers: &'static [(&'static str, &'static str)]| async move {
        plexus_echo::get(local(listen), "a.demo:8080", "/api/items", headers)
            .await
            .unwrap()
    };
    let with = get(&[("x-version", "v2")]).await;
    assert_eq!((with.status, with.body.as_str()), (200, "b"));
    let without = get(&[]).await;
    assert_eq!((without.status, without.body.as_str()), (200, "a"));
    let other = plexus_echo::get(
        local(listen),
        "a.demo:8080",
        "/other",
        &[("x-version", "v2")],
    )
    .await
    .unwrap();
    assert_eq!(other.body, "a");
}

/// Scenario: Unknown host returns 404
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_host_returns_404() {
    let a = plexus_echo::start("a", Behaviour::default()).await.unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}proxies:\n{}",
        http_service("a", &[(a.addr.port(), "v1")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let r = plexus_echo::get(local(listen), "nope.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(r.status, 404);
    assert_eq!(
        a.stats.requests.load(Ordering::Relaxed),
        0,
        "no upstream contacted"
    );
}

/// Scenario: HTTP/2 end to end
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http2_end_to_end() {
    let up = plexus_echo::start("h2", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:
  - name: h2
    namespace: demo
    ports: [{{ name: grpc, port: 8080, protocol: http2 }}]
    endpoints: [{{ address: 127.0.0.1, port: {} }}]
proxies:\n{}",
        up.addr.port(),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let stream = tokio::net::TcpStream::connect(local(listen)).await.unwrap();
    let (mut sender, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .unwrap();
    tokio::spawn(conn);
    let req = http::Request::get("http://h2.demo:8080/x")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()["x-echo-protocol"],
        "HTTP/2.0",
        "upstream saw HTTP/2"
    );
    assert_eq!(resp.into_body().collect().await.unwrap().to_bytes(), "h2");
}

/// Scenario: 80/20 split
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn weighted_split_80_20() {
    let v1 = plexus_echo::start("v1", Behaviour::default())
        .await
        .unwrap();
    let v2 = plexus_echo::start("v2", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}routes:
  - name: echo
    namespace: demo
    spec:
      hosts: [echo]
      http:
        - route: [{{ host: echo, subset: v1, weight: 80 }}, {{ host: echo, subset: v2, weight: 20 }}]
policies:
  - name: echo
    namespace: demo
    spec:
      host: echo
{SUBSETS}proxies:\n{}",
        http_service("echo", &[(v1.addr.port(), "v1"), (v2.addr.port(), "v2")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let mut conn = KeepAlive::connect(local(listen)).await.unwrap();
    let mut counts = BTreeMap::new();
    for _ in 0..1000 {
        let r = conn.get("echo.demo:8080", "/").await.unwrap();
        *counts.entry(r.body).or_insert(0u32) += 1;
    }
    let n1 = counts.get("v1").copied().unwrap_or(0);
    let n2 = counts.get("v2").copied().unwrap_or(0);
    assert_eq!(n1 + n2, 1000, "{counts:?}");
    assert!((720..=880).contains(&n1), "v1 got {n1} of 1000");
}

/// Scenario: Round robin spreads requests
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round_robin_spreads_requests() {
    let mut eps = Vec::new();
    for name in ["e1", "e2", "e3"] {
        eps.push(
            plexus_echo::start(name, Behaviour::default())
                .await
                .unwrap(),
        );
    }
    let listen = free_port();
    let ports: Vec<(u16, &str)> = eps.iter().map(|e| (e.addr.port(), "v1")).collect();
    let yaml = format!(
        "services:\n{}proxies:\n{}",
        http_service("echo", &ports),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let mut conn = KeepAlive::connect(local(listen)).await.unwrap();
    for _ in 0..30 {
        assert_eq!(conn.get("echo.demo:8080", "/").await.unwrap().status, 200);
    }
    for e in &eps {
        assert_eq!(e.stats.requests.load(Ordering::Relaxed), 10);
    }
}

/// Scenario: Failing endpoint is ejected
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failing_endpoint_is_ejected() {
    let bad = plexus_echo::start("bad", Behaviour { status: Some(503) })
        .await
        .unwrap();
    let good = plexus_echo::start("good", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}policies:
  - name: echo
    namespace: demo
    spec:
      host: echo
      outlierDetection: {{ consecutiveErrors: 3, baseEjectionTime: 30s, maxEjectionPercent: 50 }}
proxies:\n{}",
        http_service("echo", &[(bad.addr.port(), "v1"), (good.addr.port(), "v1")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let client = mesh.proxy("client", "client-token").await;
    let mut conn = KeepAlive::connect(local(listen)).await.unwrap();
    let mut statuses = Vec::new();
    for _ in 0..20 {
        statuses.push(conn.get("echo.demo:8080", "/").await.unwrap().status);
    }
    assert_eq!(
        bad.stats.requests.load(Ordering::Relaxed),
        3,
        "ejected after 3 consecutive 5xx"
    );
    assert!(statuses[10..].iter().all(|s| *s == 200), "{statuses:?}");
    let m = client.metrics().await;
    assert_eq!(
        metric(&m, &["plexus_outlier_ejections_total", "echo.demo"]),
        Some(1.0),
        "{m}"
    );
}

fn single_route(port: u16, rule_extra: &str, listen: u16) -> String {
    format!(
        "services:\n{}routes:
  - name: echo
    namespace: demo
    spec:
      hosts: [echo]
      http:
        - route: [{{ host: echo }}]
{rule_extra}proxies:\n{}",
        http_service("echo", &[(port, "v1")]),
        client_proxy(listen)
    )
}

/// Scenario: Retry recovers from a transient 503
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_recovers_from_transient_503() {
    let up = plexus_echo::start("echo", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let yaml = single_route(
        up.addr.port(),
        "          retries: { attempts: 2, retryOn: 5xx }\n",
        listen,
    );
    let mesh = Mesh::start(&yaml).await;
    let client = mesh.proxy("client", "client-token").await;
    let r = plexus_echo::get(
        local(listen),
        "echo.demo:8080",
        "/",
        &[("x-echo-fail-first", "k1")],
    )
    .await
    .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(up.stats.requests.load(Ordering::Relaxed), 2);
    let m = client.metrics().await;
    assert_eq!(
        metric(&m, &["plexus_upstream_retries_total", "echo.demo"]),
        Some(1.0),
        "{m}"
    );
}

/// Scenario: Route timeout returns 504
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn route_timeout_returns_504() {
    let up = plexus_echo::start("echo", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let yaml = single_route(up.addr.port(), "          timeout: 200ms\n", listen);
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let started = Instant::now();
    let r = plexus_echo::get(
        local(listen),
        "echo.demo:8080",
        "/",
        &[("x-echo-delay-ms", "2000")],
    )
    .await
    .unwrap();
    assert_eq!(r.status, 504);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "took {:?}",
        started.elapsed()
    );
}

/// Scenario: Unreachable upstream returns 502
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_upstream_returns_502() {
    let listen = free_port();
    let yaml = format!(
        "services:\n{}proxies:\n{}",
        http_service("echo", &[(free_port(), "v1")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let r = plexus_echo::get(local(listen), "echo.demo:8080", "/", &[])
        .await
        .unwrap();
    assert_eq!(r.status, 502, "{}", r.body);
}

/// Scenario: Requests over max_requests are rejected
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn requests_over_max_requests_are_rejected() {
    let up = plexus_echo::start("echo", Behaviour::default())
        .await
        .unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}policies:
  - name: echo
    namespace: demo
    spec:
      host: echo
      connectionPool: {{ maxRequests: 2 }}
proxies:\n{}",
        http_service("echo", &[(up.addr.port(), "v1")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let client = mesh.proxy("client", "client-token").await;
    let mut tasks = Vec::new();
    for _ in 0..6 {
        tasks.push(tokio::spawn(async move {
            plexus_echo::get(
                local(listen),
                "echo.demo:8080",
                "/",
                &[("x-echo-delay-ms", "500")],
            )
            .await
        }));
    }
    let mut ok = 0;
    let mut overflow = 0;
    for t in tasks {
        let r = t.await.unwrap().unwrap();
        match r.status {
            200 => ok += 1,
            503 if r.headers.contains_key("x-plexus-overflow") => overflow += 1,
            s => panic!("unexpected status {s}"),
        }
    }
    assert_eq!((ok, overflow), (2, 4));
    assert!(up.stats.max_in_flight.load(Ordering::Relaxed) <= 2);
    let m = client.metrics().await;
    assert_eq!(
        metric(&m, &["plexus_upstream_overflow_total", "requests"]),
        Some(4.0),
        "{m}"
    );
}

/// Scenario: TCP listener forwards bytes both ways
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tcp_listener_forwards_bytes() {
    let echo = plexus_echo::start_tcp_echo().await.unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:
  - name: db
    namespace: demo
    ports: [{{ name: tcp, port: 5432, protocol: tcp }}]
    endpoints: [{{ address: 127.0.0.1, port: {} }}]
proxies:
  - id: client
    namespace: demo
    listeners: [{{ name: db, port: {listen}, protocol: tcp, service: db, servicePort: 5432 }}]
",
        echo.port()
    );
    let mesh = Mesh::start(&yaml).await;
    let _client = mesh.proxy("client", "client-token").await;
    let mut s = tokio::net::TcpStream::connect(local(listen)).await.unwrap();
    s.write_all(b"hello mesh").await.unwrap();
    let mut buf = [0u8; 10];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello mesh");
}

/// Scenario: Not ready before the first config
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn not_ready_before_first_config() {
    let a = plexus_echo::start("a", Behaviour::default()).await.unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}proxies:\n{}",
        http_service("a", &[(a.addr.port(), "v1")]),
        client_proxy(listen)
    );
    let mut mesh = Mesh::prepare(&yaml);
    // The CA root must exist before the proxy starts, so create it up front.
    let ca =
        plexus_identity::Ca::load_or_create_dir(&mesh.dir.join("ca"), "cluster.local").unwrap();
    mesh.root_pem = ca.root_pem().to_owned();
    let proxy = Proxy::spawn(mesh.proxy_options(
        "client",
        "demo",
        "client-token",
        Duration::from_secs(3600),
    ));
    assert!(
        eventually(Duration::from_secs(5), || async {
            proxy.ready_status().await.is_some()
        })
        .await
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(proxy.ready_status().await, Some(503));
    mesh.start_control().await.unwrap();
    proxy.wait_ready().await;
    assert_eq!(proxy.ready_status().await, Some(200));
}

/// Scenario: Metrics count requests by cluster and status
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metrics_count_requests_by_cluster_and_status() {
    let a = plexus_echo::start("a", Behaviour::default()).await.unwrap();
    let listen = free_port();
    let yaml = format!(
        "services:\n{}proxies:\n{}",
        http_service("a", &[(a.addr.port(), "v1")]),
        client_proxy(listen)
    );
    let mesh = Mesh::start(&yaml).await;
    let client = mesh.proxy("client", "client-token").await;
    for status in ["200", "200", "503"] {
        plexus_echo::get(
            local(listen),
            "a.demo:8080",
            "/",
            &[("x-echo-status", status)],
        )
        .await
        .unwrap();
    }
    let m = client.metrics().await;
    let cluster = "cluster=\"outbound|8080||a.demo.svc.cluster.local\"";
    assert_eq!(
        metric(&m, &["plexus_requests_total", cluster, "code=\"200\""]),
        Some(2.0),
        "{m}"
    );
    assert_eq!(
        metric(&m, &["plexus_requests_total", cluster, "code=\"503\""]),
        Some(1.0),
        "{m}"
    );
}

/// Part of "Kubelet probes work in STRICT mode": the proxy runs rewritten probes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_probes_run_through_health_port() {
    let app = plexus_echo::start("app", Behaviour::default())
        .await
        .unwrap();
    let mesh = Mesh::start("services: []\n").await;
    let mut opts = mesh.proxy_options("client", "demo", "client-token", Duration::from_secs(3600));
    let probe = |port: u16, tcp: bool| plexus_proxy::admin::AppProbe {
        port,
        path: Some("/ready".into()),
        tcp,
        host: None,
        headers: Vec::new(),
    };
    opts.app_probes.insert(
        "/app-health/app/readiness".into(),
        probe(app.addr.port(), false),
    );
    opts.app_probes.insert(
        "/app-health/app/liveness".into(),
        probe(app.addr.port(), true),
    );
    opts.app_probes.insert(
        "/app-health/gone/readiness".into(),
        probe(free_port(), false),
    );
    let proxy = Proxy::spawn(opts);
    proxy.wait_ready().await;
    let status = |path: &'static str| async move {
        plexus_echo::get(proxy.health, "localhost", path, &[])
            .await
            .unwrap()
            .status
    };
    assert_eq!(status("/app-health/app/readiness").await, 200);
    assert_eq!(status("/app-health/app/liveness").await, 200);
    assert_eq!(status("/app-health/gone/readiness").await, 503);
    assert_eq!(
        status("/stats/prometheus").await,
        404,
        "admin paths stay off the health port"
    );
    assert_eq!(app.stats.requests.load(Ordering::Relaxed), 1);
}

/// Scenario: Probe host and headers reach the application
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_host_and_headers_reach_the_application() {
    let app = plexus_echo::start("app", Behaviour::default())
        .await
        .unwrap();
    let mesh = Mesh::start("services: []\n").await;
    let mut opts = mesh.proxy_options("client", "demo", "client-token", Duration::from_secs(3600));
    let probe = |host: &str| plexus_proxy::admin::AppProbe {
        port: app.addr.port(),
        path: Some("/healthz".into()),
        tcp: false,
        host: Some(host.into()),
        headers: vec![plexus_proxy::admin::ProbeHeader {
            name: "x-echo-expect-host".into(),
            value: "app.internal".into(),
        }],
    };
    opts.app_probes
        .insert("/app-health/app/readiness".into(), probe("app.internal"));
    opts.app_probes
        .insert("/app-health/app/liveness".into(), probe("wrong.internal"));
    let proxy = Proxy::spawn(opts);
    proxy.wait_ready().await;
    let status = |path: &'static str| async move {
        plexus_echo::get(proxy.health, "localhost", path, &[])
            .await
            .unwrap()
            .status
    };
    // The app answers 400 unless both the header and the matching Host arrive.
    assert_eq!(status("/app-health/app/readiness").await, 200);
    assert_eq!(status("/app-health/app/liveness").await, 400);
}
