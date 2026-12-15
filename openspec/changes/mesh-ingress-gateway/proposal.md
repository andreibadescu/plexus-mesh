# Proposal: ingress gateway and token hardening

## Why

Meshed services can only be called from inside the mesh. Clients outside the
cluster need an entry point that terminates their TLS, routes their requests by
host and path to mesh services over mesh mTLS, and checks their tokens before any
request reaches a workload. The review of the request-level policy change also
found three gaps in token handling: a token without `exp` never expires, a token
without `sub` matches `<iss>/*`, and `<iss>/<sub>` is ambiguous when one trusted
issuer is a prefix of another.

## Who benefits

- Platform teams expose mesh services to external clients on chosen host names,
  with HTTPS, without giving each service its own load balancer.
- Application teams route external traffic with the same `TrafficRoute` rules
  they use inside the mesh, and protect it with `AccessPolicy` and `JwtPolicy`.
- Teams that authenticate end users with an identity provider get tokens checked
  at the edge, with expiry required and request principals that name one issuer.

## What changes

- New CRD `Gateway` (`mesh.plexus.dev/v1alpha1`): a selector for gateway pods in
  its namespace, the namespaces whose routes may bind to it, and listeners, each
  with a port, protocol `HTTP` or `HTTPS`, host names and, for HTTPS, a TLS
  credential name.
- `TrafficRoute` gains `gateways`. A route that lists gateways applies to requests
  at those gateways for its `hosts`, which are then host names, and its
  destinations are mesh services. Routes without `gateways` keep applying to the
  mesh only.
- A pod annotated `plexus.dev/inject: gateway` in an injection-enabled namespace,
  with a container named `plexus-proxy`, runs as a gateway: the injector adds the
  control plane settings and token, but no capture or sidecar. The control plane
  gives gateway proxies their listeners and no capture listeners. Gateway pods are
  not mesh endpoints, so meshed clients call them in plaintext like other edge
  traffic.
- The proxy serves gateway listeners: HTTPS listeners load `tls.crt` and `tls.key`
  from a directory named after the credential under its certificate directory
  (`/etc/plexus/certs`, where the pod mounts the Secret), reload them when they
  change and reject the config while they are missing. Requests are routed by
  host and path and forwarded to mesh services over mesh mTLS with the gateway's
  identity, with `x-forwarded-for` and `x-forwarded-proto`.
- Every request at a gateway listener is checked like a request on an inbound port
  checked per request, with no peer identity: the path is normalized, bearer
  tokens are verified against the gateway's JwtPolicy issuers, and the access
  policies that select the gateway decide.
- Token hardening for every proxy: `exp` is required unless the issuer sets
  `allowMissingExpiry`, an `iat` in the future is refused, a token without `sub`
  carries no request principal, and a `requestPrincipals` pattern names the
  longest trusted issuer it starts with.
- Service ports named `https` (or with `appProtocol: https`) are TCP, not HTTP.
- `deploy/plexus-ingress.yaml` deploys an ingress gateway.

## Observable outcome

- With a Gateway and a bound TrafficRoute for `shop.example.com`, a client outside
  the mesh gets 200 from `echo` over HTTP and HTTPS through the gateway, and 404
  for another host, locally and on kind. The `echo` proxy sees the gateway's
  SPIFFE ID.
- With a JwtPolicy and an AccessPolicy selecting the gateway, a request without a
  token gets 403 on a protected path, one with a valid token gets 200 and one with
  a forged token gets 401, locally and on kind.

## Out of scope

- The egress gateway, which is the next change.
- TLS passthrough and routing by SNI, several certificates on one port, client
  certificates from external clients, TCP listeners and automatic certificates.
- Compatibility with the Kubernetes Gateway API.
- The other review notes on request checks: `;` parameters in paths, header values
  joined by commas and the Host header on loopback forwarding.
