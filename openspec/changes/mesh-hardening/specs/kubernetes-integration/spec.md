# kubernetes-integration

## ADDED Requirements

### Requirement: Repeatable capture setup

`init-iptables` SHALL be safe to run more than once in the same network namespace.

#### Scenario: Running init-iptables twice adds each jump once

- **WHEN** `init-iptables` runs twice in one network namespace
- **THEN** the nat table has exactly one jump to PLEXUS_INBOUND in PREROUTING and
  one jump to PLEXUS_OUTPUT in OUTPUT, and each PLEXUS chain holds one copy of its rules

### Requirement: Probe fidelity

Rewritten probes SHALL keep the original probe's host and HTTP headers.

#### Scenario: Probe host and headers reach the application

- **WHEN** an `httpGet` probe sets `host` and `httpHeaders` and the pod is injected
- **THEN** the proxy sends that host and those headers to the application when kubelet probes
