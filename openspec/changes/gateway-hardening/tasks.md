# Tasks: gateway hardening

## 1. Request checks

- [x] 1.1 Refuse targets that are not paths and paths with `;` or `%3B` in the
  shared request check; unit tests
- [x] 1.2 Host rules (one Host, authority as Host) in the shared request check,
  before the access policies, for gateways and ports checked per request
- [x] 1.3 Header conditions: combined value for ALLOW, lines, elements and
  combined value for DENY; unit tests

## 2. Gateway connections

- [ ] 2.1 Gateway settings `PLEXUS_GATEWAY_IDLE_SECONDS` and
  `PLEXUS_GATEWAY_MAX_CONNECTIONS` in `ProxyOptions` and the CLI
- [ ] 2.2 Idle timeout per gateway connection from requests in progress
- [ ] 2.3 Connection cap per gateway listener and
  `plexus_connections_overflow_total`

## 3. Verification and delivery

- [ ] 3.1 Integration tests for every local scenario
- [ ] 3.2 Kind check for the gateway limits
- [ ] 3.3 README gateway section, security notes and settings; record evidence
  for every scenario below

## Evidence
