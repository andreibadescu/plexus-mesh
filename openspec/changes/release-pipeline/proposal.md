# Proposal: Release pipeline

## Why

plexus-mesh has no CI and no published artifacts. Every check runs on one
Mac, and installing the mesh means building the images yourself. The
roadmap's next item is v0.1: tag a verified commit and publish signed
multi-architecture images with an SBOM and provenance, and manifests that
pin the image digests.

## Who benefits

Users install a release with `kubectl apply` from the release assets, on
amd64 or arm64 nodes, and verify what they run: each image's signature,
SBOM and build provenance name the workflow and the tag that built it.
Maintainers get every push and pull request checked on GitHub runners,
including the kind test.

## What changes

- `.github/workflows/verify.yml`: on pushes to `main` and pull requests,
  `./check` and `./check security` in the dev container, and the kind
  end-to-end test on the runner, which is itself a disposable VM, with the
  plexus CNI checked out at the commit `test/kind/run.sh` pins.
- `.github/workflows/release.yml`: on a tag `vX.Y.Z`, per architecture
  (amd64, arm64, each on its own native runner) the proxy, control plane
  and echo images built from `deploy/Dockerfile`, each through
  `./check image` (lint, build, tests, vulnerability and secret scans,
  CycloneDX SBOM), pushed to `ghcr.io/andreibadescu/plexus-{proxy,control,echo}`.
  Then one index per image tagged `X.Y.Z`, `X.Y` and `latest`, signed
  keylessly with cosign, each architecture's SBOM attached as a signed
  attestation, and a GitHub build provenance attestation per index. The
  GitHub release carries the deploy manifests pinned to the index digests,
  the SBOMs, `SHA256SUMS` with a cosign bundle, and its own provenance.
- The proxy image moves from Debian slim to Alpine, with the same three
  tools pinned by version, so the image gate passes without accepting
  findings in packages the proxy does not use.
- The images' binaries are built with cargo-auditable, so each SBOM lists
  the crates in its binary and the image scan checks them.
- `scripts/release` does the work of both release jobs, so the steps run
  and are checked the same way locally (build and image gate, a dry run of
  publishing, manifest rendering, the tag check).
- Every action is pinned by full commit SHA, at a release at least 7 days
  old; the workflows grant no permissions by default and each job only
  what it uses. `./check` lints the workflows with actionlint and a test
  rejects actions not pinned by SHA and jobs without their own permissions.
- `test/kind/run.sh` gains `PLEXUS_KIND_HOST=local` for CI runners only.
- `scripts/dev` runs as the calling user on Linux, so the dev container can
  write a CI runner's checkout.
- `CHANGELOG.md` with a 0.1.0 section; the tag must match it and the
  workspace version (already 0.1.0). README: installing a release,
  verifying it, CI, roadmap.

## Observable outcome

- `./check` lints both workflows and fails on an action pinned by tag or a
  job without its own permissions.
- `scripts/release version v0.1.0` prints `0.1.0`; other tags fail.
- The three images, built for arm64 as the release builds them, pass
  `./check image`, each with a CycloneDX SBOM.
- A dry run of publishing prints every push, signature and attestation and
  renders manifests that reference only `ghcr.io/andreibadescu` images by
  digest.

## Verified after push

The first `verify` run on GitHub and the `v0.1.0` release run itself happen
after review and are reported then: they need the pushed commit and tag.

## Out of scope

- Helm charts, binaries for macOS, a Homebrew tap.
- Publishing to registries other than GHCR.
- Reproducible-build attestations beyond provenance.
- Changing the deploy manifests' local `:dev` image names; the release
  renders the version and digest into its copies.
