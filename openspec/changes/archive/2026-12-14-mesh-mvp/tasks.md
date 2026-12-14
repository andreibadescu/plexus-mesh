# Tasks: plexus-mesh MVP

## 1. Foundation

- [x] 1.1 Dev container with protoc, `scripts/dev`, workspace `Cargo.toml` with lints,
  publish-time-locked `Cargo.lock`, `quality` commands and `deny.toml`
- [x] 1.2 `plexus-api`: `discovery.proto` and `certificates.proto`, compiled with tonic-prost-build

## 2. Identity

- [x] 2.1 `plexus-identity`: SPIFFE ID type, CA (root create and load, CSR signing that overrides
  names), unit tests
- [x] 2.2 rustls verifiers: server verifier with expected SPIFFE IDs, client verifier for the
  trust domain, rotating cert resolvers, unit tests

## 3. Proxy

- [x] 3.1 Validated config model (`TryFrom` protobuf) with reference checks
- [x] 3.2 Router: virtual hosts, path and header matching, weighted clusters, unit tests
- [x] 3.3 Cluster manager: endpoints, load balancers, outlier detection, circuit breakers, pools
  for HTTP/1.1 and HTTP/2, plain and mTLS connectors
- [x] 3.4 HTTP handler: request id, hop-by-hop headers, retries with body buffering, per-try and
  route timeouts, error codes
- [x] 3.5 Listeners: http, tcp, outbound capture (`SO_ORIGINAL_DST`, passthrough), inbound with
  ALPN detection, STRICT and PERMISSIVE
- [x] 3.6 Atomic config apply with listener reconcile and drain; readiness
- [x] 3.7 PXDS client with ACK/NACK and reconnect backoff; CA client with rotation
- [x] 3.8 Admin and health servers, Prometheus metrics, `/config_dump`, `/certs`,
  application probes on the health port
- [x] 3.9 `init-iptables` subcommand with pure rule generation and unit tests
- [x] 3.10 `plexus-proxy` binary: `run` and `init-iptables`, graceful shutdown

## 4. Control plane

- [x] 4.1 Mesh model and translation to per-proxy `ProxyConfig`, unit tests
- [x] 4.2 File source with reload by polling, static token authenticator, local CA directory
- [x] 4.3 PXDS server with debounce, version hashing, ACK/NACK tracking, `/debug/proxies`, metrics
- [x] 4.4 CA gRPC service and TLS serving certificate for the control plane
- [x] 4.5 Kubernetes source: reflectors, CRD types (`TrafficRoute`, `DestinationPolicy`),
  TokenReview authenticator, CA Secret storage
- [x] 4.6 Injection webhook: patch generation (init, native sidecar, token, probe rewriting,
  opt-out), caBundle patching, unit tests
- [x] 4.7 `plexus-control` binary: `local`, `kubernetes` and `crds`; generate
  `deploy/crds.yaml` and the test that compares it

## 5. Verification and delivery

- [x] 5.1 `plexus-echo` test server and client
- [x] 5.2 `plexus-e2e` integration suite covering the proxy-traffic, config-distribution and
  workload-identity scenarios
- [x] 5.3 Container images (`deploy/Dockerfile`), Kubernetes manifests
  (`deploy/plexus-control.yaml`), local demo under `examples/local`
- [x] 5.4 `test/kind/run.sh`: disposable Lima VM without host mounts, kind cluster, demo
  workloads, Kubernetes scenario checks, VM deletion
- [x] 5.5 README with goal, architecture, local demo, kind test, CA backup and recovery, and
  verification commands
- [x] 5.6 Record evidence for every scenario below
- [x] 5.7 Pass the Trivy gates: non-root, read-only demo workloads, the accepted, expiring
  KSV-0114 entry for the scoped webhook permission, and an npm override that moves the dev
  tools' transitive `tar` from 7.5.24 to 8.1.4 (CVE-2026-140118 and related)

## Verification runs

Run on 2026-12-14. Integration tests: `scripts/dev ./check` (27 passed in
`plexus-e2e`). Kubernetes checks: `test/kind/run.sh` on kind v0.33.0 with
Kubernetes v1.36.4, image archive SHA-256
`4322771a8371d7f8687abe87fedd06147aacb033d54c96d3255aaede8baa77a8`, 7 passed.
Evidence rows stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Route by path prefix and header | e2e route_by_path_prefix_and_header | /api with x-version v2 reached b, without header reached a
- PASS | Unknown host returns 404 | e2e unknown_host_returns_404 | 404 and zero upstream requests
- PASS | HTTP/2 end to end | e2e http2_end_to_end | h2c client got 200, upstream saw HTTP/2.0
- PASS | 80/20 split | e2e weighted_split_80_20 | v1 share within 720 to 880 of 1000
- PASS | Round robin spreads requests | e2e round_robin_spreads_requests | 10 requests on each of 3 endpoints
- PASS | Failing endpoint is ejected | e2e failing_endpoint_is_ejected | failing endpoint got exactly 3 requests, last 10 were 200, ejections metric 1
- PASS | Retry recovers from a transient 503 | e2e retry_recovers_from_transient_503 | client got 200 after 2 upstream attempts, retries metric 1
- PASS | Route timeout returns 504 | e2e route_timeout_returns_504 | 504 in under 1 s with a 2 s upstream delay
- PASS | Unreachable upstream returns 502 | e2e unreachable_upstream_returns_502 | 502 for a closed endpoint port
- PASS | Requests over max_requests are rejected | e2e requests_over_max_requests_are_rejected | 2 succeeded, 4 got 503 with x-plexus-overflow, upstream max in flight 2, overflow metric 4
- PASS | TCP listener forwards bytes both ways | e2e tcp_listener_forwards_bytes | bytes echoed back through the proxy
- PASS | Unknown captured destination passes through | kind passthrough check | meshed client to non-mesh pod IP returned 3 of 3 with 200 outside
- PASS | Not ready before the first config | e2e not_ready_before_first_config | 503 without control plane, 200 after it started
- PASS | Metrics count requests by cluster and status | e2e metrics_count_requests_by_cluster_and_status | plexus_requests_total 2 for code 200 and 1 for code 503 on the cluster
- PASS | Certificate carries the authenticated identity only | e2e certificate_carries_authenticated_identity_only | CSR claimed kube-system admin, cert has only spiffe://cluster.local/ns/shop/sa/web and chains to the root
- PASS | Unknown token gets no certificate | e2e unknown_token_gets_no_certificate | gRPC UNAUTHENTICATED
- PASS | CA root survives a control plane restart | e2e ca_root_survives_restart | same trust bundle after restart, earlier cert verifies
- PASS | Proxies use mTLS with verified identities | e2e proxies_use_mtls_with_verified_identities | 200 through STRICT inbound, server proxy counted peer spiffe://cluster.local/ns/demo/sa/client
- PASS | Wrong peer identity is rejected | e2e wrong_peer_identity_is_rejected | 502 and zero requests reached the app
- PASS | STRICT inbound rejects plaintext | e2e strict_inbound_rejects_plaintext | plaintext got no answer, app untouched, rejected metric present
- PASS | PERMISSIVE inbound accepts plaintext | e2e permissive_inbound_accepts_plaintext | plaintext got 200 from the app
- PASS | Certificate rotates before expiry | e2e certificate_rotates_before_expiry | both serials changed within 6 s while every mTLS request returned 200
- PASS | Proxy receives initial config and becomes ready | e2e proxy_receives_initial_config_and_becomes_ready | ready, acked version equals sent version on /debug/proxies
- PASS | Route change is applied without restart | e2e route_change_is_applied_without_restart | same keep-alive connection switched from v1 to v2 within 5 s, version changed
- PASS | Unappliable config is NACKed and last good config kept | e2e unappliable_config_is_nacked | NACK with bind error on /debug/proxies, version unchanged, old route served v1, nacks metric 1
- PASS | Control plane outage keeps traffic flowing | e2e control_plane_outage_keeps_traffic_flowing | 20 requests succeeded during outage, new route applied after restart
- PASS | Unauthenticated proxy is refused | e2e unauthenticated_proxy_is_refused | no token and bad token UNAUTHENTICATED, other namespace PERMISSION_DENIED, no proxy registered
- PASS | Pod in an enabled namespace is injected | kind injected check | init containers plexus-init plexus-proxy, pods 2/2 Ready
- PASS | Pod that opts out is not injected | kind opted_out check | optout pod has no init containers, 1/1 Ready
- PASS | Kubelet probes work in STRICT mode | kind probes_work check and e2e app_probes_run_through_health_port | probes moved to port 15021, httpGet and tcpSocket pods Ready in STRICT
- PASS | TrafficRoute splits traffic in kind | kind split check | 161 v1 and 39 v2 of 200
- PASS | Mesh pod reaches mesh service over mTLS in kind | kind mesh_mtls check | 20 of 20 succeeded, echo proxy counted mtls true from spiffe://cluster.local/ns/demo/sa/client
- PASS | Non-mesh pod is rejected in STRICT mode | kind outsider_rejected check | 5 of 5 failed
- PASS | Generated CRDs match committed manifests | test crds generated_crds_match_committed_manifests | output equals deploy/crds.yaml
- PASS | iptables rules exclude the proxy and excluded ports | unit iptables rules_exclude_proxy_loopback_and_ports | exact rule text matches
