# Delta for gateways

## ADDED Requirements

### Requirement: Post-quantum key exchange at HTTPS gateways

Gateway proxies SHALL prefer the hybrid key exchange X25519MLKEM768 on HTTPS
gateway listeners, SHALL serve clients that offer only classical groups, and
SHALL count the handshakes by listener and key exchange group.

#### Scenario: HTTPS gateway listeners prefer hybrid post-quantum key exchange

- **WHEN** a client that offers X25519MLKEM768 and a client that offers only
  X25519 send requests to an HTTPS gateway listener
- **THEN** both get 200, the first over X25519MLKEM768 and the second over
  X25519, and the gateway counts one handshake for each group on that listener

### Requirement: Egress tunnel idle timeout

Gateway proxies SHALL close an egress tunnel that has carried no bytes in either
direction for the tunnel idle timeout.

#### Scenario: Idle egress tunnels are closed

- **WHEN** the tunnel idle timeout is 1 second, one tunnel stays silent and
  another carries bytes every 300 milliseconds
- **THEN** the silent tunnel is closed after about 1 second, and the other still
  relays bytes after 2.5 seconds
