# Delta for proxy-traffic

## ADDED Requirements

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
