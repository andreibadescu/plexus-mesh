# Design: harden the plexus-mesh MVP

## Pod-address mTLS

`ProxyConfig` gains `repeated MeshEndpoint mesh_endpoints` (`address`, `port`,
`identities`). The control plane emits one entry per meshed endpoint and target
port, sorted for stable versions. On the capture listener the order is:

1. A service VIP in `outbound_services` goes through the L7 or TCP route as before.
2. A meshed pod address in `mesh_endpoints` gets mesh mTLS to that address and is
   relayed at L4. The client checks that the server presents one of the listed
   SPIFFE IDs.
3. Anything else passes through as plaintext.

L4 keeps the semantics of dialling a specific pod, which StatefulSet peers rely on.
TLS client configs are cached per identity list, because they do not change when
the certificate rotates: the resolver reads the current certificate at handshake time.

## Retry of rejected versions

`serve_stream` remembers when the proxy rejected a version. After `NACK_RETRY`
(5 s) the version is no longer suppressed, and the next loop iteration sends it
again with a new nonce. Every failure waits another 5 s, so a permanently bad
config costs one push per proxy every 5 s. A newer model version replaces the
rejected one at once. This replaces the MVP's "never resend" rule.

## Repeatable iptables

`iptables-restore --noflush` flushes the user chains it declares, so the PLEXUS_*
chains never duplicate. Only the jumps from the built-in `PREROUTING` and `OUTPUT`
chains can. `apply` runs `iptables -t nat -C <hook> -p tcp -j <chain>` first and
leaves out jumps that already exist. The rule text comes from a pure function, and
the kind VM runs the real binary twice in a scratch network namespace.

## Debug surface

`serve_debug` takes a `full` flag, as the proxy admin server does. The control
plane binds two listeners:

- debug, `0.0.0.0:15014`: `/ready` and `/metrics`, for probes and scrapers;
- admin, `127.0.0.1:15015`: also `/debug/proxies`, reached with `kubectl port-forward`.

## Probe fidelity

`AppProbe` gains `host` and `headers`. The injector copies `httpGet.host` and
`httpGet.httpHeaders`, and the proxy sends them to the application.
