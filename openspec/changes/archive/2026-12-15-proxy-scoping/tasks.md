# Tasks: proxy scoping

## 1. Versions and deltas

- [x] 1.1 Config versions from truncated SHA-256 with aws-lc-rs; unit test
- [x] 1.2 `canonical` replaces a missing inbound policy with the default;
  `proptest` round trip and unknown-removal properties in `plexus-api`

## 2. Scopes

- [x] 2.1 `ProxyScope` CRD and model field, Kubernetes watch, RBAC, CRD
  manifest
- [x] 2.2 Scope lookup and entry matching; scoped config pruning in
  `proxy_config`; scope on `/debug/proxies`; unit tests

## 3. Verification and delivery

- [x] 3.1 Integration tests for the scoping and version scenarios
- [x] 3.2 Kind check: scoping the client shrinks its config and keeps echo
  reachable
- [x] 3.3 README; record evidence for every scenario below

## Verification runs

Run on 2026-12-15 at `8167a3ae990220e26cd97966afac8abe0402e3b2`. Unit and
integration tests: `scripts/dev ./check` (71 passed in `plexus-e2e`, 29 in
`plexus-control`, 25 in `plexus-proxy`, 15 in `plexus-identity`, 7 in
`plexus-api`, with 512 generated cases per property). Kubernetes checks:
`test/kind/run.sh`, image archive SHA-256
`bc6a82a23582ab6b0c962dd80826f152d5cab83ec6f229bed1f5d89e218052f1`, 19 passed.
With `canonical` as before this change, the round-trip property failed on a
generated config without an inbound policy. Evidence rows stay on one line
each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | A scoped proxy gets only the services in its scope | e2e a_scoped_proxy_gets_only_the_services_in_its_scope | with 51 services and the namespace scope `./echo`, the complete config held only cluster `outbound|8080||echo.demo.svc.cluster.local`, virtual host `echo.demo.svc.cluster.local:8080` and service address `10.96.0.10:8080`, 484 bytes against 19145 unscoped (51 clusters); the client proxy ran that version and answered v1
- PASS | A route to a service outside the scope keeps working | e2e a_route_to_a_service_outside_the_scope_keeps_working and unit a_route_to_a_service_outside_the_scope_keeps_its_cluster | scoped to `./echo` with a TrafficRoute sending `/backup` to backup, the config held the backup and echo clusters, only echo's virtual host and service address, no unused subset cluster, and GET /backup/x answered backup while GET / answered v1
- PASS | A registry-only proxy refuses services outside its scope | e2e a_registry_only_proxy_refuses_services_outside_its_scope | with REGISTRY_ONLY, the capture to `10.96.1.0:8080` answered 200 other before the scope; after the scope `./echo`, the capture to echo's address answered 200 v1, the one to other's failed, and `plexus_outbound_blocked_total{listener="to-other"}` was 1
- PASS | The most specific scope applies | unit the_most_specific_scope_applies and e2e a_scoped_proxy_gets_only_the_services_in_its_scope | client-1 got demo/client (echo, its route's backup cluster and data/db), other-1 the namespace scope demo/default before z-everything (both demo services, no db or web), web-1 in shop the root scope plexus-system/mesh with `./web` resolving to shop, the gateway none, and `/debug/proxies` showed `scope: demo/client` for every client stream
- PASS | Proxies without a scope and gateways get the whole mesh | unit proxies_without_a_scope_and_gateways_get_the_whole_mesh | the gateway pod in demo, which has a namespace scope, and web-1 with the root scope removed got configs equal to those of a mesh without scopes, with all 4 service addresses and the unused subset cluster
- PASS | External hosts follow the scope | unit external_hosts_follow_the_scope | the scope `shop/api.example.com`, `shop/*.example.org` gave api.example.com:443 and other.example.org:443 through `egress|plexus-egress/egress` and that cluster, without pay.example.com or team's x.example.com, and the proxy accepted the config
- PASS | Invalid scope entries are skipped | unit invalid_scope_entries_are_skipped | the entries `echo`, `/echo`, `demo/` and `demo/echo/x` were ignored and the proxy got only data/db's cluster, service address and mesh endpoint; a local HTTP listener kept an empty `outbound|8080` route table and the proxy accepted the config
- PASS | A scope change is sent as a delta | e2e a_scope_change_is_sent_as_a_delta | adding the scope `./echo` gave a delta on the previous version removing 50 clusters and 50 service addresses with the changed route table `outbound|8080`, 3437 bytes, and the client proxy's config dump lost svc0's cluster and service address
- PASS | Proxy scoping in kind | kind scoping check | the ProxyScope `./echo` for app=client cut the client sidecar's clusters from 12 to 3, `/debug/proxies` showed scope demo/client, and the client then got 20 of 20 answers 200 (19 v1, 1 v2) from echo, whose policy admits the client only by its mTLS identity
- PASS | Config versions are SHA-256 digests | unit config_versions_are_sha256_digests | the empty config's version was `e3b0c44298fc1c149afbf4c8996fb924`, a generated config's version was 32 hex digits starting its SHA-256 digest, and removing a cluster changed it
- PASS | A proxy on an old-style version gets a complete config | e2e a_proxy_on_an_old_style_version_gets_a_complete_config | a stream that accepts deltas and reported `0123456789abcdef` got a complete config with a 32-digit version
- PASS | Generated config pairs round trip | proptest generated_config_pairs_round_trip | 512 generated pairs with shuffled lists and missing, default or STRICT inbound policies gave `apply(base, diff(base, next)) == canonical(next)`, and a delta to the same config was empty; with the old `canonical` the property failed
- PASS | Generated deltas with unknown removals are refused | proptest generated_deltas_with_unknown_removals_are_refused | 512 generated deltas with an added removal of a cluster the base lacks were refused with `delta removes unknown cluster` and the key
