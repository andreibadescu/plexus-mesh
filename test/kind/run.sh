#!/bin/sh
# Kubernetes end-to-end test. Builds the images with Docker (the plexus-mesh
# Colima profile by default), then runs kind in a disposable Lima VM that has
# no host mounts. Only the image archive and test files are copied in. The VM
# and the archive are deleted afterwards, whatever the result.
#
# The cluster's CNI is plexus, built from a pinned commit of its repository
# (PLEXUS_CNI_REPO, default ../plexus next to this checkout), which is only
# read with `git archive`.
#
# On a CI runner, which is itself a disposable VM, PLEXUS_KIND_HOST=local builds the
# images with the runner's Docker and runs the same in-VM script there with sudo.
set -eu
root=$(cd -P "$(dirname "$0")/../.." && pwd -P)
vm=${PLEXUS_KIND_VM:-plexus-mesh-kind}
host=${PLEXUS_KIND_HOST:-lima}
os=$(uname -s)
case "${host}" in
    lima) context=${DOCKER_CONTEXT:-colima-plexus-mesh} ;;
    local)
        # kind then runs as root on this machine: only on a disposable CI runner.
        if [ "${os}" != Linux ] || [ "${CI:-}" != true ]; then
            echo 'PLEXUS_KIND_HOST=local runs only on a Linux CI runner (CI=true)' >&2
            exit 1
        fi
        context=${DOCKER_CONTEXT:-default} ;;
    *) echo "Unknown PLEXUS_KIND_HOST ${host}: use lima or local" >&2; exit 1 ;;
esac
cni_repo=${PLEXUS_CNI_REPO:-${root}/../plexus}
cni_rev=c2ad7e2d305074e587faddd4a3ebec467e051e6c
out=${root}/.artifacts/kind
mkdir -p "${out}"

dir=
cleanup() {
    if [ "${host}" = lima ]; then
        limactl delete --force "${vm}" >/dev/null 2>&1 || true
    elif [ -n "${dir}" ]; then
        sudo "${dir}/kind" delete cluster --name plexus >/dev/null 2>&1 || true
        sudo rm -rf "${dir}"
    fi
    rm -f "${out}/images.tar" "${out}/plexus.yaml"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

git -C "${cni_repo}" cat-file -e "${cni_rev}^{commit}"
cni_image=plexus-cni:$(printf '%.12s' "${cni_rev}")
git -C "${cni_repo}" archive --format=tar --add-file="${root}/test/kind/plexus.Dockerfile" "${cni_rev}" |
    docker --context "${context}" build -q -f plexus.Dockerfile -t "${cni_image}" - >/dev/null
docker --context "${context}" tag "${cni_image}" plexus-cni:dev
git -C "${cni_repo}" show "${cni_rev}:deploy/kubernetes/plexus.yaml" > "${out}/plexus.yaml"

for target in proxy control echo; do
    docker --context "${context}" build -q -f "${root}/deploy/Dockerfile" \
        --target "${target}" -t "plexus-${target}:dev" "${root}" >/dev/null
done
docker --context "${context}" save -o "${out}/images.tar" \
    plexus-proxy:dev plexus-control:dev plexus-echo:dev plexus-cni:dev
shasum -a 256 "${out}/images.tar"
docker --context "${context}" image ls --format '{{.Repository}}:{{.Tag}} {{.ID}}' | grep '^plexus-.*:dev '
echo "plexus CNI ${cni_rev} as ${cni_image}"

set -- "${out}/images.tar" "${out}/plexus.yaml" "${root}/deploy/crds.yaml" \
    "${root}/deploy/plexus-control.yaml" "${root}/deploy/plexus-node.yaml" \
    "${root}/deploy/plexus-ingress.yaml" "${root}/deploy/plexus-egress.yaml" "${root}/test/kind/demo.yaml" \
    "${root}/test/kind/ambient.yaml" "${root}/test/kind/cluster.yaml" "${root}/test/kind/in-vm.sh"

if [ "${host}" = local ]; then
    dir=$(mktemp -d)
    cp "$@" "${dir}/"
    sudo sh "${dir}/in-vm.sh"
    exit 0
fi

limactl create --tty=false --name "${vm}" --mount-none --cpus 4 --memory 6 --disk 30 template:docker-rootful
limactl start --tty=false "${vm}"
mounts=$(limactl list "${vm}" --format '{{len .Config.Mounts}}')
[ "${mounts}" = 0 ] || { echo "VM ${vm} has host mounts" >&2; exit 1; }

limactl shell --workdir / "${vm}" mkdir -p /tmp/plexus
limactl copy "$@" "${vm}:/tmp/plexus/"
limactl shell --workdir / "${vm}" sudo sh /tmp/plexus/in-vm.sh
