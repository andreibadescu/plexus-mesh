# config-distribution

## ADDED Requirements

### Requirement: Retry of rejected versions

The control plane SHALL resend a rejected config version periodically until the
proxy accepts it or a newer version replaces it.

#### Scenario: NACKed config is applied after its cause clears

- **WHEN** a proxy rejected a version because a listener port was busy and the
  port is then freed
- **THEN** the proxy applies that version within 15 seconds without any model change

### Requirement: Restricted debug surface

The control plane SHALL serve the connected-proxy list only on a localhost admin
port, and readiness and metrics on its debug port.

#### Scenario: Proxy list is served only on the admin port

- **WHEN** a client asks the debug port and the admin port for `/debug/proxies`
- **THEN** the debug port answers 404 and the admin port answers with the list,
  while `/ready` and `/metrics` stay on the debug port
