# Proposal: post-quantum TLS

## Why

Every TLS connection in the mesh (mesh mTLS between proxies, PXDS and the CA,
the injection webhook and gateway HTTPS listeners) uses ring through rustls,
which offers only classical key exchange. Traffic recorded today could be
decrypted once large quantum computers exist. rustls deprecates its ring
provider for that reason and ships hybrid post-quantum key exchange
(X25519MLKEM768) with aws-lc-rs. This is the first change of the efficiency
milestone; delta config updates, proxy scoping and HTTP/2 between proxies
follow as separate changes.

The egress-gateway review also left four notes: DNS rebinding of a registered
name to a cluster-internal address applies to the direct path as well as the
gateway, `host_of` accepts `host:` with an empty port, egress tunnels have no
idle bound beyond the connection cap, and the egress listener's 404 and 403
tell an identity that reaches it which hosts are registered.

## Who benefits

- Platform and security teams get mesh traffic, control plane traffic and
  HTTPS edge traffic protected against later decryption, without any setting,
  and a metric that shows which key exchange each connection used.
- Operators keep rolling upgrades and older clients working: peers that do not
  offer the hybrid group fall back to X25519 or the NIST curves.
- Operators of egress gateways get idle tunnels closed by default.

## What changes

- aws-lc-rs replaces ring as the only crypto library: rustls, tokio-rustls,
  tonic, the Kubernetes client, rcgen, webpki, JWT verification and the CA's
  serial numbers. `cargo deny` bans ring so it does not return.
- Every TLS client and server prefers X25519MLKEM768 and falls back to
  classical groups.
- Proxies count accepted TLS handshakes by listener and key exchange group in
  `plexus_tls_handshakes_total`: the inbound listener (mesh mTLS), egress
  listeners and HTTPS gateway listeners.
- Egress gateways close a tunnel that carries no bytes for one hour,
  `PLEXUS_GATEWAY_TUNNEL_IDLE_SECONDS` (0 turns it off).
- `host_of` names no host for a value with an empty port, so `Host: name:`
  names no host and fails closed in host conditions.
- README: the key exchange and its metric; the DNS rebinding note covers
  direct connections too; the 404 and 403 answers of egress listeners; the
  tunnel idle timeout; and the working command for updating dependencies
  (`cargo generate-lockfile --publish-time`; `cargo update` has no such flag).
  The purpose of the gateways spec mentions egress listeners.

## Observable outcome

- A mesh mTLS handshake between two proxies negotiates X25519MLKEM768, and a
  peer offering only X25519 still connects, with its identity verified.
- The control plane's PXDS and CA port negotiates X25519MLKEM768 with a client
  that offers it.
- An HTTPS gateway listener negotiates X25519MLKEM768 with a client that offers
  it and X25519 with one that offers only X25519, and counts both by group.
- In kind, the server sidecar of a mesh call counts its inbound handshakes as
  X25519MLKEM768 only.
- With a 1-second tunnel idle timeout, an idle egress tunnel closes after about
  a second while a tunnel carrying bytes stays open.

## Out of scope

- Requiring the hybrid group (refusing classical-only peers), ML-KEM alone and
  post-quantum signatures in certificates.
- FIPS builds of aws-lc.
- Counting handshakes on the client side of mesh connections and on the
  control plane.
- An idle timeout for direct external connections from sidecars and for other
  TCP traffic.
