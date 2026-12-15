# Proposal: proxy scoping

## Why

Every sidecar gets a cluster, a virtual host, a service address and mesh
endpoints for every service in the mesh, and every external host, whether its
workload ever calls them or not. Config size, control plane memory per stream
(one config each since delta config updates), proxy memory and the work of
converting each update all grow with the size of the mesh, and an endpoint
change anywhere reaches every proxy. Most workloads call a handful of
services. This is the third change of the efficiency milestone; HTTP/2 between
proxies follows.

## Who benefits

- Operators of larger meshes: a scoped sidecar's config holds only what its
  workload calls, and changes to services outside its scope no longer reach it.
- Operators who use `REGISTRY_ONLY`: a scope also limits which services a
  workload's sidecar lets it reach.

## What changes

- A new resource, `ProxyScope`, lists the services and external hosts the
  selected sidecars get, as `namespace/host` entries. A scope with a selector
  applies to the selected workloads in its namespace; one without applies to
  the whole namespace, and one without in the root namespace to every
  namespace that has none. Without any scope a sidecar gets the whole mesh, as
  today. Gateways are not scoped.
- A scoped sidecar gets the clusters, virtual hosts, service addresses and mesh
  endpoints of the services in its scope, the clusters that their routes send
  to, the external hosts in its scope and the clusters its own listeners name.
  Services outside its scope are unknown destinations to it.
- The control plane shows on `/debug/proxies` which scope applies to a proxy.
- Config versions become a truncated SHA-256 digest of the encoded config
  instead of a non-cryptographic hash, so two configs cannot share a version
  by accident or by construction.
- A generated property test checks that a delta between any two configs
  rebuilds the second, and that `canonical` treats a missing inbound policy as
  the default one, as `apply` does.
- README, CRDs, RBAC and the kind test cover scopes.

## Observable outcome

- In a mesh of 50 services, a sidecar scoped to one service gets a config less
  than a tenth of the complete one, and requests to that service still work.
- A route to a service outside the scope keeps working through the route.
- With `REGISTRY_ONLY`, a scoped sidecar refuses services outside its scope.
- Adding a scope reaches a running proxy as a delta of removals.
- In kind, scoping the client to the echo service shrinks its config while it
  keeps reaching echo over mTLS.

## Out of scope

- Inferring scopes from traffic or from access policies.
- Scoping gateways, inbound listeners or the inbound policy.
- Port-level scope entries (`namespace/host:port`).
- Computing configs incrementally on the control plane.
