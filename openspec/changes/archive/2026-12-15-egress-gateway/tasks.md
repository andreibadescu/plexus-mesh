# Tasks: egress gateway

## 1. API and model

- [x] 1.1 `ExternalService` CRD, `EGRESS` Gateway listeners and
  `AccessRule.hosts`; regenerate `deploy/crds.yaml`
- [x] 1.2 Proto: external destinations, outbound policy, egress listener, capture
  destination and rule hosts; model with outbound policy, workload readiness and
  local capture listeners
- [x] 1.3 Kubernetes source and RBAC for ExternalServices and pod readiness;
  unit tests

## 2. Control plane

- [x] 2.1 Translate the registry, gateway clusters, egress listeners, the
  outbound policy and capture listeners; unit tests

## 3. Proxy

- [x] 3.1 Config conversion and host conditions in access policies; unit tests
- [x] 3.2 Host name reading from HTTP and TLS; unit tests
- [x] 3.3 Capture of external destinations through a gateway or directly, and
  the registry-only policy
- [x] 3.4 Egress listeners: mTLS, CONNECT tunnels and policy checks
- [x] 3.5 Gateway request timeout and its setting

## 4. Verification and delivery

- [x] 4.1 TLS serving and TLS requests in `plexus-echo`
- [x] 4.2 Integration tests for every local scenario
- [x] 4.3 `deploy/plexus-egress.yaml` and kind checks for egress and the
  registry-only policy
- [x] 4.4 README egress section, outbound policy, request timeout and security
  notes; record evidence for every scenario below

## Verification runs

Run on 2026-12-15. Unit and integration tests: `scripts/dev ./check` (57 passed in
`plexus-e2e`, 22 in `plexus-control`, 23 in `plexus-proxy`, 14 in
`plexus-identity`). Kubernetes checks: `test/kind/run.sh` at
`61e0fc2ca00d804a785ba2f3f17d9b1197d2be76`, image archive SHA-256
`e9a296d2712f788458b7b9e7b5c096ab1917b0e9abeae5d26536e133ef7d3724`, 16 passed.
The first two kind runs failed only the TLS part of the egress check: clap read
the PEM passed to `--ca-pem` as an option (fixed in `a87b04a`), then rustls
refused the self-signed CA certificate that openssl made for the server (fixed
in `00955d7`, where all 16 passed before the last proxy change). Evidence
rows stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Host conditions match requests and tunnels | unit authz host_conditions_match_requests_and_tunnels | `api.example.com` matched the Host `API.Example.com:8080` once normalized, `*.example.org` matched a.b.example.org and not example.org, evilexample.org or an empty host, tunnels to API.EXAMPLE.COM were admitted and to other.example.com refused, `*` admitted any host, an ALLOW rule with a path admitted no tunnel, a DENY rule with a path refused tunnels to api.example.com and not to other.example.com, and on connections an ALLOW rule with hosts refused and a DENY rule with hosts refused
- PASS | Egress listeners and gateway clusters follow ExternalServices | unit translate egress_listeners_and_gateway_clusters_follow_external_services | the gateway proxy got only egress/tunnels on 15443 listing api.example.com:443 TLS and api.example.com:80 HTTP, not other.example.org (not served) or blocked.example.com (team not admitted), and the second EGRESS listener was skipped; sidecars got seven destinations through `egress|plexus-egress/egress`, except direct.example.com with 203.0.113.7 and no cluster and lost.example.com through `egress|shop/missing`, which had no endpoints; the gateway cluster held only the ready gateway pod 10.0.0.20:15443 with spiffe://cluster.local/ns/plexus-egress/sa/egress; a bad host, a trailing dot, a bad address and the later service for api.example.com:443 were skipped; REGISTRY_ONLY and the capture listener's original destination reached the proxy config
- PASS | Egress gateway tunnels admitted destinations | e2e egress_gateway_tunnels_admitted_destinations | HTTP for api.example.com got 200 external and TLS with server name api.example.com got 200 external-tls verified against the test CA, the gateway counted one ok tunnel for each port with peer spiffe://cluster.local/ns/demo/sa/client, the sidecar counted the HTTP one on to-http, and the external servers saw 2 requests
- PASS | Egress gateway refuses other tunnels | e2e egress_gateway_refuses_other_tunnels | sa/other's connection closed before a reply and was counted as denied, with plexus_authz_denied_total 1 on egress/tunnels, CONNECT unlisted.example.com:443 got 404, GET got 405, a TLS client without a certificate got no reply, the external servers saw no request, and an open tunnel closed once a policy admitting only other.example.com was applied
- PASS | Gateway requests without a route timeout are bounded | e2e gateway_requests_without_a_route_timeout_are_bounded | with a 1 s gateway request timeout and a backend that answered after 2 s, the route without timeout got 504 after 1.004 s and the route with a 3 s timeout got 200 api after 2.009 s
- PASS | ExternalService objects and pod readiness build the model | unit kube_source external_services_and_pod_readiness_build_the_model | the model kept host api.example.com, ports 443 TLS and 80 HTTP, address 203.0.113.7 and egress gateway plexus-egress/egress, and only egress-1 was ready, not the pods with Ready False, being deleted or without conditions
- PASS | Egress gateway carries external traffic in kind | kind egress_gateway check | through the egress gateway sa/client got 5 of 5 200 external over HTTP and 5 of 5 200 external-tls over TLS verified against the test CA, the gateway counted 5 HTTP and 5 TLS tunnels from sa/client, and sa/intruder got 5 errors, counted as 5 denials
- PASS | External services without a gateway are reached directly | e2e external_services_without_a_gateway_are_reached_directly | direct.example.com got 200 external, the sidecar counted an ok connection for direct.example.com on the server's port, and the gateway's metrics did not mention it
- PASS | Host names are read from the first request or the TLS server name | unit egress host_names_are_read_from_the_first_request_or_the_tls_server_name and host_values_are_normalized | the Host `API.Example.com:8080` and absolute-form targets gave api.example.com, two Host headers, a differing authority, no Host, an IPv6 literal, CONNECT, the HTTP/2 preface and SSH bytes gave none, a ClientHello for API.example.com gave api.example.com and one without a server name gave none, half a ClientHello or request head waited for more bytes, and an oversized record gave none
- PASS | Registry-only sidecars refuse unregistered destinations | e2e registry_only_sidecars_refuse_unregistered_destinations | under ALLOW_ANY an unknown TCP echo and an unregistered host answered; with REGISTRY_ONLY the unknown address did not echo and the unregistered host's connection closed, each counted once in plexus_outbound_blocked_total on to-unknown and to-http, direct.example.com got 200 external, and the service endpoint echoed
- PASS | Registry-only mesh refuses unregistered destinations in kind | kind registry_only check | other.example.com at the external server got 3 of 3 200 external before and 3 errors after the control plane restarted with PLEXUS_OUTBOUND_POLICY=registry-only, api.example.com through the gateway and echo.demo each got 3 of 3 200, and the client sidecar counted 4 in plexus_outbound_blocked_total
