# ambient-mode Specification

## Purpose

How plexus-mesh carries the traffic of pods without a sidecar: a node proxy acts for the
ambient pods of its node, with each pod's own identity, certificates and L4 config from
the control plane, mesh mTLS between nodes and the destination's access policies.

## Requirements

### Requirement: Ambient workloads of a node

The control plane SHALL give a node proxy, authenticated as the service
account `plexus-node` of the root namespace with a token bound to a node, the
ambient workloads on that node, and SHALL issue certificates and configs for
those workloads only, with each pod's own identity.

#### Scenario: A node proxy gets its node's ambient workloads

- **WHEN** a node proxy of node A connects while two ambient pods run on A,
  one on node B and one non-ambient pod on A, and later one of A's pods is
  removed
- **THEN** it serves exactly A's two ambient pods, each with a certificate
  for the pod's SPIFFE ID, and stops serving the removed one

#### Scenario: Only the node proxy of a pod's node acts for it

- **WHEN** a certificate or a workload config is requested for an ambient pod
  by the node proxy of another node, for a non-ambient pod by the node proxy
  of its node, or for an ambient pod with a workload token
- **THEN** the control plane refuses the request with permission denied

#### Scenario: Ambient workloads get an L4 config

- **WHEN** the control plane translates the config of an ambient workload
  whose namespace has HTTP services, request rules and a JwtPolicy
- **THEN** the config has no listeners or route tables, the services' VIPs
  map to TCP clusters, and no port is checked per request

### Requirement: Node proxy data path

A node proxy SHALL carry the TCP connections of its node's ambient workloads:
outgoing ones with mesh mTLS under the workload's identity where the
destination is meshed, incoming ones with the workload's mTLS mode and access
policies, each opened from the client's address.

#### Scenario: An ambient workload reaches a sidecar over mTLS

- **WHEN** an ambient workload calls a service whose endpoint has a sidecar
  in STRICT mode
- **THEN** the call succeeds and the sidecar sees one mTLS connection from
  the workload's identity

#### Scenario: A sidecar reaches an ambient workload over mTLS

- **WHEN** a sidecar calls a service whose endpoint is an ambient workload in
  STRICT mode
- **THEN** the call succeeds over HTTP/1.1, and the node proxy counts one mTLS
  connection from the sidecar's identity

#### Scenario: Ambient workloads on two nodes keep the client address

- **WHEN** an ambient workload on node A connects to an ambient workload on
  node B
- **THEN** B's node proxy counts an mTLS connection from A's identity, and the
  application sees the connection come from A's address

#### Scenario: Ambient workloads on one node connect without TLS

- **WHEN** two ambient workloads of the same node connect, and the
  destination's policies admit only another identity
- **THEN** the connection is refused; once they admit the source's identity,
  it succeeds from the source's address without a TLS handshake

#### Scenario: Access policies apply at the node proxy

- **WHEN** an ambient workload's policies allow one identity on its port, and
  another ALLOW rule names only request paths
- **THEN** the allowed identity connects, another identity is closed before
  any byte reaches the application, and the path rule admits nobody

#### Scenario: Plaintext to an ambient workload follows its mTLS mode

- **WHEN** a client without mesh mTLS connects to an ambient workload, first
  in STRICT mode, then in PERMISSIVE mode
- **THEN** it is refused in STRICT mode and reaches the application in
  PERMISSIVE mode

#### Scenario: Revoked access closes connections at the node proxy

- **WHEN** a DENY policy for the client's identity is added while its
  connection to an ambient workload is open
- **THEN** the node proxy closes the connection

#### Scenario: Unknown sources and destinations are closed

- **WHEN** a connection reaches the node proxy from an address that is not
  one of its serving workloads, or for a destination that is not one
- **THEN** the node proxy closes it without connecting anywhere

#### Scenario: Services and unknown destinations from an ambient workload

- **WHEN** an ambient workload connects to an HTTP service's VIP, and to an
  address outside the registry, first with ALLOW_ANY, then with REGISTRY_ONLY
- **THEN** the VIP reaches the service's meshed endpoint over mTLS at L4, the
  unknown address is reached from the workload's address, and REGISTRY_ONLY
  closes it

### Requirement: Ambient pods in Kubernetes

The control plane SHALL make the pods of namespaces labelled
`plexus-dataplane=ambient` ambient workloads of their node, with a wait
container that holds their containers until their node proxy serves them,
and SHALL list them on their node until they finish, ready or not. A pod
SHALL be ambient only with both the label and the wait container the webhook
adds, and only with IPv4 addresses.

#### Scenario: Pods of an ambient namespace become ambient workloads

- **WHEN** a pod is created in a namespace labelled `plexus-dataplane=ambient`
  and the control plane sees it running with an address on a node
- **THEN** the webhook labels it `plexus.dev/dataplane: ambient` and adds the
  `plexus-ambient-wait` init container, and the control plane lists it as an
  ambient workload of that node and as a meshed endpoint of its Services

#### Scenario: Pods with a sidecar or on the host network are not ambient

- **WHEN** an ambient-labelled pod has a sidecar or runs on the host network,
  or a pod in an ambient namespace is annotated `plexus.dev/inject: "false"`
- **THEN** it is not an ambient workload, and the webhook leaves the
  annotated and host-network pods unchanged

#### Scenario: Ambient pods that are not ready stay listed

- **WHEN** an ambient pod is not ready, or is being deleted, and another one
  has finished
- **THEN** the first stays in its node's workload list and the finished one
  is removed

#### Scenario: A pod labelled ambient without the wait container is not ambient

- **WHEN** a running pod gets the label `plexus.dev/dataplane: ambient` after
  admission, or was created with it where the ambient webhook did not run
- **THEN** it has no `plexus-ambient-wait` init container, and the control
  plane does not list it as an ambient workload

#### Scenario: Ambient pods with an IPv6 address are not served

- **WHEN** a pod with the label and the wait container has an IPv6 address,
  as its `podIP` or among its `podIPs`
- **THEN** the control plane does not list it, so its wait container never
  completes and its containers do not start

### Requirement: Node proxy authentication in Kubernetes

The control plane SHALL take a node proxy's node from the node claim that
TokenReview returns for its bound token, and SHALL give a node proxy nothing
for its own identity.

#### Scenario: TokenReview's node claim binds a node proxy

- **WHEN** TokenReview authenticates a token of `plexus-system/plexus-node`
  with `authentication.kubernetes.io/node-name` in its user extra
- **THEN** the caller is bound to that node

#### Scenario: A token without a node claim cannot act for ambient pods

- **WHEN** a reviewed token has no node claim, an empty one or several
- **THEN** the caller is bound to no node, so ambient requests are refused

#### Scenario: A node proxy gets nothing for itself

- **WHEN** a node-bound node proxy token asks for a certificate without a pod,
  or opens a sidecar stream
- **THEN** the control plane refuses with permission denied

### Requirement: Capture on plexus nodes

`plexus-proxy node` SHALL capture the TCP connections from and to its node's
ambient pods on a node running the plexus CNI and carry them as the node
proxy does, keeping the original destination and the client's address, and
SHALL replace its capture rules whenever the workload list changes.

#### Scenario: The capture table follows the workload list

- **WHEN** a node proxy receives a workload list, and later a changed one
- **THEN** it installs a capture table that holds exactly the listed
  addresses each time, and nothing before the first list

#### Scenario: An ambient pod reaches a sidecar in kind

- **WHEN** an ambient pod calls a Service whose pods have a sidecar in STRICT
  mode
- **THEN** the call succeeds and the sidecar counts an mTLS connection from
  the ambient pod's identity

#### Scenario: A sidecar reaches an ambient pod in kind

- **WHEN** a pod with a sidecar calls a Service whose pod is ambient on
  another node
- **THEN** the call succeeds and that node's proxy counts an mTLS connection
  from the sidecar's identity

#### Scenario: Ambient pods on two nodes in kind

- **WHEN** an ambient pod calls an ambient pod on the other node
- **THEN** the call succeeds, the server sees the client pod's address, and
  the server's node proxy counts an mTLS connection from the client's
  identity

#### Scenario: Ambient pods on one node in kind

- **WHEN** an ambient pod calls an ambient pod on its node whose policy admits
  only it
- **THEN** the call succeeds from the client pod's address, and the node proxy
  counts it as a local connection from the client's identity

#### Scenario: Plaintext to an ambient pod is refused in kind

- **WHEN** a pod outside the mesh calls an ambient pod in STRICT mode
- **THEN** the call fails, and the node proxy counts a rejected plaintext
  connection

### Requirement: Source addresses of ambient pods

The node proxy's capture SHALL drop packets with an ambient pod's address as
source that do not come from that pod's interface, before any other capture
rule, so that no pod can connect as another or reach the node proxy's
listeners as another, with or without plexus network policy.

#### Scenario: A pod cannot connect with an ambient pod's address

- **WHEN** a pod on an ambient pod's node adds that pod's address and calls,
  from it, an ambient pod that admits only the impersonated pod, first with
  plexus network policy on and then with it off
- **THEN** both calls fail and the server sees no connection; with policy off
  the capture's source rule counts the dropped packets

#### Scenario: The capture drops spoofed sources first

- **WHEN** the node proxy builds its capture rules
- **THEN** the spoofed-source rule comes first, and the rule for the node
  proxy's own sockets matches only sockets bound to a specific address

#### Scenario: Spoofed packets to the node proxy's ports are dropped in kind

- **WHEN** with plexus network policy off, a pod that added an ambient pod's
  address sends from it to port 15006 of another ambient pod
- **THEN** the call fails and the capture's source rule counts the dropped
  packets

### Requirement: Ambient pods start captured

Ambient pods SHALL start their containers only once their node proxy serves
them, and their connections SHALL fail closed while no node proxy runs on
their node.

#### Scenario: The node proxy answers the wait probe of serving workloads only

- **WHEN** the wait probe connects from serving workloads, from a pod of the
  node that is not ambient and from an unknown address
- **THEN** only the serving workloads get `serving`, and the others are closed

#### Scenario: Ambient pods wait for their node proxy in kind

- **WHEN** an ambient pod is created on a node without a node proxy, which
  later starts
- **THEN** the pod stays in its wait container until the node proxy serves
  it, then runs

#### Scenario: Capture fails closed without the node proxy in kind

- **WHEN** the node proxy of an ambient pod's node is gone, and later back
- **THEN** the pod's calls fail while it is gone and succeed again after

### Requirement: Connections end with their workload

A node proxy SHALL close the connections it carries for a workload when the
workload leaves its node's list.

#### Scenario: A removed workload's connections are closed

- **WHEN** an ambient pod has open connections to and from other workloads
  and leaves the mesh
- **THEN** the node proxy closes them all within seconds

### Requirement: The node proxy's ports

The capture SHALL drop TCP connections and UDP packets from pods and the
network to the node proxy's listener ports on the node's own addresses, and
SHALL leave connections between other hosts on those port numbers alone.

#### Scenario: Pods cannot connect to the node proxy's ports in kind

- **WHEN** a pod that is not ambient connects to its node's address on port
  15001
- **THEN** the call fails, the capture counts the dropped packets, and the
  node proxy counts no unknown connection

#### Scenario: Traffic to port 15001 of other pods passes ambient nodes in kind

- **WHEN** a pod that is not ambient calls a pod that is not ambient on port
  15001, on a node with a node proxy
- **THEN** the call succeeds

#### Scenario: The capture drops UDP to the node proxy's ports

- **WHEN** the node proxy builds its capture rules
- **THEN** the node proxy port rule matches TCP and UDP to ports 15001 and
  15006 on the node's addresses, before the node's addresses are accepted

#### Scenario: UDP to the node proxy's ports is dropped in kind

- **WHEN** a pod that is not ambient sends UDP datagrams to its node's
  address on ports 15001 and 15006
- **THEN** the capture's node proxy port rule counts them as dropped

### Requirement: Host network only for the node proxy

Among the repository's Kubernetes manifests, only the node proxy's DaemonSet
SHALL run on the host network. A test SHALL check it in every `./check`, and
the scanner exception for it SHALL name its manifest only.

#### Scenario: Only the node proxy manifest uses the host network

- **WHEN** the tests read every YAML file of the repository
- **THEN** `deploy/plexus-node.yaml` sets `hostNetwork: true` once and no
  other file sets it

### Requirement: A wait container that waits

A `plexus-ambient-wait` init container SHALL count as the wait container
only if it runs an image of the configured proxy image's repository with
the image's own command and exactly the argument `ambient-wait`, and is not
restartable.

#### Scenario: A pod whose wait container does not wait is not ambient

- **WHEN** a labelled pod has a `plexus-ambient-wait` init container with
  another repository's image, a command, other or extra arguments, or
  `restartPolicy: Always`
- **THEN** the control plane does not list it as an ambient workload, and a
  wait container with another tag or digest of the proxy repository still
  counts

#### Scenario: A pod whose wait container does not wait is not captured in kind

- **WHEN** a pod labelled `plexus.dev/dataplane: ambient` is created where
  the ambient webhook does not run, with a `plexus-ambient-wait` init
  container that runs the proxy image with `ambient-wait --help` and exits
- **THEN** the pod runs, and its address is not in its node's capture set
