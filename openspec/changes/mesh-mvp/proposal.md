# Proposal: plexus-mesh MVP

## Why

Platform engineers running Kubernetes want what Istio gives them, mutual TLS
between workloads, traffic splitting, retries, timeouts and circuit breaking,
without having to understand Envoy's configuration surface or run a C++ data plane
they cannot read. plexus-mesh is a small service mesh written entirely in Rust:
our own proxy (the Envoy role), our own control plane (the istiod role) and our
own config protocol. It sits next to the Plexus CNI as the L4/L7 layer.

## Who benefits

- **Cluster operators** install one control plane, label a namespace and get
  mTLS and traffic management without code changes in their applications.
- **Application teams** split traffic between versions, add retries and timeouts
  and limit concurrency with two small custom resources.
- **Mesh developers**, including us, can run and test the whole mesh on a laptop
  without Kubernetes, using a file-based control plane and local proxies.

## What changes

- `plexus-proxy`: an L4/L7 sidecar proxy. Supports HTTP/1.1 and HTTP/2 (h2c)
  downstream, HTTP/1.1 or HTTP/2 upstream, routing by host, path and headers,
  weighted splits, round-robin, least-request and random load balancing,
  outlier ejection, retries, timeouts, circuit breaking, TCP proxying, transparent
  capture with iptables, mTLS with SPIFFE identities, and an admin endpoint with
  readiness, config dump and Prometheus metrics.
- `plexus-control`: the control plane. Builds a mesh model from Kubernetes
  Services, EndpointSlices, Pods and two CRDs (`TrafficRoute`,
  `DestinationPolicy`), or from a local YAML file. Streams per-proxy config over
  gRPC with ACK/NACK, runs a certificate authority that issues short-lived SPIFFE
  certificates to authenticated workloads, and injects sidecars through a
  mutating admission webhook.
- `plexus-api`: the protobuf contract between them, the Plexus Discovery
  Service (PXDS) and the certificate service.
- Container images, Kubernetes manifests, a local demo and an end-to-end test on
  kind in a disposable VM.

## Observable outcome

- On a laptop, `plexus-control` with a YAML file and two `plexus-proxy`
  processes route, split, retry, time out, circuit-break and use mTLS between
  each other. The integration suite proves this.
- On kind, labelling a namespace `plexus-injection=enabled` injects the sidecar.
  Mesh pods reach each other over mTLS, a `TrafficRoute` splits traffic between
  versions, and in STRICT mode a pod outside the mesh is refused.

## Out of scope

- Real Envoy xDS v3 compatibility. PXDS is our own, deliberately smaller protocol.
- Ingress and egress gateways, multi-cluster, VM workloads and ambient (sidecar-less) mode.
- Authorization policies, JWT validation, rate limiting, fault injection and
  request mirroring.
- WebSocket or HTTP upgrade proxying, HTTP/3 and gRPC-Web.
- Distributed tracing exporters and access-log sinks beyond structured stdout logs.
- Incremental (delta) config updates. Each push is a full per-proxy snapshot.
- Per-namespace mTLS policy. The mode is mesh-wide in this change.
- Helm charts, an operator, an `istioctl`-style CLI and production hardening such
  as HA leader election for the control plane.
