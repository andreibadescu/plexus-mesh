# Tasks: Release pipeline

## 1. Checks

- [x] 1.1 `scripts/dev` runs as the calling user on Linux; the dev image's
  home, cargo, target and cache directories are writable by any user;
  actionlint 1.7.12 (checksum pinned) in the dev image
- [ ] 1.2 `quality`: actionlint on the workflows, shellcheck on
  `scripts/release`; a repository test (`plexus-control`,
  `tests/workflows.rs`) that every action is pinned by commit and every job
  has its own permissions, with negative controls

## 2. Release

- [x] 2.1 `CHANGELOG.md` with 0.1.0; `scripts/release version`
- [x] 2.2 `scripts/release images`, `manifests`, `publish` (with
  `RELEASE_DRY_RUN=1`) and `github`; release notes template
- [x] 2.3 The proxy image on Alpine (iptables, iproute2-minimal, nftables
  pinned by version); binaries built with cargo-auditable so the SBOMs list
  their crates; the image gate passes for the three images
- [ ] 2.4 `.github/workflows/release.yml`; action SHAs and release dates
  checked against GitHub

## 3. Continuous verification

- [ ] 3.1 `test/kind/run.sh` with `PLEXUS_KIND_HOST=local` for CI runners
- [ ] 3.2 `.github/workflows/verify.yml`: checks, security checks, kind

## 4. Docs and evidence

- [ ] 4.1 README: install and verify a release, CI, roadmap; record evidence
  for every scenario below

## Evidence
