# Proposal: request-level policy and JWT authentication

## Why

`AccessPolicy` decides per connection, by peer identity, namespace and port. Many
services need finer rules: anyone in the mesh may read `/public`, only the admin
tool may call `/admin`, and only `GET` is allowed from a namespace. Services that
are called on behalf of end users also need to check the user's token, not only
the calling workload.

## Who benefits

- Application teams restrict callers by HTTP method, path and header, without
  writing that logic in every service.
- Teams with an identity provider accept only requests that carry a valid JWT
  from it, and grant access by token issuer and subject.

## What changes

- `AccessPolicy` rules gain request fields: `methods`, `paths` (exact, or with a
  `*` prefix or suffix wildcard) and `headers` (name to allowed values). Sources
  gain `requestPrincipals` (`<issuer>/<subject>` of a validated JWT).
- New CRD `JwtPolicy` (`mesh.plexus.dev/v1alpha1`): a workload selector and a
  list of issuers, each with optional audiences and an inline JSON Web Key Set.
  A request that carries an invalid bearer token is rejected with 401. A request
  without a token passes unless a rule asks for a request principal.
- The control plane tells each proxy which of its workload's ports carry HTTP,
  from the Services that select the pod (or `protocol: http` on a local inbound
  listener).
- When a workload has a policy with request fields, or a `JwtPolicy`, its proxy
  checks each request on those HTTP ports and answers a refused request with 403.
  Other ports and other workloads keep the per-connection check unchanged.
- Paths are normalized before matching, and the application receives the
  normalized path.

## Observable outcome

- With a rule that allows `GET /public/*`, a `GET /public/a` gets 200 and a
  `POST /public/a` or `GET /private` gets 403, locally and on kind.
- With a `JwtPolicy` and a rule that requires a request principal, a request with
  a valid token gets 200, one without a token gets 403 and one with an invalid
  token gets 401.

## Out of scope

- Fetching key sets from a URL (`jwksUri`); keys are given inline.
- Tokens in headers other than `Authorization: Bearer`, or in query parameters.
- Claim conditions other than issuer and subject, negative matches (`notPaths`)
  and `CUSTOM` actions.
- Request checks on outbound traffic and on WebSocket upgrades.
