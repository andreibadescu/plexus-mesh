# kubernetes-integration

## ADDED Requirements

### Requirement: Request policy resources in Kubernetes

The control plane SHALL watch JwtPolicy resources and the addresses of meshed
pods, and SHALL send each proxy the HTTP ports of its workload and the JWT
issuers that select it.

#### Scenario: JwtPolicy objects and pod addresses build the model

- **WHEN** the control plane builds the model from pods and JwtPolicy objects
- **THEN** meshed workloads carry their pod addresses, and the JwtPolicy objects
  keep their namespaces, selectors and issuers

#### Scenario: HTTP ports and JWT issuers reach the selected proxy

- **WHEN** a pod is an endpoint of an HTTP Service port and a TCP Service port,
  and JwtPolicy objects in its namespace and the root namespace select it
- **THEN** its proxy gets only the HTTP target port, the issuers of both policies
  with invalid key sets dropped, and the request fields of its access policies
