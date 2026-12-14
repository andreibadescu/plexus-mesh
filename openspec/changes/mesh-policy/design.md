# Design: access and mTLS policies

## Model

- `AccessPolicySpec { selector: {matchLabels}, action: ALLOW|DENY, rules: [{from:
  [{principals, namespaces}], ports}] }`.
- `MtlsPolicySpec { selector, mode }`.
- The mesh model gains `access_policies`, `mtls_policies` and `workloads`
  (namespace, pod name and labels of meshed pods). Local proxies declare `labels`.
- `MeshSettings.root_namespace` (default `plexus-system`) holds mesh-wide policies.

## Selection (control plane)

For the proxy of pod `P` in namespace `N` with labels `L`:

- Access policies: those in `N` whose selector matches `L`, plus those in the root
  namespace whose selector matches `L` (an empty selector matches every workload).
- mTLS mode: the first of these that exists, in name order within each step: a
  policy in `N` whose non-empty selector matches `L`; a policy in `N` without a
  selector; a policy in the root namespace without a selector; the control plane
  default (`--mtls-mode`).

The pod name and proxy id come from the proxy itself, so they are not trusted on
their own. The control plane overwrites `Node.service_account` with the
authenticated account. A workload's labels apply only when the pod runs as that
account, and a local proxy entry with `serviceAccount` applies only to that
account. Policy `ports` must be at least 1 (CRD schema minimum). A proxy that is
not bound to a workload gets the policies with empty selectors only.

The result goes into `InboundPolicy` (`mtls_mode`, `access_policies`). Policies are
sorted by namespace and name, so versions stay stable.

## Enforcement (proxy)

The inbound listener knows the destination port before the handshake and the peer
identity after it. For each accepted connection:

1. A DENY policy with a matching rule closes the connection.
2. If any ALLOW policy exists, a rule of one of them must match, or the connection
   is closed.
3. Otherwise the connection is admitted.

A rule matches when every non-empty field matches: `principals` (exact or `*`
suffix wildcard, such as `spiffe://cluster.local/ns/demo/*`), `namespaces` (the
peer's SPIFFE namespace) and `ports` (the destination port). A policy with no rules
matches nothing, so `ALLOW` with no rules denies everything, as in Istio. Plaintext
connections in PERMISSIVE mode have no identity, so only rules without principals
or namespaces can match them.

A denied connection is closed after the handshake and counted in
`plexus_authz_denied_total{listener}`. A calling proxy sees the reset and answers 502.

Open connections are checked again after every applied config, signalled on a
`watch` channel that `apply` bumps. The inbound handler subscribes before it reads
the config, so a change between the first check and the relay is never missed. A
connection that the new policies, or a switch to STRICT, no longer admit is closed.
Without this, a pooled upstream
connection from a calling proxy would keep access that had been revoked.

Enforcing at L4 keeps policy independent of the application protocol. L7 rules
are out of scope.
