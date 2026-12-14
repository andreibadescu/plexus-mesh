# proxy-traffic

## ADDED Requirements

### Requirement: Mesh traffic to pod addresses

The proxy SHALL use mesh mTLS for captured connections whose original destination
is a meshed pod address, verifying the pod's SPIFFE identity, and SHALL forward
them at L4 to that address.

#### Scenario: Meshed client reaches a meshed pod by IP over mTLS

- **WHEN** a meshed client calls a meshed pod by its IP address in STRICT mode
- **THEN** the call succeeds and the server's proxy reports the client's SPIFFE ID

#### Scenario: Pod address routing prefers services, then mesh endpoints

- **WHEN** a captured destination is a service VIP, a meshed pod address or neither
- **THEN** the proxy routes it to the service, opens mesh mTLS to the pod, or passes
  it through, in that order
