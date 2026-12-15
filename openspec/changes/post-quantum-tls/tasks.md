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
- [ ] 4.2 Kind check of the key exchange between sidecars; static musl images
  build and run
- [ ] 4.3 README: key exchange and metric, security notes (DNS rebinding on
  both paths, 404 and 403 at egress listeners), tunnel idle timeout and the
  dependency update command; record evidence for every scenario below

## Evidence

- FAIL | Mesh mTLS negotiates hybrid post-quantum key exchange | pending | pending
- FAIL | Control plane connections negotiate hybrid post-quantum key exchange | pending | pending
- FAIL | Proxies count accepted handshakes by key exchange group | pending | pending
- FAIL | Mesh traffic in kind negotiates hybrid post-quantum key exchange | pending | pending
- FAIL | HTTPS gateway listeners prefer hybrid post-quantum key exchange | pending | pending
- FAIL | Idle egress tunnels are closed | pending | pending
- FAIL | A Host with an empty port names no host | pending | pending
