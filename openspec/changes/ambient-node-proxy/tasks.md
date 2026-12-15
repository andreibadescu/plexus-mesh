# Tasks: Ambient node proxy

## 1. Folded fixes

- [x] 1.1 Trailers: keep `Trailer`, pass `TE: trailers` to HTTP/1.1 hops,
  drop `Connection` before HTTP/2 between proxies; e2e tests
- [x] 1.2 Absolute-form authority in `h2_target`; unit test
- [x] 1.3 Stream limit and keep-alive pings on the inbound HTTP/2 server
  between proxies; e2e tests

## 2. Control plane

- [x] 2.1 API: `Node.role`, `Node.node_name`, `ProxyConfig.ambient_workloads`,
  pod fields in `SignRequest`
- [x] 2.2 Model and auth: ambient workloads with their node, node-bound
  tokens in local mode
- [x] 2.3 Node and ambient workload streams, certificates for a node's
  ambient pods; L4 translation; unit and e2e tests

## 3. Node proxy

- [x] 3.1 Dial from a source address in every connect path of a proxy state
- [x] 3.2 Node proxy: workload list, per-workload state, outbound, inbound
  and same-node paths, admin
- [x] 3.3 E2E tests for the data path scenarios

## 4. Verification and delivery

- [x] 4.1 README; record evidence for every scenario below

## Verification runs

Run on 2026-12-15 at `8de6c21e0860ee6af97c101071dc73a82f4d2145`:
`scripts/dev ./check` (95 passed in `plexus-e2e`, 30 and 1 in
`plexus-control`, 26 in `plexus-proxy`, 16 in `plexus-identity`, 7 in
`plexus-api`). No Kubernetes check: capture and the kind check belong to
`ambient-capture`. With `Trailer` stripped again as before this change, both
trailer tests failed with the application seeing `x-req=none`. Pods are
loopback aliases (127.0.0.11 and 127.0.0.12 on node a, 127.0.0.21 on node b),
and node listeners have a fixed original destination. Evidence rows stay on
one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | A node proxy gets its node's ambient workloads | e2e a_node_proxy_gets_its_node_s_ambient_workloads | node a served exactly client-0 (127.0.0.11, sa/client) and other-0 (127.0.0.12, sa/other), not web-0 (not ambient) or api-0 (node b); `/debug/proxies` showed 3 streams on node a (node, client, other); after other-0 left the mesh file node a served only client-0, a connection from 127.0.0.12 was closed and counted in `plexus_node_unknown_connections_total{listener="outbound"}` 1, and other's stream disappeared
- PASS | Only the node proxy of a pod's node acts for it | e2e only_the_node_proxy_of_a_pod_s_node_acts_for_it | node a's token got a certificate with `spiffe://cluster.local/ns/demo/sa/client` and an ambient workload and a node config; certificate and workload config requests got PermissionDenied from node b's token, for non-ambient web-0, for an unknown pod, with client's own token, with a plexus-node token bound to no node and with plexus-node of namespace demo; a node stream with client's token and a sidecar stream for namespace demo with node a's token were also refused
- PASS | Ambient workloads get an L4 config | unit ambient_workloads_get_an_l4_config | with capture on, a TrafficRoute, a JwtPolicy and a path rule, api-1's ambient config had no listeners or route tables, VIP ports 80 and 5432 as TCP to `outbound|80||api.shop.svc.cluster.local` and `outbound|5432||...`, no HTTP ports or JWT issuers, its one access policy and mesh endpoints, and port 8080 not checked per request (the sidecar config of the same pod had listeners, route tables and HTTP port 8080); node a's config listed alpha/job-1 and shop/api-1 only
- PASS | An ambient workload reaches a sidecar over mTLS | e2e an_ambient_workload_reaches_a_sidecar_over_mtls | a GET from 127.0.0.11 through node a answered HTTP/1.1 200 `side`, and the sidecar counted 1 inbound mTLS connection from sa/client and no plaintext one
- PASS | A sidecar reaches an ambient workload over mTLS | e2e a_sidecar_reaches_an_ambient_workload_over_mtls | 3 GETs through the client sidecar answered 200 `api` with `x-echo-protocol: HTTP/1.1`; node b counted inbound mTLS connections from sa/client, and the sidecar counted `http1` upstream connections and no `http2`
- PASS | Ambient workloads on two nodes keep the client address | e2e ambient_workloads_on_two_nodes_keep_the_client_address | client-0 on node a got `api 127.0.0.11 hi` from the application behind node b, which counted 1 inbound mTLS connection from sa/client and no plaintext one
- PASS | Ambient workloads on one node connect without TLS | e2e ambient_workloads_on_one_node_connect_without_tls | with other's policy admitting only sa/api, client-0's connection to other-0 was closed and the application saw none; after admitting sa/client it answered `other 127.0.0.11 hi`, node a counted the connections as `mtls="local"` from sa/client and no TLS handshakes
- PASS | Access policies apply at the node proxy | e2e access_policies_apply_at_the_node_proxy | with ALLOW sa/client on the application port and an ALLOW rule for paths only, client-0 got `api 127.0.0.11 hi`, other-0 was closed with the application still at 1 connection and `plexus_authz_denied_total{listener="inbound"}` 1; with both policies naming only paths, client-0 was closed too and the application saw no new connection
- PASS | Plaintext to an ambient workload follows its mTLS mode | e2e plaintext_to_an_ambient_workload_follows_its_mtls_mode | a plaintext client was refused in STRICT mode (`mtls="rejected"` 1, application at 0 connections) and got `api 127.0.0.1 hi` in PERMISSIVE mode, counted as `mtls="false"`
- PASS | Revoked access closes connections at the node proxy | e2e revoked_access_closes_connections_at_the_node_proxy | an open connection from client-0 that had answered `api 127.0.0.11 hi` was closed within 5 s of a DENY policy for sa/client, node b counted it in `plexus_authz_denied_total`, and the next connection was refused
- PASS | Unknown sources and destinations are closed | e2e unknown_sources_and_destinations_are_closed | connections from 127.0.0.99 and from non-ambient 127.0.0.13 were closed (node a `plexus_node_unknown_connections_total{listener="outbound"}` 2), one for 127.0.0.98 at node b was closed (`listener="inbound-nobody"` 1), the application saw no connection and node b counted no TCP connection
- PASS | Services and unknown destinations from an ambient workload | e2e services_and_unknown_destinations_from_an_ambient_workload | a connection for VIP 10.96.0.21:80 (an HTTP service) answered `api 127.0.0.11 hi` over mTLS (node b mTLS from sa/client 1, node a `outbound-vip` mTLS 1); an unregistered address answered `ext 127.0.0.11 hi`; with REGISTRY_ONLY it was closed, the address saw no new connection and `plexus_outbound_blocked_total{listener="outbound-ext"}` counted it
- PASS | Trailers cross HTTP/2 between proxies to an HTTP/1.1 application | e2e trailers_cross_http2_between_proxies_to_an_http1_application | a chunked POST with `Trailer: x-req`, trailer `x-req: 1` and `TE: trailers` answered 200 with body `x-req=1 te=Some("trailers")` and response trailer `x-resp: ok`; the client counted 1 `http2` upstream connection
- PASS | Trailers cross an HTTP/1.1 upstream | e2e trailers_cross_an_http1_upstream | the same request to a plaintext HTTP/1.1 endpoint answered `x-req=1 te=Some("trailers")` with trailer `x-resp: ok` over 1 `http1` upstream connection
- PASS | An absolute-form request keeps its authority over HTTP/2 | unit requests_that_http2_cannot_carry_keep_http1 and e2e an_absolute_form_request_keeps_its_authority_over_http2 | `http://echo.demo:8080/a` without Host and `http://echo.demo/a?b` with Host `other:9` got their own authorities; through two proxies over 1 `http2` connection, `GET http://api.demo:8080/x` without Host and with Host `other.example:9` both answered 200 from an application that required Host `api.demo:8080`
- PASS | Streams between proxies are limited per connection | e2e streams_between_proxies_are_limited_per_connection | with a server limit of 4 streams and an open connection, 12 concurrent GETs with a 300 ms delay all answered 200 over 1 `http2` connection, and the application had at most 4 in flight
- PASS | A silent peer is disconnected | e2e a_silent_peer_is_disconnected | with a 300 ms keep-alive interval and timeout, a client that negotiated `plexus-mesh-h2`, sent the preface and SETTINGS and then answered nothing was disconnected within 3 s; with the default 30 s the same client was still connected after 2 s
