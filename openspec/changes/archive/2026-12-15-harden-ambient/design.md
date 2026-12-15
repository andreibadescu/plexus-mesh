# Design: Harden ambient

## Rule order

```text
chain prerouting {
  type filter hook prerouting priority dstnat + 10; policy accept;
  ip saddr @ambient fib saddr . iif oif missing counter drop comment "spoofed ambient source"
  meta l4proto tcp socket transparent 1 socket wildcard 0 meta mark set meta mark | 0x00100000 accept
  meta l4proto tcp fib daddr type local tcp dport { 15001, 15006 } counter drop comment "node proxy port"
  meta l4proto tcp fib daddr type local accept
  meta l4proto tcp ip saddr @ambient tproxy to :15001 meta mark set meta mark | 0x00100000 accept
  meta l4proto tcp ip saddr @ambient counter drop comment "no outbound listener"
  meta l4proto tcp ip daddr @ambient tproxy to :15006 meta mark set meta mark | 0x00100000 accept
  meta l4proto tcp ip daddr @ambient counter drop comment "no inbound listener"
}
```

nftables' `socket` expression looks up established and then listening
sockets for the packet's addresses and ports. A listener bound to `0.0.0.0`
matches any destination address, so with `socket transparent 1` alone the
node proxy's two listeners matched every SYN to port 15001 or 15006 that
passed the node's prerouting:

- a SYN with an ambient pod's address from another pod reached a listener
  before the spoofed-source rule (the review's half-open SYN);
- a connection from a pod or the network to the node's own address on those
  ports was accepted before the rule that drops it;
- a connection between two pods that are not ambient, on those port
  numbers, was taken by the node proxy and closed as unknown.

Two changes close this. The spoofed-source rule moves first: nothing the
node proxy carries legitimately has an ambient source from another
interface, since its own packets leave through output and replies from an
ambient pod come from its interface. And the socket rule adds
`socket wildcard 0`, so it matches only sockets bound to a specific address:
the connections the node proxy accepted (bound to the original destination)
and opened (bound to the client's address). Captured SYNs never needed that
rule; the `tproxy` rules send them to the listeners. The packets that finish
a handshake belong to a request socket, for which `socket wildcard` does not
match; the `tproxy` rules find it, since `tproxy` looks up established and
request sockets before listeners. So the listener ports are reachable only
through `tproxy`, as the `ambient-capture` design intended.

## Ambient is decided at admission

The control plane treated every pod with the label as ambient. A label can
be added to a running pod, or set by its author in a namespace where the
ambient webhook does not run, and such a pod has no wait container: it was
listed and captured, but nothing held its containers until then.

Now a pod is ambient when it has the label and the init container
`plexus-ambient-wait`. Init containers cannot be added after creation, so a
pod labelled later stays an ordinary pod until it is recreated, and a pod
that includes the wait container itself only delays its own start. Removing
the label from a running pod still takes it out of ambient mode, as before:
whoever can change a pod's labels can also delete it. A webhook that refused
label changes would need to see every pod update, with its failure policy
in the path of all of them; it is left out.

## IPv6

plexus has no IPv6 yet, so on plexus nodes pods have IPv4 addresses only.
For a dual-stack or IPv6 cluster later, the control plane does not list an
ambient pod that has an IPv6 address in `status.podIPs` (or as `podIP`). Its
wait container never gets an answer, so the pod stays in its init container
instead of running with IPv6 TCP outside the mesh. Capture of IPv6 needs an
`ip6` table and every address of a pod in the workload list, left for when
plexus has IPv6. UDP is not captured either; DNS from ambient pods works as
without the mesh, and network policy is the control for it.

## Root and capabilities

The node proxy needs `CAP_NET_ADMIN` for nftables, the policy route and
transparent sockets, in the node proxy and in the `nft` and `ip` processes it
runs. In Kubernetes, added capabilities of a container that runs as a
non-root uid are in its bounding set only: the kernel clears the permitted
and effective sets at exec, because the runtime sets no ambient capabilities.
`docker run --user 1337 --cap-drop ALL --cap-add NET_ADMIN` shows
`CapEff: 0`, against `CapEff: 0x1000` as uid 0, with the same runc as kind's
containerd. File capabilities on the binaries would need privilege escalation
allowed, which is worse; dropping to a non-root uid in process needs
`CAP_SETUID` and `CAP_SETGID`. The node proxy stays uid 0 with only
`NET_ADMIN`, no privilege escalation and a read-only root file system.

## Scanner exception

Trivy 0.77.0 ignores `# trivy:ignore:KSV-0009` in Kubernetes manifests (tried
before the object, before the pod template, above and beside
`hostNetwork`); its documentation lists inline ignores for Terraform,
CloudFormation, Helm and Dockerfiles only. A `.trivyignore.yaml` entry can
name paths, but `./check` reads `.trivyignore`. The entry stays repo-wide, as
approved, and a test checks that only `deploy/plexus-node.yaml` sets
`hostNetwork: true` among the manifests Trivy scans (`deploy/` and
`test/kind/`).

## Recovery

Nothing new is stored. A node proxy of this version replaces the table of
an older one in its first transaction; an older one replaces this table the
same way.
