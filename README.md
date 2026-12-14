# plexus-mesh

A service mesh written in Rust, inspired by [Istio](https://istio.io). It has its
own sidecar proxy in the role of Envoy, its own control plane in the role of istiod
and its own config protocol. It is the L4/L7 companion to the
[plexus](https://github.com/andreibadescu/plexus) CNI.

> **Status:** planning. The MVP plan is in
> [`openspec/changes/mesh-mvp`](openspec/changes/mesh-mvp/proposal.md).

## Goal

Label a namespace and get mutual TLS between workloads, traffic splitting,
retries, timeouts, circuit breaking and metrics, with no application changes.
The same control plane and proxies also run on a laptop without Kubernetes.

| Component | Role |
| --- | --- |
| `plexus-proxy` | Sidecar proxy: HTTP/1.1 and HTTP/2 routing, load balancing, retries, timeouts, circuit breaking, TCP proxying, mTLS with SPIFFE identities, iptables capture, admin and metrics |
| `plexus-control` | Control plane: Kubernetes or file sources, PXDS config streaming with ACK/NACK, certificate authority, sidecar injection webhook |
| `plexus-api` | Protobuf contract between them |

Out of scope for the MVP: Envoy xDS compatibility, gateways, multi-cluster,
authorization policies, WebSockets, tracing exporters. The proposal has the full list.

## Roadmap

| Milestone | What it adds |
| --- | --- |
| MVP | Proxy, control plane, CA, injection, kind end-to-end test |
| Policy | Per-namespace mTLS, authorization policies, JWT |
| Gateways | Ingress and egress gateways |
| Efficiency | Delta config updates, sidecar scoping, HTTP/2 between proxies |
| Ambient | Node-level L4 proxy integrated with the plexus CNI |

## Develop

Nothing is installed on the Mac beyond Git and Colima with the Docker CLI.
Everything else runs in a pinned dev container (`tools/dev`) inside the
`plexus-mesh` Colima profile, and the container has no network by default.

```sh
colima start --profile plexus-mesh --cpu 6 --memory 8 --vm-type vz \
  --mount "$HOME/p/plexus-mesh:w" --mount "$HOME/p/project-starter" --activate=false
export DOCKER_CONTEXT=colima-plexus-mesh
scripts/dev --net cargo fetch --locked   # downloads only
scripts/dev ./check                      # strict build, lint, tests, OpenSpec
```

## License

Apache-2.0
