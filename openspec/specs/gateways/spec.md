# gateways Specification

## Purpose

How clients outside the mesh reach mesh services: Gateway objects give gateway proxies
HTTP and HTTPS listeners, bound TrafficRoutes route their requests by host and path to
mesh services over mTLS, and the access policies that select the gateway check each
request at the edge.

## Requirements

### Requirement: Gateway configuration

The control plane SHALL give each gateway proxy one listener per port of the
Gateway objects that select it, with a virtual host for each host name of the
TrafficRoutes bound to that Gateway that the listener serves, and SHALL give
gateway proxies no capture listeners and other proxies no gateway listeners.

#### Scenario: Gateway listeners and routes reach only gateway proxies

- **WHEN** a Gateway selects `app: ingress` with an HTTP listener on 8080 and an
  HTTPS listener on 8443, and both a gateway proxy and a sidecar have that label
- **THEN** the gateway proxy gets both listeners, with the credential on the HTTPS
  one, and no capture listeners, the sidecar gets no gateway listener, and mesh
  virtual hosts ignore the route bound to the Gateway

#### Scenario: Routes bind only where the Gateway admits them

- **WHEN** routes bind to a Gateway from an admitted and a not admitted namespace,
  two routes name the same host, a host is not among the listener's hosts, a
  second Gateway takes a port already used and an HTTPS listener has no credential
- **THEN** only the admitted route's hosts that the listener serves get virtual
  hosts, the first route keeps the shared host, and the second Gateway's listener
  and the HTTPS listener without credential are skipped

### Requirement: Gateway traffic

Gateway proxies SHALL serve their listeners in plaintext or, for HTTPS, with the
TLS credential from their certificate directory, SHALL route each request by host
and path to mesh services over mesh mTLS with the gateway's identity, and SHALL
answer requests for unknown hosts with 404.

#### Scenario: Gateway routes requests by host to mesh services over mTLS

- **WHEN** a gateway serves `shop.example.com` on an HTTP listener with a route to
  the meshed `api` service
- **THEN** a request for `shop.example.com` gets 200 from `api` with
  `x-forwarded-proto: http` and the client address in `x-forwarded-for`, a request
  for another host gets 404, one with two Host headers gets 400, an absolute-form
  request reaches `api` with its authority as Host, and the `api` proxy reports
  the gateway's SPIFFE ID

#### Scenario: HTTPS listener terminates TLS and picks up a rotated certificate

- **WHEN** an HTTPS listener uses a credential whose files are then replaced by a
  certificate from another CA
- **THEN** clients that trust the first CA get 200 over TLS before the change,
  and new connections present the new certificate within 10 seconds after it

#### Scenario: Missing credential is rejected until it appears

- **WHEN** a gateway's HTTPS listener names a credential whose files do not exist
- **THEN** the proxy rejects the config and keeps the previous one, and applies it
  once the files are written

### Requirement: Edge request checks

Gateway proxies SHALL check each request on their listeners against the
AccessPolicy and JwtPolicy objects that select the gateway workload, with no peer
identity and the listener port, after normalizing the path.

#### Scenario: Gateway checks tokens and request rules

- **WHEN** a JwtPolicy and an ALLOW policy for `/public/*` or the admin token select
  the gateway
- **THEN** `/public/a` without a token gets 200, `/private` without a token and
  `/public/../private` get 403, `/private` with the admin token gets 200, a forged
  token gets 401 and an encoded slash gets 400, and refused requests never reach
  `api`

### Requirement: Gateways in Kubernetes

The control plane SHALL watch Gateway objects, SHALL treat pods annotated
`plexus.dev/inject: gateway` as gateway workloads that are not mesh endpoints,
and SHALL inject such pods with the proxy settings but without capture.

#### Scenario: Gateway pods get proxy settings without capture

- **WHEN** a pod annotated `plexus.dev/inject: gateway` with a `plexus-proxy`
  container using image `auto` is created in an enabled namespace
- **THEN** that container gets the proxy image, the control plane settings, the
  pod fields and the token volume, the pod gets no init container or sidecar, and
  injecting it again changes nothing

#### Scenario: Gateway objects and gateway pods build the model

- **WHEN** the cluster has a Gateway and an annotated gateway pod behind a Service
- **THEN** the model keeps the Gateway's selector, route namespaces and listeners,
  the pod is a gateway workload, and its endpoint is not a mesh endpoint

#### Scenario: Ingress gateway serves HTTP and HTTPS in kind

- **WHEN** `deploy/plexus-ingress.yaml` runs with a TLS Secret, a Gateway and a
  route for `shop.example.com` to `echo` v1
- **THEN** `curl` from outside the cluster gets 200 from v1 over HTTP and over
  HTTPS with the test CA, and 404 for another host, and the `echo` proxy reports
  the gateway's SPIFFE ID

#### Scenario: Gateway checks tokens in kind

- **WHEN** a JwtPolicy and an AccessPolicy for `/public/*` or the admin token
  select the ingress gateway
- **THEN** `curl` gets 200 on `/public/a`, 403 on `/private`, 200 on `/private`
  with the admin token and 401 with a token signed by another key
