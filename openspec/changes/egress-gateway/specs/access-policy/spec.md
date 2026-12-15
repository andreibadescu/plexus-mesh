# Delta for access-policy

## ADDED Requirements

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
