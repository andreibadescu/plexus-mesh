# Delta for kubernetes-integration

## ADDED Requirements

### Requirement: Scanner exceptions per manifest

Every accepted Trivy finding SHALL be listed in `.trivyignore.yaml` with the
paths of the manifests it was approved for, a reason and an expiry date,
and every Trivy scan of `./check` SHALL read that file. No exception SHALL
apply to the whole repository.

#### Scenario: Each scanner exception covers only its own manifest

- **WHEN** `./check security` scans the repository
- **THEN** it passes, `.trivyignore` does not exist, and `.trivyignore.yaml`
  lists KSV-0009 for `deploy/plexus-node.yaml` and KSV-0114 for
  `deploy/plexus-control.yaml` only

#### Scenario: Trivy flags the host network in another manifest

- **WHEN** a Deployment with the host network is added in another file and
  Trivy scans the copy as `./check security` does
- **THEN** it reports KSV-0009 for that file and not for
  `deploy/plexus-node.yaml`, and exits 1

#### Scenario: Trivy flags webhook access in another manifest

- **WHEN** a ClusterRole that may update mutating webhook configurations is added
  in another file and Trivy scans the copy as `./check security` does
- **THEN** it reports KSV-0114 for that file and not for
  `deploy/plexus-control.yaml`, and exits 1
