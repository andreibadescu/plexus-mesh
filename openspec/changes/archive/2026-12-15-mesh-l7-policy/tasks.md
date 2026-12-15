# Tasks: request-level policy and JWT authentication

## 1. API and model

- [x] 1.1 CRD fields for request conditions and the `JwtPolicy` CRD; regenerate `deploy/crds.yaml`
- [x] 1.2 Proto: request fields in `AccessRule` and `AccessSource`, `http_ports` and
  `jwt_issuers` in `InboundPolicy`; model with pod addresses, local inbound protocol
  and JWT policies

## 2. JWT verification

- [x] 2.1 `plexus-identity::jwt`: key set parsing and token verification on `ring`; unit tests
- [x] 2.2 `plexus-echo mint-jwt` and a library helper that signs ES256 tokens with a
  generated key

## 3. Control plane

- [x] 3.1 Translate request fields, JWT issuers and HTTP ports; unit tests
- [x] 3.2 Kubernetes source: watch `JwtPolicy`, pod addresses; RBAC; unit test

## 4. Proxy

- [x] 4.1 Rule matching with request fields and fail-closed per-connection semantics;
  path normalization; unit tests
- [x] 4.2 Per-request inbound serving: JWT, authorization, forwarding, metrics, re-checks

## 5. Verification and delivery

- [x] 5.1 Integration tests for every request and JWT scenario
- [x] 5.2 Kind: JWT and request-level policy checks on `echo`
- [x] 5.3 README policy section and roadmap; record evidence for every scenario below

## Verification runs

Run on 2026-12-15. Integration tests: `scripts/dev ./check` (44 passed in
`plexus-e2e`). Kubernetes checks: `test/kind/run.sh` with image archive SHA-256
`82595e3ff18b74cc57c3a885f0f951629a8894cc807ac606f90faeb5a17704f9`, 11 passed.
Evidence rows stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Path and method conditions admit only matching requests | e2e path_and_method_conditions_admit_only_matching_requests | GET /public/a got 200, POST /public/a and GET /private got 403, app saw 1 request, plexus_authz_denied_total and inbound 403 requests at least 2
- PASS | Header conditions match request headers | e2e header_conditions_match_request_headers | x-tenant a and bx got 200, x-tenant c and no header got 403
- PASS | DENY with a path condition refuses only matching requests | e2e deny_with_path_condition_refuses_only_matching_requests | /admin/users got 403, / got 200 for sa/client and sa/other
- PASS | Paths are normalized before matching | e2e paths_are_normalized_before_matching and unit inbound_http paths_are_normalized | /public/../admin, //admin and /%61dmin got 403, /public%2F..%2Fadmin got 400, the app saw /public/~user/a?x=1 for /public/./%7Euser//a?x=1
- PASS | Request fields fail closed on connections that are not checked per request | unit authz request_fields_fail_closed_without_request_details | per connection an ALLOW rule with paths admitted nothing, DENY with paths refused sa/other only, DENY with requestPrincipals refused every peer
- PASS | Open connections are re-checked when request checks start | e2e open_connections_are_rechecked_when_request_checks_start | the open keep-alive relay was closed after the DENY /blocked policy applied, a new connection got 403 on /blocked and 200 on /
- PASS | Valid token sets the request principal | e2e valid_token_sets_the_request_principal | token for alice got 200, token for bob and no token got 403
- PASS | Invalid tokens are rejected with 401 | e2e invalid_tokens_are_rejected_with_401 | expired, other-key, wrong-audience and unknown-issuer tokens got 401 with www-authenticate, app saw 0 requests, plexus_jwt_rejected_total 4
- PASS | Requests without a token pass unless a rule requires one | e2e requests_without_a_token_pass_unless_a_rule_requires_one | no token, valid token and a Basic credential got 200, a token from another key got 401
- PASS | Token verification checks algorithm, key, issuer, audience and time | unit jwt rfc_examples_verify, algorithms_keys_and_claims_are_checked and key_sets_are_validated | RFC 7515 RS256 and ES256 verified, none, HS256, unknown kid, mismatched key, crit, tampered, wrong audience, nbf and expiry beyond 60 s were refused
- PASS | Request conditions and JWT work in kind | kind request_policy check | sa/client 5 of 5 got 200 on /public/a and 403 on /private, 200 with the admin token and 401 with a forged token, intruder 5 of 5 got 403
- PASS | JwtPolicy objects and pod addresses build the model | unit kube_source jwt_policies_and_pod_addresses_build_the_model | the workload got address 10.244.0.8, the JwtPolicy kept namespace, selector, issuer, audiences and key set
- PASS | HTTP ports and JWT issuers reach the selected proxy | unit translate http_ports_and_jwt_issuers_reach_the_selected_proxy | api got http_ports [8081], issuers users then ops with the broken set dropped, uppercase methods and lowercase header names, a spoofed account got no ports
