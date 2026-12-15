# Tasks: gateway hardening

## 1. Request checks

- [x] 1.1 Refuse targets that are not paths and paths with `;` or `%3B` in the
  shared request check; unit tests
- [x] 1.2 Host rules (one Host, authority as Host) in the shared request check,
  before the access policies, for gateways and ports checked per request
- [x] 1.3 Header conditions: combined value for ALLOW, lines, elements and
  combined value for DENY; unit tests

## 2. Gateway connections

- [x] 2.1 Gateway settings `PLEXUS_GATEWAY_IDLE_SECONDS` and
  `PLEXUS_GATEWAY_MAX_CONNECTIONS` in `ProxyOptions` and the CLI
- [x] 2.2 Idle timeout per gateway connection from requests in progress
- [x] 2.3 Connection cap per gateway listener and
  `plexus_connections_overflow_total`

## 3. Verification and delivery

- [x] 3.1 Integration tests for every local scenario
- [x] 3.2 Kind check for the gateway limits
- [x] 3.3 README gateway section, security notes and settings; record evidence
  for every scenario below

## Verification runs

Run on 2026-12-15. Unit and integration tests: `scripts/dev ./check` (52 passed in
`plexus-e2e`, 20 in `plexus-control`, 19 in `plexus-proxy`, 14 in
`plexus-identity`). Kubernetes checks: `test/kind/run.sh` at
`4dacffb1c1b8144af3fbb861826b8c1cabd01a7a`, image archive SHA-256
`7d800f1ed49cfd66b2305ea7d7cbc5cddfb9313140be8e67435b61b7302ed705`, 14 passed.
Without the request check changes, the new request tests failed: CONNECT got 404
at the gateway, two Host headers got 200 there, and `/admin;x` got 403 instead of
400 on the checked port. Evidence rows stay on one line each so that `./flow` can
parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Idle gateway connections are closed | e2e idle_gateway_connections_are_closed | with a 1 s idle timeout a silent connection was closed after 1.004 s and one with partial request headers after 1.002 s, both with no bytes, an HTTP/1.1 keep-alive connection after its 200 after 1.014 s, an HTTP/2 connection after its 200 after 1.003 s, and a request whose response took 2 s got 200
- PASS | Gateway listeners cap open connections | e2e gateway_listeners_cap_open_connections | with a cap of 2 and two keep-alive connections that got 200, a third connection was closed without a reply within 40 µs, plexus_connections_overflow_total for public/http was 1, the second connection still got 200, and after the first closed a new connection got 200
- PASS | Gateway limits hold in kind | kind gateway_limits check | through the HTTP node port, `OPTIONS *` got 400 and GET /public;x got 400, and a connection that stopped in the middle of its request headers was closed after 30 s with 0 bytes
- PASS | Gateway refuses requests that are not for a path | e2e gateway_refuses_requests_that_are_not_for_a_path | CONNECT, `OPTIONS *`, /public;x, /public/..;/private and /public%3Bx got 400, api saw none of them, and /public got 200
- PASS | Ambiguous requests get 400 on ports checked per request | e2e ambiguous_requests_get_400_on_ports_checked_per_request and unit inbound_http paths_with_parameters_and_other_targets_are_refused | /admin;x, /public/..;/admin, /a%3Bb, `OPTIONS *`, CONNECT and two Host headers got 400 and the app saw none, `GET http://blocked.example/` with Host api.demo:8080 got 403 from the DENY rule on host blocked.example, `GET http://api.demo:8080/a` with Host blocked.example got 200 and the app saw Host api.demo:8080 and path /a, normalize_path refused `;`, `%3B`, `%3b`, `*`, an empty path and `a`, and kept `%3A`
- PASS | Repeated header lines cannot satisfy ALLOW or evade DENY | unit authz repeated_header_lines_cannot_satisfy_allow_or_evade_deny and request_fields_match_methods_paths_headers_and_principals | an ALLOW for x-tenant a admitted one line a and refused lines a and a, a and b, b and a, an ALLOW for "a, b" admitted lines a and b, `Mozilla/*` admitted a user-agent with commas, a DENY for x-role admin admitted user and no header and refused admin, "user, admin", "user,admin", lines user and admin, and lines admin and user
