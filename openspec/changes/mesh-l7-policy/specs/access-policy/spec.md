# access-policy

## ADDED Requirements

### Requirement: Request conditions

Proxies SHALL check each request on a workload's HTTP ports against its access
policies, including `methods`, `paths` and `headers` rule fields, when a policy
selecting the workload has request fields or a JwtPolicy selects it, and SHALL
answer a refused request with 403.

#### Scenario: Path and method conditions admit only matching requests

- **WHEN** an ALLOW policy for `api` has a rule with methods `GET` and paths `/public/*`
- **THEN** `GET /public/a` gets 200, `POST /public/a` and `GET /private` get 403
  without reaching the application, and the server proxy counts the denials

#### Scenario: Header conditions match request headers

- **WHEN** an ALLOW rule requires header `x-tenant` with value `a` or `b*`
- **THEN** requests with `x-tenant: a` or `x-tenant: bx` get 200, and requests with
  `x-tenant: c` or without the header get 403

#### Scenario: DENY with a path condition refuses only matching requests

- **WHEN** a DENY policy has a rule with paths `/admin*` and no ALLOW policy exists
- **THEN** `GET /admin/users` gets 403 and `GET /` gets 200

#### Scenario: Paths are normalized before matching

- **WHEN** a DENY rule lists `/admin*` and requests use `/public/../admin`,
  `//admin` and `/%61dmin`, or an encoded slash
- **THEN** each of the first three gets 403, the encoded slash gets 400, and an
  admitted request reaches the application with the normalized path

#### Scenario: Request fields fail closed on connections that are not checked per request

- **WHEN** a connection is checked without HTTP request details and rules use request fields
- **THEN** an ALLOW rule with request fields admits nothing, and a DENY rule with
  request fields refuses every source it names

#### Scenario: Open connections are re-checked when request checks start

- **WHEN** a keep-alive connection is open on an HTTP port and a policy with
  request fields is applied
- **THEN** the proxy closes that connection, and requests on a new connection are
  checked per request

### Requirement: JWT authentication

Proxies SHALL verify bearer tokens against the issuers of JwtPolicy objects that
select their workload, SHALL reject a request carrying an invalid token with 401,
and SHALL match the `<iss>/<sub>` of a valid token against `requestPrincipals`.

#### Scenario: Valid token sets the request principal

- **WHEN** a JwtPolicy lists issuer `https://issuer.example.com` and an ALLOW rule
  lists request principal `https://issuer.example.com/alice`
- **THEN** a request with a valid token for `alice` gets 200, and a request with a
  valid token for `bob` or without a token gets 403

#### Scenario: Invalid tokens are rejected with 401

- **WHEN** a request carries an expired token, a token signed by another key, a
  token for another audience or a token from an unknown issuer
- **THEN** it gets 401 without reaching the application, and
  `plexus_jwt_rejected_total` increases

#### Scenario: Requests without a token pass unless a rule requires one

- **WHEN** a JwtPolicy selects `api` and no access policy does
- **THEN** a request without a token and a request with a valid token get 200, and
  a request with an invalid token gets 401

#### Scenario: Token verification checks algorithm, key, issuer, audience and time

- **WHEN** tokens are verified against configured issuers
- **THEN** the RFC 7515 RS256 and ES256 examples verify, and tokens with `alg`
  `none` or `HS256`, an unknown `kid`, a key for another algorithm, a `crit`
  header, a tampered payload, a wrong audience or an expiry beyond the clock skew
  are refused

#### Scenario: Request conditions and JWT work in kind

- **WHEN** `echo` has a JwtPolicy and an ALLOW policy for `GET /public/*` from
  `sa/client` or any caller with the admin token
- **THEN** `sa/client` gets 200 on `/public/a` and 403 on `/private`, gets 200 on
  `/private` with the admin token and 401 with a token signed by another key, and
  the intruder gets 403
