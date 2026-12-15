# Delta for gateways

## ADDED Requirements

### Requirement: Egress gateway configuration

The control plane SHALL give a gateway proxy, for each Gateway that selects it,
an egress listener for the Gateway's first `EGRESS` listener, listing the hosts
and ports of the ExternalServices that name the Gateway from admitted namespaces
and that the listener serves, and SHALL point every proxy's destinations for
an ExternalService with an egress gateway at a cluster of that Gateway's ready
pods, empty when the Gateway or its `EGRESS` listener is missing.

#### Scenario: Egress listeners and gateway clusters follow ExternalServices

- **WHEN** a Gateway with an `EGRESS` listener for `*.example.com` selects a
  ready and a not ready gateway pod, ExternalServices name it from an admitted
  and a not admitted namespace, one lists a host the listener does not serve,
  and another names a missing Gateway
- **THEN** the gateway proxy's egress listener lists only the admitted served
  hosts and ports, every proxy gets those destinations with a cluster holding the
  ready pod and its SPIFFE ID, and the missing Gateway's cluster has no
  endpoints

### Requirement: Egress gateway traffic

Gateway proxies SHALL accept only mesh mTLS on egress listeners, SHALL open a
tunnel for a CONNECT request to a listed host and port that the access policies
selecting the gateway admit for the peer identity, the destination port and the
host, connecting to the destination's addresses or resolved host name, and
SHALL refuse every other request without connecting.

#### Scenario: Egress gateway tunnels admitted destinations

- **WHEN** a client behind a sidecar sends HTTP for `api.example.com` and TLS
  with server name `api.example.com` to captured addresses, and an ALLOW policy
  on the gateway admits the client's identity for that host
- **THEN** both get 200 from the external server through the gateway, the TLS
  one verified against the server's CA, and the gateway counts the tunnels with
  the client's SPIFFE ID

#### Scenario: Egress gateway refuses other tunnels

- **WHEN** a sidecar whose identity the policy does not admit connects for
  `api.example.com`, a meshed client sends CONNECT for an unlisted host and a
  GET, and a client without a mesh certificate connects
- **THEN** the first connection is closed and counted as denied, the CONNECT
  gets 404, the GET gets 405, the client without a certificate fails the
  handshake, the external server sees none of them, and an open tunnel is
  closed once a new policy no longer admits it

### Requirement: Gateway request timeout

Gateway proxies SHALL answer 504 to a request on an HTTP or HTTPS gateway
listener whose route sets no timeout when its response has not started within
the gateway request timeout.

#### Scenario: Gateway requests without a route timeout are bounded

- **WHEN** the gateway request timeout is 1 second and the backend takes 2
  seconds to answer
- **THEN** a request on a route without `timeout` gets 504 after about 1 second,
  and a request on a route with a 3-second `timeout` gets 200

### Requirement: Egress gateways in Kubernetes

The control plane SHALL watch ExternalService objects and the readiness of
gateway pods, and `deploy/plexus-egress.yaml` SHALL deploy a gateway pod for an
`EGRESS` listener.

#### Scenario: ExternalService objects and pod readiness build the model

- **WHEN** the cluster has an ExternalService, a ready gateway pod and a gateway
  pod that is not ready
- **THEN** the model keeps the ExternalService's hosts, ports, addresses and
  egress gateway, and marks only the first pod ready

#### Scenario: Egress gateway carries external traffic in kind

- **WHEN** `deploy/plexus-egress.yaml` runs with a Gateway, an ExternalService
  for `api.example.com` at a server outside the cluster, and an AccessPolicy on
  the gateway that admits `sa/client` for that host
- **THEN** the client gets 200 over HTTP and over TLS through the gateway, the
  gateway counts its tunnels with the client's SPIFFE ID, and the intruder's
  connections are closed
