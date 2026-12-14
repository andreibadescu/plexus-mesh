# Tasks: plexus-mesh MVP

## 1. Foundation

- [ ] 1.1 Dev container with protoc, `scripts/dev`, workspace `Cargo.toml` with lints,
  publish-time-locked `Cargo.lock`, `quality` commands and `deny.toml`
- [ ] 1.2 `plexus-api`: `discovery.proto` and `certificates.proto`, compiled with tonic-prost-build

## 2. Identity

- [ ] 2.1 `plexus-identity`: SPIFFE ID type, CA (root create and load, CSR signing that overrides
  names), unit tests
- [ ] 2.2 rustls verifiers: server verifier with expected SPIFFE IDs, client verifier for the
  trust domain, rotating cert resolvers, unit tests

## 3. Proxy

- [ ] 3.1 Validated config model (`TryFrom` protobuf, YAML bootstrap) with reference checks
- [ ] 3.2 Router: virtual hosts, path and header matching, weighted clusters, unit tests
- [ ] 3.3 Cluster manager: endpoints, load balancers, outlier detection, circuit breakers, pools
  for HTTP/1.1 and HTTP/2, plain and mTLS connectors
- [ ] 3.4 HTTP handler: request id, hop-by-hop headers, retries with body buffering, per-try and
  route timeouts, error codes
- [ ] 3.5 Listeners: http, tcp, outbound capture (`SO_ORIGINAL_DST`, passthrough), inbound with
  ALPN detection, STRICT and PERMISSIVE
- [ ] 3.6 Atomic config apply with listener reconcile and drain; readiness
- [ ] 3.7 PXDS client with ACK/NACK and reconnect backoff; CA client with rotation
- [ ] 3.8 Admin and health servers, Prometheus metrics, `/config_dump`, `/certs`
- [ ] 3.9 `init-iptables` subcommand with pure rule generation and unit tests
- [ ] 3.10 `plexus-proxy` binary: `run` (bootstrap file or control plane) and `init-iptables`,
  graceful shutdown

## 4. Control plane

- [ ] 4.1 Mesh model and translation to per-proxy `ProxyConfig`, unit tests
- [ ] 4.2 File source with reload by polling, static token authenticator, local CA directory
- [ ] 4.3 PXDS server with debounce, version hashing, ACK/NACK tracking, `/debug/proxies`, metrics
- [ ] 4.4 CA gRPC service and TLS serving certificate for the control plane
- [ ] 4.5 Kubernetes source: reflectors, CRD types (`TrafficRoute`, `DestinationPolicy`),
  TokenReview authenticator, CA Secret storage
- [ ] 4.6 Injection webhook: patch generation (init, native sidecar, token, probe exclusions,
  opt-out), caBundle patching, unit tests
- [ ] 4.7 `plexus-control` binary: `serve` (file or kubernetes) and `crds`; generate
  `deploy/crds.yaml` and the test that compares it

## 5. Verification and delivery

- [ ] 5.1 `plexus-echo` test server and client
- [ ] 5.2 `plexus-e2e` integration suite covering the proxy-traffic, config-distribution and
  workload-identity scenarios
- [ ] 5.3 Container images (`deploy/Dockerfile`), Kubernetes manifests
  (`deploy/plexus-control.yaml`), local demo under `examples/local`
- [ ] 5.4 `test/kind/run.sh`: disposable Lima VM without host mounts, kind cluster, demo
  workloads, Kubernetes scenario checks, VM deletion
- [ ] 5.5 README with goal, architecture, local demo, kind test, CA backup and recovery, and
  verification commands
- [ ] 5.6 Record evidence for every scenario below

## Evidence
