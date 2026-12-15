# Tasks: Harden ambient

## 1. Capture

- [ ] 1.1 Spoofed-source rule first, `socket wildcard 0` on the socket rule,
  comment on the node proxy port rule; unit test
- [ ] 1.2 Kind: spoofed packets to port 15006, a pod to its node's port
  15001, a transit pod on port 15001

## 2. Control plane

- [ ] 2.1 Ambient only with the label, the wait container and IPv4
  addresses; unit tests

## 3. Manifests and docs

- [ ] 3.1 Test that only `deploy/plexus-node.yaml` uses the host network;
  `.trivyignore` and manifest comments
- [ ] 3.2 README: rule order, ambient at admission, IPv6 and UDP, root;
  record evidence for every scenario below

<!-- markdownlint-disable MD013 -->
## Evidence

- FAIL | Pods of an ambient namespace become ambient workloads | pending | pending
- FAIL | Pods with a sidecar or on the host network are not ambient | pending | pending
- FAIL | Ambient pods that are not ready stay listed | pending | pending
- FAIL | A pod labelled ambient without the wait container is not ambient | pending | pending
- FAIL | Ambient pods with an IPv6 address are not served | pending | pending
- FAIL | A pod cannot connect with an ambient pod's address | pending | pending
- FAIL | The capture drops spoofed sources first | pending | pending
- FAIL | Spoofed packets to the node proxy's ports are dropped in kind | pending | pending
- FAIL | Pods cannot connect to the node proxy's ports in kind | pending | pending
- FAIL | Traffic to port 15001 of other pods passes ambient nodes in kind | pending | pending
- FAIL | Only the node proxy manifest uses the host network | pending | pending
