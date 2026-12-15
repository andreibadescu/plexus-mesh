# Delta for config-distribution

## ADDED Requirements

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
