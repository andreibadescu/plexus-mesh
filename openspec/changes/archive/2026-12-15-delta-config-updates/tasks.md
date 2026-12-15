# Tasks: delta config updates

## 1. Protocol

- [x] 1.1 `Node.accepts_deltas`, `DiscoveryResponse.delta` and `ConfigDelta`
  in the PXDS proto
- [x] 1.2 `plexus_api::delta`: keys, `diff`, `apply` and `canonical`, with unit
  tests for changes, removals, policies, round trips and invalid deltas

## 2. Control plane

- [x] 2.1 Per-stream base, deltas for proxies that ask, complete configs on a
  new base, after NACKs and at once after a NACK on another base
- [x] 2.2 `plexus_control_delta_pushes_total`, `plexus_control_push_bytes_total`
  and `accepts_deltas` on `/debug/proxies`

## 3. Proxy

- [x] 3.1 Ask for deltas, keep the applied PXDS config across reconnects, apply
  deltas on the applied version and reject others; unit tests

## 4. Verification and delivery

- [x] 4.1 Integration tests for every control plane scenario, with a raw PXDS
  client and a real proxy
- [x] 4.2 Kind check: scaling a meshed deployment is pushed as deltas
- [x] 4.3 README and the config-distribution purpose; record evidence for every
  scenario below

## Verification runs

Run on 2026-12-15 at `dd425f7411cde226982bb17856bb5ccb2f01879b`, with the
kind check as committed with this record. Unit and integration tests:
`scripts/dev ./check` (66 passed in `plexus-e2e`, 22 in `plexus-control`, 25 in
`plexus-proxy`, 15 in `plexus-identity`, 5 in `plexus-api`). Kubernetes checks: `test/kind/run.sh`,
image archive SHA-256
`015888fc554aab15c9b8e665f1d5ad447554428a1c17393a15ca9895ab27d959`, 18 passed.
A first kind run required every push for the scale-up to be a delta and failed
with 8 pushes and 7 deltas: the eighth was the new pod's sidecar starting with
a complete config, as specified, so the check now expects one complete config
per new proxy. Evidence rows stay on one line each so that `./flow` can parse
them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | An endpoint change is sent as a delta | e2e an_endpoint_change_is_sent_as_a_delta | with 51 services, a second echo endpoint reached the test stream as a delta on the previous version holding only `outbound|8080||echo.demo.svc.cluster.local` with 2 endpoints, 125 bytes against 19146 for the complete response; the delta applied to the previous config equalled the complete config of the new version; the client proxy answered v1 and v2 and ran the new version; the control plane counted 5 pushes, 2 deltas and 57654 bytes, and `/debug/proxies` showed `accepts_deltas: true`
- PASS | A removed service is sent as a removal | e2e a_removed_service_is_sent_as_a_removal | removing `gone` gave a delta with removed cluster `outbound|8080||gone.demo.svc.cluster.local`, removed service address `10.96.2.1:8080` and the changed route table `outbound|8080`, and the client proxy's config dump lost both the cluster and the service address
- PASS | Proxies that do not ask for deltas get complete configs | e2e proxies_that_do_not_ask_for_deltas_get_complete_configs | a stream without `accepts_deltas` got a complete config and no delta first and after each of two endpoint changes
- PASS | A delta for another version is rejected | unit control a_delta_for_another_version_is_rejected | with v1 applied, a delta on v0 got a NACK reporting v1 and `delta for version "v0", but version "v1" is applied`, the proxy kept version v1 and cluster a only, a response with both config and delta was refused, and a delta on v1 then applied as v2 with clusters a and b
- PASS | After a rejection the next config is complete | e2e after_a_rejection_the_next_config_is_complete | a delta rejected while running its base came back as a complete config of the same version after 5.05 s, and a delta rejected by a stream reporting another version was replaced by a complete config of its version after 42 ms
- PASS | A reconnecting proxy on the current version gets deltas | e2e a_reconnecting_proxy_on_the_current_version_gets_deltas | a stream reopened with the version it had acknowledged got nothing for 1 s, then after an endpoint change a delta on that version with only the echo cluster
- PASS | Endpoint changes in kind are sent as deltas | kind deltas check | scaling echo-v2 to 2 pods gave 8 pushes, 7 of them deltas, 10710 bytes, with 1 new proxy taking the one complete config, and the meshed client then got 20 of 20 answers 200 (16 v1, 4 v2)
