#!/bin/sh
# Local demo: control plane, three proxies and two echo apps on 127.0.0.1.
# Run inside the dev container: scripts/dev examples/local/demo.sh
set -eu
here=$(cd -P "$(dirname "$0")" && pwd -P)
cargo build --locked --quiet -p plexus-control -p plexus-proxy -p plexus-echo
bin=${CARGO_TARGET_DIR:-${here}/../../target}/debug
work=$(mktemp -d)
cleanup() {
    for pid in $(jobs -p); do kill "${pid}" 2>/dev/null || true; done
    rm -rf "${work}"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
RUST_LOG=${RUST_LOG:-warn}
export RUST_LOG

"${bin}/plexus-echo" serve --addr 127.0.0.1:19081 --name v1 &
"${bin}/plexus-echo" serve --addr 127.0.0.1:19082 --name v2 &
"${bin}/plexus-control" local --mesh-file "${here}/mesh.yaml" --tokens-file "${here}/tokens.yaml" \
    --ca-dir "${work}/ca" --grpc-addr 127.0.0.1:15010 --debug-addr 127.0.0.1:15014 --admin-addr 127.0.0.1:15015 &
i=0
until [ -s "${work}/ca/root.pem" ]; do
    i=$((i + 1)); [ "${i}" -lt 100 ] || { echo 'control plane did not start' >&2; exit 1; }
    sleep 0.1
done

proxy() {
    "${bin}/plexus-proxy" run --control-plane https://127.0.0.1:15010 --control-plane-name localhost \
        --ca-root-file "${work}/ca/root.pem" --token "$2" --namespace demo --node-id "$1" \
        --admin-addr "127.0.0.1:$3" --health-addr "127.0.0.1:$4" --drain 0 &
}
proxy client demo-client 15000 15021
proxy echo-v1 demo-echo 15300 15321
proxy echo-v2 demo-echo 15400 15421
for health in 15021 15321 15421; do
    i=0
    until "${bin}/plexus-echo" get "http://127.0.0.1:${health}/healthz/ready" 2>/dev/null | grep -q '^200'; do
        i=$((i + 1)); [ "${i}" -lt 100 ] || { echo "proxy on ${health} not ready" >&2; exit 1; }
        sleep 0.1
    done
done

echo '== 100 requests to echo.demo:8080 through the client proxy (80/20 split, mTLS)'
"${bin}/plexus-echo" tally http://echo.demo:8080/ --connect 127.0.0.1:15101 --count 100
echo '== Plaintext straight to a server proxy is refused in STRICT mode'
"${bin}/plexus-echo" tally http://echo.demo:8080/ --connect 127.0.0.1:15201 --count 1
echo '== Client proxy metrics'
"${bin}/plexus-echo" get http://127.0.0.1:15000/stats/prometheus | grep '^plexus_requests_total'
echo '== Peer identities seen by the v1 server proxy'
"${bin}/plexus-echo" get http://127.0.0.1:15300/stats/prometheus | grep '^plexus_tcp_connections_total'
echo '== Connected proxies (control plane)'
"${bin}/plexus-echo" get http://127.0.0.1:15015/debug/proxies
echo
