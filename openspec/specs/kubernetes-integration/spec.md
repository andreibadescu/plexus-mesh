# kubernetes-integration Specification

## Purpose

How plexus-mesh plugs into Kubernetes: sidecar injection, transparent traffic capture
with iptables, service discovery and the TrafficRoute and DestinationPolicy resources.

## Requirements

### Requirement: Sidecar injection

The control plane SHALL inject the iptables init container and the proxy sidecar
into pods created in namespaces labelled `plexus-injection=enabled`, unless the
pod opts out.

#### Scenario: Pod in an enabled namespace is injected

- **WHEN** a Deployment is created in a namespace labelled `plexus-injection=enabled`
- **THEN** its pods run `plexus-init` and the `plexus-proxy` native sidecar and become Ready

#### Scenario: Pod that opts out is not injected

- **WHEN** a pod in an enabled namespace has annotation `plexus.dev/inject: "false"`
- **THEN** it is created without the init container or sidecar

#### Scenario: Kubelet probes work in STRICT mode

- **WHEN** an injected pod has `httpGet` or `tcpSocket` probes and the mesh is in STRICT mode
- **THEN** the injector points the probes at the proxy health port, the proxy runs
  them against the application on localhost, and the pod becomes Ready while the
  application port still accepts only mesh mTLS

### Requirement: Kubernetes service discovery and traffic policy

The control plane SHALL build the mesh from Services, EndpointSlices, Pods,
`TrafficRoute` and `DestinationPolicy` resources and keep proxies up to date.

#### Scenario: TrafficRoute splits traffic in kind

- **WHEN** a `TrafficRoute` sends 80% of `echo` traffic to subset v1 and 20% to
  v2 and a meshed client sends 200 requests to `http://echo:8080`
- **THEN** v1 serves between 65% and 95% of them and v2 serves the rest

#### Scenario: Mesh pod reaches mesh service over mTLS in kind

- **WHEN** a meshed client calls a meshed service in STRICT mode
- **THEN** the call succeeds and the server's proxy reports the client's SPIFFE ID

#### Scenario: Non-mesh pod is rejected in STRICT mode

- **WHEN** a pod without a sidecar calls a meshed service in STRICT mode
- **THEN** the connection fails

#### Scenario: Generated CRDs match committed manifests

- **WHEN** `plexus-control crds` is run
- **THEN** its output equals `deploy/crds.yaml`

### Requirement: Transparent traffic capture

The init container SHALL redirect a pod's inbound and outbound TCP traffic to the
proxy, except traffic from the proxy itself, loopback and excluded ports.

#### Scenario: iptables rules exclude the proxy and excluded ports

- **WHEN** rules are generated with excluded inbound port 8081
- **THEN** they redirect inbound TCP to 15006 except ports 8081 and 15000 to
  15021, and redirect outbound TCP to 15001 except uid 1337 and 127.0.0.1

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

### Requirement: Policy resources in Kubernetes

The control plane SHALL watch AccessPolicy and MtlsPolicy resources and the labels
of meshed pods, and push updated policies to affected proxies.

#### Scenario: Pod labels select policies in Kubernetes

- **WHEN** the control plane builds the model from pods, AccessPolicy and MtlsPolicy objects
- **THEN** meshed pods appear as workloads with their labels, and the policies keep
  their namespaces and specs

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

### Requirement: TLS service ports

The control plane SHALL treat Service ports named `https` or with
`appProtocol: https` as TCP, since their traffic is TLS.

#### Scenario: Ports named https are treated as TCP

- **WHEN** a Service port is named `https` or `https-web`, or has `appProtocol: https`
- **THEN** its protocol is TCP, while `http`, `http2` and `grpc` ports stay HTTP

### Requirement: Scanner exceptions per manifest

Every accepted Trivy finding SHALL be listed in `.trivyignore.yaml` with the
paths of the manifests it was approved for, a reason and an expiry date,
and every Trivy scan of `./check` SHALL read that file. No exception SHALL
apply to the whole repository.

#### Scenario: Each scanner exception covers only its own manifest

- **WHEN** `./check security` scans the repository
- **THEN** it passes, `.trivyignore` does not exist, and `.trivyignore.yaml`
  lists KSV-0009 for `deploy/plexus-node.yaml` and KSV-0114 for
  `deploy/plexus-control.yaml` only

#### Scenario: Trivy flags the host network in another manifest

- **WHEN** a Deployment with the host network is added in another file and
  Trivy scans the copy as `./check security` does
- **THEN** it reports KSV-0009 for that file and not for
  `deploy/plexus-node.yaml`, and exits 1

#### Scenario: Trivy flags webhook access in another manifest

- **WHEN** a ClusterRole that may update mutating webhook configurations is added
  in another file and Trivy scans the copy as `./check security` does
- **THEN** it reports KSV-0114 for that file and not for
  `deploy/plexus-control.yaml`, and exits 1
