# access-policy Specification

## ADDED Requirements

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
