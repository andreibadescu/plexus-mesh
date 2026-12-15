# Design: Ambient capture

## Capture on a plexus node

plexus gives each pod a veth whose host side has no address, and a /32 route
to the pod through it; every packet a pod sends enters the node's routing.
Its eBPF programs on the pod interface enforce network policy (with policy on
they drop packets a pod sends from another address) and return the packet to
the stack, so netfilter still sees it. The node proxy runs in the host
network namespace and owns one table:

```text
table ip plexus_mesh {
  set ambient { type ipv4_addr; elements = { <the node's ambient pods> } }
  chain prerouting {
    type filter hook prerouting priority dstnat + 10; policy accept;
    meta l4proto tcp socket transparent 1 meta mark set meta mark | 0x00100000 accept
    ip saddr @ambient fib saddr . iif oif missing counter drop
    meta l4proto tcp fib daddr type local tcp dport { 15001, 15006 } counter drop
    meta l4proto tcp fib daddr type local accept
    meta l4proto tcp ip saddr @ambient tproxy to :15001 meta mark set meta mark | 0x00100000 accept
    meta l4proto tcp ip saddr @ambient counter drop
    meta l4proto tcp ip daddr @ambient tproxy to :15006 meta mark set meta mark | 0x00100000 accept
    meta l4proto tcp ip daddr @ambient counter drop
  }
}
ip rule: fwmark 0x00100000/0x00100000 lookup 15006
ip route: local 0.0.0.0/0 dev lo table 15006
```

- **Order.** Packets of sockets the node proxy already holds (accepted
  connections, and the replies to connections it opened from a client's
  address) go to it first. Then spoofed sources are dropped, then the
  node's own addresses are left alone, then connections from an ambient pod
  go to the outbound listener (15001) and connections to one to the inbound
  listener (15006). From an ambient pod to another one of the node, the
  outbound rule wins and the node proxy hands the connection over in process.
- **After DNAT.** The chain runs after the nat prerouting hook, so with
  kube-proxy a Service address is already a backend, as it is with plexus's
  own Service balancing at the socket. The node proxy sees pod addresses and
  uses mTLS to meshed ones; the L4 config already handles that. NodePort
  traffic for an ambient pod is captured too, after its DNAT.
- **The node's own addresses** are not captured: replies from a local socket
  would never pass prerouting. Pods reach the node and host-network pods on
  it in plaintext, as without the mesh, and the node (kubelet probes) reaches
  pods directly, since its packets do not pass prerouting either. The node is
  trusted with its pods anyway. Connections from pods or the network to the
  node proxy's own ports are dropped, so they cannot loop through it.
- **Transparent sockets.** The listeners and every connection the node proxy
  opens for a workload set `IP_TRANSPARENT`: a listener accepts connections
  for any address and reports it as the local address, which is the original
  destination; an outgoing connection binds the client's address. The marked
  packets reach the listener through the local route of table 15006.
- **Fail closed.** If no node proxy listens, `tproxy` does not match and the
  next rule drops the packet. The table, the rule and the route stay when the
  node proxy stops, so a restart or an upgrade closes new connections of
  ambient pods instead of letting them through in plaintext. A starting node
  proxy changes nothing until its first workload list, then replaces the
  whole table in one `nft -f` transaction on each change of the list.
- **Marks.** 0x00100000 is clear of kube-proxy's (0x4000, 0x8000) and plexus's
  (0x00400000); the rule ORs it into the mark.

## Source addresses

The node proxy treats a connection as its workload's because of the source
address. A packet with an ambient pod's address as source must therefore come
from that pod's interface: the reverse-path rule drops it otherwise, whether
it comes from another pod or from the network. The /32 route of a pod points
into its interface, so `fib saddr . iif oif missing` is exactly "not from the
pod's interface", without depending on interface names. plexus with network
policy on drops such packets earlier, at the pod's interface; the rule makes
capture safe with policy off too. The kind check tries both.

## Ambient pods start captured

The mutating webhook gets a second entry, `ambient.plexus.dev`, for
namespaces labelled `plexus-dataplane=ambient` and not
`plexus-injection=enabled`. It labels each pod `plexus.dev/dataplane:
ambient` and adds the init container `plexus-ambient-wait`
(`plexus-proxy ambient-wait`, no privileges). Pods annotated
`plexus.dev/inject: "false"`, on the host network or with a sidecar are left
alone.

The wait container connects to `169.254.7.127:15008` every second. That
address is never local and goes through the node's routing; once the pod's
address is in the table, the connection reaches the node proxy, which answers
`serving` when it holds the pod's certificate and config and closes
otherwise. Until then it is captured and closed, or not captured and never
answered. The pod's own containers start only after that, so they never run
uncaptured, and a pod scheduled while its node has no node proxy waits.

The control plane treats a pod as ambient when it has the label, runs neither
a sidecar nor on the host network, has an address and has not finished
(`Succeeded` or `Failed`). Readiness does not matter: a pod that is not ready
yet, or is shutting down, still needs its traffic carried, and dropping it
from the list would remove its capture and leave it in plaintext. Ambient
pods are meshed endpoints for everyone else.

## Node proxy authentication in Kubernetes

The `ambient-node-proxy` design said TokenReview reports the node of a bound
token, but the authenticator never read it, so `Workload.node` stayed empty
and every node proxy was refused. The node is in the review's user extra:
since Kubernetes 1.32 (on by default since 1.30), a token bound to a pod
carries its node, and TokenReview returns it as
`status.user.extra["authentication.kubernetes.io/node-name"]`. The API server
does not check that value when the token is used, but it copies it from the
pod's `spec.nodeName`, which never changes, when it issues the token, and the
token is only valid while that pod exists. The authenticator takes the node
from that key when it holds exactly one non-empty value, and no node
otherwise, so older clusters fail closed.

The DaemonSet runs as `plexus-system/plexus-node` with a projected token for
the `plexus-mesh` audience. A caller authenticated as that account with a node
may open node and ambient workload streams and get certificates for its
node's ambient pods, and nothing else: a certificate without a pod, or a
sidecar stream, is refused. The node proxy reads the mesh root from the
ConfigMap `plexus-ca-root` that the control plane writes in its namespace at
start (get, create and update on that name only).

## Connections end with their workload

When a workload leaves the node's list (pod deleted, moved, no longer
ambient, or a new pod at its address), the node proxy closes every connection
it carries for it: from it, to it, and between it and another workload of the
node. A pod's address can be reused by a new pod; a connection opened under
the old pod's identity must not outlive it. Each workload holds a retirement
signal, and each connection task waits on the signals of the workloads it
involves.

## Kind with plexus

`test/kind/run.sh` builds the plexus image from a pinned commit of the plexus
repository (`../plexus`, read with `git archive`, never changed) with
`test/kind/plexus.Dockerfile`, and its pinned manifest with the image
replaced. The cluster has a control-plane node and a worker, no default CNI,
kube-proxy, and plexus with network policy on. The existing checks run there
unchanged; ambient pods are placed on both nodes by name.

## Recovery

Nothing new is stored. A node proxy that restarts finds its table in place,
which keeps new connections of its ambient pods closed until it has the
workload list again. If the mesh root changes, the node proxy must be
restarted to read the new ConfigMap, as sidecars must be re-injected.
