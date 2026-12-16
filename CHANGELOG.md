# Changelog

Each release lists what changed for users. Versions follow
[Semantic Versioning](https://semver.org/); before 1.0, a minor version may
change the custom resources and the PXDS protocol.

## [0.1.0] - 2026-12-16

The first release: multi-architecture images (linux/amd64, linux/arm64) of
`plexus-proxy`, `plexus-control` and `plexus-echo` on GHCR, signed with
cosign, with SBOMs and build provenance, and deploy manifests pinned to the
image digests.

### Added

- Sidecar proxy with mTLS between workloads, SPIFFE identities from a
  built-in CA, STRICT and PERMISSIVE modes and the hybrid post-quantum key
  exchange X25519MLKEM768.
- Control plane that streams each proxy its configuration over PXDS, with
  delta updates and per-sidecar scoping (`ProxyScope`), and injects the
  sidecar into labelled namespaces.
- HTTP/1.1 and HTTP/2 routing by host, path and headers, weighted splits,
  retries, timeouts, circuit breaking, outlier ejection and three load
  balancers (`TrafficRoute`, `DestinationPolicy`); TCP proxying and
  transparent capture; HTTP/2 between proxies.
- Access policies by identity, namespace, port, method, path, header, host
  and JWT subject (`AccessPolicy`, `JwtPolicy`), and mTLS modes per
  namespace or workload (`MtlsPolicy`).
- Ingress gateways for HTTP and HTTPS and egress gateways for registered
  external hosts (`Gateway`, `ExternalService`), with a registry-only
  outbound policy.
- Ambient mode on plexus CNI nodes: a node proxy carries pods' TCP with mTLS
  under each pod's identity, without sidecars.
- Prometheus metrics, config dumps and control plane views of connected
  proxies.
- CI on every push and pull request, including the kind end-to-end test, and
  a release workflow for tags.
