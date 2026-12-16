# release Specification

## Purpose

How plexus-mesh is checked and released: every push and pull request runs the checks and
the kind test on GitHub runners with pinned actions and per-job permissions, and a
version tag publishes signed multi-architecture images with SBOMs and provenance, and
release manifests that pin the images by digest.

## Requirements

### Requirement: Continuous verification

Every push to `main` and every pull request SHALL run `./check`,
`./check security` and the kind end-to-end test on GitHub runners. Every
action SHALL be pinned by full commit SHA, the workflows SHALL grant no
permissions by default, and each job SHALL declare the permissions it uses.
`./check` SHALL lint the workflows and fail on a violation.

#### Scenario: Workflows pin every action by commit

- **WHEN** `./check` runs on the repository
- **THEN** actionlint passes on both workflows, every `uses` names a
  40-character commit SHA followed by a version comment, the top-level
  permissions are empty and every job lists its own

#### Scenario: An action pinned by tag fails the check

- **WHEN** a workflow step uses an action by tag or branch, such as
  `actions/checkout@v7`
- **THEN** the workflow test fails and names the workflow and the action

#### Scenario: A job without its own permissions fails the check

- **WHEN** a workflow grants permissions at the top level, or a job has no
  `permissions` of its own
- **THEN** the workflow test fails and names the workflow and the job

#### Scenario: The kind test refuses the local host outside CI

- **WHEN** `test/kind/run.sh` runs with `PLEXUS_KIND_HOST=local` on macOS,
  or on Linux without `CI=true`
- **THEN** it exits 1 before building an image or creating a cluster

#### Scenario: The kind test still runs in a Lima VM

- **WHEN** `test/kind/run.sh` runs on the Mac without `PLEXUS_KIND_HOST`
- **THEN** it builds the images in the Colima profile, runs every kind check
  in a disposable Lima VM without host mounts, and deletes the VM

### Requirement: Release version

A release tag SHALL be `vX.Y.Z` with `X.Y.Z` equal to the workspace version
in `Cargo.toml` and to a `## [X.Y.Z]` section of `CHANGELOG.md`. The release
workflow SHALL check it before building anything.

#### Scenario: A release tag that matches the version passes

- **WHEN** `scripts/release version v0.1.0` runs
- **THEN** it prints `0.1.0` and exits 0

#### Scenario: A release tag that does not match is refused

- **WHEN** the tag is `v0.1.1`, `0.1.0`, `v0.1` or `v0.1.0-rc.1`
- **THEN** `scripts/release version` exits 1 and says why

#### Scenario: A version without a changelog section is refused

- **WHEN** `CHANGELOG.md` has no section for the workspace version
- **THEN** `scripts/release version` exits 1 and names `CHANGELOG.md`

### Requirement: Release images

For each architecture, linux/amd64 and linux/arm64, the release SHALL build
the proxy, control plane and echo images from `deploy/Dockerfile`, pass each
through `./check image` and push only images that passed.

#### Scenario: Release images pass the image gate

- **WHEN** `scripts/release images` builds the three images for the Docker
  engine's architecture without pushing
- **THEN** each passes `./check image`, and its CycloneDX SBOM, which lists the
  crates of its binary, is written next to the build output

### Requirement: Signed images

The release SHALL publish one index per image at
`ghcr.io/andreibadescu/plexus-{proxy,control,echo}` tagged `X.Y.Z`, `X.Y` and
`latest`, sign each index keylessly with cosign, attach each architecture's
CycloneDX SBOM as a signed attestation and attest each index's build
provenance.

#### Scenario: Publishing signs and attests every image

- **WHEN** publishing runs as a dry run with a complete build for amd64 and
  arm64
- **THEN** for each image it creates the index from both architectures'
  digests with the three tags, attests each architecture's SBOM, signs the
  index by digest, and reports the index digests for the provenance
  attestations, without logging in or pushing

#### Scenario: An incomplete build is refused before publishing

- **WHEN** an architecture's digest or SBOM for one of the images is missing
- **THEN** publishing exits 1 naming the missing file, before logging in to
  the registry

### Requirement: Release assets

The GitHub release SHALL carry the deploy manifests with every image pinned
to its index digest, the SBOMs, and `SHA256SUMS` over them with a keyless
cosign bundle, all covered by a build provenance attestation.

#### Scenario: Release manifests pin the images by digest

- **WHEN** the manifests are rendered for 0.1.0 with a proxy and a control
  plane digest
- **THEN** `plexus-control.yaml` runs `ghcr.io/andreibadescu/plexus-control:0.1.0@DIGEST`
  and injects `ghcr.io/andreibadescu/plexus-proxy:0.1.0@DIGEST`,
  `plexus-node.yaml` runs that proxy image, the gateway manifests keep
  `auto`, `crds.yaml` is unchanged and no `:dev` image remains

#### Scenario: A malformed digest is refused

- **WHEN** a digest is not `sha256:` and 64 lowercase hexadecimal digits
- **THEN** rendering exits 1 and writes no manifest
