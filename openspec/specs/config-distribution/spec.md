# config-distribution Specification

## Purpose

How plexus-control delivers configuration to proxies over PXDS: per-proxy configs,
scoped to what a sidecar calls and sent whole or as deltas on the version a proxy
applied, atomic apply with ACK/NACK, resilience to control plane outages and
authenticated streams.

## Requirements

### Requirement: Streaming configuration

The control plane SHALL stream a complete per-proxy configuration to each
connected proxy over PXDS and SHALL push a new version whenever the mesh model
changes it.

#### Scenario: Proxy receives initial config and becomes ready

- **WHEN** a proxy connects with a valid token
- **THEN** it receives its config, applies it, sends an ACK with that version and reports ready

#### Scenario: Route change is applied without restart

- **WHEN** the operator changes a route's weights while traffic flows
- **THEN** the proxy applies the new version within 5 seconds without restarting
  or dropping its listeners, and new requests follow the new weights

### Requirement: ACK and NACK

The proxy SHALL apply each config atomically, acknowledge applied versions and
reject (NACK) configs it cannot apply while keeping its last good config.

#### Scenario: Unappliable config is NACKed and last good config kept

- **WHEN** a new config adds a listener on a port that is already in use
- **THEN** the proxy sends a NACK with the error, keeps serving the previous
  config, and the control plane shows the NACK on `/debug/proxies`

### Requirement: Resilience to control plane outages

Proxies SHALL keep serving with their last config while the control plane is
unavailable and SHALL reconnect with backoff.

#### Scenario: Control plane outage keeps traffic flowing

- **WHEN** the control plane stops while traffic flows and starts again later
  with a changed config
- **THEN** requests keep succeeding during the outage and the proxy receives the
  changed config after the control plane returns

### Requirement: Authenticated discovery

The control plane SHALL refuse discovery streams that do not present a valid
workload token.

#### Scenario: Unauthenticated proxy is refused

- **WHEN** a client opens a discovery stream without a token or with an unknown token
- **THEN** the stream fails with gRPC status UNAUTHENTICATED and no config is sent

### Requirement: Retry of rejected versions

The control plane SHALL resend a rejected config version periodically until the
proxy accepts it or a newer version replaces it.

#### Scenario: NACKed config is applied after its cause clears

- **WHEN** a proxy rejected a version because a listener port was busy and the
  port is then freed
- **THEN** the proxy applies that version within 15 seconds without any model change

### Requirement: Restricted debug surface

The control plane SHALL serve the connected-proxy list only on a localhost admin
port, and readiness and metrics on its debug port.

#### Scenario: Proxy list is served only on the admin port

- **WHEN** a client asks the debug port and the admin port for `/debug/proxies`
- **THEN** the debug port answers 404 and the admin port answers with the list,
  while `/ready` and `/metrics` stay on the debug port

### Requirement: Delta config updates

The control plane SHALL send a proxy that asks for deltas only the resources
that changed since the config it last sent that proxy, with the keys of the
resources it removed and the version the delta applies to, and SHALL send a
complete config to proxies that do not ask for deltas, on a new stream whose
proxy runs another version, and after the proxy rejects a config. A proxy SHALL
apply a delta only to the config of the version it applied, and SHALL reject
any other delta and keep its config.

#### Scenario: An endpoint change is sent as a delta

- **WHEN** a proxy that asks for deltas runs a config with 50 services, and one
  service gets another endpoint
- **THEN** the control plane sends a delta on the previous version with only
  that service's cluster, smaller than a tenth of the complete config, that
  delta applied to the previous config equals the complete config of the new
  version, the control plane counts the delta push and its bytes, and requests
  through the proxy reach the new endpoint

#### Scenario: A removed service is sent as a removal

- **WHEN** a service is removed from the mesh
- **THEN** the delta names its cluster and its service address as removed and
  carries the changed route table, and the proxy's config dump no longer lists
  the cluster or the service address

#### Scenario: Proxies that do not ask for deltas get complete configs

- **WHEN** a proxy that does not ask for deltas, as one built before deltas,
  connects and the mesh then changes
- **THEN** each response carries a complete config and no delta

#### Scenario: A delta for another version is rejected

- **WHEN** a proxy receives a delta whose base is not the version it applied
- **THEN** it rejects the delta, keeps its config and version, and reports the
  mismatch in the rejection

#### Scenario: After a rejection the next config is complete

- **WHEN** a proxy rejects a delta while running its base version, and later
  rejects one whose base it does not run
- **THEN** the control plane resends the first version as a complete config
  after the retry delay, and answers the second within a second with a complete
  config

#### Scenario: A reconnecting proxy on the current version gets deltas

- **WHEN** a proxy that asks for deltas reconnects with the version the control
  plane would send it, and the mesh then changes
- **THEN** the control plane sends nothing on the new stream until the change,
  and then a delta on that version

#### Scenario: Endpoint changes in kind are sent as deltas

- **WHEN** a meshed deployment is scaled up in kind
- **THEN** the control plane sends the sidecars that were running deltas and
  only the new pod's sidecar a complete config, and a meshed client keeps
  reaching the service over mTLS

### Requirement: Proxy scoping

The control plane SHALL give a sidecar that a `ProxyScope` applies to only the
services and external hosts the scope lists, the clusters that their routes
send to and the clusters and route tables its own listeners name, SHALL apply
the most specific scope (workload, then namespace, then root namespace), and
SHALL give sidecars without a scope, and gateways, the whole mesh.

#### Scenario: A scoped proxy gets only the services in its scope

- **WHEN** a proxy in a mesh of 50 services is scoped to one service
- **THEN** its config holds that service's clusters, virtual host and service
  address and none of the others, is smaller than a tenth of the unscoped
  config, and requests through the proxy reach the service

#### Scenario: A route to a service outside the scope keeps working

- **WHEN** a TrafficRoute of a service in the scope sends requests to a
  service outside it
- **THEN** the proxy gets the destination's cluster but not its virtual host
  or service address, and requests follow the route

#### Scenario: A registry-only proxy refuses services outside its scope

- **WHEN** the outbound policy is `REGISTRY_ONLY` and a scoped proxy captures
  connections to a service in its scope and to one outside it
- **THEN** the first reaches the service and the second is closed and counted
  as blocked

#### Scenario: The most specific scope applies

- **WHEN** a workload scope, a namespace scope and a root namespace scope
  exist
- **THEN** the selected workload gets the workload scope, other workloads in
  that namespace the namespace scope, workloads in other namespaces the root
  scope, `.` names the proxy's own namespace, and `/debug/proxies` names the
  scope that applies

#### Scenario: Proxies without a scope and gateways get the whole mesh

- **WHEN** no scope applies to a sidecar, or a namespace scope selects a
  gateway's namespace
- **THEN** their configs are the same as without scopes

#### Scenario: External hosts follow the scope

- **WHEN** a scope lists an external host by name and another by `*.suffix`
- **THEN** the proxy gets those external destinations and the egress gateway
  cluster they use, and not the external hosts the scope does not list

#### Scenario: Invalid scope entries are skipped

- **WHEN** a scope has entries without a `/` or with an empty namespace or
  host, besides a valid entry
- **THEN** the invalid entries are ignored and the proxy gets the valid
  entry's service

#### Scenario: A scope change is sent as a delta

- **WHEN** a scope is added for a running proxy that accepts deltas
- **THEN** the control plane sends a delta that removes the services outside
  the scope, and the proxy's config dump no longer lists them

#### Scenario: Proxy scoping in kind

- **WHEN** the meshed client is scoped to the echo service in kind
- **THEN** its config holds fewer clusters than before and it keeps reaching
  echo over mTLS

### Requirement: Config versions

The control plane SHALL name each config version by the first 128 bits of the
SHA-256 digest of the encoded config.

#### Scenario: Config versions are SHA-256 digests

- **WHEN** the control plane computes the version of a config
- **THEN** it is 32 hex digits equal to the start of the SHA-256 digest of the
  encoded config, and configs that differ get different versions

#### Scenario: A proxy on an old-style version gets a complete config

- **WHEN** a proxy that accepts deltas connects reporting a 16-digit version
  from a control plane built before this change
- **THEN** the control plane sends it a complete config

### Requirement: Delta round trip

Applying the delta between any two configs with unique keys to the first SHALL
give the second with its lists sorted by key and a missing inbound policy
replaced by the default one, and a delta that removes a key its base lacks
SHALL be refused.

#### Scenario: Generated config pairs round trip

- **WHEN** a property test generates pairs of configs, including ones without
  an inbound policy or with the default one
- **THEN** applying the delta between each pair to the first equals the
  canonical second

#### Scenario: Generated deltas with unknown removals are refused

- **WHEN** a property test removes a key that the base config lacks
- **THEN** applying the delta fails and names the key

### Requirement: Mesh endpoints of route targets

The control plane SHALL give a scoped sidecar the mesh endpoints of every
service whose clusters it gets, including route targets outside its scope.

#### Scenario: A route target outside the scope keeps mTLS to its pods

- **WHEN** a TrafficRoute of a service in the scope sends requests to a
  meshed service outside it
- **THEN** the scoped proxy's config holds the target's mesh endpoints, and a
  captured connection to one of its pods uses mTLS with the pod's identity

### Requirement: Rejections of untracked responses

The control plane SHALL count a rejection whose nonce it no longer tracks and
show it on `/debug/proxies`, and SHALL keep the stream's base, version and
retry state, since the proxy still answers the newer responses.

#### Scenario: A rejection of an evicted response changes nothing else

- **WHEN** a proxy that has not answered more than 16 responses rejects the
  oldest of them, then acknowledges the newest
- **THEN** the control plane counts the rejection and shows it with an empty
  version, sends no complete config, and sends the next change as a delta on
  the newest version
