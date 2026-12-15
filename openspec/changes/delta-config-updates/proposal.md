# Proposal: delta config updates

## Why

The control plane sends every proxy its complete configuration whenever
anything in it changes. Endpoints change most often (a pod starts, stops or
becomes ready), and each such change resends every cluster, route table,
service address and mesh endpoint to every proxy, although only the clusters of
one service differ. The bytes on the wire, and the work of encoding and
decoding them, grow with the size of the mesh times the number of proxies on
every change. This is the second change of the efficiency milestone; proxy
scoping and HTTP/2 between proxies follow as separate changes.

## Who benefits

- Operators of larger meshes get much smaller config pushes on endpoint and
  policy changes, so less control plane bandwidth and CPU.
- Operators keep rolling upgrades working: proxies built before this change,
  and a control plane built before it, keep exchanging complete configs.

## What changes

- A proxy asks for deltas in the node it sends first. The control plane then
  sends, instead of the complete config, the resources that changed since the
  config it last sent to that proxy, by key, with the keys of removed ones:
  listeners, route tables, clusters, service addresses, mesh endpoints and
  external destinations, plus the inbound policy and the outbound policy when
  they changed. Each delta names the version it applies to.
- The proxy applies a delta to the config of the version it runs, then checks
  and applies the result as it does a complete config. It rejects a delta for
  any other version and keeps its config.
- The control plane sends a complete config on a new stream when the proxy
  runs another version, after any rejection, and to proxies that do not ask for
  deltas. When a proxy rejects a delta because it runs another version than the
  delta's base, the complete config follows at once instead of after the retry
  delay.
- The control plane counts delta pushes in `plexus_control_delta_pushes_total`
  and the encoded size of all pushes in `plexus_control_push_bytes_total`.
- README and the PXDS protocol comments describe deltas.

## Observable outcome

- In a mesh of 50 services, a new endpoint of one service reaches a proxy that
  asks for deltas as a delta with only that service's clusters, much smaller
  than the complete config, and requests reach the new endpoint.
- A removed service arrives as removals, and the proxy's config dump no longer
  lists its cluster and service address.
- A proxy that does not ask for deltas still gets complete configs.
- After a rejection, the next config a proxy receives is complete.
- In kind, scaling a meshed deployment reaches the sidecars as deltas while
  traffic keeps flowing.

## Out of scope

- Finer resources than a route table: a changed route resends the route table
  of its port, with the virtual hosts of every service on that port.
- Deltas across reconnects to a proxy on an older version: the control plane
  does not keep past configs, so such a proxy gets one complete config.
- Computing each proxy's config incrementally on the control plane, and
  converting only changed resources on the proxy.
- Sending a proxy only the resources it needs (the proxy scoping change).
