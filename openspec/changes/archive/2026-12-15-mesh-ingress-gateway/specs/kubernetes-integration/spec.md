# kubernetes-integration Specification

## ADDED Requirements

### Requirement: TLS service ports

The control plane SHALL treat Service ports named `https` or with
`appProtocol: https` as TCP, since their traffic is TLS.

#### Scenario: Ports named https are treated as TCP

- **WHEN** a Service port is named `https` or `https-web`, or has `appProtocol: https`
- **THEN** its protocol is TCP, while `http`, `http2` and `grpc` ports stay HTTP
