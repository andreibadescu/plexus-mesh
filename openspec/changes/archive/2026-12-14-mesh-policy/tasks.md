# Tasks: access and mTLS policies

## 1. API and model

- [x] 1.1 CRD types `AccessPolicy` and `MtlsPolicy`; regenerate `deploy/crds.yaml`
- [x] 1.2 Proto: access policies in `InboundPolicy`; mesh model with workloads, policies,
  root namespace and local proxy labels

## 2. Control plane

- [x] 2.1 Selection of the mTLS mode and access policies per proxy; unit tests
- [x] 2.2 Kubernetes source: watch both CRDs, workloads from meshed pods; RBAC; unit test

## 3. Proxy

- [x] 3.1 Validated policy model and a pure `authorize` function; unit tests
- [x] 3.2 Enforce on the inbound listener after the handshake; denial metric

## 4. Verification and delivery

- [x] 4.1 Integration tests for ALLOW, DENY, selectors, ports and scoped mTLS modes
- [x] 4.2 Kind: ALLOW policy for `echo`, a meshed intruder pod is refused, the client still succeeds
- [x] 4.3 README policy section and examples; record evidence for every scenario below
- [x] 4.4 Close the reviewed risks: bind label lookup to the authenticated service account,
  subscribe to config changes before the first policy check, and require policy ports to be
  at least 1 in the CRD schema

## Verification runs

Run on 2026-12-14. Integration tests: `scripts/dev ./check` (36 passed in
`plexus-e2e`, two consecutive green runs). Kubernetes checks: `test/kind/run.sh`
with image archive SHA-256
`362db7f210bbd8f9354d647026e2166a54f58ee73291ce67a6630c8cbae2ec3e`, 10 passed.
Evidence rows stay on one line each so that `./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | ALLOW policy admits only the listed identity | e2e allow_policy_admits_only_listed_identity | sa/client got 200, sa/other got 502, app saw 1 request, plexus_authz_denied_total at least 1
- PASS | DENY policy overrides ALLOW | e2e deny_policy_overrides_allow | namespace ALLOW plus DENY for sa/other admitted sa/client and refused sa/other
- PASS | Policies apply only to selected workloads and ports | e2e policies_apply_only_to_selected_workloads_and_ports | a policy for app=other left api open, port 9999 rule refused, app port rule admitted
- PASS | Rule matching handles wildcards, namespaces and plaintext | unit authz wildcards_namespaces_and_plaintext and deny_wins_and_allow_nothing_denies | prefix, namespace and port rules match as specified, plaintext matches only identity-free rules
- PASS | Policy changes apply to open connections | e2e policy_changes_apply_to_open_connections | an open keep-alive connection failed after a policy that refuses it was applied
- PASS | AccessPolicy refuses another meshed identity in kind | kind intruder_refused check | intruder 5 of 5 got 502, client 5 of 5 got 200
- PASS | A proxy cannot borrow another workload's labels | unit translate claimed_pod_name_needs_the_matching_service_account | spoofed account got no policies for app=api and no local listeners, honest proxy got both
- PASS | Namespace STRICT overrides a PERMISSIVE mesh default | e2e namespace_strict_overrides_permissive_default | plaintext got 200, then was refused after the demo MtlsPolicy STRICT applied
- PASS | Workload PERMISSIVE overrides a STRICT namespace | e2e workload_permissive_overrides_strict_namespace | plaintext to the app=api workload got 200 in a STRICT namespace
- PASS | Mode and policy selection follows precedence | unit translate mtls_mode_and_access_policy_precedence | workload, namespace, root and default modes chosen in order, policies filtered and sorted
- PASS | Pod labels select policies in Kubernetes | unit kube_source pods_and_policies_build_the_model | meshed pod became a workload with labels, both policy kinds kept namespace and spec
