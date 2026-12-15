# Proposal: egress gateway

## Why

Meshed workloads reach hosts outside the cluster through plain passthrough: the
sidecar forwards any captured connection it does not know, so a platform team
cannot name the hosts workloads may call, cannot send that traffic through a few
known exit pods, and cannot decide by workload identity who may call which
external host. The gateway-hardening review also noted that a slow request body,
or an HTTP/2 stream that never ends, keeps a gateway request in progress, so the
idle timeout never applies and only a route `timeout` bounds it.

## Who benefits

- Platform teams get one place where traffic leaves the mesh: gateway pods that
  firewalls can single out, with access policies by SPIFFE identity and host
  name, and a mesh setting that refuses every unregistered destination.
- Application teams register the external hosts they call in an
  `ExternalService` and keep calling them by name, over HTTP or their own TLS.
- Operators of ingress gateways get a default bound on requests whose route sets
  no timeout.

## What changes

- New CRD `ExternalService` (`mesh.plexus.dev/v1alpha1`): host names outside the
  mesh, ports with protocol `HTTP` or `TLS`, optional addresses to use instead of
  DNS, and an optional egress gateway (`namespace/name` of a `Gateway`).
- `Gateway` listeners gain protocol `EGRESS`: on gateway pods, a listener that
  accepts mesh mTLS from sidecars and opens tunnels (HTTP CONNECT) to the
  ExternalService hosts and ports that name the Gateway, from the namespaces it
  admits.
- Sidecars send a captured connection to an unknown address on an
  ExternalService port by the host name in its first HTTP request or its TLS
  server name: through a CONNECT tunnel over mTLS to a ready pod of the egress
  gateway, or, without a gateway, straight to the service's addresses or its
  resolved host name. The gateway connects by name, so a workload cannot pick
  the address behind an allowed host.
- `AccessPolicy` rules gain `hosts` (exact, `*.suffix` or `*`), matched against
  the Host of a request checked per request or at a gateway, and against the
  host of a tunnel at an egress listener, where the policy also sees the peer
  identity and the destination port.
- Outbound policy `REGISTRY_ONLY` (control plane `PLEXUS_OUTBOUND_POLICY=registry-only`,
  or `settings.outboundPolicy` in local mode): sidecars close captured
  connections to addresses that are not a service, a mesh endpoint, a service
  endpoint or a registered external host and port, and count them. The default
  `ALLOW_ANY` keeps passthrough.
- Ingress gateway listeners answer 504 when a request on a route without
  `timeout` has no response within the gateway request timeout (default 60
  seconds, `PLEXUS_GATEWAY_REQUEST_TIMEOUT_SECONDS`, 0 turns it off).
- `deploy/plexus-egress.yaml` deploys an egress gateway. The README documents
  egress, the outbound policy and the request timeout, and states in its security
  notes that slow request bodies and HTTP/2 streams without an end keep a
  request in progress, so only a timeout bounds them.

## Observable outcome

- With an ExternalService for `api.example.com` through an egress gateway and an
  access policy that admits `sa/client` for that host, the client gets 200 from
  the external server over HTTP and over TLS, locally and on kind; another
  identity's connections are closed, and the gateway counts both by identity.
- With `REGISTRY_ONLY`, a captured connection to an unregistered address or host
  is closed and counted, while services and registered hosts keep working,
  locally and on kind.
- With a gateway request timeout of 1 second, a slow request on a route without
  `timeout` gets 504 at an ingress gateway, and one on a route with a longer
  timeout gets 200.

## Out of scope

- TLS origination (the gateway encrypting plaintext requests), HTTP routing,
  retries and per-request rules for external traffic: tunnels carry bytes.
- External TCP services without a host name in their traffic, wildcard
  ExternalService hosts, HTTP/2 prior knowledge, IPv6 and proxies resolving
  host names for applications.
- A per-namespace outbound policy, connection pools and outlier settings for
  external hosts, and egress for the gateway pods' own traffic.
- Checking that the HTTP Host inside a TLS tunnel matches its server name.
- The other review notes: `%253B` in paths, quote-aware splitting of header
  values and the joined value used by ALLOW header conditions.
