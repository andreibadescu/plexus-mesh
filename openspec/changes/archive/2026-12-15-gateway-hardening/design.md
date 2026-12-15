# Design: gateway hardening

## Idle timeout instead of separate header and keep-alive timeouts

hyper's HTTP/1 header read timeout starts only once its HTTP/1 handler runs. In
front of it, the server reads the first bytes of each connection to tell HTTP/1
from HTTP/2 with no timeout, and HTTP/2 has no idle timeout at all, only
keep-alive pings that an attacker answers. So the gateway tracks requests in
progress per connection instead: a request is in progress from the moment its
headers are complete until its response body has been sent or dropped. While no
request is in progress, a timer runs; when it reaches the idle timeout, the
connection is dropped. One rule then covers the first bytes, slow request
headers, idle keep-alive connections and idle HTTP/2 connections, and it never
cuts a response.

The count lives in a `watch` channel, so a request that starts and ends between
two polls still restarts the timer. Dropping is safe because nothing is in
progress. A request whose headers complete in the same instant as the timer
fires can be lost with the connection, as with any idle timeout; clients retry
such requests on a new connection.

The default is 30 seconds, hyper's own default for header reads. The HTTPS
handshake keeps its separate 10-second timeout, after which the idle timer
starts.

## Connection cap

Each gateway listener's accept loop holds a semaphore with the configured number
of permits. A connection takes a permit for its whole life. When none is left the
accepted connection is closed at once and counted, instead of leaving it in the
kernel backlog, where clients would wait without feedback. The cap is a proxy
setting rather than a Gateway field, because it protects the proxy process, not a
route.

## Request targets and `;`

Only origin-form paths (starting with `/`) are checked and forwarded. CONNECT and
`OPTIONS *` have no path to check, and forwarding them would hand a tunnel or a
server-wide request to a mesh service, so they get 400.

Servlet containers and frameworks built on them remove `;` path parameters
before routing, and some treat `..;` as `..`, so `/public/..;/admin` passes a
`/public/*` rule there but reaches `/admin`. Other servers keep `;` as part of the
segment. Removing parameters before matching would make the proxy wrong for the
second kind, and removing them before forwarding would silently change requests
for applications that use them. So a path with `;`, or `%3B`, which some servers
decode before splitting, gets 400, as an encoded `/` already does. Query strings
are not affected.

## Host

The gateway already answers 400 to two Host headers and sets Host to the URI
authority after its checks. Both rules move into the shared request check, before
the access policies, so header conditions on `host` see the authority that
routing uses, and ports checked per request apply them too: the application
there then always sees the authority the client addressed. HTTP/2 requests
forwarded to the application carry the authority only in `:authority`.

## Header conditions

RFC 9110 lets a recipient combine a header's lines into one value joined by
commas, and applications read headers differently: the first line, the last,
the combined value or the list elements. A condition must give the safe answer
for all of them. An ALLOW condition therefore matches only the combined value: a
single line behaves as before, and `x-tenant: a` sent twice no longer matches
`a`. A DENY condition matches if any line, any comma-separated element (trimmed)
or the combined value matches, so `x-role: user, admin` and a second `x-role:
admin` line are both refused by a DENY for `admin`. Splitting can only add
refusals, so values that contain commas for other reasons, such as `user-agent`,
keep working in ALLOW conditions.

## Recovery

All state is per connection and in memory. Changing the settings needs a proxy
restart, as the other proxy settings do.
