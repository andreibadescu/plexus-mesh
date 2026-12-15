# Design: request-level policy and JWT authentication

## Model

- `AccessRule` gains `methods`, `paths` and `headers` (map from header name to
  allowed values). `AccessSource` gains `requestPrincipals`. Values in `paths`,
  `headers` and both principal lists match exactly, or by prefix with a trailing
  `*`, or by suffix with a leading `*`. `*` alone matches any value, so a header
  rule `x-tenant: ["*"]` only asks for the header to be present.
- `JwtPolicySpec { selector, issuers: [{ issuer, audiences, jwks }] }`. `jwks` is
  a JSON Web Key Set as a string.
- `Workload` gains the pod address. `LocalInbound` gains `protocol` (default `tcp`).
- `InboundPolicy` gains `http_ports` and `jwt_issuers`. `AccessRule` and
  `AccessSource` in PXDS mirror the CRD fields.

## Selection (control plane)

- JWT issuers: `JwtPolicy` objects whose selector matches, first those in the
  workload's namespace, then those in the root namespace, each in name order. An
  issuer whose key set does not parse is dropped with a warning. The first policy
  that names an issuer wins, so a namespace policy overrides a root one.
- HTTP ports: for a local proxy, the target ports of inbound listeners declared
  `protocol: http`. For a pod, the target ports of Services whose endpoints have
  the pod's address, if every Service port that targets that port is HTTP. The
  pod comes from the authenticated binding introduced by the policy change (pod
  name and service account), so a proxy cannot claim another pod's ports.

## Enforcement (proxy)

A port is checked per request when it is in `http_ports` and either a selected
access policy has a rule with request fields or a JWT issuer is configured. For
those ports the inbound listener terminates mTLS as before, then serves HTTP/1.1
and h2c itself and forwards each request to `127.0.0.1:<port>` over one
upstream connection per downstream connection, in the downstream HTTP version.
Plaintext in PERMISSIVE mode is served the same way, except traffic that starts
with a TLS record: it cannot be parsed, so it gets the per-connection check.

For each request:

1. The path is normalized: percent-encoded unreserved characters are decoded,
   repeated slashes are merged and `.` and `..` segments are removed. A path with
   an encoded `/` or `\` gets 400. The application receives the normalized path
   and the original query.
2. If JWT issuers are configured and the request has an `Authorization: Bearer`
   header, the token must verify, or the request gets 401 and counts in
   `plexus_jwt_rejected_total{listener}`. Two `Authorization` headers, or a
   `Bearer` header that is not `Bearer <token>`, also give 401. Other schemes are
   left to the application.
3. The access policies are evaluated with the peer identity, port, method,
   normalized path, headers and the token's `<iss>/<sub>`. A refused request gets
   403 and counts in `plexus_authz_denied_total{listener}`.
4. Forwarded requests count in `plexus_requests_total{cluster="inbound|<port>"}`.

The per-connection check still runs where requests are not checked. There, a
rule with request fields cannot be evaluated, so it fails closed: in an ALLOW
policy it matches nothing, and in a DENY policy its request fields are ignored,
so it refuses every source it names. Whatever the per-connection check admits, the
per-request check would admit for every request.

Config changes: each request reads the current config, so policy changes apply to
open per-request connections at their next request. A plaintext per-request
connection is closed when the mode becomes STRICT. An open per-connection relay
on a port that becomes checked per request is closed, so the client reconnects
and its requests are checked.

## JWT verification

Verification lives in `plexus-identity`, so the control plane validates key sets
with the same code the proxy uses. It is written on `ring`, which the mesh
already uses for TLS:

- Compact JWS with three base64url parts, at most 16 KiB. Header `alg` must be
  RS256, RS384, RS512, PS256, PS384, PS512, ES256, ES384 or EdDSA. `none`, HMAC
  algorithms and a `crit` header are refused.
- The `iss` claim selects the issuer. Candidate keys match the header `kid` when
  it is set and the key's `alg` when the key names one. RSA keys need at least
  2048 bits.
- `exp` and `nbf` are checked when present, with 60 seconds of clock skew. When
  audiences are configured, `aud` (a string or a list) must contain one of them.
- The request principal is `<iss>/<sub>`. The token is forwarded unchanged.

There is no state to lose: issuers and keys live in the `JwtPolicy` objects.

## Testing

- Unit tests: rule matching with request fields and the fail-closed per-connection
  semantics, path normalization, JWT verification with the RFC 7515 RS256 and
  ES256 examples and generated ES256 keys, translation and the Kubernetes source.
- Integration tests in `plexus-e2e` with real proxies and tokens minted by
  `plexus-echo` from a key generated at test time, so no private key is committed.
- Kind: after the existing checks, apply a `JwtPolicy` and a request-level
  `AccessPolicy` to `echo` and check 200, 401 and 403 answers.
