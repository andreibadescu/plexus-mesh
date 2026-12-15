# gateways Specification

## Purpose

How traffic enters and leaves the mesh through gateway proxies: Gateway objects give
gateway proxies HTTP and HTTPS listeners, bound TrafficRoutes route their requests by
host and path to mesh services over mTLS, and the access policies that select the
gateway check each request at the edge; EGRESS listeners tunnel sidecars' connections
to the external hosts that ExternalServices register.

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

### Requirement: Egress gateway configuration

The control plane SHALL give a gateway proxy, for each Gateway that selects it,
an egress listener for the Gateway's first `EGRESS` listener, listing the hosts
and ports of the ExternalServices that name the Gateway from admitted namespaces
and that the listener serves, and SHALL point every proxy's destinations for
an ExternalService with an egress gateway at a cluster of that Gateway's ready
pods, empty when the Gateway or its `EGRESS` listener is missing.

#### Scenario: Egress listeners and gateway clusters follow ExternalServices

- **WHEN** a Gateway with an `EGRESS` listener for `*.example.com` selects a
  ready and a not ready gateway pod, ExternalServices name it from an admitted
  and a not admitted namespace, one lists a host the listener does not serve,
  and another names a missing Gateway
- **THEN** the gateway proxy's egress listener lists only the admitted served
  hosts and ports, every proxy gets those destinations with a cluster holding the
  ready pod and its SPIFFE ID, and the missing Gateway's cluster has no
  endpoints

### Requirement: Egress gateway traffic

Gateway proxies SHALL accept only mesh mTLS on egress listeners, SHALL open a
tunnel for a CONNECT request to a listed host and port that the access policies
selecting the gateway admit for the peer identity, the destination port and the
host, connecting to the destination's addresses or resolved host name, and
SHALL refuse every other request without connecting.

#### Scenario: Egress gateway tunnels admitted destinations

- **WHEN** a client behind a sidecar sends HTTP for `api.example.com` and TLS
  with server name `api.example.com` to captured addresses, and an ALLOW policy
  on the gateway admits the client's identity for that host
- **THEN** both get 200 from the external server through the gateway, the TLS
  one verified against the server's CA, and the gateway counts the tunnels with
  the client's SPIFFE ID

#### Scenario: Egress gateway refuses other tunnels

- **WHEN** a sidecar whose identity the policy does not admit connects for
  `api.example.com`, a meshed client sends CONNECT for an unlisted host and a
  GET, and a client without a mesh certificate connects
- **THEN** the first connection is closed and counted as denied, the CONNECT
  gets 404, the GET gets 405, the client without a certificate fails the
  handshake, the external server sees none of them, and an open tunnel is
  closed once a new policy no longer admits it

### Requirement: Gateway request timeout

Gateway proxies SHALL answer 504 to a request on an HTTP or HTTPS gateway
listener whose route sets no timeout when its response has not started within
the gateway request timeout.

#### Scenario: Gateway requests without a route timeout are bounded

- **WHEN** the gateway request timeout is 1 second and the backend takes 2
  seconds to answer
- **THEN** a request on a route without `timeout` gets 504 after about 1 second,
  and a request on a route with a 3-second `timeout` gets 200

### Requirement: Egress gateways in Kubernetes

The control plane SHALL watch ExternalService objects and the readiness of
gateway pods, and `deploy/plexus-egress.yaml` SHALL deploy a gateway pod for an
`EGRESS` listener.

#### Scenario: ExternalService objects and pod readiness build the model

- **WHEN** the cluster has an ExternalService, a ready gateway pod and a gateway
  pod that is not ready
- **THEN** the model keeps the ExternalService's hosts, ports, addresses and
  egress gateway, and marks only the first pod ready

#### Scenario: Egress gateway carries external traffic in kind

- **WHEN** `deploy/plexus-egress.yaml` runs with a Gateway, an ExternalService
  for `api.example.com` at a server outside the cluster, and an AccessPolicy on
  the gateway that admits `sa/client` for that host
- **THEN** the client gets 200 over HTTP and over TLS through the gateway, the
  gateway counts its tunnels with the client's SPIFFE ID, and the intruder's
  connections are closed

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
