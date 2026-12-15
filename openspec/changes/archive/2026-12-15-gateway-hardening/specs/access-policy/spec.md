# Delta for access-policy

## ADDED Requirements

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
