# Delta for proxy-traffic

## ADDED Requirements

### Requirement: Host values with an empty port

Proxies SHALL read no host from a Host value or URI authority whose port is
empty or not numeric.

#### Scenario: A Host with an empty port names no host

- **WHEN** a captured connection starts with a request with `Host:
  api.example.com:`, and the values `api.example.com:` and
  `api.example.com:8080` are read as hosts
- **THEN** the connection and the first value name no host, and the second gives
  `api.example.com`
