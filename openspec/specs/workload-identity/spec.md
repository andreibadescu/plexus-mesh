# workload-identity Specification

## Purpose

How workloads get and prove identity: a CA that issues short-lived SPIFFE certificates
to authenticated workloads, mutual TLS between proxies with identity checks, STRICT and
PERMISSIVE inbound modes and certificate rotation.

## Requirements

### Requirement: Certificate authority

The control plane SHALL issue short-lived X.509 certificates whose only identity
is the SPIFFE ID of the authenticated workload, and SHALL keep its root across restarts.

#### Scenario: Certificate carries the authenticated identity only

- **WHEN** a workload authenticated as `ns/shop sa/web` sends a CSR that claims
  another identity
- **THEN** the issued certificate has exactly the URI SAN
  `spiffe://cluster.local/ns/shop/sa/web` and chains to the mesh root

#### Scenario: Unknown token gets no certificate

- **WHEN** a CSR is sent with an invalid token
- **THEN** the CA answers UNAUTHENTICATED and issues nothing

#### Scenario: CA root survives a control plane restart

- **WHEN** the control plane restarts with the same CA storage
- **THEN** it loads the same root, and certificates issued before the restart still verify

### Requirement: Mutual TLS between proxies

Proxies SHALL use mutual TLS to reach mesh endpoints and SHALL verify that the
peer's SPIFFE ID is one the control plane allowed for that endpoint.

#### Scenario: Proxies use mTLS with verified identities

- **WHEN** a client proxy calls a mesh endpoint whose server proxy has identity `sa/api`
- **THEN** the request succeeds over TLS with ALPN `plexus-mesh` and the server
  proxy sees the client's SPIFFE ID

#### Scenario: Wrong peer identity is rejected

- **WHEN** the control plane says an endpoint must be `sa/api` but the server
  presents `sa/other`
- **THEN** the client proxy aborts the handshake and answers 502

### Requirement: Inbound mTLS modes

The inbound listener SHALL enforce the mesh mTLS mode: STRICT accepts only mesh
mTLS, PERMISSIVE also accepts other traffic and relays it unchanged.

#### Scenario: STRICT inbound rejects plaintext

- **WHEN** a plaintext client connects to an inbound listener in STRICT mode
- **THEN** the connection is closed without reaching the application

#### Scenario: PERMISSIVE inbound accepts plaintext

- **WHEN** a plaintext client connects to an inbound listener in PERMISSIVE mode
- **THEN** the request reaches the application unchanged

### Requirement: Certificate rotation

Proxies SHALL renew their certificate before it expires without restarting or
dropping listeners.

#### Scenario: Certificate rotates before expiry

- **WHEN** the CA issues certificates with a 6 second lifetime
- **THEN** the proxy's certificate serial changes within 6 seconds and mTLS
  requests keep succeeding
