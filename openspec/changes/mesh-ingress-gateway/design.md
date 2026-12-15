# Design: ingress gateway and token hardening

## Model

- `GatewaySpec { selector, routeNamespaces, listeners: [{ name, port, protocol,
  hosts, tls: { credentialName } }] }`. `protocol` is `HTTP` or `HTTPS`. Empty
  `hosts` serves every host. Empty `routeNamespaces` admits routes from the
  Gateway's namespace only, and `["*"]` admits every namespace.
- `TrafficRouteSpec.gateways`: `name` (in the route's namespace) or
  `namespace/name`.
- `Workload.gateway` is set for pods annotated `plexus.dev/inject: gateway`.
  `LocalProxy.gateway` marks a local proxy as a gateway.
- PXDS: a new listener kind `GatewayListener { route_table, tls_credential }` and
  `JwtIssuer.allow_missing_expiry`.

## Who is a gateway

The control plane decides, from the authenticated binding introduced by the policy
change: the proxy's pod (pod name and service account) must carry the gateway
annotation, or its local proxy entry must say `gateway: true`. A proxy cannot
make itself a gateway, and a Gateway that selects ordinary sidecars gives them
nothing, so it cannot make them bind the application's ports. Gateway proxies get
no capture listeners: without iptables, the inbound capture listener would
forward connections to itself.

Gateway pods are workloads, so their labels select Gateways and policies, but
their endpoints are not mesh endpoints: their listeners serve edge traffic, not
mesh mTLS.

## Listeners and routes (control plane)

For a gateway proxy, Gateways in its namespace whose selector matches, in name
order, give one listener per port on `0.0.0.0`. A later listener on a port already
taken is skipped with a warning, as is an `HTTPS` listener without a valid
credential name (lowercase letters, digits, `-` and `.`, not starting with `.`).
Each port has the route table `gateway|<port>`.

The route table holds one virtual host per host name of the TrafficRoutes bound
to that Gateway: routes whose `gateways` name it, from a namespace the Gateway
admits, in namespace and name order. A host is served when one of the listener's
hosts matches it (exact, `*.suffix` or `*`). The first route naming a host wins;
later ones are skipped for that host with a warning, so a second team cannot take
over a host. Rules translate as for the mesh, with destinations resolved in the
route's namespace and the destination's first port unless it names one. There is
no default route: a request for another host or path gets 404.

Mesh virtual hosts ignore routes that list gateways.

## TLS credentials (proxy)

The certificate and key never reach the control plane or PXDS. The control plane
needs no access to Secrets: the gateway pod mounts its own Secret at
`/etc/plexus/certs/<credential>/` (the proxy's `--cert-dir`), as Kubernetes TLS
Secrets lay out `tls.crt` and `tls.key`. The name check keeps reads inside that
directory.

Applying a config loads every credential its gateway listeners use before
anything changes. A missing or invalid credential rejects the config, and the
control plane's 5-second retry applies it once the files are there. On each new
connection, at most every 5 seconds, the proxy re-reads the files and swaps in a
changed certificate. A changed file that does not load keeps the previous
certificate and logs a warning. TLS 1.2 and 1.3 are offered with ALPN `h2` and
`http/1.1`.

There is no state to lose: Gateways and routes are Kubernetes objects and
certificates are mounted Secrets.

## Requests at gateways (proxy)

Each request on a gateway listener is checked with the same code as a request on
an inbound port checked per request, with no peer identity and the listener port:

1. The path is normalized, and an encoded `/` or `\` gets 400.
2. With JWT issuers configured, an `Authorization: Bearer` token must verify, or
   the request gets 401.
3. The access policies that select the gateway workload decide, or the request
   gets 403. Rules with `principals` or `namespaces` never match edge traffic.

Before these steps, a request with more than one Host header gets 400, since
another hop could pick the other one. The normalized path is used for routing
and forwarded. The Host header is kept, except that a request with a URI
authority (absolute form, or HTTP/2) gets that authority as its Host, since
routing uses it. The proxy sets `x-forwarded-proto` to `http` or `https` and
appends the client address to `x-forwarded-for`. Requests go to the chosen
cluster with retries, timeouts and mesh mTLS as on the outbound path, so the
backend sees the gateway's SPIFFE ID.

## Token hardening

- `exp` is required unless the issuer sets `allowMissingExpiry`, for issuers
  that sign tokens without expiry, such as legacy Kubernetes service account
  tokens.
- An `iat` later than now plus the 60-second clock skew is refused.
- A token without a non-empty `sub` verifies but carries no request principal, so
  it matches no `requestPrincipals` pattern, not even `*`.
- When access policies are converted in the proxy, each `requestPrincipals`
  pattern is resolved against the workload's trusted issuers: `*` matches any
  principal; a pattern that starts with a trusted issuer followed by `/` names the
  longest such issuer and matches tokens from that issuer whose `sub` matches the
  rest; any other pattern is matched against `<iss>/<sub>`. With trusted issuers
  `https://a` and `https://a/b`, the pattern `https://a/b/admin` matches subject
  `admin` of `https://a/b` only, not subject `b/admin` of `https://a`.

## Protocol detection

`https` ports were detected as HTTP because the name starts with `http`. Their
traffic is TLS, so they are TCP now. This matters for meshed clients calling a
gateway's HTTPS port.

## Testing

- Unit tests: translation of gateways, the Kubernetes source, the injector's
  gateway mode, token verification and request principal patterns.
- Integration tests in `plexus-e2e` with a local gateway proxy, a test CA from
  `plexus-identity` for the HTTPS listener and tokens minted at test time.
- Kind: `deploy/plexus-ingress.yaml` with a Secret made by `openssl` in the test
  VM, then `curl` from the VM to the gateway's node ports, over HTTP and HTTPS,
  with and without tokens.
