# Design: HTTP/2 between proxies

## Negotiation

Mesh mTLS already uses ALPN: clients offer `plexus-mesh`, and the inbound
listener treats a ClientHello that offers it as mesh traffic. This change adds
`plexus-mesh-h2`, which means "HTTP/2 between proxies, carrying requests that
the application receives as HTTP/1.1".

- For HTTP clusters with upstream protocol HTTP/1.1, a client proxy offers
  `plexus-mesh-h2, plexus-mesh` to meshed endpoints. Every other mesh
  connection (HTTP/2 clusters, TCP clusters, pod addresses, egress tunnels)
  keeps offering `plexus-mesh` alone, so nothing else changes.
- The inbound listener's server config lists `plexus-mesh-h2, plexus-mesh`.
  rustls picks the first protocol in the server's order that the client
  offers, so a new client and a new server agree on `plexus-mesh-h2`.
- A proxy built before this change offers or accepts only `plexus-mesh`, so a
  mixed pair settles on it and HTTP/1.1, as today. The sniffer still keys on
  `plexus-mesh`, which new clients keep offering.
- The egress listener keeps a server config with `plexus-mesh` alone.

The server needs no knowledge of the port's protocol: the client only offers
`plexus-mesh-h2` for HTTP/1.1 clusters, and the protocol name says how to
reach the application. HTTP/2 clusters keep sending HTTP/2 over `plexus-mesh`,
which the server relays or serves as today.

## Client side

Each endpoint state already holds an HTTP/1.1 pool and one HTTP/2 sender. For
an HTTP/1.1 cluster and a meshed endpoint:

1. Reuse the endpoint's open HTTP/2 sender if there is one.
2. Otherwise, unless the endpoint answered with `plexus-mesh` before, take the
   endpoint's HTTP/2 lock so that concurrent first requests open one
   connection, and check again for an HTTP/2 sender or an idle HTTP/1.1
   connection.
3. Otherwise take a connection slot (circuit breaking is unchanged), connect
   offering both protocols, and use the negotiated one: HTTP/2 is stored as
   the endpoint's sender; `plexus-mesh` marks the endpoint as an HTTP/1.1 peer
   and the connection joins the HTTP/1.1 pool. An HTTP/1.1 peer skips the lock
   and opens connections as today, still offering both protocols, so a peer
   that is upgraded in place moves to HTTP/2 on its next new connection.

A request is rewritten for HTTP/2 only when it can be: the authority comes from
the Host header (`upstream` when there is none), the path from the request
target, and Host is removed. CONNECT, a target that is not a path, or a Host
that is not a valid authority go over an HTTP/1.1 connection offering
`plexus-mesh` alone, as today. Responses are marked HTTP/1.1 for the
downstream connection.

Retries, timeouts, outlier detection and least-request balancing work on
attempts and endpoints and are unchanged. `maxConnections` counts the one
HTTP/2 connection per endpoint. A reset stream or a closed connection is an
upstream reset, as for HTTP/2 clusters today; the next request opens a new
connection.

Both ends allow header lists up to 408 KiB on these connections (hyper's
HTTP/1.1 read buffer), so requests and responses that pass over HTTP/1.1 pass
here too; hyper's HTTP/2 default is 16 KiB.

## Server side

After the handshake, the inbound listener branches on the negotiated
protocol. For `plexus-mesh-h2`:

- If the port is not checked per request, the access policies are applied to
  the peer once, as for a relayed connection, and a refused peer is closed.
- The connection is served by an HTTP/2-only server. For each request, a port
  checked per request gets the full request check (normalization, JWT, policy)
  as today; another port gets the connection-level policy check against the
  current config. Each request goes to the application over HTTP/1.1 with
  Host set from the request's authority, through the same per-connection
  application client the per-request path uses.
- On every config change, a connection on a port not checked per request is
  closed when the policies no longer admit the peer, so long streams are cut
  as relayed connections are. Requests on the connection are counted in
  `plexus_requests_total` under cluster `inbound|<port>`.

The per-request serving path for HTTP/1.1 and h2c from applications is the same
code with the application's own protocol, and now also re-reads whether the
port is checked per request on each request.

## Metrics

`plexus_upstream_connections_total{cluster, protocol}` counts HTTP connections
a proxy opens to upstream endpoints, `protocol` being `http1` or `http2`. The
kind check and the tests read it to show which protocol was used.

## Scoped mesh endpoints

`proxy_config` builds mesh endpoints after pruning clusters: a service's mesh
endpoints are kept when the service is in scope or any of its clusters
(including subset clusters) is kept. Captured connections to those pods then
use mTLS with the pod's identity, as for services in scope.

## NACKs for untracked responses

The control plane keeps the last 16 unanswered responses per stream. A NACK
whose nonce is not among them is older than every tracked response, so the
proxy will still answer those. Such a NACK is counted and recorded on
`/debug/proxies` with an empty version, and the stream's base, current version
and retry state stay as they are. A rejection of a tracked response is handled
as before.

## Recovery

No new state. A proxy that loses its HTTP/2 connection opens a new one on the
next request; a proxy rolled back to an earlier build negotiates `plexus-mesh`
again.
