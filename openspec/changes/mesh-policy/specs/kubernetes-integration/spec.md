# kubernetes-integration

## ADDED Requirements

### Requirement: Policy resources in Kubernetes

The control plane SHALL watch AccessPolicy and MtlsPolicy resources and the labels
of meshed pods, and push updated policies to affected proxies.

#### Scenario: Pod labels select policies in Kubernetes

- **WHEN** the control plane builds the model from pods, AccessPolicy and MtlsPolicy objects
- **THEN** meshed pods appear as workloads with their labels, and the policies keep
  their namespaces and specs
