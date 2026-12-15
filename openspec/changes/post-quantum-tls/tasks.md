# Tasks: post-quantum TLS

## 1. Crypto library

- [x] 1.1 Switch rustls, tokio-rustls, tonic, kube, rcgen and webpki to
  aws-lc-rs; resolve aws-lc-rs and aws-lc-sys at the 7-day cut-off
- [x] 1.2 aws-lc-rs for JWT verification, CA serial numbers and the echo test
  signer; the provider and its process default in each binary
- [x] 1.3 Ban ring in `deny.toml`

## 2. Key exchange

- [x] 2.1 Key exchange group names and `plexus_tls_handshakes_total` on inbound,
  egress and HTTPS gateway listeners
- [x] 2.2 Unit tests for mesh mTLS with hybrid and classical-only clients

## 3. Review notes

- [x] 3.1 `host_of` refuses an empty port; unit tests
- [x] 3.2 Egress tunnel idle timeout and `PLEXUS_GATEWAY_TUNNEL_IDLE_SECONDS`

## 4. Verification and delivery

- [x] 4.1 Integration tests for the control plane port, HTTPS gateway
  listeners, the handshake metric and idle tunnels
- [x] 4.2 Kind check of the key exchange between sidecars; static musl images
  build and run
- [x] 4.3 README: key exchange and metric, security notes (DNS rebinding on
  both paths, 404 and 403 at egress listeners), tunnel idle timeout and the
  dependency update command; record evidence for every scenario below

## Verification runs

Run on 2026-12-15 at `882d445b3b30f3f5a8e852e3d66169f36f125c24`. Unit and
integration tests: `scripts/dev ./check` and `scripts/dev ./check security` (61
passed in `plexus-e2e`, 22 in `plexus-control`, 24 in `plexus-proxy`, 15 in
`plexus-identity`; cargo deny reported advisories, bans, licenses and sources
ok, and Trivy no findings). With rustls's `ring` feature turned back on as a
trial, `cargo deny check bans` failed with `crate 'ring = 0.17.14' is explicitly
banned`. Kubernetes checks: `test/kind/run.sh`, image archive SHA-256
`3e7843d7f8b62c8f711589f920cc775b6aed5c453e7f61b2e6b1f0725b579080`, 17 passed.
The release build of the three images took 98 seconds in the plexus-mesh profile
with the base layers cached, and their content sizes went from 34.9, 6.9 and
2.1 MB with ring to 35.5, 7.5 and 2.7 MB (proxy, control, echo). Evidence rows
stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Mesh mTLS negotiates hybrid post-quantum key exchange | unit tls mesh_mtls_prefers_hybrid_post_quantum_key_exchange | with the default provider both client and server saw X25519MLKEM768, with an X25519-only client both saw X25519, and in both handshakes the server saw spiffe://cluster.local/ns/default/sa/web and the client verified spiffe://cluster.local/ns/default/sa/api
- PASS | Control plane connections negotiate hybrid post-quantum key exchange | e2e control_plane_connections_negotiate_hybrid_post_quantum_key_exchange | the PXDS and CA port negotiated X25519MLKEM768 with a client offering the default groups and X25519 with an X25519-only client, and a CSR signed over the proxies' gRPC channel succeeded
- PASS | Proxies count accepted handshakes by key exchange group | e2e proxies_count_accepted_handshakes_by_key_exchange_group and idle_egress_tunnels_are_closed | after one request through the client proxy, the api proxy's only handshake line was `plexus_tls_handshakes_total{listener="inbound",group="X25519MLKEM768"} 1`, and the egress gateway counted 2 X25519MLKEM768 handshakes on egress/tunnels for its two tunnels
- PASS | Mesh traffic in kind negotiates hybrid post-quantum key exchange | kind post_quantum check | after the split and mTLS checks the sidecars of echo-v1 and echo-v2 each had only `plexus_tls_handshakes_total{listener="inbound",group="X25519MLKEM768"} 1`, and all 17 kind checks passed with the static musl images
- PASS | HTTPS gateway listeners prefer hybrid post-quantum key exchange | e2e https_gateway_listeners_prefer_hybrid_post_quantum_key_exchange | a client with the default groups got 200 api over X25519MLKEM768 and an X25519-only client got 200 api over X25519, and the gateway counted 1 handshake for each group on public/https
- PASS | Idle egress tunnels are closed | e2e idle_egress_tunnels_are_closed | with a 1 s tunnel idle timeout the silent tunnel got HTTP/1.1 200 OK and was closed 1.003 s after its last bytes, while the busy tunnel answered 9 requests 300 ms apart over 2.76 s and then one more with 200; with the timeout off the silent tunnel was still open after 5 s and the test failed
- PASS | A Host with an empty port names no host | unit egress a_host_with_an_empty_port_names_no_host | `api.example.com:` gave no host and `api.example.com:8080` gave api.example.com, and requests with `Host: api.example.com:` or the target `http://api.example.com:/` named no host
