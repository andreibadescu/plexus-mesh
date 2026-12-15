# Tasks: Ambient wait check and scanner scope

## 1. Control plane

- [x] 1.1 `inject::is_ambient_wait` (name, proxy repository, no command,
  exactly `ambient-wait`, not restartable) used by `kube_source::is_ambient`
  with the configured proxy image; unit tests

## 2. Capture

- [x] 2.1 The node proxy port rule matches TCP and UDP (`th dport`); unit
  test
- [x] 2.2 Kind: a labelled pod with a wait container that does not wait is
  not captured; UDP from a pod to its node's ports 15001 and 15006 is
  dropped and counted

## 3. Scanner exceptions

- [x] 3.1 `.trivyignore.yaml` with `paths`, `--ignorefile` in `./check`,
  `.trivyignore` deleted; comments in the manifests and the host network
  test
- [x] 3.2 Trivy flags a host-network Deployment and webhook access in other
  files, and passes the repository

## 4. Docs and evidence

- [x] 4.1 README: ambient admission, UDP, scanner exceptions, the two Next
  items removed (the roadmap row follows the archive); record evidence for
  every scenario below

## Verification runs

Run on 2026-12-15 at `bea1643`: `scripts/dev ./check` (99 passed in
`plexus-e2e`, 41 and 1 and 2 in `plexus-control`, 29 in `plexus-proxy`, 16
in `plexus-identity`, 7 in `plexus-api`); `scripts/dev ./check security`
passed with every Trivy target at 0 findings; and `test/kind/run.sh`:
passed=34 failed=0, the 32 earlier checks unchanged and 2 new ones, with
plexus `c2ad7e2` (network policy on, kube-proxy) as the CNI. The capture
table loaded in kind lists the node proxy port rule as
`meta l4proto { tcp, udp } fib daddr type local th dport { 15001, 15006 }`.

Negative control for the wait check: with `is_ambient` reverted to the name
check only (not committed), the new unit test failed with 11 pods listed
instead of 3: every variant but the renamed container.

Trivy 0.77.0 in the dev container, on a copy of the tracked files made as
`./check security` makes it, with `--severity HIGH,CRITICAL --scanners
vuln,misconfig`. The extra files were a Deployment that is hardened except
for the host network, as `deploy/extra-host.yaml`, and a ClusterRole that
may get and update `mutatingwebhookconfigurations`, as
`test/extra-webhook.yaml`:

| Run | Ignore file | Exit | Findings |
| --- | --- | --- | --- |
| repository | `.trivyignore.yaml` | 0 | none |
| repository and extra files | `.trivyignore.yaml` | 1 | KSV-0009 `deploy/extra-host.yaml`, KSV-0114 `test/extra-webhook.yaml` |
| repository and extra files | old `.trivyignore` from `1cf7c36` | 0 | none |
| repository | none | 1 | KSV-0114 `deploy/plexus-control.yaml`, KSV-0009 `deploy/plexus-node.yaml` |

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Pods of an ambient namespace become ambient workloads | unit pods_of_an_ambient_namespace_become_ambient_workloads, ambient_pods_get_the_label_and_the_wait_container; kind Node proxies capture their ambient pods in kind | api-1 and job-1 (wait container with the proxy image and `ambient-wait`) listed on their nodes, api-1 a meshed endpoint; the webhook's wait container passes `is_ambient_wait`; in kind amb-client, amb-local and amb-remote had label ambient, `plexus-ambient-wait` exited 0 and each address was in its node's capture set
- PASS | Pods with a sidecar or on the host network are not ambient | unit pods_with_a_sidecar_or_on_the_host_network_are_not_ambient, opted_out_host_network_and_sidecar_pods_stay_out_of_ambient | only the sidecar pod was a workload; the webhook left opted-out, host-network and injected pods unchanged
- PASS | Ambient pods that are not ready stay listed | unit ambient_pods_that_are_not_ready_stay_listed | starting-1 and stopping-1 stayed on node-a; `Succeeded` and `Failed` pods were removed
- PASS | A pod labelled ambient without the wait container is not ambient | unit a_pod_labelled_ambient_without_the_wait_container_is_not_ambient | only admitted-1 was listed; relabelled-1 and unadmitted-1 were not workloads
- PASS | Ambient pods with an IPv6 address are not served | unit ambient_pods_with_an_ipv6_address_are_not_served | v4-1 listed; dual-1 and v6-1 not, and no workloads
- PASS | A pod whose wait container does not wait is not ambient | unit a_pod_whose_wait_container_does_not_wait_is_not_ambient, image_repositories_drop_the_tag_and_digest | with proxy image `ghcr.io/example/plexus-proxy:0.1.0`, admitted-1, older-1 (tag 0.0.9) and digest-1 (`@sha256:0123`) were listed; another repository, another registry, no image, a command, `--help` added, `run`, no arguments, `restartPolicy: Always` and another name were not workloads; with the name check only, 11 pods were listed
- PASS | A pod whose wait container does not wait is not captured in kind | kind A pod whose wait container does not wait is not captured in kind | fake-wait in `outside` (no ambient webhook), labelled ambient, `plexus-ambient-wait` running plexus-proxy:dev with `ambient-wait --help`: ready, init exit 0, 10.244.0.5 not in plexus-control-plane's capture set while amb-local's 10.244.0.3 was
- PASS | Pods cannot connect to the node proxy's ports in kind | kind Pods cannot connect to the node proxy's ports in kind | spoofer -> 172.18.0.3:15001: error, node proxy port drops 0 -> 5, unknown connections at the node proxy 0 -> 0
- PASS | Traffic to port 15001 of other pods passes ambient nodes in kind | kind Traffic to port 15001 of other pods passes ambient nodes in kind | outsider -> spoofer's transit container at 10.244.0.4:15001: `3 200 transit`
- PASS | The capture drops UDP to the node proxy's ports | unit the_capture_drops_udp_to_the_node_proxy_ports, rules_capture_exactly_the_listed_addresses | one node proxy port rule, `meta l4proto { tcp, udp } fib daddr type local th dport { 15001, 15006 } counter drop`, after only the spoofed-source and TCP socket rules and before the local accept; nft in kind loaded it unchanged
- PASS | UDP to the node proxy's ports is dropped in kind | kind UDP to the node proxy's ports is dropped in kind | from the spoofer's network namespace, 3 datagrams each to 172.18.0.3:15001 and :15006: node proxy port drops 5 -> 11
- PASS | Only the node proxy manifest uses the host network | integration only_the_node_proxy_manifest_uses_the_host_network | every YAML file of the checkout, `.trivyignore.yaml` included, was read and only `deploy/plexus-node.yaml` set `hostNetwork: true`, once
- PASS | Each scanner exception covers only its own manifest | `scripts/dev ./check security`; Trivy table above | `./check security` passed; `.trivyignore` is deleted; `.trivyignore.yaml` lists KSV-0114 for `deploy/plexus-control.yaml` and KSV-0009 for `deploy/plexus-node.yaml`, each until 2027-06-30; without it Trivy reports exactly those two
- PASS | Trivy flags the host network in another manifest | Trivy table above | with `.trivyignore.yaml`, KSV-0009 for `deploy/extra-host.yaml` only and exit 1; with the old `.trivyignore`, exit 0 and no finding
- PASS | Trivy flags webhook access in another manifest | Trivy table above | with `.trivyignore.yaml`, KSV-0114 for `test/extra-webhook.yaml` only and exit 1; with the old `.trivyignore`, exit 0 and no finding
