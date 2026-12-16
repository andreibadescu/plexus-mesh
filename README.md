# plexus-mesh

A service mesh for Kubernetes, written in Rust. Its sidecar proxy,
`plexus-proxy`, carries each workload's traffic: it encrypts it with mutual TLS,
routes and balances HTTP and TCP, and enforces access policies. The same proxy
runs as an ingress gateway for clients outside the mesh. Its control plane,
`plexus-control`, watches the cluster, streams each proxy its configuration over
PXDS (its own gRPC protocol), issues SPIFFE certificates from a built-in CA and
injects the sidecar into labelled namespaces. It is the L4/L7 companion to the
[plexus](https://github.com/andreibadescu/plexus) CNI.

> **Status:** MVP. The proxy, control plane, CA and injector work locally and on
> kind. The current specs are in [`openspec/specs`](openspec/specs). The MVP
> plan and the evidence for each scenario are in
> [`openspec/changes/archive/2026-12-14-mesh-mvp`](openspec/changes/archive/2026-12-14-mesh-mvp/tasks.md).
> Releases and their changes are listed in [CHANGELOG.md](CHANGELOG.md).

## What it does

Label a namespace and its pods get a sidecar that gives them:

- **mTLS with SPIFFE identities** (`spiffe://cluster.local/ns/<ns>/sa/<sa>`).
  Short-lived certificates from the built-in CA rotate at half life, and each
  client checks the server's identity. The mode is STRICT or PERMISSIVE. TLS
  prefers the hybrid post-quantum key exchange X25519MLKEM768.
- **Access policies**: allow or deny callers by SPIFFE identity, namespace and port
  (`AccessPolicy`), and on HTTP ports by method, path, header and JWT subject.
  Bearer tokens are verified against trusted issuers (`JwtPolicy`). mTLS modes can
  be set per namespace or per workload (`MtlsPolicy`). Revoked access also closes
  open connections.
- **Ingress gateways** (`Gateway`): HTTP and HTTPS listeners for clients outside
  the mesh, routed by host and path with `TrafficRoute` rules to mesh services
  over mTLS, with tokens and request rules checked at the edge.
- **Egress** (`ExternalService`): hosts outside the mesh that workloads call by
  name, over HTTP or their own TLS. Sidecars send that traffic through an egress
  gateway, which checks the caller's identity and the host, or directly. With
  the `REGISTRY_ONLY` outbound policy, nothing else leaves the mesh.
- **HTTP/1.1 and HTTP/2 routing** by host, path and headers, with weighted traffic
  splitting between versions.
- **HTTP/2 between proxies**: a sidecar or gateway sends an application's
  HTTP/1.1 requests to a meshed pod over one multiplexed HTTP/2 connection per
  pod, inside mTLS, and the pod's proxy hands each request to the application
  over HTTP/1.1. Concurrent requests no longer open one connection each.
  Proxies built before this keep HTTP/1.1 with each other and with new ones.
  Proxies count the HTTP connections they open in
  `plexus_upstream_connections_total` by cluster and protocol. Each such
  connection carries up to 1000 requests at once; a connection quiet for 30
  seconds is pinged and closed if the peer does not answer within 20 seconds.
  Request and response trailers pass through HTTP/1.1 hops as through HTTP/2
  ones when the client sends `TE: trailers`.
- **Resilience**: retries, per-try and route timeouts, circuit breaking
  (`maxRequests`, `maxConnections`, `maxPendingRequests`) and outlier ejection.
- **Load balancing**: round robin, least request (power of two choices) or random.
- **TCP proxying** and transparent capture with iptables. Calls to a meshed pod's
  IP address, as headless Services and StatefulSets make, use mTLS at L4 to that
  pod. Unknown destinations pass through unchanged, unless the outbound policy
  is `REGISTRY_ONLY`.
- **Observability**: Prometheus metrics, config dump, certificate info and
  control plane views of connected proxies and NACKs. A rejected config version is
  retried every 5 seconds until it applies.
- **Delta config updates**: after its first complete config, a proxy receives
  only the listeners, route tables, clusters, service addresses, mesh endpoints
  and external hosts that changed, so a new endpoint resends one service's
  clusters instead of the whole mesh. A rejected config, or a reconnect from an
  older version, is followed by a complete config. The control plane tracks the
  last 16 responses a proxy has not answered; a rejection of an older one is
  counted and shown, and changes nothing else. Proxies and a control plane
  built before deltas keep exchanging complete configs. The control plane counts
  `plexus_control_delta_pushes_total` and the bytes of all pushes in
  `plexus_control_push_bytes_total`.
- **Proxy scoping** (`ProxyScope`): a sidecar can get only the services and
  external hosts its workload calls, so its config, and the updates it
  receives, no longer grow with the whole mesh.
- **Ambient mode** on nodes running the [plexus](https://github.com/andreibadescu/plexus)
  CNI: pods of a labelled namespace get no sidecar. One node proxy per node
  carries their TCP connections with mTLS under each pod's own identity, the
  pod's mTLS mode and access policies, and the client's address on both
  sides.

```text
 clients ── HTTP or HTTPS ──► plexus-proxy gateway ── mTLS ──► sidecars
 plexus-control ── PXDS (gRPC, TLS) ──► plexus-proxy sidecars ◄── mTLS ──► sidecars
   ├─ watches Services, EndpointSlices, Pods and the mesh.plexus.dev resources
   ├─ CA: signs CSRs for TokenReview-authenticated workloads
   └─ webhook: injects plexus-init (iptables) + plexus-proxy (native sidecar),
      or configures the plexus-proxy container of a gateway pod
```

| Component | Role |
| --- | --- |
| [`plexus-proxy`](crates/plexus-proxy) | Sidecar and gateway proxy, `init-iptables`, the ambient `node` proxy and `ambient-wait` |
| [`plexus-control`](crates/plexus-control) | Control plane: `local` (YAML file) or `kubernetes` mode, CA, injector |
| [`plexus-api`](crates/plexus-api) | Protobuf contract: `Discovery.Stream` and `Certificates.Sign` |
| [`plexus-identity`](crates/plexus-identity) | SPIFFE IDs, CA, rustls verifiers |
| [`plexus-echo`](crates/plexus-echo) | Test-only echo server and client |

Not yet supported: Envoy xDS compatibility, TLS origination for external
services, multi-cluster, WebSockets and tracing exporters. Each change under
[`openspec/changes/archive`](openspec/changes/archive) lists what it left out.

## Try it locally

Two app versions, each behind a proxy, called through a client proxy, with STRICT
mTLS and an 80/20 split ([mesh.yaml](examples/local/mesh.yaml)):

```sh
scripts/dev examples/local/demo.sh
```

```text
== 100 requests to echo.demo:8080 through the client proxy (80/20 split, mTLS)
83 200 v1
17 200 v2
== Plaintext straight to a server proxy is refused in STRICT mode
1 error
== Peer identities seen by the v1 server proxy
plexus_tcp_connections_total{listener="inbound",mtls="true",peer_identity="spiffe://cluster.local/ns/demo/sa/client"} 1
```

## Install on Kubernetes

Needs Kubernetes 1.29 or later (native sidecars), and 1.32 for ambient mode.
Each [release](https://github.com/andreibadescu/plexus-mesh/releases) has the
manifests with the images pinned by digest, for amd64 and arm64 nodes:

```sh
base=https://github.com/andreibadescu/plexus-mesh/releases/download/v0.1.0
kubectl apply -f "$base/crds.yaml"
kubectl apply -f "$base/plexus-control.yaml"
kubectl -n plexus-system set env deploy/plexus-control PLEXUS_MTLS_MODE=strict  # optional
kubectl label namespace demo plexus-injection=enabled
```

The images are `ghcr.io/andreibadescu/plexus-proxy`, `plexus-control` and
`plexus-echo` (the test server). Each is signed by the release workflow,
carries a CycloneDX SBOM per architecture and has build provenance; the
release notes list the digests and the commands to verify them:

```sh
cosign verify ghcr.io/andreibadescu/plexus-control:0.1.0 \
  --certificate-identity https://github.com/andreibadescu/plexus-mesh/.github/workflows/release.yml@refs/tags/v0.1.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify oci://ghcr.io/andreibadescu/plexus-control:0.1.0 --repo andreibadescu/plexus-mesh
```

From source, build and load the images (`deploy/Dockerfile`, targets `proxy`,
`control` and `echo`) and apply the files in `deploy/`, which name them
`plexus-proxy:dev` and `plexus-control:dev`.

Opt a pod out with the annotation `plexus.dev/inject: "false"`. Name service ports
`http`, `http2` or `grpc`, or set `appProtocol`. Other ports are treated as TCP.

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: DestinationPolicy
metadata: { name: echo, namespace: demo }
spec:
  host: echo
  loadBalancer: LEAST_REQUEST
  connectionPool: { maxRequests: 100, connectTimeout: 2s }
  outlierDetection: { consecutiveErrors: 5, baseEjectionTime: 30s, maxEjectionPercent: 50 }
  subsets:
    - { name: v1, labels: { version: v1 } }
    - { name: v2, labels: { version: v2 } }
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: TrafficRoute
metadata: { name: echo, namespace: demo }
spec:
  hosts: [echo]
  http:
    - matches: [{ headers: { x-canary: { exact: "1" } } }]
      route: [{ host: echo, subset: v2 }]
    - route:
        - { host: echo, subset: v1, weight: 80 }
        - { host: echo, subset: v2, weight: 20 }
      timeout: 2s
      retries: { attempts: 2, perTryTimeout: 500ms, retryOn: "5xx,connect-failure" }
```

### Policies

`AccessPolicy` decides which callers may connect to the selected workloads, and
`MtlsPolicy` sets their mTLS mode. A matching `DENY` wins. When any `ALLOW` policy
selects a workload, only matching connections are admitted. Policies in
`plexus-system` apply mesh-wide.

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: echo-callers, namespace: demo }
spec:
  selector: { matchLabels: { app: echo } }
  rules:
    - from: [{ principals: ["spiffe://cluster.local/ns/demo/sa/client"] }]
    - from: [{ namespaces: [monitoring] }]
      ports: [9090]
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: MtlsPolicy
metadata: { name: strict, namespace: demo }
spec:
  mode: STRICT          # add a selector to target workloads instead of the namespace
```

The mTLS mode comes from the most specific policy: workload, then namespace, then
`plexus-system`, then `PLEXUS_MTLS_MODE`. Plaintext connections have no identity,
so only rules without `principals` or `namespaces` can admit them.

Rules can also name `methods`, `paths`, `headers` and `hosts` (the Host
without its port, matched exactly, by `*.suffix` or `*`), and sources can name
`requestPrincipals` (`<issuer>/<subject>` of a verified JWT). Paths, header values
and principals match exactly, by prefix (`/api/*`) or by suffix (`*.css`), and
`*` matches any value. A header sent on several lines matches an `ALLOW` rule
only by its combined value (`a, b`), and a `DENY` rule by any line, any
comma-separated element or the combined value. A `JwtPolicy` lists the issuers
whose bearer tokens a workload accepts, with their public keys as an inline JSON
Web Key Set. Tokens must carry `exp` unless the issuer sets
`allowMissingExpiry: true`:

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: JwtPolicy
metadata: { name: users, namespace: demo }
spec:
  selector: { matchLabels: { app: echo } }
  issuers:
    - issuer: https://issuer.example.com
      audiences: [echo]
      jwks: '{"keys":[{"kty":"EC","crv":"P-256","x":"...","y":"..."}]}'
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: echo-requests, namespace: demo }
spec:
  selector: { matchLabels: { app: echo } }
  rules:
    - from: [{ namespaces: [demo] }]
      methods: [GET]
      paths: ["/public/*"]
    - from: [{ requestPrincipals: ["https://issuer.example.com/admin"] }]
```

When a workload has such a rule or a `JwtPolicy`, its proxy checks every request
on its HTTP ports (named `http`, `http2` or `grpc`, or with `appProtocol`) and
answers 403 to refused requests. A request with an invalid `Authorization: Bearer`
token gets 401. One without a token passes unless a rule asks for a request
principal. Elsewhere, rules with request fields fail closed: in an `ALLOW` policy
they match nothing, and in a `DENY` policy they refuse every source they name.

A token without `sub` has no request principal, so it matches no
`requestPrincipals` entry, not even `*`. An entry that starts with a trusted
issuer and `/` names the longest such issuer: with issuers `https://a` and
`https://a/b`, `https://a/b/admin` matches subject `admin` of `https://a/b` only.

### Ingress gateway

A gateway is a pod that runs `plexus-proxy` as its own container. In a namespace
labelled `plexus-injection=enabled`, the annotation `plexus.dev/inject: gateway`
makes the injector configure that container (image `auto` becomes the proxy
image) without adding capture or a sidecar.
[`deploy/plexus-ingress.yaml`](deploy/plexus-ingress.yaml) deploys one behind a
`LoadBalancer` Service (ports 80 and 443 to 8080 and 8443). A `Gateway` gives the
selected gateway pods their listeners, and a `TrafficRoute` that lists the
gateway routes requests for its `hosts`, which are then host names, to mesh
services:

```sh
kubectl apply -f deploy/plexus-ingress.yaml
# For HTTPS; the pod sees a Secret created later within about a minute.
kubectl -n plexus-ingress create secret tls ingress-cert --cert tls.crt --key tls.key
```

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: Gateway
metadata: { name: ingress, namespace: plexus-ingress }
spec:
  selector: { matchLabels: { app: plexus-ingress } }
  routeNamespaces: [shop]       # namespaces whose routes may bind; default: its own
  listeners:
    - { name: http, port: 8080, protocol: HTTP, hosts: [shop.example.com] }
    - name: https
      port: 8443
      protocol: HTTPS
      hosts: ["*.example.com"]
      tls: { credentialName: ingress-cert }   # /etc/plexus/certs/ingress-cert/tls.{crt,key}
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: TrafficRoute
metadata: { name: shop, namespace: shop }
spec:
  hosts: [shop.example.com]
  gateways: [plexus-ingress/ingress]   # a route with gateways no longer applies inside the mesh
  http:
    - matches: [{ path: { prefix: /api } }]
      route: [{ host: api }]
    - route: [{ host: web }]
```

Requests for other hosts get 404, and host names match exactly, so
`shop.example.com.` with a trailing dot gets 404 too. The gateway calls mesh
services over mTLS with its own identity
(`spiffe://cluster.local/ns/plexus-ingress/sa/plexus-ingress`), so their access
policies must admit it. It keeps the Host header (or sets it to the URI
authority of an absolute-form or HTTP/2 request), sets `x-forwarded-proto` and
appends the client address to `x-forwarded-for`. Only one listener per port is
used: the first Gateway in name order wins it, and the first route in namespace
and name order wins a host.

A gateway connection that has had no request in progress for 30 seconds is
closed, including one that is still sending its request headers; a request in
progress is never cut. Each listener holds at most 10000 connections and closes
further ones as soon as it accepts them, counting them in
`plexus_connections_overflow_total`. Set `PLEXUS_GATEWAY_IDLE_SECONDS` and
`PLEXUS_GATEWAY_MAX_CONNECTIONS` on the gateway container to change them. A
request on a route without `timeout` gets 504 if its response has not started
within 60 seconds; set `PLEXUS_GATEWAY_REQUEST_TIMEOUT_SECONDS` to change that,
or 0 to turn it off. A route's own `timeout` replaces it.

`AccessPolicy` and `JwtPolicy` objects that select the gateway pods check every
request at their listeners, as on a port checked per request but with no peer
identity: rules with `principals` or `namespaces` never match there. The path is
normalized first. With a `JwtPolicy` for the issuer selecting the gateway, this
lets anyone call `/public/*` and needs a valid token for everything else:

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: edge, namespace: plexus-ingress }
spec:
  selector: { matchLabels: { app: plexus-ingress } }
  rules:
    - paths: ["/public/*"]
    - from: [{ requestPrincipals: ["https://issuer.example.com/*"] }]
```

### Egress gateway

An `ExternalService` registers hosts outside the mesh by name. Each port says
how a sidecar learns the host of a captured connection: `HTTP` from the Host of
the first request, `TLS` from the server name of the application's own TLS. A
captured connection on such a port, to an address that is not a service or a
pod behind one, goes to the matching host and port: through the named egress
gateway, or without one, straight to `addresses` or the host's DNS addresses.
Each host and port belongs to the first ExternalService in namespace and name
order.

[`deploy/plexus-egress.yaml`](deploy/plexus-egress.yaml) runs an egress gateway
pod. A `Gateway` with an `EGRESS` listener gives it the ExternalServices that
name it, from the namespaces in `routeNamespaces`. Sidecars open an HTTP CONNECT
tunnel to a ready gateway pod over mTLS, and the gateway connects to the host
itself, so a workload cannot pick the address behind an allowed name. The
access policies that select the gateway see the caller's SPIFFE ID, the
destination port and the host. A tunnel carries bytes, so rules with `methods`,
`paths`, `headers` or `requestPrincipals` fail closed on it: in an `ALLOW`
policy they admit nothing, and in a `DENY` policy they refuse the callers and
hosts they name.

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: Gateway
metadata: { name: egress, namespace: plexus-egress }
spec:
  selector: { matchLabels: { app: plexus-egress } }
  routeNamespaces: [shop]
  listeners: [{ name: tunnels, port: 15443, protocol: EGRESS }]
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: ExternalService
metadata: { name: payments, namespace: shop }
spec:
  hosts: [api.payments.example]
  ports:
    - { name: https, port: 443, protocol: TLS }
  egressGateway: plexus-egress/egress   # omit to connect from the sidecar
  # addresses: [203.0.113.10]           # instead of DNS
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: payments-callers, namespace: plexus-egress }
spec:
  selector: { matchLabels: { app: plexus-egress } }
  rules:
    - from: [{ principals: ["spiffe://cluster.local/ns/shop/sa/checkout"] }]
      hosts: [api.payments.example]
```

If the named Gateway or its `EGRESS` listener is missing, or no gateway pod is
ready, connections for its hosts are closed, never sent directly. Open tunnels
are closed when a new policy no longer admits them, and when they move no bytes
in either direction for an hour: set `PLEXUS_GATEWAY_TUNNEL_IDLE_SECONDS` on
the gateway container to change that, or 0 to turn it off. The gateway counts
tunnels in `plexus_external_connections_total` by destination, caller and
result.

By default, captured connections to unknown destinations pass through. Set
`PLEXUS_OUTBOUND_POLICY=registry-only` on the control plane, or
`settings.outboundPolicy: REGISTRY_ONLY` in local mode, and sidecars close
connections to anything that is not a service, a pod behind a service or a
registered host and port, counting them in `plexus_outbound_blocked_total`.

### Proxy scopes

By default every sidecar gets every service and external host in the mesh. A
`ProxyScope` limits the selected sidecars to the `namespace/host` entries it
lists. The namespace is a name, `.` for the sidecar's own namespace or `*` for
any; the host is `*`, a service name or an ExternalService host, exactly or as
`*.suffix` (external hosts belong to the namespace of their ExternalService).

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: ProxyScope
metadata: { name: default, namespace: plexus-system }
spec:                       # no selector: every namespace without its own scope
  hosts: ["./*", "plexus-system/*"]
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: ProxyScope
metadata: { name: checkout, namespace: shop }
spec:
  selector: { matchLabels: { app: checkout } }
  hosts: ["./*", "payments/api", "shop/api.payments.example"]
```

One scope applies to a sidecar, the most specific one: a scope in its
namespace whose selector selects it, then one there without a selector, then
one without a selector in `plexus-system`, each the first in name order.
Scopes are not merged. Entries without a `/` are ignored. `/debug/proxies`
shows the scope of each proxy as `scope`. Gateways are not scoped.

A scoped sidecar still gets the clusters its routes send to, so a
`TrafficRoute` of a service in scope can send traffic to a service outside it,
and its own listeners keep working. It also gets the meshed pods of those
services, so connections to their pod addresses use mTLS. Any other service
outside the scope is an unknown destination: it passes through as plaintext,
which a STRICT server refuses, or, with the `REGISTRY_ONLY` outbound policy, it
is closed and counted in `plexus_outbound_blocked_total`. Adding or changing a
scope reaches running sidecars like any other config change.

### Ambient mode

On nodes running the plexus CNI, with Kubernetes 1.32 or later, a pod can do
without a sidecar. Deploy the node proxies, then label a namespace:

```sh
kubectl apply -f deploy/plexus-node.yaml
kubectl label namespace shop plexus-dataplane=ambient
```

New pods in that namespace get the label `plexus.dev/dataplane: ambient` and
an init container, `plexus-ambient-wait`, that holds their containers until
the node proxy of their node serves them, so they never run uncaptured. Pods
annotated `plexus.dev/inject: "false"`, on the host network or in a namespace
also labelled `plexus-injection=enabled` are left alone; existing pods change
when they are recreated. A pod is ambient only with both the label and the
wait container, which a pod cannot gain after it is created: labelling a
running pod, or creating a labelled pod in a namespace without
`plexus-dataplane=ambient`, leaves it an ordinary pod. Recreate it in an
ambient namespace instead. The wait container counts only as the webhook
writes it: an image of the control plane's proxy image repository (any tag
or digest, so running pods stay ambient when the control plane moves to a
new proxy image), the image's own command, exactly the argument
`ambient-wait` and no `restartPolicy: Always`. A pod with a
`plexus-ambient-wait` container that does anything else is an ordinary pod.

The node proxy (`plexus-proxy node`, the DaemonSet `plexus-system/plexus-node`)
installs the nftables table `ip plexus_mesh` on its node: TCP connections from
and to the node's ambient pods go to it with TPROXY, after kube-proxy's DNAT,
so it sees pod addresses. It carries them at L4 like a sidecar's TCP
listeners, with the pod's identity and config: mTLS to meshed destinations
(sidecars and other nodes' ambient pods), the pod's mTLS mode and access
policies for incoming connections, and no TLS between two ambient pods of one
node. Every connection keeps the client's address, so applications, network
policies and logs see the same addresses as without the mesh. Ambient pods are
meshed endpoints for everyone else. They get no L7: no HTTP routes, retries,
request rules or JWT checks; rules with request fields fail closed at the node
proxy, as on egress tunnels. TCP connections and UDP datagrams from pods or
the network to the node proxy's ports on the node's addresses are dropped;
traffic between other pods on the same port numbers passes.

The table stays in place when the node proxy stops, so ambient pods' new
connections fail instead of leaving in plaintext until it is back, and pods
created meanwhile wait in their init container. To take a namespace out of
ambient mode, remove its label and recreate its pods; the table then holds no
addresses. `/config_dump` on the node proxy's admin port lists its workloads.
When a pod leaves the node, the node proxy closes its connections, counted in
`plexus_node_retired_connections_total`.

### Ports

| Port | Where | Purpose |
| --- | --- | --- |
| 15001 | sidecar | Outbound capture |
| 15006 | sidecar | Inbound capture (mTLS termination) |
| 15000 | sidecar, localhost | Admin: `/ready`, `/config_dump`, `/certs`, `/stats/prometheus` |
| 15021 | sidecar | `/healthz/ready` and rewritten kubelet probes (`/app-health/...`) |
| 15010 | control plane | PXDS and CA (gRPC over TLS) |
| 15014 | control plane | `/ready`, `/metrics` |
| 15015 | control plane, localhost | `/debug/proxies` (use `kubectl port-forward`) |
| 15017 | control plane | Injection webhook (Service port 443) |
| 8080, 8443 | ingress gateway | `Gateway` listeners in `deploy/plexus-ingress.yaml` (any port from 1024) |
| 15443 | egress gateway | `EGRESS` listener in `deploy/plexus-egress.yaml` (mTLS from sidecars) |
| 15001, 15006 | node proxy, host network | Transparent listeners for connections from and to ambient pods |
| 15000 | node proxy, node's localhost | Admin: `/ready`, `/config_dump`, `/stats/prometheus` |
| 169.254.7.127:15008 | from ambient pods | What `plexus-ambient-wait` asks; only the node proxy answers it |

On a gateway pod, the admin and health ports are the same as on a sidecar, and
there are no capture ports.

### CA backup and recovery

The mesh root lives in the Secret `plexus-system/plexus-ca`. It is created on first
start, or you can create it beforehand with `root.pem` and `root-key.pem` to bring
your own root. Back it up:

```sh
kubectl -n plexus-system get secret plexus-ca -o yaml > plexus-ca.backup.yaml  # store securely
```

If the Secret is lost, the control plane creates a new root. Sidecars keep serving
with their current certificates, but they cannot reconnect or renew, because their
injected bootstrap root no longer matches. Restore the backup, or re-inject with
`kubectl rollout restart deployment -n <namespace>`.

### Security notes

- TLS uses aws-lc-rs. Proxies, the control plane and gateway HTTPS listeners
  prefer the hybrid post-quantum key exchange X25519MLKEM768 and fall back to
  X25519 or the NIST curves for peers that do not offer it, such as proxies
  built before it or older edge clients. Proxies count the TLS handshakes they
  accept (inbound mesh mTLS, egress and HTTPS gateway listeners) in
  `plexus_tls_handshakes_total` by listener and group, so classical-only peers
  show there. Certificates are still signed with ECDSA P-256.
- Kubelet `httpGet` and `tcpSocket` probes are rewritten to go through the proxy,
  so STRICT mode stays on for the application port. gRPC and HTTPS probe ports are
  excluded from capture.
- In PERMISSIVE mode, server-first protocols wait 5 seconds for the protocol
  sniffer before being treated as plaintext.
- On ports checked per request, paths are normalized before matching (`.` and
  `..` segments removed, repeated slashes merged, encoded unreserved characters
  decoded) and the application receives the normalized path. Requests that an
  application could read differently get 400: paths with an encoded `/` or `\`,
  with `;` or `%3B` (path parameters), targets that are not paths (CONNECT,
  `OPTIONS *`) and more than one Host header. The Host header is set to the URI
  authority of absolute-form and HTTP/2 requests before the checks. Tokens are
  forwarded to the application unchanged.
  Key sets are inline; fetching them from a URL is not supported yet.
- HTTP/2 between proxies is negotiated in the mTLS handshake with the ALPN
  protocol `plexus-mesh-h2`, offered next to `plexus-mesh` only for HTTP/1.1
  requests. The server proxy applies the same checks as for HTTP/1.1: the
  request checks on ports checked per request, and on other ports the
  connection's access check, repeated against the current policies for each
  request. A policy change that refuses the peer closes the connection.
  Requests that HTTP/2 cannot carry the same way (CONNECT, targets that are
  not paths, a Host that is not a valid authority) use HTTP/1.1. An
  absolute-form request keeps its target's authority, whatever its Host
  says. Header lists up to 408 KiB pass, as over HTTP/1.1.
- Gateway TLS keys stay in the gateway pod: the proxy reads them from the mounted
  Secret, and neither the control plane nor PXDS sees them. The control plane
  needs no access to Secrets. The proxy re-reads the files at most every 5
  seconds and keeps the previous certificate if a new one does not load. A
  config whose credential is missing is rejected and retried until it appears.
  Credential names are directory names, so reads stay under `/etc/plexus/certs`.
- Gateways check every request as above, with or without policies. They append
  the client address to `x-forwarded-for`; entries before it come from the
  client.
- A request whose body arrives slowly, or an HTTP/2 stream that never ends, is
  a request in progress, so the gateway idle timeout does not close its
  connection; only its route `timeout` or the gateway request timeout bounds it,
  and only until the response starts. A response body that the client reads
  slowly is not bounded.
- An egress gateway connects wherever the ExternalServices it admits point,
  including addresses inside the cluster, and so does a sidecar for an
  ExternalService without a gateway. That includes a registered name whose DNS
  records point, or later change to point, inside the cluster (DNS rebinding):
  register only names whose DNS you trust, and admit only namespaces trusted
  with that. Firewall rules should let only the egress gateway pods reach
  external hosts.
- An egress listener answers 404 to a tunnel for a host it does not list and
  403 to one its policies refuse, so a mesh identity that reaches it can tell
  registered hosts from refused ones. Host names are not secret.
- For TLS, the host is the server name the application sends. The Host header
  inside the encrypted stream is not checked, so a CDN that serves several
  names on one address can be reached for any of them (domain fronting).
- On a port that an ExternalService uses, sidecars wait up to 5 seconds for the
  first bytes of a captured connection to an unknown address, so server-first
  protocols on that port start late.
- Service ports named `https` (or with `appProtocol: https`) are TCP: their
  traffic is TLS that the proxy cannot read.
- Capture is IPv4 only.
- A `ProxyScope` limits what a sidecar's config holds, not who may call a
  service: with `ALLOW_ANY`, a workload's traffic to a service outside its
  scope still leaves as pass-through. Use `AccessPolicy` to refuse callers.
- A node proxy authenticates as the service account `plexus-node` of the root
  namespace with a token bound to its pod. The control plane takes its node
  from TokenReview (`authentication.kubernetes.io/node-name`, Kubernetes
  1.32), and lets it obtain the certificates and configs of that node's
  ambient pods only, with each pod's own identity: the trust a node already
  has over its pods. It gets nothing for itself. It runs on the host network
  as root with `NET_ADMIN` only, no privilege escalation and a read-only root
  file system. It cannot run as another uid: the container runtime clears the
  added capabilities of a non-root process at exec, because Kubernetes sets
  no ambient capabilities. Trivy's KSV-0009 (host network) is accepted in
  [.trivyignore.yaml](.trivyignore.yaml) for `deploy/plexus-node.yaml`
  only, so Trivy still flags the host network in any other file, and a test
  fails in every `./check` if another manifest uses it. It checks access
  policies per connection; rules with request fields fail closed there.
- Between two ambient pods of one node, the node proxy knows the client by its
  address. Its capture first drops packets that carry an ambient pod's
  address but do not come from that pod's interface, from another pod or from
  the network, before any other rule, including those for the node proxy's
  own ports; plexus with network policy on drops them earlier. So no pod can
  connect as another, or reach the node proxy as another.
- The node and host-network pods reach ambient pods, and ambient pods reach
  the node, without the node proxy: their packets never pass the node's
  prerouting. Kubelet probes work that way. The node is trusted with its pods
  anyway; keep untrusted workloads off the host network.
- Ambient capture covers IPv4 TCP only. UDP from and to ambient pods, such as
  DNS or QUIC, is not captured: it travels as without the mesh, with no mTLS
  or access policies; use network policy for it. plexus has no IPv6 yet; a
  pod with an IPv6 address is not ambient, so its wait container never
  completes and it does not start, instead of sending IPv6 outside the mesh.
- Config versions are the first 128 bits of the SHA-256 digest of the encoded
  config, so two configs never share a version in practice.
- The control plane may update only the `plexus-sidecar-injector` webhook
  configuration, to set its caBundle. Trivy's KSV-0114 ignores `resourceNames`, so
  the finding is accepted in [.trivyignore.yaml](.trivyignore.yaml) for
  `deploy/plexus-control.yaml` only, with an expiry date. Every Trivy scan of
  `./check` reads that file with `--ignorefile`; each entry names the paths
  it covers, and no exception applies to the whole repository.

## Develop

Nothing is installed on the Mac beyond Git and Colima with the Docker CLI.
Everything else runs in the pinned dev container (`tools/dev`) inside the
`plexus-mesh` Colima profile. The container has no network unless `--net` is given.

```sh
colima start --profile plexus-mesh --cpu 4 --memory 4 --vm-type vz \
  --mount "$HOME/p/stack/plexus-mesh:w" --mount "$HOME/p/project-starter" --activate=false
export DOCKER_CONTEXT=colima-plexus-mesh
scripts/dev --net cargo fetch --locked        # downloads only
scripts/dev --net cargo deny fetch db         # advisory database for ./check security
```

| When | Command |
| --- | --- |
| Formatting and lint during development | `scripts/dev ./check style` |
| Ordinary change (lint, build, unit and integration tests, OpenSpec) | `scripts/dev ./check` |
| Dependencies (adds `cargo deny`, Trivy source scan) | `scripts/dev ./check security` |
| Focused tests | `scripts/dev cargo test -p plexus-e2e -- route_` |
| Kubernetes end to end (disposable Lima VM, about 15 minutes) | `test/kind/run.sh` |
| Regenerate CRDs | `scripts/dev sh -c 'cargo run -q -p plexus-control -- crds > deploy/crds.yaml'` |

Dependencies resolve with a publish-time cut-off of at least 7 days. To update
them all, run:

```sh
scripts/dev --net sh -c 'RUSTC_BOOTSTRAP=1 cargo -Zunstable-options generate-lockfile --publish-time "$(date -u -d "-7 days" +%Y-%m-%dT%H:%M:%SZ)"'
```

To add a dependency without updating the others, note the versions that
command picks for the new crates, restore `Cargo.lock`, add the dependency and
pin them with `cargo update -p NAME --precise VERSION`.

`test/kind/run.sh` builds the images in the Colima profile, then creates a Lima
VM with `--mount-none` and copies in only the image archive and test files. It
runs kind v0.33.0 with Kubernetes v1.36.4 (both pinned by checksum) and deletes the
VM and the archive at the end. The cluster has two nodes and the plexus CNI,
built from a pinned commit of `../plexus` (or `PLEXUS_CNI_REPO`) with
[`test/kind/plexus.Dockerfile`](test/kind/plexus.Dockerfile); that repository
is only read with `git archive`.

Planned work follows [AGENTS.md](AGENTS.md): one OpenSpec change, an
independent review, then `./flow NAME ready SHA`.

### CI and releases

[`verify`](.github/workflows/verify.yml) runs on every push to `main` and every
pull request: `./check` and `./check security` in the dev container, and the
kind test on the runner, which is a disposable VM itself
(`PLEXUS_KIND_HOST=local`, refused anywhere but a Linux CI runner), with plexus
checked out at the commit `test/kind/run.sh` pins.

A signed tag `vX.Y.Z` on a verified commit runs
[`release`](.github/workflows/release.yml). The tag must match the workspace
version in `Cargo.toml` and a `## [X.Y.Z]` section of `CHANGELOG.md`. On an
amd64 and an arm64 runner, [`scripts/release`](scripts/release) builds the three
images and passes each through `./check image` (every check, then the image
scans and its SBOM) before pushing it. The publish job joins them into one index
per image tagged `X.Y.Z`, `X.Y` and `latest`, signs each index with cosign
(keyless, the workflow's identity), attests each architecture's SBOM and each
index's build provenance, and creates the GitHub release with the manifests
pinned to the index digests, the SBOMs and `SHA256SUMS` with its cosign bundle.
Every action is pinned by commit SHA, and each job gets only the permissions it
uses; `./check` lints the workflows and tests both rules.

To check the release steps locally: `scripts/release version vX.Y.Z`,
`scripts/release images X.Y.Z .artifacts/release-test` (build and image gate for
the Colima profile's architecture, no push), and
`RELEASE_DRY_RUN=1 scripts/release publish ...`, which prints the commands it
would run.

## Roadmap

| Milestone | What it adds |
| --- | --- |
| MVP (done) | Proxy, control plane, CA, injection, kind end-to-end test |
| Hardening (done) | Pod-IP mTLS, NACK retry, repeatable capture, localhost proxy list |
| Policy (done) | `AccessPolicy` and `MtlsPolicy` with per-namespace and per-workload scope |
| L7 policy (done) | Path, method and header conditions, JWT authentication |
| Ingress gateway (done) | `Gateway` listeners for HTTP and HTTPS, edge token and request checks, token hardening, connection limits |
| Egress gateway (done) | `ExternalService`, `EGRESS` gateway listeners, host conditions, registry-only outbound policy, gateway request timeout |
| Efficiency (done) | Delta config updates, sidecar scoping, HTTP/2 between proxies, aws-lc-rs with post-quantum key exchange |
| Ambient (done) | Node-level L4 proxy for pods without a sidecar on plexus CNI nodes: the node proxy and its control plane side ([ambient-node-proxy](openspec/changes/archive/2026-12-15-ambient-node-proxy/proposal.md)), capture, the DaemonSet, ambient pods in Kubernetes and the kind check on plexus ([ambient-capture](openspec/changes/archive/2026-12-15-ambient-capture/proposal.md)) |
| Ambient hardening (done) | Spoofed sources dropped before every other capture rule, the node proxy's ports closed to pods and the network, ambient only with the wait container and IPv4 addresses, host network for the node proxy only ([harden-ambient](openspec/changes/archive/2026-12-15-harden-ambient/proposal.md)) |
| Ambient wait and scanner scope (done) | Ambient only with the wait container the webhook adds (proxy image repository, its own command, exactly `ambient-wait`, not restartable), UDP to the node proxy's ports dropped too, each Trivy exception scoped to its own manifest ([ambient-wait-and-scanner-scope](openspec/changes/archive/2026-12-15-ambient-wait-and-scanner-scope/proposal.md)) |
| v0.1 release (done) | CI on every push and pull request with the kind test, signed multi-architecture images with SBOMs and provenance on GHCR, release manifests pinned by digest ([release-pipeline](openspec/changes/archive/2026-12-16-release-pipeline/proposal.md)) |

### Next

Candidates for the next changes, smallest first:

- **L7 for ambient pods**: a waypoint proxy, a `plexus-proxy` deployment per
  namespace or service, that node proxies send a destination's traffic to
  over mTLS, giving ambient pods HTTP routes, retries, request rules and JWT
  checks.
- **Multi-cluster**: one root of trust across clusters, endpoints of remote
  clusters' services in PXDS and an east-west gateway that carries mTLS
  between them.

## License

Apache-2.0
