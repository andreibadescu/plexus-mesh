# Tasks: ingress gateway and token hardening

## 1. API and model

- [x] 1.1 `Gateway` CRD, `TrafficRoute.gateways` and `JwtIssuer.allowMissingExpiry`;
  regenerate `deploy/crds.yaml`
- [x] 1.2 Proto: gateway listener kind and `allow_missing_expiry`; model with
  gateways, gateway workloads and local gateway proxies; `https` ports as TCP

## 2. Token hardening

- [x] 2.1 `plexus-identity::jwt`: required expiry, `iat` check and tokens without
  a subject; unit tests
- [x] 2.2 Request principal patterns resolved against the trusted issuers; unit tests

## 3. Control plane

- [x] 3.1 Translate gateways: listeners, route tables and no capture; unit tests
- [x] 3.2 Kubernetes source, RBAC and the injector's gateway mode; unit tests

## 4. Proxy

- [x] 4.1 Gateway listeners with TLS credentials from the certificate directory,
  reload, and rejection while they are missing
- [x] 4.2 Request checks and forwarded headers at gateways, sharing the inbound
  per-request check

## 5. Verification and delivery

- [x] 5.1 Integration tests for every gateway and token scenario
- [x] 5.2 `deploy/plexus-ingress.yaml` and kind checks for the ingress gateway
- [x] 5.3 README gateway section, security notes and roadmap; record evidence for
  every scenario below

## Verification runs

Run on 2026-12-15. Unit and integration tests: `scripts/dev ./check` (48 passed in
`plexus-e2e`, 20 in `plexus-control`, 17 in `plexus-proxy`, 14 in
`plexus-identity`). Kubernetes checks: `test/kind/run.sh` at
`9c5ad9014d02ff40f2ea588e5110297aa8bbfda7`, image archive SHA-256
`ae0e200aa353145a47e1935dab90d139f5b5d97971738338315bdac235864806`, 13 passed.
Evidence rows stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Gateway listeners and routes reach only gateway proxies | unit translate gateway_listeners_and_routes_reach_only_gateway_proxies | the gateway proxy got public/http on 8080 and public/https on 8443 with shop-cert and no 15001 or 15006 listener, the sidecar with the same labels got only the capture listeners, the mesh virtual host for shop kept only its default route, a proxy claiming the gateway pod with another account got no gateway listener
- PASS | Routes bind only where the Gateway admits them | unit translate routes_bind_only_where_the_gateway_admits_them | gateway port 8080 served shop.example.com, api.example.org, dup.example.org and local.example.org but not blocked.example.net or the routes from team and with a short name from demo, shop.example.com kept a-first's cluster, b-second's 8080 listener and the HTTPS listeners without a valid credential were skipped
- PASS | Gateway routes requests by host to mesh services over mTLS | e2e gateway_routes_requests_by_host_to_mesh_services_over_mtls | shop.example.com got 200 from api with x-forwarded-proto http and x-forwarded-for 127.0.0.1, or 203.0.113.7, 127.0.0.1 when the client sent one, other.example.com got 404, two Host headers got 400, an absolute-form request reached api with its authority as Host, the api proxy counted mTLS connections from spiffe://cluster.local/ns/edge/sa/ingress
- PASS | HTTPS listener terminates TLS and picks up a rotated certificate | e2e https_listener_terminates_tls_and_picks_up_a_rotated_certificate | 200 over TLS trusting the first CA and the second CA refused, after the files changed new connections presented the second CA's certificate within about 5 s and the first CA was refused, an unparseable replacement kept the second certificate
- PASS | Missing credential is rejected until it appears | e2e missing_credential_is_rejected_until_it_appears | plexus_config_nacks_total rose and last_nack named late-cert, the version and the HTTP listener stayed, HTTPS got 200 within 10 s after the files were written and the version changed
- PASS | Gateway checks tokens and request rules | e2e gateway_checks_tokens_and_request_rules | /public/a got 200, /private and /public/../private got 403, a forged token got 401, /public%2F..%2Fprivate got 400, api saw none of these, /private with the admin token got 200, plexus_jwt_rejected_total and plexus_authz_denied_total counted on public/http
- PASS | Gateway pods get proxy settings without capture | unit inject gateway_pods_get_proxy_settings_without_capture | no init container, image auto became plexus-proxy:dev and an explicit image was kept, the control plane settings replaced the pod's own PLEXUS_CONTROL_PLANE while PLEXUS_CERT_DIR stayed, the token volume with the plexus audience was mounted, a second injection and a pod without plexus-proxy were left alone
- PASS | Gateway objects and gateway pods build the model | unit kube_source gateways_and_gateway_pods_build_the_model | the Gateway kept selector app ingress, routeNamespaces demo and both listeners with shop-cert, the annotated pod was a gateway workload, its endpoint was not a mesh endpoint and its https port was TCP
- PASS | Ingress gateway serves HTTP and HTTPS in kind | kind ingress_gateway check | curl from the VM got 5 of 5 200 v1 over HTTP and over HTTPS with the self-signed certificate, 404 for other.example.com, the echo v1 proxy counted an mTLS connection from spiffe://cluster.local/ns/plexus-ingress/sa/plexus-ingress
- PASS | Gateway checks tokens in kind | kind gateway_tokens check | over HTTPS 3 of 3 got 200 on /public/a, 403 on /private, 200 on /private with the admin token and 401 with a token signed by another key
- PASS | Tokens without an expiry or issued in the future are refused | unit jwt expiry_issue_time_and_subject_are_checked and translate http_ports_and_jwt_issuers_reach_the_selected_proxy | a token without exp gave MissingExpiry, iat 120 s ahead gave NotYetValid and 30 s ahead passed, allowMissingExpiry accepted the token without exp but not the future iat, the option reached the PXDS issuer and the proxy's issuer
- PASS | Tokens without a subject carry no request principal | unit jwt tokens_without_a_subject_have_none and authz tokens_without_a_subject_match_no_request_principal | tokens with a missing or empty sub verified without a subject, rules listing `<issuer>/*` and `*` refused such a request and admitted a token with sub a
- PASS | Request principals name one issuer | unit authz request_principals_name_one_issuer | with issuers `https://a` and `https://a/b`, `https://a/b/admin` matched admin of `https://a/b` and not b/admin of `https://a`, `https://a/*` stayed within `https://a`, with only `https://a` trusted it matched b/admin, `*/admin` matched the joined form
- PASS | Ports named https are treated as TCP | unit model protocol_detection and kube_source gateways_and_gateway_pods_build_the_model | https, https-web and appProtocol https were TCP, http, http-web, grpc and http2 stayed HTTP
