# Tasks: HTTP/2 between proxies

## 1. Control plane fixes

- [x] 1.1 Mesh endpoints of services whose clusters a scoped proxy keeps;
  unit and e2e tests
- [x] 1.2 A NACK for an untracked nonce only counts and records; e2e test

## 2. HTTP/2 between proxies

- [x] 2.1 `plexus-mesh-h2` ALPN: client config offering both protocols for
  HTTP/1.1 clusters, inbound server config accepting both, egress unchanged
- [x] 2.2 Client: HTTP/2 sender per meshed endpoint with HTTP/1.1 fallback,
  request rewriting, `plexus_upstream_connections_total`; unit tests
- [x] 2.3 Server: serve `plexus-mesh-h2` connections as HTTP/2, checks per
  connection or per request, HTTP/1.1 to the application, revocation
- [x] 2.4 `plexus-echo tally --concurrency`

## 3. Verification and delivery

- [x] 3.1 Integration tests for the HTTP/2 scenarios, including peers that
  offer only `plexus-mesh`
- [x] 3.2 Kind check: concurrent requests from the client to echo share one
  connection per echo sidecar
- [x] 3.3 README; record evidence for every scenario below

## Verification runs

Run on 2026-12-15 at `0b18e485aac286f2295b266187425bee13946268`. Unit and
integration tests: `scripts/dev ./check` (79 passed in `plexus-e2e`, 29 and 1
in `plexus-control`, 26 in `plexus-proxy`, 16 in `plexus-identity`, 7 in
`plexus-api`). Kubernetes checks: `test/kind/run.sh`, image archive SHA-256
`e3d29e208dc4d43fc22d05a971fcdf755521faa07e62a5224f46eb3818618723`, 20 passed.
Against the code before this change, the evicted-NACK test got a complete
config (nonce 19) within 7 seconds, and the route-target test saw the captured
connection arrive as plaintext with no mesh endpoint in the client's config.
Evidence rows stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Concurrent requests share one HTTP/2 connection | e2e concurrent_requests_share_one_http2_connection | 20 GETs at once with a 300 ms delay all answered 200 api with at most 20 in flight at the application, which saw HTTP/1.1 and the Host `api.demo:8080`; the server proxy accepted 1 mTLS connection from sa/client and counted 20 requests on `inbound`, and the client counted `plexus_upstream_connections_total{protocol="http2"}` 1 and no `http1`
- PASS | A server proxy without HTTP/2 gets HTTP/1.1 | e2e a_server_proxy_without_http2_gets_http1 and unit http2_between_proxies_is_negotiated_only_when_both_offer_it | an inbound listener accepting only `plexus-mesh` answered 20 of 20 requests (two bursts of 10) over 10 connections that all negotiated `plexus-mesh`, and the client counted 10 `http1` connections and no `http2`; in the unit test a client offering both protocols agreed on `plexus-mesh` with that server config and on `plexus-mesh-h2` with the inbound one
- PASS | A client proxy without HTTP/2 is still served | e2e a_client_proxy_without_http2_is_still_served and unit http2_between_proxies_is_negotiated_only_when_both_offer_it | a client with the `plexus-mesh`-only config and sa/client's certificate got 3 of 3 answers 200 api over HTTP/1.1, and the server proxy counted 3 mTLS connections from sa/client; the inbound config chose `plexus-mesh` for that offer
- PASS | Requests between proxies are checked one by one over HTTP/2 | e2e requests_between_proxies_are_checked_one_by_one_over_http2 | with an ALLOW rule for sa/client on `/public/*`, GET /public/a answered 200 api and GET /private 403 access denied over the same HTTP/2 connection (client `http2` 1, server accepted 1), and the application got 1 request
- PASS | Revoked access closes HTTP/2 connections between proxies | e2e revoked_access_closes_http2_connections_between_proxies | a request held open by a 5 s delay ended with 502 44 ms after a DENY policy for sa/client was written, the next request got 502, the application saw no request after the change and `plexus_authz_denied_total{listener="inbound"}` was 2
- PASS | Requests that HTTP/2 cannot carry use HTTP/1.1 | unit requests_that_http2_cannot_carry_keep_http1 | CONNECT, `OPTIONS *`, two Host headers, `bad host` and `user@echo` gave no HTTP/2 target; GET /a?b=1 with Host `echo.demo:8080` became `http://echo.demo:8080/a?b=1`, a missing or empty Host became `upstream`, and the rewritten request was HTTP/2 without Host and kept its other headers
- PASS | Gateways reach sidecars over HTTP/2 | e2e gateways_reach_sidecars_over_http2 | 10 requests at once to the gateway's HTTP listener answered 200 api over HTTP/1.1 at the application; the gateway counted 1 `http2` upstream connection and no `http1`, and the api proxy 1 mTLS connection from the gateway's identity
- PASS | HTTP/2 between proxies in kind | kind HTTP/2 between proxies check | 40 requests 20 at a time with a 200 ms delay answered 34 v1 and 6 v2, all 200; echo-v1 and echo-v2 each stayed at 1 mTLS connection from sa/client (1 -> 1), and the client sidecar counted 1 `http2` connection per echo subset cluster and no `http1`; earlier, 220 requests of the split and mTLS checks had used that single connection on echo-v1
- PASS | A route target outside the scope keeps mTLS to its pods | unit a_route_target_outside_the_scope_keeps_its_mesh_endpoints and e2e a_route_target_outside_the_scope_keeps_mtls_to_its_pods | scoped to `./echo` with a route to backup, the config held backup's pod `10.0.0.2:9080` as a mesh endpoint with sa/backup (not web's pod), which the proxy also lists as a service endpoint; in PERMISSIVE mode a captured GET to backup's pod answered 200 backup and the server proxy counted 1 mTLS connection from sa/client and no plaintext one
- PASS | A rejection of an evicted response changes nothing else | e2e a_rejection_of_an_evicted_response_changes_nothing_else | after 18 unanswered responses, a NACK of nonce 1 brought no response within 7 s, `plexus_control_nacks_total` went from 0 to 1 and `/debug/proxies` showed last_nack with an empty version; after the ACK of nonce 18 the next change came as a delta on that version with echo's cluster
