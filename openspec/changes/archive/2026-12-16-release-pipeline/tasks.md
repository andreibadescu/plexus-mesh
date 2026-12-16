# Tasks: Release pipeline

## 1. Checks

- [x] 1.1 `scripts/dev` runs as the calling user on Linux; the dev image's
  home, cargo, target and cache directories are writable by any user;
  actionlint 1.7.12 (checksum pinned) in the dev image
- [x] 1.2 `quality`: actionlint on the workflows, shellcheck on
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
- [x] 2.4 `.github/workflows/release.yml`; action SHAs and release dates
  checked against GitHub

## 3. Continuous verification

- [x] 3.1 `test/kind/run.sh` with `PLEXUS_KIND_HOST=local` for CI runners
- [x] 3.2 `.github/workflows/verify.yml`: checks, security checks, kind

## 4. Docs and evidence

- [x] 4.1 README: install and verify a release, CI, roadmap; record evidence
  for every scenario below

## Verification runs

Run on 2026-12-16 on the tree committed as `74e5fc8` (the README follows in
the next commit), arm64 in the `plexus-mesh` Colima profile:

- `scripts/dev ./check` passed (99 tests in `plexus-e2e`, 41, 1 and 2
  in `plexus-control` plus its 5 new workflow tests, 29 in `plexus-proxy`, 16 in
  `plexus-identity`, 7 in `plexus-api`), actionlint 1.7.12 included;
  `scripts/dev ./check security` passed (`advisories ok, bans ok, licenses
  ok, sources ok`, every Trivy target clean).
- `scripts/release images 0.1.0 .artifacts/release-test` (no push): the
  first run, with the proxy on `debian:trixie-slim`, failed the gate with
  109 HIGH findings in the proxy image and stopped before the other two.
  On Alpine with cargo-auditable, all three passed `./check image`.
- `test/kind/run.sh` (Lima path, under the test-VM lock, VM deleted
  afterwards): passed=34 failed=0 with the Alpine proxy image
  (`/etc/alpine-release` 3.25.0) and plexus `c2ad7e2` as the CNI; the node
  proxy's table loaded as before (`meta l4proto { tcp, udp } fib daddr type
  local th dport { 15001, 15006 } ... drop`).

Actions and tools, each checked against GitHub on 2026-12-16 (tag commit
equals the pinned SHA, release at least 7 days old):

| Action or tool | Version | Pinned | Released |
| --- | --- | --- | --- |
| actions/checkout | v7.0.1 | `3d3c42e5aac5ba805825da76410c181273ba90b1` | 2026-07-20 |
| actions/upload-artifact | v7.0.2 | `cf430e030ddbb5b0abf93d22962f4752f3646cd9` | 2026-10-07 |
| actions/download-artifact | v8.0.2 | `9000827ccba6bdab643e8b6fd33ac0654aef8333` | 2026-10-07 |
| actions/attest-build-provenance | v4.2.2 | `4d101475d8b20a2381f78447822ac1eab6504dd8` | 2026-08-06 |
| actions/attest (used by the above, pinned there) | v4.2.1 | `508db95dd578ae2727ebd6217d5ba78e4fbda05d` | 2026-07-29 |
| cosign (linux-amd64) | v3.1.6 | SHA-256 `318a99ad...` (equals GitHub's asset digest) | 2026-11-25 |
| actionlint (linux arm64, amd64) | v1.7.12 | SHA-256 `325e971b...`, `8aca8db9...` | 2026-03-30 |
| cargo-auditable (linux musl) | v0.7.8 | SHA-256 `3a84e924...`, `6de0005f...` | 2026-11-25 |

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Workflows pin every action by commit | `scripts/dev ./check`: actionlint, test workflows_pin_every_action_and_grant_only_job_permissions | actionlint found 0 errors in release.yml and verify.yml; the test read exactly release.yml and verify.yml and found no violation: 11 `uses` lines, each a 40-digit SHA with a version comment, `permissions: {}` at the top, every job with its own
- PASS | An action pinned by tag fails the check | unit an_action_pinned_by_tag_fails, an_action_without_a_version_comment_fails; verify.yml's first checkout changed to `actions/checkout@v7` (not committed) | the workflow test failed with `verify.yml: job check uses actions/checkout@v7, not pinned by commit SHA` and the missing version comment; `@main`, an uppercase or 39-digit SHA, `./local-action`, `docker://alpine:3` and a name without owner are refused
- PASS | A job without its own permissions fails the check | unit a_job_without_its_own_permissions_fails; verify.yml with `permissions: contents: read` at the top and none on job kind (not committed) | the workflow test failed with `verify.yml: top-level permissions must be {}` and `verify.yml: job kind has no permissions of its own`; `write-all` at the top is refused too
- PASS | The kind test refuses the local host outside CI | `PLEXUS_KIND_HOST=local` on the Mac with and without `CI=true`, in the dev container (Linux) without `CI` and with `CI=false`, and `PLEXUS_KIND_HOST=vm` | each exited 1 with `PLEXUS_KIND_HOST=local runs only on a Linux CI runner (CI=true)` (or `Unknown PLEXUS_KIND_HOST vm`), before `.artifacts/kind` was created, an image built or a VM touched
- PASS | The kind test still runs in a Lima VM | `test/kind/run.sh` | images.tar `eba87f54...`, Lima VM without mounts, passed=34 failed=0, VM deleted (`limactl list`: no instance)
- PASS | A release tag that matches the version passes | `scripts/release version v0.1.0` | printed `0.1.0`, exit 0
- PASS | A release tag that does not match is refused | `scripts/release version` with v0.1.1, 0.1.0, v0.1, v0.1.0-rc.1, v00.1.0 | exit 1 each: does not match the workspace version in Cargo.toml (0.1.0), does not start with v, is not vX.Y.Z (three)
- PASS | A version without a changelog section is refused | CHANGELOG.md heading changed to `## [0.0.9]`, `## [0.1.0x]`, `### [0.1.0]` (not committed) | exit 1 each with `CHANGELOG.md has no section ## [0.1.0]`; restored, `0.1.0`
- PASS | Release images pass the image gate | `scripts/release images 0.1.0 .artifacts/release-test` | proxy, control and echo each passed `./check image` (0 vulnerabilities, 0 secrets, 0 misconfigurations); CycloneDX 1.7 SBOMs with 158 components (126 crates, 30 Alpine packages), 187 (186 crates) and 100 (99 crates); archives removed
- PASS | Publishing signs and attests every image | `RELEASE_DRY_RUN=1 scripts/release publish 0.1.0` with stand-in digests for amd64 and arm64 and the real SBOMs, `GITHUB_OUTPUT` set; then `github` | one dry-run `docker login`, 6 `cosign attest --type cyclonedx` on the per-architecture digests, 3 `imagetools create` with `0.1.0`, `0.1` and `latest` from both digests, 3 `cosign sign` on the index digests, `cosign sign-blob` for SHA256SUMS; GITHUB_OUTPUT got `registry` and the three index digests; `sha256sum -c SHA256SUMS` passed over 11 files; `gh release create v0.1.0 --verify-tag` with the 5 manifests, 6 SBOMs and SHA256SUMS; nothing was run against a registry
- PASS | An incomplete build is refused before publishing | publish with `arm64/plexus-control.cdx.json` removed, `amd64/plexus-echo.digest` removed, then holding `sha256:abc` (not a dry run) | exit 1 each with `missing .../arm64/plexus-control.cdx.json`, `missing .../amd64/plexus-echo.digest`, `... holds no sha256 digest`; no login line and DIST not created
- PASS | Release manifests pin the images by digest | `scripts/release manifests 0.1.0` with two digests; plus an extra `image: busybox:1.37` in plexus-node.yaml and `value: other-proxy:1` in plexus-control.yaml (not committed) | plexus-control.yaml runs `ghcr.io/andreibadescu/plexus-control:0.1.0@sha256:...07` and sets PLEXUS_PROXY_IMAGE to `...plexus-proxy:0.1.0@sha256:...08`, plexus-node.yaml runs that proxy, the gateways keep `auto`, crds.yaml is byte-identical, 0 `:dev`; the two altered manifests failed naming the line, with nothing written
- PASS | A malformed digest is refused | `scripts/release manifests` with uppercase hex, 65 digits, `sha512:`, no prefix, empty; version `0.1` | exit 1 each (`... is not sha256:<64 hex digits>`, `version 0.1 is not X.Y.Z`); DIST not created
