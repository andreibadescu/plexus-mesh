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
- [ ] 4.2 Kind check: scaling a meshed deployment is pushed as deltas
- [ ] 4.3 README and the config-distribution purpose; record evidence for every
  scenario below

## Evidence
