# Tasks: proxy scoping

## 1. Versions and deltas

- [ ] 1.1 Config versions from truncated SHA-256 with aws-lc-rs; unit test
- [ ] 1.2 `canonical` replaces a missing inbound policy with the default;
  `proptest` round trip and unknown-removal properties in `plexus-api`

## 2. Scopes

- [ ] 2.1 `ProxyScope` CRD and model field, Kubernetes watch, RBAC, CRD
  manifest
- [ ] 2.2 Scope lookup and entry matching; scoped config pruning in
  `proxy_config`; scope on `/debug/proxies`; unit tests

## 3. Verification and delivery

- [ ] 3.1 Integration tests for the scoping and version scenarios
- [ ] 3.2 Kind check: scoping the client shrinks its config and keeps echo
  reachable
- [ ] 3.3 README; record evidence for every scenario below

## Evidence
