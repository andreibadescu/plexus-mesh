# Proposal: Ambient node proxy

## Why

Every meshed pod runs its own sidecar today. A sidecar costs each pod memory,
CPU and a restart to inject or upgrade, and an application that only needs
mTLS and connection-level policies pays for a full HTTP proxy. The ambient
milestone adds a second data plane: one proxy per node carries the TCP
traffic of the pods on that node that opt in, with mTLS under each pod's own
identity and the same access policies at L4, without a sidecar.

The milestone is split in two changes. This one builds the node proxy and the
control plane side and verifies them locally. The next one, `ambient-capture`,
captures the pods' traffic on a Kubernetes node running the plexus CNI and
deploys the node proxy as a DaemonSet, checked in kind.

Three findings of the http2-between-proxies review are folded in, because
they touch the same proxy paths:

- Request trailers are dropped before an HTTP/1.1 application or upstream,
  and `TE: trailers` is only passed on to HTTP/2 hops.
- An absolute-form request without a Host header goes over HTTP/2 between
  proxies with the authority `upstream` instead of its own.
- The inbound HTTP/2 server between proxies sets no stream limit of its own
  and never notices a peer that stopped answering.

## Who benefits

- Operators who want mTLS and connection policies for many pods without a
  sidecar in each of them.
- Applications that use HTTP trailers (gRPC-Web, chunked uploads with
  checksums) behind HTTP/1.1 hops.
- Operators of busy meshes: proxies bound the streams on each connection
  between them and close connections to peers that disappeared.

## What changes

- `plexus-proxy` gets a node proxy (a library entry point in this change; the
  `node` command and capture follow in `ambient-capture`). It learns the
  ambient workloads of its node from the control plane, holds one certificate
  and one config stream per workload, and carries connections at L4:
  - From a workload: services, meshed pods, external hosts and unknown
    destinations as a sidecar's outbound capture handles them, with mesh mTLS
    under the workload's identity and every connection opened from the
    workload's own address. HTTP services are carried as TCP to their
    endpoints.
  - To a workload: mesh mTLS is terminated with the workload's identity, or
    plaintext is refused in STRICT mode; the workload's access policies are
    checked per connection and re-checked on every config change, and the
    connection is delivered from the client's address.
  - Between two workloads of the same node: no TLS, the node proxy applies the
    destination's policies to the source workload's identity.
- The control plane marks pods as ambient and records their node. A node
  proxy authenticates as the service account `plexus-node` of the root
  namespace with a token bound to its node; it may request the list of its
  node's ambient workloads, and certificates and configs for those workloads
  only. Ambient workloads get an L4 config: no listeners or route tables,
  services as TCP, no request checks.
- Trailers, absolute-form authorities and the inbound HTTP/2 limits above.

## Observable outcome

- A workload behind one node proxy reaches a workload behind another, and a
  sidecar, over mTLS with its own identity; the server sees the client's
  address.
- A sidecar reaches an ambient workload over mTLS, and the workload's access
  policies and mTLS mode apply at its node proxy.
- A node proxy refuses connections from addresses that are not its node's
  ambient workloads, and the control plane refuses certificates and configs
  for pods on other nodes.
- Request trailers reach an HTTP/1.1 application through two proxies, and
  absolute-form requests keep their authority.

## Out of scope

- Capturing pod traffic on a node (nftables, policy routing), the `node`
  command, the DaemonSet, Kubernetes pod discovery and the kind check: the
  `ambient-capture` change.
- L7 for ambient workloads: HTTP routing, retries, splits, request rules and
  JWT verification need a sidecar. Rules with request fields fail closed at a
  node proxy, as they do on egress tunnels.
- HTTP/2 between a sidecar and a node proxy (the node proxy accepts only
  `plexus-mesh`, so sidecars fall back to HTTP/1.1 relayed at L4), UDP, and
  one shared stream per node instead of one per workload.
