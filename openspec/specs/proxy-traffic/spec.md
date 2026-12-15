# proxy-traffic Specification

## Purpose

What plexus-proxy does with traffic: HTTP/1.1 and HTTP/2 routing, weighted splits, load
balancing with outlier detection, retries, timeouts, circuit breaking, TCP proxying,
readiness and metrics.

## Requirements

### Requirement: HTTP routing

The proxy SHALL route HTTP/1.1 and HTTP/2 requests by host, path (exact or
prefix) and request headers to a cluster, using the first matching route of the
best matching virtual host.

#### Scenario: Route by path prefix and header

- **WHEN** a route table sends `/api` with header `x-version: v2` to cluster B
  and every other `/` request to cluster A
- **THEN** a request to `/api/items` with `x-version: v2` reaches B
- **AND** a request to `/api/items` without the header reaches A

#### Scenario: Unknown host returns 404

- **WHEN** a request arrives with a Host that matches no virtual host
- **THEN** the proxy answers 404 without contacting any upstream

#### Scenario: HTTP/2 end to end

- **WHEN** an h2c client sends a request through an HTTP listener to a cluster
  whose upstream protocol is HTTP/2
- **THEN** the upstream receives the request over HTTP/2 and the client gets the response

### Requirement: Weighted traffic splitting

The proxy SHALL split requests between weighted clusters in proportion to their
integer weights.

#### Scenario: 80/20 split

- **WHEN** a route sends weight 80 to v1 and 20 to v2 and 1000 requests are sent
- **THEN** v1 receives between 72% and 88% of them and v2 receives the rest

### Requirement: Load balancing and outlier detection

The proxy SHALL balance requests across a cluster's endpoints with the configured
policy and SHALL temporarily eject endpoints that keep failing.

#### Scenario: Round robin spreads requests

- **WHEN** a round-robin cluster has three healthy endpoints and receives 30 requests
- **THEN** each endpoint receives 10 requests

#### Scenario: Failing endpoint is ejected

- **WHEN** one of two endpoints always answers 503 and outlier detection ejects
  after 3 consecutive 5xx
- **THEN** after the ejection, subsequent requests all reach the healthy endpoint
- **AND** `plexus_outlier_ejections_total` increases

### Requirement: Retries and timeouts

The proxy SHALL retry failed attempts according to the route's retry policy and
SHALL bound each request by the route timeout.

#### Scenario: Retry recovers from a transient 503

- **WHEN** the upstream answers 503 to the first attempt and 200 to the second,
  and the route allows 2 retries on `5xx`
- **THEN** the client receives 200 and `plexus_upstream_retries_total` increases

#### Scenario: Route timeout returns 504

- **WHEN** the route timeout is 200 ms and the upstream takes 2 s to answer
- **THEN** the client receives 504 within 1 s

#### Scenario: Unreachable upstream returns 502

- **WHEN** a cluster's only endpoint refuses connections and the route has no retries
- **THEN** the client receives 502

### Requirement: Circuit breaking

The proxy SHALL fail requests fast once a cluster's concurrency limits are reached.

#### Scenario: Requests over max_requests are rejected

- **WHEN** a cluster allows 2 in-flight requests, the upstream is slow and 6
  requests are sent concurrently
- **THEN** at most 2 reach the upstream at once, the others get 503 with header
  `x-plexus-overflow`, and `plexus_upstream_overflow_total` increases

### Requirement: TCP proxying

The proxy SHALL forward raw TCP for TCP listeners and for captured outbound
destinations that are not mesh services.

#### Scenario: TCP listener forwards bytes both ways

- **WHEN** a TCP listener points at an echo server and a client writes bytes
- **THEN** the client reads the same bytes back through the proxy

#### Scenario: Unknown captured destination passes through

- **WHEN** a captured outbound connection's original destination is not a known service
- **THEN** the proxy connects to the original destination and relays the
  traffic unchanged

### Requirement: Admin and metrics

The proxy SHALL expose readiness, a config dump and Prometheus metrics on a
localhost admin port, and readiness on a health port.

#### Scenario: Not ready before the first config

- **WHEN** the proxy has started but has not applied any config
- **THEN** `/healthz/ready` answers 503, and it answers 200 after the first config is applied

#### Scenario: Metrics count requests by cluster and status

- **WHEN** requests succeed and fail through the proxy
- **THEN** `/stats/prometheus` reports `plexus_requests_total` with cluster and code labels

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

### Requirement: External services

Sidecars SHALL send a captured connection to an address that is not a service,
a mesh endpoint or a service endpoint, on a port of a registered external
destination, by the host name of its first HTTP request or its TLS server name:
through a CONNECT tunnel over mesh mTLS to the destination's egress gateway, or
without one, directly to the destination's addresses or resolved host name.

#### Scenario: External services without a gateway are reached directly

- **WHEN** an ExternalService without a gateway lists `direct.example.com` with
  the external server's address, and a client behind a sidecar sends HTTP for
  that host to a captured address
- **THEN** the request gets 200 from the external server, and the sidecar counts
  the connection for `direct.example.com`

#### Scenario: Host names are read from the first request or the TLS server name

- **WHEN** captured connections start with HTTP requests with a Host with a port,
  an absolute-form target, two Host headers or an authority that differs from
  the Host, a TLS ClientHello with and without a server name, an HTTP/2 preface,
  or bytes that are neither
- **THEN** the host is read from the Host, the absolute-form authority and the
  server name, without port and lowercased, and none is read from the others

### Requirement: Outbound policy

With outbound policy `REGISTRY_ONLY`, sidecars SHALL close captured connections
to addresses that are not a service, a mesh endpoint, a service endpoint or a
registered external host and port, and count them; with `ALLOW_ANY`, the
default, such connections pass through.

#### Scenario: Registry-only sidecars refuse unregistered destinations

- **WHEN** the outbound policy is `REGISTRY_ONLY` and a client behind a sidecar
  connects to an unknown address, sends HTTP with an unregistered host to an
  external port, sends HTTP for a registered host, and connects to a service
  endpoint address
- **THEN** the first two connections are closed and counted in
  `plexus_outbound_blocked_total`, the registered host gets 200, and the service
  endpoint is reached

#### Scenario: Registry-only mesh refuses unregistered destinations in kind

- **WHEN** the control plane runs with `PLEXUS_OUTBOUND_POLICY=registry-only`
- **THEN** the client's request with an unregistered host to the external
  server, which passed through before, fails, while requests through the egress
  gateway and to mesh services still get 200

### Requirement: Host values with an empty port

Proxies SHALL read no host from a Host value or URI authority whose port is
empty or not numeric.

#### Scenario: A Host with an empty port names no host

- **WHEN** a captured connection starts with a request with `Host:
  api.example.com:`, and the values `api.example.com:` and
  `api.example.com:8080` are read as hosts
- **THEN** the connection and the first value name no host, and the second gives
  `api.example.com`

### Requirement: HTTP/2 between proxies

A proxy SHALL send the requests of an HTTP/1.1 cluster to a meshed endpoint
over one multiplexed HTTP/2 connection per endpoint when the endpoint's proxy
accepts HTTP/2 between proxies in the mTLS handshake, and over HTTP/1.1 when it
does not. The server proxy SHALL apply the same access checks as for HTTP/1.1,
close the connection when a policy change refuses the peer, and deliver each
request to the application over HTTP/1.1.

#### Scenario: Concurrent requests share one HTTP/2 connection

- **WHEN** 20 HTTP/1.1 requests are sent at once through a client proxy to a
  meshed service in STRICT mode
- **THEN** all of them succeed, the server proxy accepts one mTLS connection
  from the client, the client proxy counts one `http2` upstream connection and
  no `http1` one, and the application receives every request over HTTP/1.1
  with the Host the client sent

#### Scenario: A server proxy without HTTP/2 gets HTTP/1.1

- **WHEN** the endpoint's proxy offers only the mesh protocol of earlier
  versions
- **THEN** the client proxy sends the requests over HTTP/1.1 inside mTLS, they
  succeed, and it counts `http1` upstream connections only

#### Scenario: A client proxy without HTTP/2 is still served

- **WHEN** a client that offers only the mesh protocol of earlier versions
  sends HTTP/1.1 requests over mTLS to a server proxy
- **THEN** the server proxy answers them as before

#### Scenario: Requests between proxies are checked one by one over HTTP/2

- **WHEN** the server's port is checked per request and two requests share
  the HTTP/2 connection between the proxies, one to an allowed path and one to
  a refused path
- **THEN** the first gets 200 and the second 403 from the server proxy, and
  only the first reaches the application

#### Scenario: Revoked access closes HTTP/2 connections between proxies

- **WHEN** a policy change refuses the client's identity on a port that is not
  checked per request while an HTTP/2 connection between the proxies is open
- **THEN** the server proxy closes that connection, and further requests fail
  without reaching the application

#### Scenario: Requests that HTTP/2 cannot carry use HTTP/1.1

- **WHEN** a request is a CONNECT, has a target that is not a path or has a
  Host that is not a valid authority
- **THEN** it is not rewritten for HTTP/2, and other requests are rewritten
  with the Host as authority and without the Host header

#### Scenario: Gateways reach sidecars over HTTP/2

- **WHEN** an ingress gateway routes concurrent requests to a meshed service
- **THEN** they succeed over one `http2` upstream connection per endpoint

#### Scenario: HTTP/2 between proxies in kind

- **WHEN** the meshed client sends 40 requests, 20 at a time, to echo in kind
- **THEN** all of them succeed, each echo sidecar accepts at most one new mTLS
  connection from the client, and the client sidecar counts `http2` upstream
  connections to echo and no `http1` ones

### Requirement: Trailers across hops

A proxy SHALL pass request trailers on to the next hop and response trailers
back when the client accepts them (`TE: trailers`), over HTTP/1.1 hops as over
HTTP/2 ones.

#### Scenario: Trailers cross HTTP/2 between proxies to an HTTP/1.1 application

- **WHEN** an HTTP/1.1 client sends a chunked request with a trailer and
  `TE: trailers` through a client proxy to a meshed service whose application
  speaks HTTP/1.1 and answers with a trailer
- **THEN** the application receives the request trailer, and the client
  receives the response trailer

#### Scenario: Trailers cross an HTTP/1.1 upstream

- **WHEN** the same request goes through a client proxy to a plaintext
  HTTP/1.1 endpoint
- **THEN** the endpoint receives the request trailer, and the client receives
  the response trailer

### Requirement: Authority of absolute-form requests

A proxy SHALL send an absolute-form HTTP/1.1 request over HTTP/2 between
proxies with the authority of its target, whatever its Host header says.

#### Scenario: An absolute-form request keeps its authority over HTTP/2

- **WHEN** an absolute-form request without a Host header, or with a
  different one, is rewritten for HTTP/2 between proxies
- **THEN** its authority is the target's

### Requirement: Limits of HTTP/2 between proxies

The server proxy SHALL bound the concurrent streams of each HTTP/2 connection
between proxies, and SHALL close a connection whose peer stops answering
pings.

#### Scenario: Streams between proxies are limited per connection

- **WHEN** a client proxy sends more concurrent requests to one endpoint than
  the server proxy's stream limit
- **THEN** all of them succeed, and the application never has more requests
  in flight than the limit

#### Scenario: A silent peer is disconnected

- **WHEN** a client completes the HTTP/2 handshake between proxies and then
  answers nothing
- **THEN** the server proxy closes the connection after its keep-alive
  interval and timeout
