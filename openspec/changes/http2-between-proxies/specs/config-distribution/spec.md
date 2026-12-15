# Delta for config-distribution

## ADDED Requirements

### Requirement: Mesh endpoints of route targets

The control plane SHALL give a scoped sidecar the mesh endpoints of every
service whose clusters it gets, including route targets outside its scope.

#### Scenario: A route target outside the scope keeps mTLS to its pods

- **WHEN** a TrafficRoute of a service in the scope sends requests to a
  meshed service outside it
- **THEN** the scoped proxy's config holds the target's mesh endpoints, and a
  captured connection to one of its pods uses mTLS with the pod's identity

### Requirement: Rejections of untracked responses

The control plane SHALL count a rejection whose nonce it no longer tracks and
show it on `/debug/proxies`, and SHALL keep the stream's base, version and
retry state, since the proxy still answers the newer responses.

#### Scenario: A rejection of an evicted response changes nothing else

- **WHEN** a proxy that has not answered more than 16 responses rejects the
  oldest of them, then acknowledges the newest
- **THEN** the control plane counts the rejection and shows it with an empty
  version, sends no complete config, and sends the next change as a delta on
  the newest version
