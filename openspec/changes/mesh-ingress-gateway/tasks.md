# Tasks: ingress gateway and token hardening

## 1. API and model

- [x] 1.1 `Gateway` CRD, `TrafficRoute.gateways` and `JwtIssuer.allowMissingExpiry`;
  regenerate `deploy/crds.yaml`
- [x] 1.2 Proto: gateway listener kind and `allow_missing_expiry`; model with
  gateways, gateway workloads and local gateway proxies; `https` ports as TCP

## 2. Token hardening

- [x] 2.1 `plexus-identity::jwt`: required expiry, `iat` check and tokens without
  a subject; unit tests
- [x] 2.2 Request principal patterns resolved against the trusted issuers; unit tests

## 3. Control plane

- [x] 3.1 Translate gateways: listeners, route tables and no capture; unit tests
- [x] 3.2 Kubernetes source, RBAC and the injector's gateway mode; unit tests

## 4. Proxy

- [ ] 4.1 Gateway listeners with TLS credentials from the certificate directory,
  reload, and rejection while they are missing
- [ ] 4.2 Request checks and forwarded headers at gateways, sharing the inbound
  per-request check

## 5. Verification and delivery

- [ ] 5.1 Integration tests for every gateway and token scenario
- [ ] 5.2 `deploy/plexus-ingress.yaml` and kind checks for the ingress gateway
- [ ] 5.3 README gateway section, security notes and roadmap; record evidence for
  every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence
