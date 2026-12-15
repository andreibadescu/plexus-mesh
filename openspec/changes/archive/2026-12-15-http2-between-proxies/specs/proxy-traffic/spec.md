# Delta for proxy-traffic

## ADDED Requirements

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
