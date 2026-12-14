# Design: plexus-mesh MVP

## Context

Istio splits the mesh into a control plane (istiod: discovery, CA, injector) and
a data plane (Envoy sidecars configured over xDS). plexus-mesh keeps that split
and the Kubernetes integration points, but replaces Envoy and xDS with code we
own and can test end to end.

```text
                 +--------------------------------------------+
                 | plexus-control                             |
  Kubernetes --> |  model <- Services, EndpointSlices, Pods,  |
  API or YAML    |           TrafficRoute, DestinationPolicy  |
                 |  translate -> per-proxy ProxyConfig        |
                 |  PXDS gRPC :15010   CA gRPC :15010          |
                 |  injector webhook :15017  debug :15014     |
                 +-----------^-----------------^--------------+
                   config    |  ACK/NACK       | CSR + token -> SPIFFE cert
                 +-----------+-----------------+--------------+
  app <-> lo --> | plexus-proxy (uid 1337)                    |
                 |  :15001 outbound capture  :15006 inbound   |
                 |  :15000 admin (localhost) :15021 health    |
                 +--------------------------------------------+
                         ^  mTLS (SPIFFE, ALPN plexus-mesh)  v
                     other sidecars
```

## Workspace

| Crate | Role |
| --- | --- |
| `plexus-api` | Protobuf contract compiled with `tonic-prost-build` (needs `protoc` at build time). |
| `plexus-identity` | SPIFFE IDs, CA (sign CSR, root persistence), rustls verifiers that check SPIFFE URI SANs. |
| `plexus-proxy` | Library and binary: listeners, router, cluster manager, pools, mTLS, admin, iptables init. |
| `plexus-control` | Library and binary: model, file and Kubernetes sources, translation, PXDS and CA servers, injector. |
| `plexus-echo` | Test-only HTTP echo server and client used by the demo and the kind test. |
| `plexus-e2e` | Integration tests that run control plane, proxies and echo servers in-process on loopback. |

Main dependencies: tokio, hyper 1 with hyper-util, rustls with the ring provider
and tokio-rustls, rustls-webpki, rcgen, x509-parser, tonic and prost, kube and
k8s-openapi, prometheus-client, serde and serde_yaml, clap and tracing. Versions
are locked in `Cargo.lock`, resolved with cargo's `--publish-time` cut-off, at
least 7 days before resolution. serde_json is 1.0.157 for RUSTSEC-2026-0649 and
RUSTSEC-2026-0650, which `cargo deny` checks in `./check security`.

## Decisions

### Own protocol (PXDS) with full snapshots

One bidirectional gRPC stream per proxy: `Discovery.Stream`. The proxy sends
`DiscoveryRequest{node}` first. The control plane answers with a
`DiscoveryResponse{version, nonce, config}` that holds the whole `ProxyConfig`
for that proxy (listeners, route tables, clusters, outbound services, inbound
policy). The proxy replies with the same nonce and either the applied version
(ACK) or an `error_detail` (NACK). A NACKed proxy keeps its last good config. The
control plane records the NACK, exposes it on `/debug/proxies` and counts it in a
metric. It does not resend that version.

- Why snapshots instead of per-type or delta xDS: at MVP scale a snapshot is a few
  KiB, removes ordering problems between resource types (a route can never refer to
  a cluster the proxy has not received) and makes ACK/NACK atomic.
- Repeated fields are sorted before encoding, so the same model always gives the
  same bytes. The version is a hash of those bytes, and an unchanged config is not
  re-sent.
- Model changes are debounced (100 ms) and published on a `tokio::sync::watch`.
  Each stream rebuilds its own proxy's config.

### Proxy config is validated twice

The control plane drops invalid custom-resource rules with a warning, such as
unknown hosts or weights that sum to zero. The proxy converts protobuf into its
own validated model (`TryFrom`), and every reference must resolve: routes to
clusters and listeners to route tables. Applying a config is all-or-nothing. New
listeners are bound first. If one fails to bind or validation fails, the newly
bound sockets are dropped, the old snapshot stays and the proxy sends a NACK.
Unchanged listeners keep their sockets, removed listeners stop accepting, and their
open connections drain.

### Listeners

| Kind | Use | Behaviour |
| --- | --- | --- |
| `outbound_capture` | Kubernetes, :15001 | Read `SO_ORIGINAL_DST`, look up `(vip, port)` in outbound services. HTTP uses the port's route table `outbound\|<port>`, TCP uses a cluster, and unknown destinations pass through as plain TCP. |
| `inbound` | Kubernetes :15006 or local explicit port | Terminate mTLS (STRICT or PERMISSIVE), then forward TCP to `127.0.0.1:<original or configured port>`. |
| `http` | local mode | Serve HTTP using a named route table (the Host header selects the virtual host). |
| `tcp` | local mode | Forward to a cluster. |

Inbound detection: the listener reads the TLS ClientHello through a rewindable
reader. ALPN `plexus-mesh` means mesh mTLS. Anything else, including plaintext and
application TLS, is replayed byte-for-byte to the application when the mode is
PERMISSIVE, and the connection is closed when it is STRICT.

### HTTP data path

- Downstream: `hyper_util::server::conn::auto` serves HTTP/1.1 and h2c (prior knowledge).
- Routing: virtual hosts by `Host`/`:authority` (exact, then `*.suffix`, then `*`),
  then the first matching route by path (exact or prefix) and header matchers. No
  match gives 404. A request id is added when missing and hop-by-hop headers are removed.
- Weighted clusters: a random pick weighted by integer weights.
- Upstream pool per endpoint: idle HTTP/1.1 senders are reused, and one shared
  HTTP/2 sender per endpoint. A connect timeout applies per cluster.
- Load balancing: round robin, least request (power of two choices on in-flight
  requests) or random, over endpoints that are not ejected. If every endpoint is
  ejected, all of them are used (panic mode, as in Envoy).
- Outlier detection: consecutive 5xx or connect failures eject an endpoint for
  `base_ejection * times_ejected`. `max_ejection_percent` caps how many are ejected.
- Retries: `attempts`, `per_try_timeout`, and `retry_on` in `5xx`,
  `gateway-error`, `connect-failure` and `reset`. A retry prefers a different
  endpoint. A request body is buffered for replay only up to 64 KiB. Larger or
  streaming bodies get a single attempt.
- Timeouts: a route timeout covers all attempts and gives 504 when it fires.
- Circuit breaking per cluster: `max_requests` (in-flight), `max_connections`
  and `max_pending_requests` (requests waiting for a connection). Overflow fails
  fast with 503 and `x-plexus-overflow`.
- Errors the proxy generates: 404 for no route, 503 for no healthy upstream or
  overflow, 502 for upstream connect or TLS failure, 504 for a timeout.

### Identity and mTLS

- SPIFFE ID: `spiffe://<trust-domain>/ns/<namespace>/sa/<service-account>`.
- The proxy generates an ECDSA P-256 key, sends a CSR and a bearer token to the CA
  (`Certificates.Sign`), and receives a leaf certificate and the trust bundle.
- The CA ignores every name in the CSR. The URI SAN comes only from the
  authenticated token: a Kubernetes TokenReview with audience `plexus-mesh` in a
  cluster, or a static token file in local mode. The default TTL is 24 h.
- Rotation: renew at half the lifetime, or immediately after a failure with
  backoff. Server and client certificate resolvers read the current certificate
  from an `ArcSwap`, so new handshakes use the new certificate without a restart.
- Secure naming: every mTLS endpoint in a cluster carries the SPIFFE IDs allowed
  to serve it, derived from the endpoint pod's service account. The client
  verifier checks the chain against the trust bundle with webpki and requires one
  of those URI SANs. Inbound requires a client certificate that chains to the
  bundle and has a SPIFFE ID in the trust domain.
- Auto mTLS: an endpoint whose pod has no sidecar is sent as plaintext, so meshed
  clients can still call non-mesh services.
- The mode is mesh-wide: PERMISSIVE (the default) or STRICT.
- Control plane transport: PXDS and the CA run on one TLS gRPC port. The control
  plane serves a certificate from its own CA for
  `plexus-control.<ns>.svc`. The proxy trusts the root it gets at bootstrap: an
  environment variable injected by the webhook, or a file in local mode.

### CA state and recovery

- Kubernetes: the root key and certificate live in the Secret
  `plexus-system/plexus-ca`. On start the control plane loads it, or creates it if
  missing. A conflict on create means another replica won, so it re-reads.
  Operators can provide their own root by creating the Secret beforehand.
- Local mode: `--ca-dir` holds `root.pem` and `root-key.pem` (0600) and is created
  if empty.
- Losing the root: the control plane generates a new one. Existing sidecars keep
  serving with their current certificates until those expire, but their bootstrap
  root no longer matches, so they cannot reconnect or renew. Recovery is
  `kubectl rollout restart` of meshed workloads, which re-injects the new root.
  Back up the Secret to avoid this. The README documents it.

### Kubernetes integration

- Sources: kube-rs reflectors for Services, EndpointSlices, Pods, `TrafficRoute`
  and `DestinationPolicy` (group `mesh.plexus.dev`, version `v1alpha1`). Any
  change triggers a debounced model rebuild.
- CRD manifests are generated from the Rust types (`plexus-control crds`). A test
  fails if `deploy/crds.yaml` differs from the generated output.
- Translation: one route table per HTTP port (`outbound|<port>`). Each service on
  that port gets a virtual host with domains `name`, `name.ns`, `name.ns.svc`,
  `name.ns.svc.<cluster-domain>` and the VIP, each with and without `:port`.
  Clusters are named `outbound|<port>|<subset>|<fqdn>`. Subsets come from
  `DestinationPolicy.subsets`, selected by pod labels. A `TrafficRoute` with no
  matching rules falls back to the default cluster.
- Injection: a `MutatingWebhookConfiguration` with `failurePolicy: Fail` and a
  namespace selector `plexus-injection=enabled`. The control plane's namespace
  is excluded and the pod annotation `plexus.dev/inject: "false"` opts out. The
  patch adds:
  - init container `plexus-init` (`plexus-proxy init-iptables`, root with only
    `NET_ADMIN` and `NET_RAW`), which installs the nat rules;
  - native sidecar `plexus-proxy` (an init container with `restartPolicy: Always`,
    uid 1337, all capabilities dropped and a read-only root filesystem), with a
    startup probe on `:15021/healthz/ready`. Kubernetes starts application
    containers only after the proxy has a certificate and config (needs 1.29 or later);
  - a projected service account token with audience `plexus-mesh`, the root CA
    PEM and pod metadata through the downward API.
- Probes: kubelet probes come from the node in plaintext, so STRICT mode would
  refuse them. The injector rewrites `httpGet` and `tcpSocket` probes to
  `:15021/app-health/<container>/<kind>`. The original targets go to the proxy in
  `PLEXUS_APP_PROBES`, and the proxy runs them against `127.0.0.1`, where its own
  traffic is not captured. Excluding probe ports from capture was rejected because
  probes usually share the service port, which would then bypass mTLS. gRPC and
  HTTPS probes cannot be rewritten, so their ports are excluded. Users can exclude
  more ports with the `plexus.dev/exclude-inbound-ports` annotation.
- The webhook serving certificate is issued by the mesh CA. On start the control
  plane patches the webhook configuration's `caBundle`. RBAC limits this to `get`
  and `update` on the `plexus-sidecar-injector` configuration. Trivy's KSV-0114
  ignores `resourceNames`, so the owner accepted the finding in `.trivyignore`,
  with an expiry. Installing the CA at install time instead was rejected, because
  the CA key would then pass through the operator's machine.

### iptables rules (pod network namespace, nat table)

- `PREROUTING` for TCP goes to `PLEXUS_INBOUND`. Excluded ports and 15000-15021
  return. Everything else is redirected to `:15006`.
- `OUTPUT` for TCP goes to `PLEXUS_OUTPUT`. Owner uid 1337 returns, which stops
  loops. Destination `127.0.0.1/32` returns. Everything else is redirected to `:15001`.
- The rules are generated as `iptables-restore --noflush` input by a pure,
  unit-tested function.

### Observability

- Admin `127.0.0.1:15000`: `/ready`, `/config_dump` (JSON), `/certs` (serial and
  expiry) and `/stats/prometheus`. Health `0.0.0.0:15021` serves only
  `/healthz/ready` and the rewritten `/app-health/...` probes.
- Metrics: `plexus_requests_total{listener,cluster,code}`,
  `plexus_request_duration_seconds`, `plexus_upstream_retries_total`,
  `plexus_upstream_overflow_total`, `plexus_outlier_ejections_total`,
  `plexus_tcp_connections_total`, `plexus_config_version_info`,
  `plexus_config_nacks_total` and `plexus_cert_expiry_timestamp_seconds`.
- Control plane `:15014`: `/ready`, `/debug/proxies` (connected proxies with
  acknowledged versions and last NACK) and `/metrics`.

### Testing

- Unit tests next to each module (matching, load balancing, outlier ejection,
  iptables rules, translation, CA signing, verifiers, injection patch).
- `plexus-e2e` runs the real control plane library (file source, local CA,
  static tokens) on its own runtime, so that stopping it closes connections like a
  process exit. It also runs real proxies and echo servers on 127.0.0.1 ephemeral ports. It
  covers routing, splits, retries, timeouts, circuit breaking, mTLS, NACK,
  control plane restart and rotation. It needs no network beyond loopback, so it
  runs inside the network-less dev container through `./check`.
- `test/kind/run.sh` creates a disposable Lima VM with no host mounts, copies
  in the image archive and manifests, runs kind there, checks the Kubernetes
  scenarios and deletes the VM. This is kept outside `./check` because it needs a
  privileged VM.

## Risks

- **Startup ordering**: native sidecars need Kubernetes 1.29 or later. Older
  clusters are not supported.
- **Probe rewriting**: gRPC and HTTPS probe ports are excluded from capture, so
  those ports bypass mTLS. Prefer `httpGet` probes on meshed workloads.
- **Crypto provider**: rustls deprecates the ring provider for lacking post-quantum
  key exchange. ring keeps static musl builds free of the aws-lc C toolchain.
  Moving to aws-lc-rs is a follow-up.
- **Single control plane replica**: proxies keep their last config during an
  outage but cannot renew certificates. A 24 h TTL gives a wide window.
- **iptables backend**: the init image uses the Debian `iptables` (nft backend).
  Nodes need nf_tables, the default on current kernels.

## Follow-ups from the advisory review

These were found non-blocking and left for later changes:

- Captured traffic to pod IPs (headless Services, StatefulSet DNS) passes through
  as plaintext, because outbound services are keyed by VIP. In STRICT mode such
  calls to meshed pods fail.
- A NACKed version is not resent on the same stream, even after its cause clears.
  It is sent again after the next model change or a reconnect.
- `init-iptables` appends its jump rules, so re-running it in the same network
  namespace duplicates them. That is harmless, but untidy.
- Control plane `:15014` (`/debug/proxies`, `/metrics`) and the proxy health
  port's `/app-health/...` are unauthenticated inside the cluster.
- Rewritten `httpGet` probes keep the port and path but drop custom host and headers.
