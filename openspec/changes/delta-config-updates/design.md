# Design: delta config updates

## Protocol

PXDS keeps one stream per proxy and the same ACK and NACK exchange. Three
fields are added, so older peers ignore them:

- `Node.accepts_deltas`: the proxy can apply deltas. A control plane built
  before this change ignores it and keeps sending complete configs, which the
  new proxy still applies. A proxy built before it never sets it, so the new
  control plane sends it complete configs only.
- `DiscoveryResponse.delta`, set instead of `config`: a `ConfigDelta` with
  `base_version`, the changed resources of each kind and the keys of the
  removed ones, and the inbound and outbound policies when they changed.
  `version_info` stays the version of the complete config the delta produces,
  so versions, ACKs, `/debug/proxies` and the proxies' version metric mean what
  they meant.

Resources are keyed as the proxy already requires them to be unique:
listeners, route tables and clusters by name, service addresses and mesh
endpoints by `address:port`, and external destinations by `host:port`. The port
never contains a colon, so `address:port` is unique for IPv6 addresses too. A
changed resource is sent whole; a cluster with one new endpoint is resent with
all its endpoints. Route tables are per port and hold the virtual hosts of all
services on that port, so a route change resends that table; endpoint changes,
the most frequent ones, touch only clusters and mesh endpoints.

`plexus_api::delta` holds the shared logic: `diff(base, next, base_version)`
for the control plane and `apply(base, delta)` for the proxy, with unit tests
that `apply(base, diff(base, next))` gives `next` with its lists sorted by key
(`canonical`). The proxy does not depend on list order: every list becomes a
map keyed as above, and listeners are bound by address.

## Control plane

Each stream keeps the version and config last sent to its proxy as the base
of the next delta; it assumes the proxy applies responses in order, which the
stream guarantees. A new stream has no base. When the proxy's version in its
first request equals the config the control plane computes, nothing is sent
(as before) and that config becomes the base; otherwise the first response is
complete. The control plane keeps no past configs, so a proxy on an older
version gets one complete config after a reconnect or a control plane restart.

Any NACK clears the base, so the next response is complete. A NACK of a delta
whose base differs from the version the proxy reports means the proxy never
had that base (it rejected an earlier response that the delta was built on).
That is not a rejection of the version itself, so the version is not held back
for the 5-second retry; if it was the newest response sent, the complete
config is sent at once. A rejection of a version for its content keeps today's
retry. An older NACK that newer responses have overtaken changes nothing but
the status, so pipelined rejections do not resend a config twice.

Each stream holds one config, so control plane memory grows by one config per
connected proxy. Proxy scoping, the next change, makes those configs smaller.
`plexus_control_pushes_total` keeps counting every push;
`plexus_control_delta_pushes_total` counts deltas and
`plexus_control_push_bytes_total` the encoded size of every response, so an
operator can see what deltas save. `/debug/proxies` shows whether a proxy
accepts deltas.

## Proxy

The proxy keeps the PXDS config of the version it applied, across reconnects.
For a complete config it uses that config; for a delta it requires
`base_version` to be the applied version, applies the delta and rejects
removals of keys it does not have and duplicate keys. The result is converted
and applied exactly like a complete config: validated whole and applied
atomically, with clusters keeping their pools and outlier state. Rejections
keep the previous config and version, and the stored PXDS config only changes
when an apply succeeds, so the two never disagree. Converting the whole config
on every update costs proxy CPU in proportion to its size; making that
incremental is out of scope, and proxy scoping reduces the size.

## Recovery

No state outlives a process except the proxy's applied config, which a
complete config replaces at any time. Any disagreement about the base, from a
lost response, a rejection or a restarted control plane, ends in one complete
config, so a proxy cannot drift from what the control plane computes.
