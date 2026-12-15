# config-distribution Specification

## Purpose

How plexus-control delivers configuration to proxies over PXDS: complete per-proxy
configs, sent whole or as deltas on the version a proxy applied, atomic apply with
ACK/NACK, resilience to control plane outages and authenticated streams.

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
