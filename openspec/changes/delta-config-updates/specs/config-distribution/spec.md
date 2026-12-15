# Delta for config-distribution

## ADDED Requirements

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
