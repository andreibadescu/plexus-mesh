# Tasks: Ambient wait check and scanner scope

## 1. Control plane

- [ ] 1.1 `inject::is_ambient_wait` (name, proxy repository, no command,
  exactly `ambient-wait`, not restartable) used by `kube_source::is_ambient`
  with the configured proxy image; unit tests

## 2. Capture

- [ ] 2.1 The node proxy port rule matches TCP and UDP (`th dport`); unit
  test
- [ ] 2.2 Kind: a labelled pod with a wait container that does not wait is
  not captured; UDP from a pod to its node's ports 15001 and 15006 is
  dropped and counted

## 3. Scanner exceptions

- [ ] 3.1 `.trivyignore.yaml` with `paths`, `--ignorefile` in `./check`,
  `.trivyignore` deleted; comments in the manifests and the host network
  test
- [ ] 3.2 Trivy flags a host-network Deployment and webhook access in other
  files, and passes the repository

## 4. Docs and evidence

- [ ] 4.1 README: ambient admission, UDP, scanner exceptions, the two Next
  items removed (the roadmap row follows the archive); record evidence for
  every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence

- FAIL | Pods of an ambient namespace become ambient workloads | not run | pending
- FAIL | Pods with a sidecar or on the host network are not ambient | not run | pending
- FAIL | Ambient pods that are not ready stay listed | not run | pending
- FAIL | A pod labelled ambient without the wait container is not ambient | not run | pending
- FAIL | Ambient pods with an IPv6 address are not served | not run | pending
- FAIL | A pod whose wait container does not wait is not ambient | not run | pending
- FAIL | A pod whose wait container does not wait is not captured in kind | not run | pending
- FAIL | Pods cannot connect to the node proxy's ports in kind | not run | pending
- FAIL | Traffic to port 15001 of other pods passes ambient nodes in kind | not run | pending
- FAIL | The capture drops UDP to the node proxy's ports | not run | pending
- FAIL | UDP to the node proxy's ports is dropped in kind | not run | pending
- FAIL | Only the node proxy manifest uses the host network | not run | pending
- FAIL | Each scanner exception covers only its own manifest | not run | pending
- FAIL | Trivy flags the host network in another manifest | not run | pending
- FAIL | Trivy flags webhook access in another manifest | not run | pending
