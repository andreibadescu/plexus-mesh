# Delta for gateways

## ADDED Requirements

### Requirement: Gateway connection limits

Gateway proxies SHALL close a connection that has had no request in progress for
the gateway idle timeout, including one that has not completed its first request
headers, SHALL never close a connection while a request on it is in progress
because of that timeout, and SHALL close connections accepted beyond a
listener's connection cap at once.

#### Scenario: Idle gateway connections are closed

- **WHEN** the gateway idle timeout is 1 second and clients open a connection that
  sends nothing, one that stops in the middle of its request headers, an HTTP/1.1
  keep-alive connection after a request and an HTTP/2 connection after a request
- **THEN** the gateway closes each of them within 3 seconds, and a request whose
  response takes 2 seconds still gets 200

#### Scenario: Gateway listeners cap open connections

- **WHEN** a gateway listener's connection cap is 2 and two connections are open
- **THEN** a third connection is closed without a reply and counted in
  `plexus_connections_overflow_total`, and after one of the first two closes a
  new connection gets 200

#### Scenario: Gateway limits hold in kind

- **WHEN** the ingress gateway from `deploy/plexus-ingress.yaml` runs with its
  default settings
- **THEN** `OPTIONS *` and a path with `;` get 400 over HTTP, and a connection
  that stops in the middle of its request headers is closed between 25 and 40
  seconds later

### Requirement: Gateway request targets

Gateway proxies SHALL answer 400 to requests whose target is not a path or whose
path contains `;` or `%3B`, without forwarding them.

#### Scenario: Gateway refuses requests that are not for a path

- **WHEN** clients send CONNECT, `OPTIONS *`, `GET /public;x` and
  `GET /public/..;/private` to a gateway listener
- **THEN** each gets 400 and none reaches `api`
