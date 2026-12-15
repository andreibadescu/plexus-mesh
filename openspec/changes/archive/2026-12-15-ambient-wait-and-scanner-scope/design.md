# Design: Ambient wait check and scanner scope

## What counts as the wait container

`kube_source::is_ambient` now asks `inject::is_ambient_wait` for some init
container of the pod. It holds when the container:

- is named `plexus-ambient-wait`;
- has an image whose repository (the reference without `@digest` and
  without a `:tag` after the last `/`) equals the repository of the
  control plane's `--proxy-image`, and is not empty;
- has no `command`, so the image's entrypoint, `plexus-proxy`, runs;
- has exactly the arguments `["ambient-wait"]`. Extra arguments are refused
  because `ambient-wait --help` exits 0 without waiting;
- has no `restartPolicy: Always`. A restartable init container counts as
  started as soon as it runs, so the next containers would not wait for it.

These are the fields the webhook writes. Environment, security context and
pull policy do not change what `ambient-wait` does.

### Why the repository and not the exact image

An upgrade changes `--proxy-image`, for example `plexus-proxy:0.1.0` to
`0.1.1`. Running pods keep the image they were admitted with. An exact match
would drop every running ambient pod from its node's capture when the new
control plane starts, so their traffic would leave uncaptured until they are
recreated. Every tag and digest of the proxy repository runs `plexus-proxy`,
whose `ambient-wait` waits for the node proxy. A proxy older than ambient
mode has no `ambient-wait` and fails, so the pod does not start.

The comparison is on the strings: `docker.io/library/plexus-proxy` and
`plexus-proxy` differ. The webhook writes the configured string, so its pods
match; a pod written by hand with another spelling is not ambient, which
fails closed.

## UDP to the node proxy's ports

```text
meta l4proto { tcp, udp } fib daddr type local th dport { 15001, 15006 } counter drop comment "node proxy port"
```

`th dport` reads the destination port of either transport header. The rule
keeps its place: after the spoofed-source drop and the socket rule (TCP
only), before the accept of the node's own addresses. UDP to other ports
of the node and UDP between pods are unchanged.

## Path-scoped scanner exceptions

Trivy reads `.trivyignore` from the working directory by default, and that
format has no paths. `.trivyignore.yaml` has `misconfigurations` entries
with `id`, `paths`, `statement` and `expired_at`; Trivy 0.77.0 reads it only
when given with `--ignorefile` (checked in `harden-ambient`). `./check` runs
every scan from the repository root on a copy of the tracked files, so paths
are relative to that copy, as in `deploy/plexus-node.yaml`.

`scan()` in `./check` passes `--ignorefile .trivyignore.yaml` to every Trivy
call, so the secret, source, image and SBOM scans read the same exceptions,
as they all read `.trivyignore` before. `.trivyignore` is deleted, so no
repository-wide entry is left to fall back on.

The host network test in `crates/plexus-control/tests/manifests.rs` stays:
it runs in every `./check`, without Trivy, and keeps the same rule in the
fast path.

## Recovery

Nothing is stored. If the new check wrongly refused real ambient pods, their
addresses would leave the capture set and their wait containers would never
complete on restart; reverting the control plane restores them. The kind
run checks that webhook-admitted pods stay captured.
