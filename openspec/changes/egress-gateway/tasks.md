# Tasks: egress gateway

## 1. API and model

- [ ] 1.1 `ExternalService` CRD, `EGRESS` Gateway listeners and
  `AccessRule.hosts`; regenerate `deploy/crds.yaml`
- [ ] 1.2 Proto: external destinations, outbound policy, egress listener, capture
  destination and rule hosts; model with outbound policy, workload readiness and
  local capture listeners
- [ ] 1.3 Kubernetes source and RBAC for ExternalServices and pod readiness;
  unit tests

## 2. Control plane

- [ ] 2.1 Translate the registry, gateway clusters, egress listeners, the
  outbound policy and capture listeners; unit tests

## 3. Proxy

- [ ] 3.1 Config conversion and host conditions in access policies; unit tests
- [ ] 3.2 Host name reading from HTTP and TLS; unit tests
- [ ] 3.3 Capture of external destinations through a gateway or directly, and
  the registry-only policy
- [ ] 3.4 Egress listeners: mTLS, CONNECT tunnels and policy checks
- [ ] 3.5 Gateway request timeout and its setting

## 4. Verification and delivery

- [ ] 4.1 TLS serving and TLS requests in `plexus-echo`
- [ ] 4.2 Integration tests for every local scenario
- [ ] 4.3 `deploy/plexus-egress.yaml` and kind checks for egress and the
  registry-only policy
- [ ] 4.4 README egress section, outbound policy, request timeout and security
  notes; record evidence for every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence

- BLOCKED | Host conditions match requests and tunnels | pending | not run yet
- BLOCKED | Egress listeners and gateway clusters follow ExternalServices | pending | not run yet
- BLOCKED | Egress gateway tunnels admitted destinations | pending | not run yet
- BLOCKED | Egress gateway refuses other tunnels | pending | not run yet
- BLOCKED | Gateway requests without a route timeout are bounded | pending | not run yet
- BLOCKED | ExternalService objects and pod readiness build the model | pending | not run yet
- BLOCKED | Egress gateway carries external traffic in kind | pending | not run yet
- BLOCKED | External services without a gateway are reached directly | pending | not run yet
- BLOCKED | Host names are read from the first request or the TLS server name | pending | not run yet
- BLOCKED | Registry-only sidecars refuse unregistered destinations | pending | not run yet
- BLOCKED | Registry-only mesh refuses unregistered destinations in kind | pending | not run yet
