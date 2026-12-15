# Tasks: Ambient capture

## 1. Control plane

- [x] 1.1 TokenReview node claim; unit tests
- [x] 1.2 Refuse certificates without a pod and sidecar streams to node-bound
  node proxies; e2e test
- [x] 1.3 Ambient pods from the Kubernetes source (label, no sidecar or host
  network, address, not finished) as workloads and meshed endpoints; unit
  tests
- [x] 1.4 Ambient webhook entry: label and wait container; unit tests
- [x] 1.5 `plexus-ca-root` ConfigMap; RBAC

## 2. Node proxy

- [x] 2.1 Transparent listeners (original destination from the socket) and
  transparent connections
- [x] 2.2 Retire workloads: close their connections; e2e test
- [x] 2.3 Wait probe answer and `ambient-wait` command; e2e test
- [x] 2.4 Capture table and policy route, applied on each workload list;
  unit and e2e tests
- [x] 2.5 `node` command

## 3. Deployment and kind

- [x] 3.1 Proxy image with nftables and iproute2; `deploy/plexus-node.yaml`;
  webhook entry in `deploy/plexus-control.yaml`
- [x] 3.2 plexus image from a pinned commit, two-node kind cluster with plexus
- [x] 3.3 Ambient workloads and kind checks for the kind scenarios

## 4. Verification and delivery

- [x] 4.1 README; record evidence for every scenario below

## Verification runs

Run on 2026-12-15 at `f16cfea` with the kind check's `node_count` fix and the
README of the following commit: `scripts/dev ./check` (99 passed in
`plexus-e2e`, 37 and 1 in `plexus-control`, 27 in `plexus-proxy`, 16 in
`plexus-identity`, 7 in `plexus-api`), and `test/kind/run.sh`: passed=29
failed=0, the 20 earlier checks unchanged and 9 ambient checks, on a
control-plane node and a worker with plexus `c2ad7e2` (network policy on,
kube-proxy) as the CNI. The first kind run found the ambient Pods listed
before their ServiceAccounts; the second failed only "Ambient pods on two
nodes in kind", whose metric helper exited on a node proxy without TCP
samples yet (the call itself answered `200 10.244.0.5`). The nftables rules
were also loaded twice in a scratch container of the proxy image, and the
policy rule added and deleted. Evidence rows stay on one line each so that
`./flow` can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Pods of an ambient namespace become ambient workloads | unit ambient_pods_get_the_label_and_the_wait_container, pods_of_an_ambient_namespace_become_ambient_workloads; kind Node proxies capture their ambient pods in kind | the webhook added `plexus.dev/dataplane: ambient` and `plexus-ambient-wait` (args `ambient-wait`, non-root, all capabilities dropped) before the pod's own init container, no sidecar or token, and the `/inject-ambient` review patch held it; api-1 and job-1 were listed on node-a and node-b, api-1 as a meshed endpoint with its service account; in kind amb-client, amb-local and amb-remote had the label, `plexus-ambient-wait` exited 0, and each address was in the `ambient` set of its node's table (control plane: 10.244.0.5, 10.244.0.6)
- PASS | Pods with a sidecar or on the host network are not ambient | unit pods_with_a_sidecar_or_on_the_host_network_are_not_ambient, opted_out_host_network_and_sidecar_pods_stay_out_of_ambient | ambient-labelled pods with a sidecar, on the host network, labelled `none` or without an address were not listed (only the sidecar pod was a workload); the webhook left pods annotated `false` or `gateway`, on the host network or already injected unchanged
- PASS | Ambient pods that are not ready stay listed | unit ambient_pods_that_are_not_ready_stay_listed | a pending pod that was not ready and a pod being deleted stayed in node-a's list; `Succeeded` and `Failed` pods were removed
- PASS | TokenReview's node claim binds a node proxy | unit tokenreview_node_claim_binds_a_node_proxy; kind | `system:serviceaccount:plexus-system:plexus-node` with node-name `worker-1` became plexus-system/plexus-node on worker-1; in kind both node proxies, authenticated by TokenReview with pod-bound tokens, got their node's workload lists (control plane log: `proxy connected proxy=node.plexus-worker identity=spiffe://cluster.local/ns/plexus-system/sa/plexus-node`)
- PASS | A token without a node claim cannot act for ambient pods | unit a_token_without_a_node_claim_cannot_act_for_ambient_pods | no extra, an empty list, an empty name and two names all gave no node; a user that is not a service account was refused
- PASS | A node proxy gets nothing for itself | e2e a_node_proxy_gets_nothing_for_itself | node-a's token and the unbound plexus-node token got PermissionDenied for a certificate without a pod and for a sidecar stream of plexus-system; client's token still got `sa/client`, and node-a's token client-0's certificate
- PASS | The capture table follows the workload list | unit rules_capture_exactly_the_listed_addresses; e2e the_capture_table_follows_the_workload_list | the rules replace `ip plexus_mesh` in one transaction with exactly the IPv4 addresses (IPv6 dropped, no elements for an empty list) and the nine rules in order; node a applied [127.0.0.11, 127.0.0.12], then [127.0.0.11] after other-0 left; a node proxy whose stream was refused applied nothing
- PASS | An ambient pod reaches a sidecar in kind | kind An ambient pod reaches a sidecar in kind | amb-client got `2 200 v1` and `3 200 v2` from echo.demo:8080 (STRICT, sidecars); the echo sidecars' mTLS connections from sa/amb-client went 0 -> 5
- PASS | A sidecar reaches an ambient pod in kind | kind A sidecar reaches an ambient pod in kind | demo client on plexus-worker got `5 200 amb-client` from amb-client on plexus-control-plane; that node proxy's inbound mTLS connections from sa/client went 0 -> 1
- PASS | Ambient pods on two nodes in kind | kind Ambient pods on two nodes in kind | amb-client (10.244.0.5) -> amb-remote answered `200 10.244.0.5`; plexus-worker's inbound mTLS connections from sa/amb-client went 0 -> 1
- PASS | Ambient pods on one node in kind | kind Ambient pods on one node in kind | amb-client -> amb-local (which admits only sa/amb-client) answered `200 10.244.0.5`, counted as `mtls="local"` from sa/amb-client 0 -> 1 on plexus-control-plane; amb-remote -> amb-local failed
- PASS | Plaintext to an ambient pod is refused in kind | kind Plaintext to an ambient pod is refused in kind | outsider -> amb-remote: `3 error`; plexus-worker's inbound `mtls="rejected"` went 0 -> 3
- PASS | A pod cannot connect with an ambient pod's address | kind A pod cannot connect with an ambient pod's address; unit rules_capture_exactly_the_listed_addresses | the spoofer on amb-client's node, with amb-client's 10.244.0.5 added to its eth0, called amb-local from it: with plexus network policy on, error and the capture's spoofed-source counter stayed 0 (plexus dropped it first); with `PLEXUS_POLICY=false`, error and the counter went 0 -> 5; amb-client's local connections stayed 1 -> 1, and amb-client itself still got `200 10.244.0.5` afterwards
- PASS | The node proxy answers the wait probe of serving workloads only | e2e the_node_proxy_answers_the_wait_probe_of_serving_workloads_only | from 127.0.0.11 and 127.0.0.12 the probe got `serving\n`; from non-ambient 127.0.0.13 and unknown 127.0.0.99 it was closed with nothing, and `plexus_node_unknown_connections_total` stayed 0
- PASS | Ambient pods wait for their node proxy in kind | kind Ambient pods wait for their node proxy in kind | with the DaemonSet's pods gone, amb-late on plexus-control-plane was still `Pending` after 20 s with `plexus-ambient-wait` running and not ready; once the node proxies were back it became Ready
- PASS | Capture fails closed without the node proxy in kind | kind Capture fails closed without the node proxy in kind | without node proxies amb-client -> amb-remote failed (the tables stayed); with them back it answered `200 10.244.0.5`
- PASS | A removed workload's connections are closed | e2e a_removed_workload_s_connections_are_closed | after other-0 left the mesh file, node a closed its open connection to api and client-0's open connection to it within 5 s, counted in `plexus_node_retired_connections_total` on `outbound` 1 and `outbound-other` 1, while client-0's own connection to api kept echoing
