# Delta for workload-identity

## ADDED Requirements

### Requirement: Post-quantum key exchange

Proxies and the control plane SHALL offer and prefer the hybrid key exchange
X25519MLKEM768 in their TLS handshakes, SHALL complete handshakes with peers
that offer only classical groups, and proxies SHALL count the TLS handshakes
they accept by listener and key exchange group.

#### Scenario: Mesh mTLS negotiates hybrid post-quantum key exchange

- **WHEN** a proxy's mesh mTLS client connects to another proxy's mesh mTLS
  server, and a client that offers only X25519 connects to the same server
- **THEN** the first handshake uses X25519MLKEM768 and the second X25519, and
  both sides verify the peer's SPIFFE ID in each

#### Scenario: Control plane connections negotiate hybrid post-quantum key exchange

- **WHEN** a TLS client that trusts the mesh root and offers X25519MLKEM768
  connects to the control plane's PXDS and CA port, and another that offers only
  X25519 does too
- **THEN** the first negotiates X25519MLKEM768 and the second X25519

#### Scenario: Proxies count accepted handshakes by key exchange group

- **WHEN** a client proxy calls a mesh service whose server proxy terminates
  mesh mTLS
- **THEN** the server proxy counts the handshake in `plexus_tls_handshakes_total`
  with listener `inbound` and group `X25519MLKEM768`

#### Scenario: Mesh traffic in kind negotiates hybrid post-quantum key exchange

- **WHEN** a meshed client calls a mesh service over mTLS in kind
- **THEN** the service's sidecars count their inbound handshakes with group
  `X25519MLKEM768` and with no other group
