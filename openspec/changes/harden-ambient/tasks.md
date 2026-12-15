# Tasks: Harden ambient

## 1. Capture

- [x] 1.1 Spoofed-source rule first, `socket wildcard 0` on the socket rule,
  comment on the node proxy port rule; unit test
- [x] 1.2 Kind: spoofed packets to port 15006, a pod to its node's port
  15001, a transit pod on port 15001

## 2. Control plane

- [x] 2.1 Ambient only with the label, the wait container and IPv4
  addresses; unit tests

## 3. Manifests and docs

- [x] 3.1 Test that only `deploy/plexus-node.yaml` uses the host network;
  `.trivyignore` and manifest comments
- [x] 3.2 README: rule order, ambient at admission, IPv6 and UDP, root;
  record evidence for every scenario below

## Verification runs

Run on 2026-12-15 at `86ecb6b`: `scripts/dev ./check` (99 passed in
`plexus-e2e`, 39 and 1 and 2 in `plexus-control`, 28 in `plexus-proxy`, 16
in `plexus-identity`, 7 in `plexus-api`), and `test/kind/run.sh`: passed=32
failed=0, the 29 earlier checks unchanged and 3 new ones, with plexus
`c2ad7e2` (network policy on, kube-proxy) as the CNI. As a negative control,
the same kind run with the capture rules of `24d0bca` (only `capture.rs`
reverted, not committed) gave passed=29 failed=3, exactly the three new
checks: the spoofed SYN to amb-local:15006 left the spoofed-source counter
at 5 -> 5, the spoofer's call to 172.18.0.2:15001 reached the node proxy
(unknown connections 0 -> 1), and outsider -> spoofer:15001 gave `3 error`.

Non-root: `docker run --user 1337 --cap-drop ALL --cap-add NET_ADMIN
--security-opt no-new-privileges` in the plexus-mesh profile (Docker 29.5.2,
runc) showed `CapPrm` and `CapEff` 0 and `CapBnd` 0x1000; as uid 0 `CapEff`
was 0x1000. Inline ignores: Trivy 0.77.0 reported KSV-0009 for
`deploy/plexus-node.yaml` with `# trivy:ignore:KSV-0009` before the
DaemonSet, before `template:`, above `hostNetwork` and at the end of that
line; a `.trivyignore.yaml` entry with `paths` worked only with
`--ignorefile`.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Pods of an ambient namespace become ambient workloads | unit pods_of_an_ambient_namespace_become_ambient_workloads, ambient_pods_get_the_label_and_the_wait_container; kind Node proxies capture their ambient pods in kind | api-1 (label and wait container) listed on node-a and job-1 on node-b, api-1 a meshed endpoint with its service account; the webhook added the label and `plexus-ambient-wait`; in kind amb-client, amb-local and amb-remote had label ambient, `plexus-ambient-wait` exited 0 and each address was in its node's capture set (control plane: 10.244.0.5, 10.244.0.6)
- PASS | Pods with a sidecar or on the host network are not ambient | unit pods_with_a_sidecar_or_on_the_host_network_are_not_ambient, opted_out_host_network_and_sidecar_pods_stay_out_of_ambient | pods with a sidecar, on the host network, labelled `none` or without an address were not listed (only the sidecar pod was a workload); the webhook left opted-out, host-network and injected pods unchanged
- PASS | Ambient pods that are not ready stay listed | unit ambient_pods_that_are_not_ready_stay_listed | starting-1 (not ready) and stopping-1 (being deleted) stayed on node-a; `Succeeded` and `Failed` pods were removed
- PASS | A pod labelled ambient without the wait container is not ambient | unit a_pod_labelled_ambient_without_the_wait_container_is_not_ambient | of three labelled pods on node-a only admitted-1 (with `plexus-ambient-wait`) was listed; relabelled-1 (its own init container only) and unadmitted-1 (no init containers) were not workloads at all
- PASS | Ambient pods with an IPv6 address are not served | unit ambient_pods_with_an_ipv6_address_are_not_served | v4-1 (podIPs 10.244.0.15) was listed; dual-1 (10.244.0.16 and fd00:10:244::16) and v6-1 (podIP fd00:10:244::17) were not, and were no workloads
- PASS | A pod cannot connect with an ambient pod's address | kind A pod cannot connect with an ambient pod's address | the spoofer with amb-client's 10.244.0.5 on its eth0 called amb-local: error with plexus policy on, error with `PLEXUS_POLICY=false` and the spoofed-source counter 0 -> 5; amb-client's local connections stayed 1 -> 1, and amb-client itself got `200 10.244.0.5` afterwards
- PASS | The capture drops spoofed sources first | unit the_capture_drops_spoofed_sources_first, rules_capture_exactly_the_listed_addresses; kind table dump | the first rule is the spoofed-source drop, the only socket rule is `socket transparent 1 socket wildcard 0`, and the node proxy port drop comes before the local accept; the control-plane node's table in kind listed the rules in that order
- PASS | Spoofed packets to the node proxy's ports are dropped in kind | kind Spoofed packets to the node proxy's ports are dropped in kind | with policy off, the spoofer sending from 10.244.0.5 to amb-local:15006 got error and the spoofed-source counter went 5 -> 10; with the old rules it stayed 5 -> 5
- PASS | Pods cannot connect to the node proxy's ports in kind | kind Pods cannot connect to the node proxy's ports in kind | spoofer -> 172.18.0.2:15001 (its node): error, the node proxy port counter 0 -> 5, unknown connections at the node proxy 0 -> 0; with the old rules the node proxy accepted and closed it (unknown 0 -> 1)
- PASS | Traffic to port 15001 of other pods passes ambient nodes in kind | kind Traffic to port 15001 of other pods passes ambient nodes in kind | outsider -> spoofer's transit container at 10.244.0.7:15001 on plexus-control-plane: `3 200 transit`; with the old rules `3 error`
- PASS | Only the node proxy manifest uses the host network | integration only_the_node_proxy_manifest_uses_the_host_network, host_network_lines_ignore_comments_and_spacing | every YAML file of the checkout was read and only `deploy/plexus-node.yaml` set `hostNetwork: true`, once; comments and `hostNetwork: false` are not counted, flow style is
