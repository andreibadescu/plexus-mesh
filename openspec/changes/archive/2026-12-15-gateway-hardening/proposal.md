# Proposal: gateway hardening

## Why

The review of the ingress gateway found that a client can hold gateway
connections open for free: plaintext listeners have no timeout while the client
sends its request headers or sits idle, the HTTPS timeout covers only the
handshake, and a listener accepts any number of connections. It also found that
CONNECT and `OPTIONS *` requests skip path normalization and are forwarded.
Earlier reviews of request checks noted three ways a request can mean one thing
to the proxy and another to the application: `;` path parameters, a header sent
on several lines or as a comma-separated list, and a Host header that differs
from the URI authority on ports checked per request.

## Who benefits

- Platform teams that expose a gateway to the internet get bounded connection
  use per client and per listener, with settings to tune.
- Application teams whose access policies match paths or headers get the same
  decision whatever path parameters, header layout or Host form the client uses.

## What changes

- A gateway connection that has no request in progress for the gateway idle
  timeout is closed, whether it is still sending its first request headers,
  between keep-alive requests or an idle HTTP/2 connection. A request in progress
  is never cut. Default 30 seconds, set with `PLEXUS_GATEWAY_IDLE_SECONDS`.
- Each gateway listener holds at most `PLEXUS_GATEWAY_MAX_CONNECTIONS` (default
  10000) connections. Further connections are closed as soon as they are
  accepted and counted in `plexus_connections_overflow_total`.
- At gateways and on ports checked per request, these requests get 400 without
  reaching the application: a target that is not a path (CONNECT, `OPTIONS *`), a
  path with `;` or `%3B`, and more than one Host header. The Host header is set
  to the URI authority of absolute-form and HTTP/2 requests before the checks, so
  header conditions, routing and the application see the same host.
- Header conditions in access policies: an ALLOW condition matches a header sent
  on several lines only by its combined value (`a, b`), and a DENY condition also
  matches any single line or comma-separated element.
- The README documents these limits, that a Host with a trailing dot gets 404,
  and the settings.

## Observable outcome

- With an idle timeout of 1 second, a gateway closes a connection that sends
  nothing, one that stops in the middle of its request headers, an idle
  keep-alive connection and an idle HTTP/2 connection, while a request that
  takes 2 seconds still gets 200.
- With a cap of 2, a third connection to a gateway listener is closed at once and
  counted, and a new connection works after one of the first two closes.
- CONNECT, `OPTIONS *` and paths with `;` get 400 at a gateway and on a port
  checked per request, locally and on kind, and a request with two Host headers
  gets 400 on a port checked per request.

## Out of scope

- Timeouts for slow request bodies and slow readers of responses. Route
  `timeout` bounds a request that sets it.
- Per-client connection or rate limits, and limits on sidecar listeners.
- Accepting a Host with a trailing dot as the same host.
- The egress gateway, which is the next change.
