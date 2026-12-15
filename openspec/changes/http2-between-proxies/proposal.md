# Proposal: HTTP/2 between proxies

## Why

A sidecar sends an application's HTTP/1.1 requests to a meshed endpoint over
HTTP/1.1 inside mesh mTLS. Each connection carries one request at a time, so
concurrent requests open one connection, and one mTLS handshake, each: a
workload that sends 50 requests at once to a service holds about 50 mTLS
connections to each of its pods, and so does every gateway. Connection counts,
handshake work and file descriptors on both proxies grow with concurrency
instead of with the number of peers. This is the last change of the
efficiency milestone.

Two findings of the proxy-scoping review are folded in, because they touch the
same paths:

- A scoped sidecar keeps the cluster of a route target outside its scope, so
  the target's pod addresses are known service endpoints, but it does not get
  that service's mesh endpoints. A captured connection to one of those pods
  is passed through as plaintext instead of using mTLS, which a PERMISSIVE
  server accepts without an identity.
- A NACK whose nonce the control plane no longer tracks (more than 16
  unanswered responses) is handled as a rejection of an unknown version: the
  stream's base is dropped and a complete config follows after the retry
  delay, although the proxy still answers the newer responses.

## Who benefits

- Operators of busy meshes and gateways: concurrent requests between two
  proxies share one connection, so connection counts and handshakes no longer
  grow with load.
- Operators who scope sidecars: route targets outside a scope keep mTLS to
  their pods.
- Anyone with a proxy that falls behind the control plane: a late rejection no
  longer triggers a needless complete config.

## What changes

- Proxies offer a second mesh protocol in the mTLS handshake, HTTP/2 between
  proxies. A sidecar or gateway sends the HTTP/1.1 requests of an HTTP cluster
  to a meshed endpoint over one multiplexed HTTP/2 connection per endpoint
  when the endpoint's proxy accepts it, and over HTTP/1.1, as today, when it
  does not (a proxy built before this change).
- The server proxy serves such a connection as HTTP: it applies the access
  policies per connection as today, or per request on ports checked per
  request, and delivers each request to the application over HTTP/1.1 with the
  Host header set from the request's authority. A policy change that refuses
  the peer closes the connection, as it closes a relayed one.
- Clusters whose upstream protocol is HTTP/2, TCP connections and connections
  to pod addresses are unchanged.
- Proxies count the HTTP connections they open to upstream endpoints by
  cluster and protocol in `plexus_upstream_connections_total`.
- A scoped sidecar gets the mesh endpoints of every service whose clusters it
  gets.
- A NACK for a response the control plane no longer tracks is counted and
  shown on `/debug/proxies`, and changes nothing else on the stream.
- `plexus-echo tally` can send requests concurrently, for the kind check.
- README, specs and the kind test cover HTTP/2 between proxies.

## Observable outcome

- 20 concurrent HTTP/1.1 requests through a client proxy to a meshed service
  use one mTLS connection between the proxies, and the application receives
  each of them over HTTP/1.1.
- A server proxy that offers only the earlier mesh protocol still gets
  HTTP/1.1 requests from a new client proxy, and a client proxy that offers
  only the earlier protocol is still served by a new server proxy.
- Per-request checks and revocation keep working over HTTP/2 between proxies.
- In kind, 40 concurrent requests from the meshed client to echo add at most
  one mTLS connection on each echo sidecar.

## Out of scope

- HTTP/2 to applications that speak HTTP/1.1, and HTTP/1.1 upgrades
  (WebSockets) across proxies.
- Several HTTP/2 connections per endpoint, or limits on streams per connection
  beyond the HTTP/2 defaults.
- HTTP/2 keep-alive pings between proxies.
- Changing L4 traffic (TCP services, pod addresses, egress tunnels).
