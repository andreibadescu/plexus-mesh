# Tasks: HTTP/2 between proxies

## 1. Control plane fixes

- [x] 1.1 Mesh endpoints of services whose clusters a scoped proxy keeps;
  unit and e2e tests
- [x] 1.2 A NACK for an untracked nonce only counts and records; e2e test

## 2. HTTP/2 between proxies

- [ ] 2.1 `plexus-mesh-h2` ALPN: client config offering both protocols for
  HTTP/1.1 clusters, inbound server config accepting both, egress unchanged
- [ ] 2.2 Client: HTTP/2 sender per meshed endpoint with HTTP/1.1 fallback,
  request rewriting, `plexus_upstream_connections_total`; unit tests
- [ ] 2.3 Server: serve `plexus-mesh-h2` connections as HTTP/2, checks per
  connection or per request, HTTP/1.1 to the application, revocation
- [ ] 2.4 `plexus-echo tally --concurrency`

## 3. Verification and delivery

- [ ] 3.1 Integration tests for the HTTP/2 scenarios, including peers that
  offer only `plexus-mesh`
- [ ] 3.2 Kind check: concurrent requests from the client to echo share one
  connection per echo sidecar
- [ ] 3.3 README; record evidence for every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence
