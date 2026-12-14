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
