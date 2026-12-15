# Design: post-quantum TLS

## One crypto library

aws-lc-rs becomes the only crypto library in the build: the rustls,
tokio-rustls, tonic (`tls-aws-lc`), kube (`aws-lc-rs`), rcgen and webpki
features switch to it, and the two direct users of ring (JWT signature
verification and the CA's random serial numbers, plus the test signer in
`plexus-echo`) use aws-lc-rs's API of the same shape. `deny.toml` bans ring, so a
dependency that brings it back fails `./check security`. One library means one
set of advisories to follow and one implementation of each algorithm.

The licenses of aws-lc-rs and aws-lc-sys (ISC, Apache-2.0, MIT and
BSD-3-Clause, some as choices) are already allowed.

The new crates resolve at the newest versions published at least 7 days ago
(aws-lc-rs 1.19.0, aws-lc-sys 0.47.0), as the README asks. The README's
update command named a `cargo update` flag that cargo does not have; the
working form is `cargo generate-lockfile -Zunstable-options --publish-time`.

## Builds

The release images stay static musl binaries. `aws-lc-sys` compiles its C and
assembly sources with the `cc` crate and the target's C compiler; for
`*-unknown-linux-musl` that is `musl-gcc` from `musl-tools`, which both the
development container and `deploy/Dockerfile` already install. It ships
pregenerated bindings for these targets, so neither CMake, Go, clang nor
bindgen is needed. Image sizes and build time are recorded in the evidence.

## Key exchange

`plexus_identity::provider()` returns rustls's aws-lc-rs default provider. Its
key exchange groups are, in order, X25519MLKEM768, secp384r1, X25519 and
secp256r1, so a client offers the hybrid group first and a server picks it when
the client offers it. Each binary also installs the provider as the process
default at start, which tonic and the Kubernetes client use for the TLS configs
they build themselves.

Preferring rather than requiring the hybrid group keeps a rolling upgrade
working: a proxy built before this change offers X25519 only and still reaches
upgraded proxies, and edge clients without ML-KEM still reach HTTPS gateways.
Requiring it is a later, explicit setting.

## Handshake metric

`plexus_tls_handshakes_total{listener, group}` counts TLS handshakes that a
proxy completes as the server: on inbound listeners (mesh mTLS), egress
listeners and HTTPS gateway listeners. Every mesh connection ends at some
proxy's inbound or egress listener, so the server side sees each handshake
once, and an operator can see when classical-only peers are gone. `group` is
the IANA name (`X25519MLKEM768`, `X25519`, `secp256r1`, ...) or `unknown`.

The control plane's gRPC server keeps tonic's TLS acceptor, which does not
expose the negotiated group; a test checks the group a client negotiates with
it instead.

## Egress tunnel idle timeout

An egress tunnel holds one of the gateway's connections and an upstream socket
for as long as both ends keep it open. `GatewayLimits.tunnel_idle_timeout`
(default one hour, `PLEXUS_GATEWAY_TUNNEL_IDLE_SECONDS`, 0 turns it off) closes
a tunnel when no bytes have moved in either direction for that long. Both
streams of the relay share one last-activity time, updated on every read that
returns data; a watchdog sleeps until that time plus the timeout and closes the
tunnel if nothing moved meanwhile. One hour leaves long-lived connections with
application keepalives alone while bounding abandoned ones.

## Host values

`host_of` gives `None` for a value whose port is empty (`name:`), as it does for
a non-numeric port. On a captured connection that means no host, so the
connection is not sent to an external destination (and is closed under
`REGISTRY_ONLY`); in request checks it means no host, so rules with `hosts`
fail closed. The authority of an absolute-form request target is now read whole
rather than through the URI parser's host, which drops an empty port and user
information, so either of those there also names no host.
