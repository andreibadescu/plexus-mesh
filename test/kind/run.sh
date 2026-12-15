#!/bin/sh
# Kubernetes end-to-end test. Builds the images with Docker (the plexus-mesh
# Colima profile by default), then runs kind in a disposable Lima VM that has
# no host mounts. Only the image archive and test files are copied in. The VM
# and the archive are deleted afterwards, whatever the result.
set -eu
root=$(cd -P "$(dirname "$0")/../.." && pwd -P)
vm=${PLEXUS_KIND_VM:-plexus-mesh-kind}
context=${DOCKER_CONTEXT:-colima-plexus-mesh}
out=${root}/.artifacts/kind
mkdir -p "${out}"

cleanup() {
    limactl delete --force "${vm}" >/dev/null 2>&1 || true
    rm -f "${out}/images.tar"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

for target in proxy control echo; do
    docker --context "${context}" build -q -f "${root}/deploy/Dockerfile" \
        --target "${target}" -t "plexus-${target}:dev" "${root}" >/dev/null
done
docker --context "${context}" save -o "${out}/images.tar" plexus-proxy:dev plexus-control:dev plexus-echo:dev
shasum -a 256 "${out}/images.tar"
docker --context "${context}" image ls --format '{{.Repository}}:{{.Tag}} {{.ID}}' | grep '^plexus-.*:dev '

limactl create --tty=false --name "${vm}" --mount-none --cpus 4 --memory 6 --disk 30 template:docker-rootful
limactl start --tty=false "${vm}"
mounts=$(limactl list "${vm}" --format '{{len .Config.Mounts}}')
[ "${mounts}" = 0 ] || { echo "VM ${vm} has host mounts" >&2; exit 1; }

limactl shell --workdir / "${vm}" mkdir -p /tmp/plexus
limactl copy "${out}/images.tar" "${root}/deploy/crds.yaml" "${root}/deploy/plexus-control.yaml" \
    "${root}/deploy/plexus-ingress.yaml" "${root}/deploy/plexus-egress.yaml" "${root}/test/kind/demo.yaml" \
    "${root}/test/kind/in-vm.sh" \
    "${vm}:/tmp/plexus/"
limactl shell --workdir / "${vm}" sudo sh /tmp/plexus/in-vm.sh
