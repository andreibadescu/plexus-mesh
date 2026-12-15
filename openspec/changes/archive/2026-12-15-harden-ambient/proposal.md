# Proposal: Harden ambient

## Why

The final review of `ambient-capture` passed with five follow-ups:

- The capture accepts packets of the node proxy's transparent sockets before
  it drops spoofed sources. Its listeners on `0.0.0.0:15001` and
  `0.0.0.0:15006` count as such sockets, so a pod can send a SYN with an
  ambient pod's address to any address on those ports and reach a listener
  (half open: the answer goes to the real pod).
- The KSV-0009 exception for the node proxy's host network is repo-wide in
  `.trivyignore`; an inline ignore on the manifest would be narrower.
- The node proxy runs as root. A non-root uid with `NET_ADMIN` would be
  better if the capability survives.
- IPv6 and UDP are not captured. An ambient pod with an IPv6 address would
  send IPv6 TCP outside the mesh.
- A pod labelled `plexus.dev/dataplane: ambient` after admission, or created
  with that label where the ambient webhook does not run, becomes ambient
  without `plexus-ambient-wait`, so its containers may run before capture.

## Who benefits

Operators running ambient mode: capture closes the last way to reach the
node proxy with another pod's address, no pod becomes ambient without
starting captured, and the limits that remain (UDP, root, the repo-wide
scanner exception) are written down with their reasons.

## What changes

- Capture drops spoofed ambient sources first. The rule for the node proxy's
  own sockets matches connected sockets only (`socket wildcard 0`), not its
  wildcard listeners, so pods and the network can no longer connect to the
  listener ports on the node's addresses, and connections from non-ambient
  pods to other hosts on ports 15001 and 15006 are no longer taken by the
  node proxy.
- A pod is ambient only with the label and the `plexus-ambient-wait` init
  container, which init containers cannot gain after admission. A pod with
  an IPv6 address is not ambient: its wait container never completes, so it
  fails closed instead of sending IPv6 TCP outside the mesh.
- A test keeps every manifest but `deploy/plexus-node.yaml` off the host
  network, since Trivy 0.77.0 does not honour inline ignores in Kubernetes
  manifests and the KSV-0009 entry has to stay repo-wide.
- README and the node manifest say why the node proxy stays root (the
  container runtime clears added capabilities of a non-root uid at exec),
  what is not captured (UDP, IPv6) and how to make an existing pod ambient
  (recreate it).

## Observable outcome

- In kind, spoofed packets to the node proxy's ports are dropped and
  counted, a pod cannot connect to the node proxy's ports on its node, and
  traffic between other pods on port 15001 passes through an ambient node.
- Unit tests show the new rule order, and that pods without the wait
  container or with an IPv6 address are not ambient.

## Out of scope

- IPv6 and UDP capture (plexus has no IPv6 yet).
- A non-root node proxy: it needs ambient capabilities, which Kubernetes does
  not set, or file capabilities with privilege escalation allowed.
- Rejecting label changes on running pods in the webhook.
