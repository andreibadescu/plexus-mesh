# Proposal: access and mTLS policies

## Why

mTLS tells each workload who is calling. It does not yet let operators act on
that: every authenticated workload can call every other one. The mTLS mode is also
mesh-wide, so one legacy namespace forces PERMISSIVE everywhere. Istio solves both
with AuthorizationPolicy and PeerAuthentication. plexus-mesh needs the same.

## Who benefits

- Application teams restrict who may call their service, by SPIFFE identity,
  namespace and port.
- Operators move namespaces to STRICT one at a time, and exempt individual
  workloads where needed.

## What changes

- New CRD `AccessPolicy` (`mesh.plexus.dev/v1alpha1`): a workload selector, an
  `ALLOW` or `DENY` action, and rules matching peer principals, peer namespaces and
  destination ports. As in Istio, a matching DENY wins. When any ALLOW policy
  selects a workload, only matching connections are admitted. With no ALLOW policy,
  everything not denied is admitted.
- New CRD `MtlsPolicy`: a mode (`STRICT` or `PERMISSIVE`) for a whole namespace or
  for selected workloads. Precedence: workload policy, then namespace policy, then
  a policy in the root namespace (`plexus-system`), then the control plane default.
- Root-namespace `AccessPolicy` objects apply mesh-wide.
- Proxies enforce policies on the inbound listener per connection, after the mTLS
  handshake, and count denials.
- The same resources work in the local YAML file, where proxies declare their labels.

## Observable outcome

- With an ALLOW policy for `sa/client`, `sa/client` reaches the service and another
  meshed identity is refused, locally and on kind.
- A namespace can be STRICT while the mesh default is PERMISSIVE, and one workload
  in it can be PERMISSIVE.

## Out of scope

- L7 conditions (paths, methods, headers, JWT claims) and `CUSTOM` actions.
- Per-port mTLS modes.
- Policy for egress (outbound) traffic.
