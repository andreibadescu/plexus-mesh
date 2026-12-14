# Tasks: access and mTLS policies

## 1. API and model

- [ ] 1.1 CRD types `AccessPolicy` and `MtlsPolicy`; regenerate `deploy/crds.yaml`
- [ ] 1.2 Proto: access policies in `InboundPolicy`; mesh model with workloads, policies,
  root namespace and local proxy labels

## 2. Control plane

- [ ] 2.1 Selection of the mTLS mode and access policies per proxy; unit tests
- [ ] 2.2 Kubernetes source: watch both CRDs, workloads from meshed pods; RBAC; unit test

## 3. Proxy

- [ ] 3.1 Validated policy model and a pure `authorize` function; unit tests
- [ ] 3.2 Enforce on the inbound listener after the handshake; denial metric

## 4. Verification and delivery

- [ ] 4.1 Integration tests for ALLOW, DENY, selectors, ports and scoped mTLS modes
- [ ] 4.2 Kind: ALLOW policy for `echo`, a meshed intruder pod is refused, the client still succeeds
- [ ] 4.3 README policy section and examples; record evidence for every scenario below

## Evidence
