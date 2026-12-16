<!-- markdownlint-disable-file MD041 -- GitHub shows the release title above these notes. -->
<!-- Template for scripts/release github: the @NAMES@ are replaced and the
     per-architecture digests appended. The CHANGELOG.md section comes first. -->
### Install

Kubernetes 1.29 or later (1.32 for ambient mode), on amd64 or arm64 nodes:

```sh
base=https://github.com/@REPOSITORY@/releases/download/v@VERSION@
kubectl apply -f "$base/crds.yaml"
kubectl apply -f "$base/plexus-control.yaml"
kubectl apply -f "$base/plexus-node.yaml"      # ambient mode, on plexus CNI nodes
kubectl apply -f "$base/plexus-ingress.yaml"   # an ingress gateway
kubectl apply -f "$base/plexus-egress.yaml"    # an egress gateway
```

The manifests pin each image by digest:

| Image | Index digest |
| --- | --- |
| `@REGISTRY@/plexus-proxy:@VERSION@` | `@PROXY@` |
| `@REGISTRY@/plexus-control:@VERSION@` | `@CONTROL@` |
| `@REGISTRY@/plexus-echo:@VERSION@` (test server) | `@ECHO@` |

### Verify

Every index is signed by this repository's release workflow for this tag,
and has a build provenance attestation:

```sh
id=https://github.com/@REPOSITORY@/.github/workflows/release.yml@refs/tags/v@VERSION@
issuer=https://token.actions.githubusercontent.com
cosign verify --certificate-identity "$id" --certificate-oidc-issuer "$issuer" \
  @REGISTRY@/plexus-proxy@@PROXY@
gh attestation verify oci://@REGISTRY@/plexus-proxy@@PROXY@ --repo @REPOSITORY@
```

Each architecture's image carries its CycloneDX SBOM as a signed
attestation (the same SBOMs are attached below):

```sh
cosign verify-attestation --type cyclonedx \
  --certificate-identity "$id" --certificate-oidc-issuer "$issuer" \
  @REGISTRY@/plexus-proxy@ARCH_DIGEST   # a digest from the list below
```

`SHA256SUMS` covers the release files and has a cosign bundle; each file
also has a build provenance attestation:

```sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json \
  --certificate-identity "$id" --certificate-oidc-issuer "$issuer" SHA256SUMS
sha256sum -c SHA256SUMS
gh attestation verify plexus-control.yaml --repo @REPOSITORY@
```

### Per-architecture images
