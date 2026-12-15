# Delta for proxy-traffic

## ADDED Requirements

### Requirement: External services

Sidecars SHALL send a captured connection to an address that is not a service,
a mesh endpoint or a service endpoint, on a port of a registered external
destination, by the host name of its first HTTP request or its TLS server name:
through a CONNECT tunnel over mesh mTLS to the destination's egress gateway, or
without one, directly to the destination's addresses or resolved host name.

#### Scenario: External services without a gateway are reached directly

- **WHEN** an ExternalService without a gateway lists `direct.example.com` with
  the external server's address, and a client behind a sidecar sends HTTP for
  that host to a captured address
- **THEN** the request gets 200 from the external server, and the sidecar counts
  the connection for `direct.example.com`

#### Scenario: Host names are read from the first request or the TLS server name

- **WHEN** captured connections start with HTTP requests with a Host with a port,
  an absolute-form target, two Host headers or an authority that differs from
  the Host, a TLS ClientHello with and without a server name, an HTTP/2 preface,
  or bytes that are neither
- **THEN** the host is read from the Host, the absolute-form authority and the
  server name, without port and lowercased, and none is read from the others

### Requirement: Outbound policy

With outbound policy `REGISTRY_ONLY`, sidecars SHALL close captured connections
to addresses that are not a service, a mesh endpoint, a service endpoint or a
registered external host and port, and count them; with `ALLOW_ANY`, the
default, such connections pass through.

#### Scenario: Registry-only sidecars refuse unregistered destinations

- **WHEN** the outbound policy is `REGISTRY_ONLY` and a client behind a sidecar
  connects to an unknown address, sends HTTP with an unregistered host to an
  external port, sends HTTP for a registered host, and connects to a service
  endpoint address
- **THEN** the first two connections are closed and counted in
  `plexus_outbound_blocked_total`, the registered host gets 200, and the service
  endpoint is reached

#### Scenario: Registry-only mesh refuses unregistered destinations in kind

- **WHEN** the control plane runs with `PLEXUS_OUTBOUND_POLICY=registry-only`
- **THEN** the client's request with an unregistered host to the external
  server, which passed through before, fails, while requests through the egress
  gateway and to mesh services still get 200
