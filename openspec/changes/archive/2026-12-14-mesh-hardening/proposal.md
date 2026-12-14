# Proposal: harden the plexus-mesh MVP

## Why

The MVP reviews left five gaps that bite real workloads:

- A meshed client that dials a pod IP, for example through a headless Service or
  StatefulSet DNS, sends plaintext, so in STRICT mode the call fails.
- A config version a proxy rejected is never resent, so a proxy can stay on old
  config after the cause (a busy port, say) has gone.
- Running `init-iptables` twice in one network namespace duplicates its jump rules.
- `/debug/proxies` lists every workload identity on a port reachable from the
  whole cluster.
- A rewritten `httpGet` probe loses its custom `host` and `httpHeaders`.

## Who benefits

Operators running StatefulSets and headless Services in STRICT mode, and anyone
debugging config rollouts or securing the control plane.

## What changes

- Proxies get the list of meshed pod endpoints. Captured connections to a meshed
  pod address use mesh mTLS to that exact pod (L4), verifying its identity.
- The control plane resends a rejected version every 5 seconds until the proxy
  accepts it or a newer version replaces it.
- `init-iptables` checks for its jump rules and adds them only when they are missing.
- The control plane serves `/ready` and `/metrics` on its public debug port and
  `/debug/proxies` only on a localhost admin port.
- Rewritten probes keep the host and headers.

## Observable outcome

- On kind, a meshed client reaches a meshed pod by its IP in STRICT mode, and the
  server's proxy reports the client's SPIFFE ID.
- After the busy port is freed, the NACKed config is applied without any other change.
- Running `init-iptables` twice leaves exactly one jump rule per hook.

## Out of scope

- L7 features such as retries or splits for pod-IP traffic. That traffic is forwarded
  at L4 to the dialled pod.
- Authentication on the metrics endpoint.
- IPv6 capture.
