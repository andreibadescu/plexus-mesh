# Design: Ambient node proxy

## One stream and one certificate per workload

A node proxy acts for every ambient pod on its node. The simplest correct
model reuses what a sidecar already has: for each workload the node proxy
runs one proxy state (certificate store, cluster manager, config, version)
fed by its own PXDS stream and certificate requests, all authenticated with
the node proxy's token and naming the pod. The control plane translates the
same workload config a sidecar would get (policies, mTLS mode, scope, mesh
endpoints, deltas), with an L4 shape. A node with 100 ambient pods holds 100
streams; a shared node stream with a workload-centric config would scale
better and is left for later, since it needs a second translation and delta
format.

A separate stream with role `NODE` returns the node's ambient workloads
(namespace, pod, address, service account). It always gets complete configs.
The node proxy starts a workload's state when it appears and stops it, which
closes its stream, when it disappears. A workload serves traffic only once it
has a certificate and an applied config; until then connections from and to
its address are closed.

## Authorizing a node proxy

`Node.role` says what a stream is for: a sidecar or gateway (unset), a node
(`NODE`) or a workload carried by a node proxy (`AMBIENT_WORKLOAD`).
`SignRequest` can name a pod. Both are only honoured for a caller
authenticated as `<root namespace>/plexus-node` whose token names a node:

- In local mode the token file gives the node (`node:`).
- In Kubernetes (`ambient-capture`), TokenReview reports the node of the pod
  a bound token belongs to (`authentication.kubernetes.io/node-name`), so a
  node proxy cannot claim another node.

The pod must be in the model as ambient, on that node; its service account
comes from the model, never from the request. A workload stream is closed when
the pod leaves the node or stops being ambient. A node proxy can therefore
obtain the identities of its own node's ambient pods and nothing else, which
is the trust a node already has over its pods.

## Data path

Connections reach the node proxy on listeners that know each connection's
source and original destination. In this change the original destination is
fixed per listener, the way local-mode capture listeners work, which lets the
e2e tests run without privileges; `ambient-capture` adds transparent
listeners where it is the socket's local address.

- Outbound (source = a workload's address): a destination that is another
  workload of the node is handed to the inbound path in process, with the
  source workload's identity as the peer. Anything else follows the sidecar's
  capture order (service VIPs, mesh endpoints, service endpoints, external
  ports, unknown) with the workload's proxy state, so mTLS uses its
  certificate and its config decides. A source that is not a serving
  workload is closed.
- Inbound (destination = a workload's address): the first bytes are sniffed
  as on a sidecar. Mesh mTLS is terminated with the workload's certificate and
  `plexus-mesh` only; plaintext is refused in STRICT mode. The access policies
  are checked for the destination port with no request details, so rules with
  request fields fail closed, and checked again on every config change of the
  workload.
- Every connection a node proxy opens for a workload, to a destination or to
  the workload itself, is bound to the client's address: the workload's
  address on the way out, the client's on the way in. Servers, network
  policies and logs see the same addresses as without the mesh. In this
  change the addresses are loopback aliases; `ambient-capture` binds
  transparently.

## Folded fixes

- `Trailer` is an end-to-end field and is no longer stripped. When the client
  sent `TE: trailers`, an HTTP/1.1 hop gets `TE: trailers` with
  `Connection: te` (RFC 9110, section 10.1.4), as HTTP/2 hops already did.
  hyper sends request trailers on HTTP/1.1 only for names the `Trailer` field
  lists, and response trailers only when the request had `TE: trailers`.
  `Connection` is removed before a request goes over HTTP/2 between proxies.
- The HTTP/2 target of an absolute-form request is its own authority (RFC
  9112, section 3.2.2), not the Host header.
- The inbound HTTP/2 server between proxies allows 1000 concurrent streams per
  connection, and pings a connection that has been quiet for 30 seconds,
  closing it when the ping is not answered within 20 seconds. Clients wait for
  a free stream (hyper queues requests beyond the peer's limit). Until the
  server's SETTINGS arrive, a client opens at most 100 streams (hyper's
  default), below this limit and below the 200 that proxies built before this
  change allow.

## Recovery

Nothing is stored: a restarted node proxy fetches its workload list, then a
certificate and config per workload. Until a workload is served again its
connections are closed, never passed through, so a restart fails closed.
