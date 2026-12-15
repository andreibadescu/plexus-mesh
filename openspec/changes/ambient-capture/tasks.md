# Tasks: Ambient capture

## 1. Control plane

- [ ] 1.1 TokenReview node claim; unit tests
- [ ] 1.2 Refuse certificates without a pod and sidecar streams to node-bound
  node proxies; e2e test
- [ ] 1.3 Ambient pods from the Kubernetes source (label, no sidecar or host
  network, address, not finished) as workloads and meshed endpoints; unit
  tests
- [ ] 1.4 Ambient webhook entry: label and wait container; unit tests
- [ ] 1.5 `plexus-ca-root` ConfigMap; RBAC

## 2. Node proxy

- [ ] 2.1 Transparent listeners (original destination from the socket) and
  transparent connections
- [ ] 2.2 Retire workloads: close their connections; e2e test
- [ ] 2.3 Wait probe answer and `ambient-wait` command; e2e test
- [ ] 2.4 Capture table and policy route, applied on each workload list;
  unit and e2e tests
- [ ] 2.5 `node` command

## 3. Deployment and kind

- [ ] 3.1 Proxy image with nftables and iproute2; `deploy/plexus-node.yaml`;
  webhook entry in `deploy/plexus-control.yaml`
- [ ] 3.2 plexus image from a pinned commit, two-node kind cluster with plexus
- [ ] 3.3 Ambient workloads and kind checks for the kind scenarios

## 4. Verification and delivery

- [ ] 4.1 README; record evidence for every scenario below

## Evidence
