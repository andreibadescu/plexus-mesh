# workload-identity

## ADDED Requirements

### Requirement: Scoped mTLS modes

The control plane SHALL give each proxy the mTLS mode from the most specific
MtlsPolicy: a workload policy, then a namespace policy, then a root-namespace
policy, then the mesh default.

#### Scenario: Namespace STRICT overrides a PERMISSIVE mesh default

- **WHEN** the mesh default is PERMISSIVE and a namespace-wide MtlsPolicy in `demo` is STRICT
- **THEN** a plaintext connection to a `demo` workload's inbound listener is refused

#### Scenario: Workload PERMISSIVE overrides a STRICT namespace

- **WHEN** `demo` is STRICT and a workload MtlsPolicy selecting `app: api` is PERMISSIVE
- **THEN** a plaintext connection to the `api` workload's inbound listener is admitted

#### Scenario: A proxy cannot borrow another workload's labels

- **WHEN** a proxy claims the pod name of a workload that runs as a different service account
- **THEN** it gets neither that pod's labels nor a local proxy entry bound to another account

#### Scenario: Mode and policy selection follows precedence

- **WHEN** root, namespace and workload MtlsPolicy and AccessPolicy objects exist
- **THEN** each proxy gets the most specific mode and only the access policies
  selecting it, sorted by namespace and name
