# Design: proxy scoping

## Resource

```yaml
apiVersion: mesh.plexus.dev/v1alpha1
kind: ProxyScope
metadata: { name: client, namespace: demo }
spec:
  selector: { matchLabels: { app: client } }   # omit for the whole namespace
  hosts: ["./echo", "plexus-system/*", "*/api.payments.example"]
```

Each entry is `NAMESPACE/HOST`. `NAMESPACE` is a namespace, `.` for the
proxy's own namespace (so one scope in the root namespace can say "my own
namespace" for every proxy) or `*` for any. `HOST` is `*`, a service name, or
an external host name, exactly or as `*.suffix`. External hosts belong to the
namespace of their ExternalService. Entries without a `/` or with an empty
part are skipped with a warning; a scope whose entries are all invalid is an
empty scope, which still keeps the proxy's own listeners working.

The scope that applies is found as for `MtlsPolicy`: the first scope in name
order in the proxy's namespace whose non-empty selector matches its workload,
else the first one there without a selector, else the first one without a
selector in the root namespace, else none. Only one scope applies; scopes are
not merged, so a workload scope replaces the namespace scope rather than
adding to it. That keeps "which scope applies" a single answer on
`/debug/proxies`.

Gateways ignore scopes: their routes come from Gateways and TrafficRoutes, and
an egress gateway needs every ExternalService that names it.

## Building a scoped config

`proxy_config` builds every cluster as today, so route validation still sees
the whole mesh. With a scope it then keeps:

- virtual hosts, service addresses and mesh endpoints of the services in the
  scope (a route table whose port has no service in scope is dropped);
- external destinations whose ExternalService namespace and host match;
- the route tables that the proxy's own listeners name, empty if no service in
  scope uses that port, so explicit listeners still validate;
- exactly the clusters that the kept route tables, service addresses,
  listeners and external destinations name.

Pruning clusters by reference means a TrafficRoute of a service in scope that
sends traffic to a service outside it keeps working: the destination's
cluster comes along, but its service address and virtual host do not. Subset
clusters that no route uses are not sent to scoped proxies.

A service outside the scope is an unknown destination: with `ALLOW_ANY` a
connection to it passes through as plaintext (and a STRICT server refuses it),
with `REGISTRY_ONLY` it is closed and counted. A scope is therefore also a
reachability limit under `REGISTRY_ONLY`, but not an access control: access
policies on the server still decide who may call it.

A scope change, or a service entering or leaving a scope, changes the config
and is sent like any other change, as a delta to proxies that accept them.

## Config versions

`version` becomes the first 16 bytes of the SHA-256 digest of the encoded
config, in hex (32 characters), computed with aws-lc-rs, which the control
plane already uses for TLS. The default hasher made collisions cheap to find
and is not stable across Rust releases. After an upgrade a proxy reports a
16-character version that never equals a new one, so it gets one complete
config, as after any control plane restart with a different config.

## Delta property test

`proptest` (a dev dependency of `plexus-api` only, default features off)
generates pairs of configs with unique keys and random contents, including a
missing or default inbound policy, and checks that
`apply(base, diff(base, next)) == canonical(next)`, and that a delta removing
a key the base lacks is refused. `canonical` now turns a missing inbound
policy into the default one, which is what `apply` returns and what the proxy
does with a config without one.

## Recovery

Scopes add no state: a scope lost or deleted gives the proxy the whole mesh
again on the next config. The version change costs one complete config per
proxy on upgrade.
