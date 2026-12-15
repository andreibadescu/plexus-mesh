# Delta for ambient-mode

## MODIFIED Requirements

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

## ADDED Requirements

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
