# Proposal: Ambient capture

## Why

The `ambient-node-proxy` change built the node proxy and its control plane
side, tested with loopback addresses. Nothing yet sends a pod's traffic to it
on a real node, starts it on each node, or tells the control plane which pods
are ambient, and in Kubernetes mode the control plane refuses every node proxy,
because it never reads the node a token is bound to. This change finishes the
ambient milestone: capture on nodes running the plexus CNI, the `node` command
and its DaemonSet, ambient pods in Kubernetes, and a kind check with plexus as
the cluster's CNI.

The final review of `ambient-node-proxy` asked for four more things, folded in
here:

- The same-node path identifies the source workload by its TCP source
  address, so capture must guarantee that a pod cannot use another pod's
  address.
- `TokenReviewer` never set the node of a token, so Kubernetes mode failed
  closed for node proxies; its design text said TokenReview reports the node
  without saying where.
- Connections stayed open after their pod left the node.
- A node proxy's own token could get a certificate for the node proxy's
  identity; and the workload list ignores readiness, which needs a decision.

## Who benefits

- Operators of clusters on the plexus CNI who want mTLS and connection
  policies for pods without a sidecar: they label a namespace and deploy one
  DaemonSet.
- Everyone relying on ambient identities: a pod cannot take another pod's
  identity on its node, and a removed pod's connections end with it.

## What changes

- `plexus-proxy node` runs the node proxy on a node. It installs one nftables
  table that sends the TCP connections of its node's ambient pods to it with
  TPROXY, from them and to them, and a policy route that delivers them
  locally. Its listeners take each connection's original destination from the
  socket, and it connects from the client's address with transparent sockets.
  Packets that claim an ambient pod's address but do not come from that pod's
  interface are dropped. Capture stays installed while the node proxy is
  away, so the pods' connections fail closed.
- `plexus-proxy ambient-wait` is the init container of ambient pods: it waits
  until its node proxy serves the pod, so the pod's containers never run
  uncaptured.
- `deploy/plexus-node.yaml`: the `plexus-node` service account and DaemonSet.
  The control plane publishes the mesh root in the ConfigMap
  `plexus-system/plexus-ca-root` for it.
- The control plane: pods in namespaces labelled `plexus-dataplane=ambient`
  get the label `plexus.dev/dataplane: ambient` and the wait container from a
  second webhook; such pods are ambient workloads and meshed endpoints.
  TokenReview's node claim (`authentication.kubernetes.io/node-name`) binds a
  node proxy to its node. A node-bound node proxy token gets nothing for
  itself: no certificate and no sidecar config.
- The node proxy closes a workload's connections when the workload leaves its
  node.
- `test/kind`: two nodes with plexus built from a pinned commit of its
  repository as the CNI, the existing checks, and ambient checks.

## Observable outcome

- In kind, an ambient pod reaches a sidecar, a sidecar reaches an ambient
  pod, and ambient pods on one node and on two nodes reach each other, with
  mTLS and the client's address; plaintext to an ambient pod is refused in
  STRICT mode.
- A pod that sends from an ambient pod's address reaches nothing as that pod,
  with plexus network policy on, and with it off.
- Without a node proxy on a node, its ambient pods' connections fail and new
  ambient pods wait in their init container; both recover when it returns.

## Out of scope

- CNIs other than plexus, IPv6 and UDP capture.
- L7 for ambient workloads, HTTP/2 between a sidecar and a node proxy, and
  one shared stream per node (as in `ambient-node-proxy`).
- Removing capture from a node: the table stays until the node restarts.
  Ambient pods are moved off a node by removing the namespace label and
  restarting them, which empties the table.
