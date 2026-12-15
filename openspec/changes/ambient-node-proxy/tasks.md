# Tasks: Ambient node proxy

## 1. Folded fixes

- [ ] 1.1 Trailers: keep `Trailer`, pass `TE: trailers` to HTTP/1.1 hops,
  drop `Connection` before HTTP/2 between proxies; e2e tests
- [ ] 1.2 Absolute-form authority in `h2_target`; unit test
- [ ] 1.3 Stream limit and keep-alive pings on the inbound HTTP/2 server
  between proxies; e2e tests

## 2. Control plane

- [ ] 2.1 API: `Node.role`, `Node.node_name`, `ProxyConfig.ambient_workloads`,
  pod fields in `SignRequest`
- [ ] 2.2 Model and auth: ambient workloads with their node, node-bound
  tokens in local mode
- [ ] 2.3 Node and ambient workload streams, certificates for a node's
  ambient pods; L4 translation; unit and e2e tests

## 3. Node proxy

- [ ] 3.1 Dial from a source address in every connect path of a proxy state
- [ ] 3.2 Node proxy: workload list, per-workload state, outbound, inbound
  and same-node paths, admin
- [ ] 3.3 E2E tests for the data path scenarios

## 4. Verification and delivery

- [ ] 4.1 README; record evidence for every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence
