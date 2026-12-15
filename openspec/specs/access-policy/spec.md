# access-policy Specification

## Purpose

Who may connect to a meshed workload: AccessPolicy objects admit or refuse inbound
connections by peer SPIFFE identity, namespace and destination port, enforced by the
workload's proxy, including on connections that are already open.

## Requirements

### Requirement: Identity-based access control

Proxies SHALL admit or refuse inbound connections according to the AccessPolicy
objects that select their workload: a matching DENY refuses, and when ALLOW
policies exist only a matching ALLOW admits.

#### Scenario: ALLOW policy admits only the listed identity

- **WHEN** an ALLOW policy for the `api` workload lists principal `sa/client`
- **THEN** a call from `sa/client` succeeds and a call from `sa/other` fails, and
  the server proxy counts the denial

#### Scenario: DENY policy overrides ALLOW

- **WHEN** one policy allows the whole `demo` namespace and another denies `sa/other`
- **THEN** `sa/client` is admitted and `sa/other` is refused

#### Scenario: Policies apply only to selected workloads and ports

- **WHEN** an ALLOW-nothing policy selects `app: other` and another ALLOW policy
  lists only port 9999
- **THEN** a workload without that label stays open, and a connection to a port not
  listed is refused

#### Scenario: Rule matching handles wildcards, namespaces and plaintext

- **WHEN** rules use a `*` principal suffix, a namespace list or no identity fields
- **THEN** peers match by prefix and SPIFFE namespace, and plaintext peers match
  only rules without identity fields

#### Scenario: Policy changes apply to open connections

- **WHEN** a connection is open and a new policy no longer admits it
- **THEN** the proxy closes that connection when it applies the new config

#### Scenario: AccessPolicy refuses another meshed identity in kind

- **WHEN** an ALLOW policy admits only `sa/client` to `echo` and a meshed pod with
  another service account calls `echo`
- **THEN** that pod's calls fail while `sa/client` still succeeds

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

### Requirement: Token expiry and request principals

Proxies SHALL refuse tokens without `exp` unless their issuer allows it and
tokens issued in the future, SHALL give tokens without `sub` no request
principal, and SHALL match each `requestPrincipals` pattern against the one
trusted issuer it names.

#### Scenario: Tokens without an expiry or issued in the future are refused

- **WHEN** a token has no `exp`, or an `iat` beyond the clock skew
- **THEN** it is refused, unless it only lacks `exp` and its issuer sets
  `allowMissingExpiry`, which the control plane passes to the proxy

#### Scenario: Tokens without a subject carry no request principal

- **WHEN** a valid token has no `sub` and rules list request principals
  `https://issuer.example.com/*` and `*`
- **THEN** neither rule matches the request

#### Scenario: Request principals name one issuer

- **WHEN** a workload trusts issuers `https://a` and `https://a/b` and a rule lists
  request principal `https://a/b/admin`
- **THEN** a token from `https://a/b` for `admin` matches, and a token from
  `https://a` for `b/admin` does not

### Requirement: Unambiguous request checks

On ports checked per request, proxies SHALL answer 400 to requests whose target
is not a path, whose path contains `;` or `%3B`, or that carry more than one Host
header, SHALL set the Host header to the URI authority before the checks, and
SHALL match a header condition in an ALLOW rule against the header's combined
value only, and in a DENY rule against each line, each comma-separated element
and the combined value.

#### Scenario: Ambiguous requests get 400 on ports checked per request

- **WHEN** a port is checked per request and clients send `/admin;x`,
  `/public/..;/admin`, `/a%3Bb`, `OPTIONS *`, CONNECT or two Host headers
- **THEN** each gets 400 without reaching the application, and an absolute-form
  request is checked with its authority as Host and reaches the application
  with it

#### Scenario: Repeated header lines cannot satisfy ALLOW or evade DENY

- **WHEN** an ALLOW rule requires `x-tenant: a` and a DENY rule refuses
  `x-role: admin`
- **THEN** one `x-tenant: a` line is admitted and `x-tenant` lines `a` and `a`,
  or `a` and `b`, are not, `x-role: user` is admitted, and `x-role: user, admin`
  or lines `user` and `admin` are refused

### Requirement: Host conditions

Access rules SHALL match `hosts` against the Host without port of a request
checked per request or at a gateway, and against the host of a tunnel at an
egress listener, where rules with methods, paths, headers or request principals
fail closed; without a host, rules with `hosts` SHALL fail closed like other
request fields.

#### Scenario: Host conditions match requests and tunnels

- **WHEN** rules list `api.example.com`, `*.example.org` and `*` as hosts, and
  requests, tunnels and connections without a host are checked
- **THEN** the hosts match exactly, by longer suffix and as any host, ignoring
  case and the port, an ALLOW rule with a path admits no tunnel, a DENY rule
  with a path refuses a tunnel to its host, and without a host an ALLOW rule
  with hosts matches nothing while a DENY rule with hosts refuses
