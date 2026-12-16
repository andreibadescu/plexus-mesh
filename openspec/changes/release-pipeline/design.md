# Design: Release pipeline

## One script, run the same way locally and in CI

`scripts/release` holds the release steps; the workflows call it. Its
subcommands:

| Subcommand | Where | What |
| --- | --- | --- |
| `version vX.Y.Z` | everywhere | Tag check against `Cargo.toml` and `CHANGELOG.md` |
| `images VERSION OUT [push]` | each architecture's runner, or the Mac | Build the three targets, `./check image` each, copy the SBOMs; with `push`, push `IMAGE:VERSION-ARCH` and record its digest |
| `publish VERSION BUILDS DIST` | the publish job | Indexes, SBOM attestations, signatures, pinned manifests, `SHA256SUMS` and its bundle |
| `manifests VERSION CONTROL PROXY DIST` | inside `publish`, or alone | Render the pinned manifests |
| `github VERSION DIST` | the publish job, last | Release notes and the GitHub release |

`RELEASE_DRY_RUN=1` makes `publish` print the registry, cosign and gh
commands instead of running them, with stand-in digests, so the order and
the arguments can be checked without credentials.

## The image gate

`./check image` takes one archive and runs the whole project check before
scanning it, so each architecture runs it three times; the build and the
dependencies are cached in the dev container volumes after the first. The
SBOM is the one `./check image` writes as `.artifacts/SHA256.cdx.json` for
that archive. Archives go under `.artifacts/release/`, which Git ignores,
so the source scan does not see them. An image is pushed only after all
three passed.

## Signatures, SBOMs and provenance

- cosign v3.1.6 (checksum pinned) signs keylessly with the workflow's OIDC
  identity. Each index is signed by digest; each architecture's image gets
  its SBOM as a `cyclonedx` attestation, so `cosign verify-attestation`
  finds it on the image a node actually pulls.
- `actions/attest-build-provenance` writes a SLSA provenance attestation for
  each index, pushed to GHCR next to it, and one for the release files.
  Storage records are only available to organisation repositories, so
  `create-storage-record` is off.
- The publish job is the only one with `id-token`, `attestations` and
  `contents: write`; image jobs have `packages: write` to push their
  per-architecture images.

## Manifests

The deploy manifests keep `plexus-control:dev` and `plexus-proxy:dev`, which
the README's local build and the kind test load. `publish` renders copies
with `sed`, replacing exactly those two references, then fails unless every
`image:` and `PLEXUS_PROXY_IMAGE` value is `auto` or a `ghcr.io` reference
with a digest. Pinning the proxy image with a digest keeps ambient pods
recognised: the control plane compares only the repository
(`image_repository` drops the tag and the digest). A tag on the image
reference is informative; the digest decides what runs.

## Versions

The workspace version is already 0.1.0. The tag check compares the tag with
it and with the `CHANGELOG.md` section, and is the first step of both
release jobs, so a mistyped tag stops before anything is built or pushed.

## Kind in CI

A GitHub runner is a disposable VM, so `PLEXUS_KIND_HOST=local` builds the
images with the runner's Docker and runs `in-vm.sh` with `sudo` from a
temporary directory instead of a Lima VM. It refuses unless the host is
Linux and `CI=true`, so it cannot run on the Mac or a workstation by
mistake. The plexus CNI commit stays in one place: the workflow reads
`cni_rev` from `run.sh` and checks plexus out at it next to the checkout,
where `run.sh` looks by default.

## Recovery

A failed release run leaves no GitHub release: it is created last. Images
pushed by a failed run are overwritten by a rerun of the same tag. A wrong
release is fixed by a new patch version, never by moving a tag.
