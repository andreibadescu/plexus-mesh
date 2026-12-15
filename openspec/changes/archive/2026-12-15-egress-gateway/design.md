# Design: egress gateway

## Model

- `ExternalServiceSpec { hosts, ports: [{ name, port, protocol }], addresses,
  egressGateway }`. `protocol` is `HTTP` (the host comes from the request's Host)
  or `TLS` (the host comes from the TLS server name). `addresses` are IP
  addresses used instead of resolving the host name. `egressGateway` is `name`
  (in the ExternalService's namespace) or `namespace/name` of a `Gateway`.
- `GatewayProtocol::Egress` for Gateway listeners; `AccessRule.hosts`.
- `MeshSettings.outboundPolicy`: `ALLOW_ANY` (default) or `REGISTRY_ONLY`, set by
  `PLEXUS_OUTBOUND_POLICY` (`allow-any` or `registry-only`) on the control plane.
- `Workload.ready`: the pod's Ready condition is true and it is not being
  deleted. Local `workloads` entries default to ready.
- `LocalProxy.captures`: listeners that behave like the outbound capture listener
  with a fixed original destination, so that local tests and proxies without
  iptables exercise capture.
- PXDS: `ProxyConfig.external_destinations` and `ProxyConfig.outbound_policy`, a
  listener kind `EgressListener { destinations }`,
  `OutboundCaptureListener.original_destination` and `AccessRule.hosts`. An
  `ExternalDestination` has a host, a port, a protocol, addresses and, for
  sidecars, the name of the cluster of its egress gateway.

## Registry (control plane)

ExternalServices are mesh-wide, like Services. Hosts are lowercased; a host that
is not a DNS name (letters, digits, `-` and dots, no empty label, no trailing
dot) is skipped, and a service with an address that is not an IP address is
skipped, with a warning. Each host and port belongs to the first ExternalService
in namespace and name order that lists it; later ones are skipped for it.

Every proxy gets every destination. A destination with an egress gateway names
the cluster `egress|<namespace>/<name>`: one endpoint per ready gateway pod in
the Gateway's namespace that its selector matches, at the port of its first
`EGRESS` listener, expecting the SPIFFE ID of the pod's service account. If the
Gateway does not exist or has no `EGRESS` listener, the cluster has no
endpoints and connections for its destinations are closed: naming a gateway
never falls back to a direct connection. Admission is enforced by the gateway
itself, which only lists admitted destinations.

## Egress listeners (control plane)

A gateway proxy gets, for each Gateway that selects it, its first `EGRESS`
listener (later ones are skipped with a warning), under the existing rule of one
listener per port. The listener lists the destinations of the ExternalServices
whose `egressGateway` names that Gateway, from namespaces it admits
(`routeNamespaces`), for hosts that the listener's `hosts` serve. `tls` is
ignored on `EGRESS` listeners.

## Capture (sidecar)

A captured connection to `dst` goes, in order, to:

1. a service VIP or a mesh endpoint, as before;
2. a service endpoint (an IP endpoint of any cluster, such as a pod without a
   sidecar): passthrough;
3. on a port that some destination uses: the host name read from the first
   bytes. The proxy reads until a TLS ClientHello is complete (its server name)
   or an HTTP/1 request head is complete (the authority of an absolute-form
   target, else the single Host header, without port and lowercased), for at
   most 64 KiB and 5 seconds. Two Host headers, or an authority that differs from
   the Host header, give no host. A destination with that host, port and
   protocol takes the connection;
4. anything else: passthrough with the bytes already read under `ALLOW_ANY`, or
   closed and counted in `plexus_outbound_blocked_total` under `REGISTRY_ONLY`.

Through a gateway, the sidecar picks an endpoint of the gateway cluster,
connects with mesh mTLS, sends `CONNECT host:port HTTP/1.1`, and on 200 writes
the bytes it read and relays both ways; any other answer closes the connection.
Without a gateway, it connects to the destination's addresses, or to the
addresses its host resolves to, in order, within 10 seconds. Both count in
`plexus_external_connections_total{listener, destination, peer_identity, result}`
with result `ok` or `failed`.

Server-first protocols on such a port wait for the 5-second read before passing
through. Domain fronting (an allowed TLS server name with another HTTP Host
inside) is not detected.

## Egress listener (gateway proxy)

The listener accepts only mesh mTLS (the client must present a SPIFFE ID of the
trust domain), with a 10-second handshake, then serves HTTP/1.1 whose request
headers must arrive within the gateway idle timeout. It answers:

- 405 to any method but CONNECT;
- 404 to a CONNECT whose host and port it does not list;
- 403 when the access policies that select the gateway refuse the peer
  identity, the destination port and the host;
- 502 when the connection to the destination's addresses or resolved host fails;
- 200 otherwise, then relays the upgraded connection until either side closes.

Each outcome counts in `plexus_external_connections_total` with result `ok`,
`unknown`, `denied` or `failed`. The listener's connection cap applies; a
tunnel is a request in progress, so the idle timeout does not close it. After
every applied config, open tunnels are checked again, and a tunnel whose
destination is no longer listed or whose peer is no longer admitted is closed,
as inbound connections are.

## Host conditions

`hosts` patterns are lowercased and match exactly, by `*.suffix` (a longer host
ending in `.suffix`) or `*`. On a request checked per request or at a gateway,
the host is the Host header after the Host rules, without port. On a tunnel, it
is the CONNECT host, and methods, paths, headers and request principals are
unknown: an ALLOW rule that names them matches nothing and a DENY rule ignores
them. Without a host (connection checks), `hosts` fails closed like the other
request fields, and it counts as one, so HTTP ports with such rules are checked
per request.

## Gateway request timeout

`GatewayLimits.request_timeout` (default 60 seconds) is used as the route timeout
on HTTP and HTTPS gateway listeners when the route sets none: it covers every
attempt until the response starts. It does not bound a response body or a slow
reader, and a route can only lengthen it with its own `timeout`.

## Recovery

There is no state to lose. ExternalServices, Gateways and policies are
Kubernetes objects, and tunnels live with their connections. Without a control
plane, proxies keep their last config; without ready gateway pods, connections
through the gateway are closed rather than sent directly.

## Testing

- Unit tests: translation of the registry, egress listeners, gateway clusters,
  the outbound policy and capture listeners; the Kubernetes source; host
  conditions; host name reading; config conversion.
- Integration tests in `plexus-e2e`: a local egress gateway proxy (its address
  comes from a `workloads` entry), a client proxy with capture listeners whose
  original destinations are echo servers over HTTP and TLS (with a test CA), a
  registry-only mesh, and the gateway request timeout.
- Kind: `deploy/plexus-egress.yaml`, echo servers outside the cluster on the
  kind Docker network over HTTP and TLS, an ExternalService with their address,
  an access policy for `sa/client`, then the control plane switched to
  `registry-only`.
