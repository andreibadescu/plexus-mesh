# Proposal: Ambient wait check and scanner scope

## Why

The roadmap's two smallest next items close gaps that `harden-ambient` left:

- A pod counts as ambient when it has the label and an init container named
  `plexus-ambient-wait`. Any container of that name passes, so a pod created
  with the label where the ambient webhook does not run can pass with one
  that does not wait (another image, another command, `--help`, or a
  restartable init container that lets the next containers start at once).
- The capture drops TCP to the node proxy's ports on the node's own
  addresses, but not UDP. Nothing listens on UDP there today; a listener
  added later would be open to pods and the network.
- `.trivyignore` cannot name a path, so the KSV-0009 (host network) and
  KSV-0114 (webhook configuration access) exceptions apply to every file of
  the repository. Another manifest with the host network or webhook access
  would pass `./check security` unnoticed.

## Who benefits

Operators running ambient mode: a pod is ambient only if its first-start
wait is the one the webhook adds. Maintainers: each scanner exception covers
only the manifest it was approved for, so Trivy flags the same finding in
any other file.

## What changes

- A pod is ambient only if its `plexus-ambient-wait` init container runs an
  image of the configured proxy image's repository (any tag or digest, so
  running pods stay ambient across a control plane upgrade), keeps the
  image's command, has exactly the argument `ambient-wait` and no restart
  policy `Always`.
- The capture's "node proxy port" rule matches TCP and UDP to ports 15001
  and 15006 on the node's addresses.
- The two exceptions move to `.trivyignore.yaml`, each with `paths` naming
  its manifest, an expiry and its reason. `./check` passes it to every Trivy
  scan with `--ignorefile`. `.trivyignore` is deleted.
- README, manifest comments and the host network test say so.

## Observable outcome

- Unit tests: pods whose wait container has another name's image, a
  command, other arguments or `restartPolicy: Always` are not ambient; the
  webhook's own wait container is. The capture rule lists `tcp` and `udp`.
- In kind: webhook-admitted ambient pods are still captured, a labelled pod
  with a `plexus-ambient-wait` container that exits at once is not in its
  node's capture set, and UDP from a pod to its node's port 15001 and 15006
  is dropped and counted.
- Trivy, run as `./check security` runs it, reports KSV-0009 for a
  host-network Deployment added in another file and KSV-0114 for webhook
  access in another file, and nothing for the two approved manifests.

## Out of scope

- Requiring the wait container to be the first init container: init
  containers before it run before capture, but only with the pod's own
  traffic, which is the pod author's choice.
- Rejecting such pods at admission; they are ordinary pods, not ambient.
- UDP capture, the waypoint proxy and the v0.1 release.
