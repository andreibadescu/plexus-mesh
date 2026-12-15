# Tasks: request-level policy and JWT authentication

## 1. API and model

- [x] 1.1 CRD fields for request conditions and the `JwtPolicy` CRD; regenerate `deploy/crds.yaml`
- [x] 1.2 Proto: request fields in `AccessRule` and `AccessSource`, `http_ports` and
  `jwt_issuers` in `InboundPolicy`; model with pod addresses, local inbound protocol
  and JWT policies

## 2. JWT verification

- [x] 2.1 `plexus-identity::jwt`: key set parsing and token verification on `ring`; unit tests
- [x] 2.2 `plexus-echo mint-jwt` and a library helper that signs ES256 tokens with a
  generated key

## 3. Control plane

- [x] 3.1 Translate request fields, JWT issuers and HTTP ports; unit tests
- [x] 3.2 Kubernetes source: watch `JwtPolicy`, pod addresses; RBAC; unit test

## 4. Proxy

- [x] 4.1 Rule matching with request fields and fail-closed per-connection semantics;
  path normalization; unit tests
- [x] 4.2 Per-request inbound serving: JWT, authorization, forwarding, metrics, re-checks

## 5. Verification and delivery

- [x] 5.1 Integration tests for every request and JWT scenario
- [ ] 5.2 Kind: JWT and request-level policy checks on `echo`
- [ ] 5.3 README policy section and roadmap; record evidence for every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence
