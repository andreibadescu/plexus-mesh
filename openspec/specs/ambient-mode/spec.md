# ambient-mode Specification

## Purpose

How plexus-mesh carries the traffic of pods without a sidecar: a node proxy acts for the
ambient pods of its node, with each pod's own identity, certificates and L4 config from
the control plane, mesh mTLS between nodes and the destination's access policies.

## Requirements

### Requirement: Ambient workloads of a node

The control plane SHALL give a node proxy, authenticated as the service
account `plexus-node` of the root namespace with a token bound to a node, the
ambient workloads on that node, and SHALL issue certificates and configs for
those workloads only, with each pod's own identity.

#### Scenario: A node proxy gets its node's ambient workloads

- **WHEN** a node proxy of node A connects while two ambient pods run on A,
  one on node B and one non-ambient pod on A, and later one of A's pods is
  removed
- **THEN** it serves exactly A's two ambient pods, each with a certificate
  for the pod's SPIFFE ID, and stops serving the removed one

#### Scenario: Only the node proxy of a pod's node acts for it

- **WHEN** a certificate or a workload config is requested for an ambient pod
  by the node proxy of another node, for a non-ambient pod by the node proxy
  of its node, or for an ambient pod with a workload token
- **THEN** the control plane refuses the request with permission denied

#### Scenario: Ambient workloads get an L4 config

- **WHEN** the control plane translates the config of an ambient workload
  whose namespace has HTTP services, request rules and a JwtPolicy
- **THEN** the config has no listeners or route tables, the services' VIPs
  map to TCP clusters, and no port is checked per request

### Requirement: Node proxy data path

A node proxy SHALL carry the TCP connections of its node's ambient workloads:
outgoing ones with mesh mTLS under the workload's identity where the
destination is meshed, incoming ones with the workload's mTLS mode and access
policies, each opened from the client's address.

#### Scenario: An ambient workload reaches a sidecar over mTLS

- **WHEN** an ambient workload calls a service whose endpoint has a sidecar
  in STRICT mode
- **THEN** the call succeeds and the sidecar sees one mTLS connection from
  the workload's identity

#### Scenario: A sidecar reaches an ambient workload over mTLS

- **WHEN** a sidecar calls a service whose endpoint is an ambient workload in
  STRICT mode
- **THEN** the call succeeds over HTTP/1.1, and the node proxy counts one mTLS
  connection from the sidecar's identity

#### Scenario: Ambient workloads on two nodes keep the client address

- **WHEN** an ambient workload on node A connects to an ambient workload on
  node B
- **THEN** B's node proxy counts an mTLS connection from A's identity, and the
  application sees the connection come from A's address

#### Scenario: Ambient workloads on one node connect without TLS

- **WHEN** two ambient workloads of the same node connect, and the
  destination's policies admit only another identity
- **THEN** the connection is refused; once they admit the source's identity,
  it succeeds from the source's address without a TLS handshake

#### Scenario: Access policies apply at the node proxy

- **WHEN** an ambient workload's policies allow one identity on its port, and
  another ALLOW rule names only request paths
- **THEN** the allowed identity connects, another identity is closed before
  any byte reaches the application, and the path rule admits nobody

#### Scenario: Plaintext to an ambient workload follows its mTLS mode

- **WHEN** a client without mesh mTLS connects to an ambient workload, first
  in STRICT mode, then in PERMISSIVE mode
- **THEN** it is refused in STRICT mode and reaches the application in
  PERMISSIVE mode

#### Scenario: Revoked access closes connections at the node proxy

- **WHEN** a DENY policy for the client's identity is added while its
  connection to an ambient workload is open
- **THEN** the node proxy closes the connection

#### Scenario: Unknown sources and destinations are closed

- **WHEN** a connection reaches the node proxy from an address that is not
  one of its serving workloads, or for a destination that is not one
- **THEN** the node proxy closes it without connecting anywhere

#### Scenario: Services and unknown destinations from an ambient workload

- **WHEN** an ambient workload connects to an HTTP service's VIP, and to an
  address outside the registry, first with ALLOW_ANY, then with REGISTRY_ONLY
- **THEN** the VIP reaches the service's meshed endpoint over mTLS at L4, the
  unknown address is reached from the workload's address, and REGISTRY_ONLY
  closes it
