#!/bin/sh
# Runs inside the disposable VM: kind cluster, plexus-mesh, demo workloads, checks.
# Expects images.tar, plexus.yaml (the plexus CNI), cluster.yaml, crds.yaml,
# plexus-control.yaml, plexus-node.yaml, plexus-ingress.yaml,
# plexus-egress.yaml, demo.yaml and ambient.yaml next to it.
set -eu
cd "$(dirname "$0")"

case $(dpkg --print-architecture) in
    arm64)
        kind_sum=20022bee6cfcd5086cb7234d218e3454e6090022f2a8f55d1fa7fcf42c3867a2
        kubectl_sum=0ecf44450ee6063bf19dd166a103ee6df4a9034455c2abce626e6eea657d73fb
        arch=arm64 ;;
    amd64)
        kind_sum=aee6151561422756b764a4ae28e7f44cda5af5a9eead3cc9985112b1de8d8e0d
        kubectl_sum=8b8f088da2dab964f853b38464033b1be15ede2839eca751482357c45abdd05a
        arch=amd64 ;;
    *) echo 'Unsupported architecture' >&2; exit 1 ;;
esac
node_image=kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed

curl -fsSL --proto '=https' -o kind "https://github.com/kubernetes-sigs/kind/releases/download/v0.33.0/kind-linux-${arch}"
printf '%s  kind\n' "${kind_sum}" | sha256sum -c --quiet -
curl -fsSL --proto '=https' -o kubectl "https://dl.k8s.io/release/v1.36.4/bin/linux/${arch}/kubectl"
printf '%s  kubectl\n' "${kubectl_sum}" | sha256sum -c --quiet -
chmod +x kind kubectl
PATH=$PWD:$PATH
export PATH

# Capture setup must be repeatable: run init-iptables twice in a scratch netns.
docker load -q -i images.tar
docker rm -f plexus-netns >/dev/null 2>&1 || true
docker run -d --name plexus-netns --network none plexus-echo:dev serve >/dev/null
for _ in 1 2; do
    docker run --rm --network container:plexus-netns --cap-add NET_ADMIN --cap-add NET_RAW --user 0 \
        plexus-proxy:dev init-iptables --exclude-inbound-ports 8081
done
docker run --rm --network container:plexus-netns --cap-add NET_ADMIN --cap-add NET_RAW --user 0 \
    --entrypoint iptables-save plexus-proxy:dev -t nat > iptables-twice.txt
docker rm -f plexus-netns >/dev/null

# The ambient checks run plexus-echo from this VM inside a pod's network namespace.
docker rm -f plexus-echo-bin >/dev/null 2>&1 || true
docker create --name plexus-echo-bin plexus-echo:dev >/dev/null
docker cp plexus-echo-bin:/plexus-echo ./plexus-echo >/dev/null
docker rm plexus-echo-bin >/dev/null

# plexus is the CNI: the nodes become Ready once its agents run.
kind create cluster --name plexus --image "${node_image}" --config cluster.yaml
kind load image-archive images.tar --name plexus
sed -e 's#image: "ghcr.io/andreibadescu/plexus:[^"]*"#image: "plexus-cni:dev"#' \
    -e 's#imagePullPolicy: IfNotPresent#imagePullPolicy: Never#' plexus.yaml | kubectl apply -f -
kubectl -n kube-system rollout status ds/plexus-agent --timeout=300s
kubectl wait --for=condition=Ready node --all --timeout=300s

kubectl apply -f crds.yaml
kubectl wait --for condition=established --timeout=60s \
    crd/trafficroutes.mesh.plexus.dev crd/destinationpolicies.mesh.plexus.dev \
    crd/accesspolicies.mesh.plexus.dev crd/mtlspolicies.mesh.plexus.dev crd/jwtpolicies.mesh.plexus.dev \
    crd/gateways.mesh.plexus.dev crd/externalservices.mesh.plexus.dev crd/proxyscopes.mesh.plexus.dev
sed 's/value: permissive/value: strict/' plexus-control.yaml | kubectl apply -f -
kubectl -n plexus-system rollout status deploy/plexus-control --timeout=180s
i=0
while :; do
    bundle=$(kubectl get mutatingwebhookconfiguration plexus-sidecar-injector \
        -o jsonpath='{.webhooks[0].clientConfig.caBundle}')
    [ -z "${bundle}" ] || break
    i=$((i + 1)); [ "${i}" -lt 60 ] || { echo 'caBundle never set' >&2; exit 1; }
    sleep 1
done

# The webhook fails closed, so wait until its Service routes to a ready pod.
i=0
while :; do
    ready=$(kubectl -n plexus-system get endpointslices -l kubernetes.io/service-name=plexus-control \
        -o jsonpath='{.items[*].endpoints[?(@.conditions.ready==true)].addresses[0]}')
    [ -z "${ready}" ] || break
    i=$((i + 1)); [ "${i}" -lt 60 ] || { echo 'webhook endpoint never ready' >&2; exit 1; }
    sleep 1
done
i=0
until kubectl apply -f demo.yaml; do
    i=$((i + 1)); [ "${i}" -lt 10 ] || exit 1
    sleep 3
done
kubectl -n demo rollout status deploy/echo-v1 deploy/echo-v2 deploy/client deploy/intruder --timeout=240s
kubectl -n outside rollout status deploy/outsider --timeout=120s
kubectl -n demo wait --for=condition=Ready pod/optout --timeout=120s

# Ingress gateway, with a self-signed certificate for shop.example.com in its Secret.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
    -subj /CN=shop.example.com -addext subjectAltName=DNS:shop.example.com \
    -keyout ingress.key -out ingress.crt 2>/dev/null
kubectl create namespace plexus-ingress
kubectl label namespace plexus-ingress plexus-injection=enabled
kubectl -n plexus-ingress create secret tls ingress-cert --cert ingress.crt --key ingress.key
kubectl apply -f plexus-ingress.yaml
kubectl -n plexus-ingress rollout status deploy/plexus-ingress --timeout=180s
node_ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' plexus-control-plane)
http_port=$(kubectl -n plexus-ingress get svc plexus-ingress -o jsonpath='{.spec.ports[?(@.name=="http")].nodePort}')
https_port=$(kubectl -n plexus-ingress get svc plexus-ingress -o jsonpath='{.spec.ports[?(@.name=="https")].nodePort}')

# Egress gateway, and servers outside the cluster on the kind Docker network:
# HTTP on 8080 and, sharing the address, TLS on 8443 with a certificate for
# api.example.com from a test CA (rustls refuses a self-signed CA certificate
# as a server certificate).
kubectl apply -f plexus-egress.yaml
kubectl -n plexus-egress rollout status deploy/plexus-egress --timeout=180s
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
    -subj /CN=external-test-ca -keyout external-ca.key -out external-ca.crt 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
    -subj /CN=api.example.com -keyout external.key -out external.csr 2>/dev/null
printf '%s\n' subjectAltName=DNS:api.example.com basicConstraints=critical,CA:FALSE \
    extendedKeyUsage=serverAuth keyUsage=critical,digitalSignature > external.ext
openssl x509 -req -in external.csr -CA external-ca.crt -CAkey external-ca.key -CAcreateserial \
    -days 1 -extfile external.ext -out external.crt 2>/dev/null
# The server runs as an unprivileged user; this key exists only in the test VM.
chmod 0644 external.key external.crt
docker rm -f plexus-external plexus-external-tls >/dev/null 2>&1 || true
docker run -d --name plexus-external --network kind plexus-echo:dev \
    serve --addr 0.0.0.0:8080 --name external >/dev/null
docker run -d --name plexus-external-tls --network container:plexus-external \
    -v "${PWD}/external.crt:/certs/tls.crt:ro" -v "${PWD}/external.key:/certs/tls.key:ro" \
    plexus-echo:dev serve --addr 0.0.0.0:8443 --name external-tls \
    --tls-cert /certs/tls.crt --tls-key /certs/tls.key >/dev/null
external_ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' plexus-external)
kubectl get pods -A -o wide

passed=0
failed=0
check() {
    name=$1
    shift
    if "$@"; then
        echo "PASS | ${name}"
        passed=$((passed + 1))
    else
        echo "FAIL | ${name}"
        failed=$((failed + 1))
    fi
}

tally() {
    ns=$1
    deploy=$2
    shift 2
    kubectl -n "${ns}" exec "deploy/${deploy}" -c app -- /plexus-echo tally "$@"
}

injected() {
    names=$(kubectl -n demo get pod -l app=echo,version=v1 -o jsonpath='{.items[0].spec.initContainers[*].name}')
    echo "  init containers: ${names}"
    [ "${names}" = "plexus-init plexus-proxy" ]
}

opted_out() {
    names=$(kubectl -n demo get pod optout -o jsonpath='{.spec.initContainers[*].name}')
    [ -z "${names}" ]
}

probes_work() {
    port=$(kubectl -n demo get pod -l app=echo,version=v1 -o jsonpath='{.items[0].spec.containers[0].readinessProbe.httpGet.port}')
    echo "  rewritten readiness probe port: ${port}"
    [ "${port}" = 15021 ] &&
        kubectl -n demo wait --for=condition=Ready pod -l app=echo --timeout=30s >/dev/null &&
        kubectl -n demo wait --for=condition=Ready pod -l app=client --timeout=30s >/dev/null
}

split() {
    out=$(tally demo client http://echo.demo:8080/ --count 200)
    echo "${out}" | sed 's/^/  /'
    v1=$(echo "${out}" | awk '$2 == 200 && $3 == "v1" { print $1 }')
    v2=$(echo "${out}" | awk '$2 == 200 && $3 == "v2" { print $1 }')
    [ "$((${v1:-0} + ${v2:-0}))" -eq 200 ] && [ "${v1:-0}" -ge 130 ] && [ "${v1:-0}" -le 190 ]
}

mesh_mtls() {
    out=$(tally demo client http://echo.demo:8080/ --count 20)
    ok=$(echo "${out}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    [ "${ok}" -eq 20 ] || return 1
    pod=$(kubectl -n demo get pod -l app=echo,version=v1 -o jsonpath='{.items[0].metadata.name}')
    metrics=$(stats "${pod}")
    line=$(echo "${metrics}" | grep 'plexus_tcp_connections_total' | grep 'mtls="true"' |
        grep 'peer_identity="spiffe://cluster.local/ns/demo/sa/client"' || true)
    echo "  ${line}"
    [ -n "${line}" ]
}

post_quantum() {
    pods=$(kubectl -n demo get pod -l app=echo -o jsonpath='{.items[*].metadata.name}')
    [ -n "${pods}" ] || return 1
    for pod in ${pods}; do
        metrics=$(stats "${pod}")
        lines=$(echo "${metrics}" | grep '^plexus_tls_handshakes_total{listener="inbound",' || true)
        echo "${lines}" | sed "s/^/  ${pod}: /"
        hybrid=$(echo "${lines}" | awk '/group="X25519MLKEM768"/ { n += $2 } END { print n + 0 }')
        other=$(echo "${lines}" | awk '/^plexus/ && !/group="X25519MLKEM768"/ { n += $2 } END { print n + 0 }')
        [ "${hybrid}" -gt 0 ] && [ "${other}" -eq 0 ] || return 1
    done
}

outsider_rejected() {
    out=$(tally outside outsider http://echo.demo:8080/ --count 5)
    echo "${out}" | sed 's/^/  /'
    [ "${out}" = "5 error" ]
}

stats() {
    ns_stats demo "$1"
}

ns_stats() {
    ns=$1
    pod=$2
    kubectl -n "${ns}" port-forward "pod/${pod}" 25000:15000 >/dev/null 2>&1 &
    pf=$!
    sleep 2
    curl -fsS http://127.0.0.1:25000/stats/prometheus || true
    kill "${pf}" 2>/dev/null || true
    wait "${pf}" 2>/dev/null || true
}

client_peer_count() {
    stats "$1" | grep 'plexus_tcp_connections_total' | grep 'mtls="true"' |
        grep 'peer_identity="spiffe://cluster.local/ns/demo/sa/client"' | awk '{ n += $2 } END { print n + 0 }'
}

# Runs before pod_ip_mtls, whose connections to pod addresses are L4.
http2_between_proxies() {
    pods=$(kubectl -n demo get pod -l app=echo -o jsonpath='{.items[*].metadata.name}')
    client=$(kubectl -n demo get pod -l app=client -o jsonpath='{.items[0].metadata.name}')
    [ -n "${pods}" ] && [ -n "${client}" ] || return 1
    before=$(for pod in ${pods}; do client_peer_count "${pod}"; done)
    out=$(tally demo client http://echo.demo:8080/ --count 40 --concurrency 20 --header x-echo-delay-ms=200)
    echo "${out}" | sed 's/^/  /'
    ok=$(echo "${out}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    bad=0
    i=0
    for pod in ${pods}; do
        i=$((i + 1))
        was=$(echo "${before}" | sed -n "${i}p")
        after=$(client_peer_count "${pod}")
        echo "  mTLS connections from sa/client on ${pod}: ${was} -> ${after}"
        [ "${after}" -le "$((was + 1))" ] || bad=1
    done
    metrics=$(stats "${client}")
    lines=$(echo "${metrics}" | grep '^plexus_upstream_connections_total' | grep 'echo.demo' || true)
    echo "${lines}" | sed 's/^/  client: /'
    h2=$(echo "${lines}" | awk '/protocol="http2"/ { n += $2 } END { print n + 0 }')
    h1=$(echo "${lines}" | awk '/protocol="http1"/ { n += $2 } END { print n + 0 }')
    [ "${ok}" -eq 40 ] && [ "${bad}" -eq 0 ] && [ "${h2}" -gt 0 ] && [ "${h1}" -eq 0 ]
}

pod_ip_mtls() {
    pod=$(kubectl -n demo get pod -l app=echo,version=v1 -o jsonpath='{.items[0].metadata.name}')
    before=$(client_peer_count "${pod}")
    out=$(tally demo client http://echo-headless.demo:8080/ --count 3)
    echo "${out}" | sed 's/^/  /'
    after=$(client_peer_count "${pod}")
    echo "  mTLS connections from sa/client on ${pod}: ${before} -> ${after}"
    [ "${out}" = "3 200 v1" ] && [ "${after}" -ge "$((before + 3))" ]
}

iptables_twice() {
    bad=0
    for rule in '-A PREROUTING -p tcp -j PLEXUS_INBOUND' '-A OUTPUT -p tcp -j PLEXUS_OUTPUT' \
        '-A PLEXUS_INBOUND -p tcp.* --dport 8081 -j RETURN' '-A PLEXUS_OUTPUT -j PLEXUS_REDIRECT'; do
        n=$(grep -c -- "${rule}" iptables-twice.txt || true)
        echo "  ${n}x ${rule}"
        [ "${n}" -eq 1 ] || bad=1
    done
    [ "${bad}" -eq 0 ] || sed 's/^/    /' iptables-twice.txt
    [ "${bad}" -eq 0 ]
}

intruder_refused() {
    refused=$(tally demo intruder http://echo.demo:8080/ --count 5)
    echo "${refused}" | sed 's/^/  intruder: /'
    allowed=$(tally demo client http://echo.demo:8080/ --count 5)
    echo "${allowed}" | sed 's/^/  client: /'
    ok_intruder=$(echo "${refused}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    ok_client=$(echo "${allowed}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    [ "${ok_intruder}" -eq 0 ] && [ "${ok_client}" -eq 5 ]
}

passthrough() {
    ip=$(kubectl -n outside get pod -l app=outsider -o jsonpath='{.items[0].status.podIP}')
    out=$(tally demo client "http://${ip}:8080/" --count 3)
    echo "${out}" | sed 's/^/  /'
    [ "${out}" = "3 200 outside" ]
}

# From the VM, outside the cluster, through the gateway's node ports: prints the
# status code and the start of the body. Extra arguments go to curl.
edge() {
    url=$1
    shift
    rm -f edge-body.txt
    code=$(curl -sS --max-time 5 -o edge-body.txt -w '%{http_code}' --cacert ingress.crt \
        --resolve "shop.example.com:${https_port}:${node_ip}" "$@" "${url}" 2>/dev/null) || code=000
    body=$(head -c 40 edge-body.txt 2>/dev/null | tr -d '\n')
    printf '%s %s\n' "${code}" "${body}"
}

edge_http() {
    path=$1
    shift
    edge "http://${node_ip}:${http_port}${path}" -H 'Host: shop.example.com' "$@"
}

edge_https() {
    path=$1
    shift
    edge "https://shop.example.com:${https_port}${path}" "$@"
}

# Run a command N times and count its distinct outputs: "<count> <output>".
repeat() {
    n=$1
    shift
    i=0
    while [ "${i}" -lt "${n}" ]; do
        "$@"
        i=$((i + 1))
    done | sort | uniq -c | awk '{ $1 = $1; print }'
}

gateway_peer_count() {
    stats "$1" | grep 'plexus_tcp_connections_total' | grep 'mtls="true"' |
        grep 'peer_identity="spiffe://cluster.local/ns/plexus-ingress/sa/plexus-ingress"' |
        awk '{ n += $2 } END { print n + 0 }'
}

ingress_gateway() {
    kubectl apply -f - <<EOF || return 1
apiVersion: mesh.plexus.dev/v1alpha1
kind: Gateway
metadata: { name: ingress, namespace: plexus-ingress }
spec:
  selector: { matchLabels: { app: plexus-ingress } }
  routeNamespaces: [demo]
  listeners:
    - { name: http, port: 8080, protocol: HTTP, hosts: [shop.example.com] }
    - { name: https, port: 8443, protocol: HTTPS, hosts: [shop.example.com], tls: { credentialName: ingress-cert } }
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: TrafficRoute
metadata: { name: shop, namespace: demo }
spec:
  hosts: [shop.example.com]
  gateways: [plexus-ingress/ingress]
  http: [{ route: [{ host: echo, subset: v1 }] }]
EOF
    i=0
    while :; do
        got=$(edge_http /)
        [ "${got}" != '200 v1' ] || break
        i=$((i + 1)); [ "${i}" -lt 30 ] || return 1
        sleep 2
    done
    http=$(repeat 5 edge_http /)
    https=$(repeat 5 edge_https /)
    other=$(edge "http://${node_ip}:${http_port}/" -H 'Host: other.example.com')
    # The gateway keeps its upstream connections open, so one is enough.
    pod=$(kubectl -n demo get pod -l app=echo,version=v1 -o jsonpath='{.items[0].metadata.name}')
    seen=$(gateway_peer_count "${pod}")
    echo "  HTTP: ${http}"
    echo "  HTTPS: ${https}"
    echo "  other host: ${other}"
    echo "  mTLS connections from the gateway on ${pod}: ${seen}"
    [ "${http}" = '5 200 v1' ] && [ "${https}" = '5 200 v1' ] &&
        [ "${other%% *}" = 404 ] && [ "${seen}" -ge 1 ]
}

gateway_tokens() {
    issuer=https://issuer.example.com
    minted=$(docker run --rm plexus-echo:dev mint-jwt --issuer "${issuer}" --subject admin --audience shop)
    jwks=$(echo "${minted}" | sed -n 1p)
    admin=$(echo "${minted}" | sed -n 2p)
    forged=$(docker run --rm plexus-echo:dev mint-jwt --issuer "${issuer}" --subject admin --audience shop | sed -n 2p)
    kubectl apply -f - <<EOF || return 1
apiVersion: mesh.plexus.dev/v1alpha1
kind: JwtPolicy
metadata: { name: shop-users, namespace: plexus-ingress }
spec:
  selector: { matchLabels: { app: plexus-ingress } }
  issuers: [{ issuer: "${issuer}", audiences: [shop], jwks: '${jwks}' }]
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: shop-requests, namespace: plexus-ingress }
spec:
  selector: { matchLabels: { app: plexus-ingress } }
  rules:
    - paths: ["/public/*"]
    - from: [{ requestPrincipals: ["${issuer}/admin"] }]
EOF
    i=0
    while :; do
        got=$(edge_https /private)
        [ "${got}" != '403 access denied' ] || break
        i=$((i + 1)); [ "${i}" -lt 30 ] || return 1
        sleep 2
    done
    public=$(repeat 3 edge_https /public/a)
    private=$(repeat 3 edge_https /private)
    with_admin=$(repeat 3 edge_https /private -H "authorization: Bearer ${admin}")
    with_forged=$(repeat 3 edge_https /private -H "authorization: Bearer ${forged}")
    echo "  GET /public/a: ${public}"
    echo "  GET /private: ${private}"
    echo "  GET /private with the admin token: ${with_admin}"
    echo "  GET /private with a forged token: ${with_forged}"
    [ "${public}" = '3 200 v1' ] && [ "${private}" = '3 403 access denied' ] &&
        [ "${with_admin}" = '3 200 v1' ] && [ "${with_forged}" = '3 401 invalid token' ]
}

# Ambiguous targets get 400, and with the default 30-second idle timeout a
# connection that stops in the middle of its request headers is closed.
gateway_limits() {
    star=$(edge "http://${node_ip}:${http_port}/" -H 'Host: shop.example.com' \
        -X OPTIONS --request-target '*')
    semicolon=$(edge_http '/public;x')
    closed=$(python3 - "${node_ip}" "${http_port}" <<'EOF'
import socket, sys, time
s = socket.create_connection((sys.argv[1], int(sys.argv[2])), timeout=60)
s.sendall(b"GET / HTTP/1.1\r\nHost: shop.example.com\r\nx-slow: ")
start = time.monotonic()
try:
    data = s.recv(4096)
except OSError:
    data = b""
print(round(time.monotonic() - start), len(data))
EOF
    ) || return 1
    echo "  OPTIONS *: ${star}"
    echo "  GET /public;x: ${semicolon}"
    echo "  partial request headers: closed after ${closed% *} s with ${closed#* } bytes"
    [ "${star%% *}" = 400 ] && [ "${semicolon%% *}" = 400 ] &&
        [ "${closed% *}" -ge 25 ] && [ "${closed% *}" -le 40 ] && [ "${closed#* }" = 0 ]
}

# Sum of the egress gateway's plexus_external_connections_total lines that
# contain every argument.
egress_count() {
    pod=$(kubectl -n plexus-egress get pod -l app=plexus-egress -o jsonpath='{.items[0].metadata.name}')
    metrics=$(ns_stats plexus-egress "${pod}")
    lines=$(echo "${metrics}" | grep '^plexus_external_connections_total' || true)
    for fragment do
        lines=$(echo "${lines}" | grep -F -- "${fragment}" || true)
    done
    echo "${lines}" | awk 'NF { n += $2 } END { print n + 0 }'
}

# HTTP and TLS to api.example.com through the egress gateway, which admits
# only sa/client.
egress_gateway() {
    kubectl apply -f - <<EOF || return 1
apiVersion: mesh.plexus.dev/v1alpha1
kind: Gateway
metadata: { name: egress, namespace: plexus-egress }
spec:
  selector: { matchLabels: { app: plexus-egress } }
  routeNamespaces: [demo]
  listeners: [{ name: tunnels, port: 15443, protocol: EGRESS }]
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: ExternalService
metadata: { name: api, namespace: demo }
spec:
  hosts: [api.example.com]
  addresses: ["${external_ip}"]
  ports:
    - { name: http, port: 8080, protocol: HTTP }
    - { name: https, port: 8443, protocol: TLS }
  egressGateway: plexus-egress/egress
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: egress-callers, namespace: plexus-egress }
spec:
  selector: { matchLabels: { app: plexus-egress } }
  rules:
    - from: [{ principals: ["spiffe://cluster.local/ns/demo/sa/client"] }]
      hosts: [api.example.com]
EOF
    client='peer_identity="spiffe://cluster.local/ns/demo/sa/client"'
    intruder='peer_identity="spiffe://cluster.local/ns/demo/sa/intruder"'
    # Until the sidecars have the ExternalService, requests pass through.
    i=0
    while :; do
        tally demo client http://api.example.com:8080/ --connect "${external_ip}:8080" >/dev/null
        seen=$(egress_count "${client}" 'result="ok"')
        refused=$(tally demo intruder http://api.example.com:8080/ --connect "${external_ip}:8080")
        [ "${seen}" -lt 1 ] || [ "${refused}" != '1 error' ] || break
        i=$((i + 1)); [ "${i}" -lt 30 ] || return 1
        sleep 2
    done
    http_dest='destination="api.example.com:8080"'
    https_dest='destination="api.example.com:8443"'
    before_http=$(egress_count "${client}" "${http_dest}" 'result="ok"')
    before_https=$(egress_count "${client}" "${https_dest}" 'result="ok"')
    before_denied=$(egress_count "${intruder}" 'result="denied"')
    http=$(tally demo client http://api.example.com:8080/ --connect "${external_ip}:8080" --count 5)
    ca=$(cat external-ca.crt)
    https=$(tally demo client https://api.example.com:8443/ --connect "${external_ip}:8443" --count 5 \
        --ca-pem "${ca}")
    refused=$(tally demo intruder http://api.example.com:8080/ --connect "${external_ip}:8080" --count 5)
    tunnels_http=$(($(egress_count "${client}" "${http_dest}" 'result="ok"') - before_http))
    tunnels_https=$(($(egress_count "${client}" "${https_dest}" 'result="ok"') - before_https))
    denied=$(($(egress_count "${intruder}" 'result="denied"') - before_denied))
    echo "  client HTTP: ${http}"
    echo "  client TLS: ${https}"
    echo "  intruder HTTP: ${refused}"
    echo "  gateway tunnels from sa/client: ${tunnels_http} HTTP, ${tunnels_https} TLS; denied for sa/intruder: ${denied}"
    [ "${http}" = '5 200 external' ] && [ "${https}" = '5 200 external-tls' ] &&
        [ "${refused}" = '5 error' ] && [ "${tunnels_http}" -eq 5 ] &&
        [ "${tunnels_https}" -eq 5 ] && [ "${denied}" -eq 5 ]
}

unregistered() {
    tally demo client http://other.example.com:8080/ --connect "${external_ip}:8080" "$@"
}

# Restarts the control plane with the registry-only outbound policy.
registry_only() {
    before=$(unregistered --count 3)
    kubectl -n plexus-system set env deploy/plexus-control PLEXUS_OUTBOUND_POLICY=registry-only >/dev/null ||
        return 1
    kubectl -n plexus-system rollout status deploy/plexus-control --timeout=180s >/dev/null || return 1
    i=0
    while :; do
        got=$(unregistered)
        [ "${got}" != '1 error' ] || break
        i=$((i + 1)); [ "${i}" -lt 30 ] || return 1
        sleep 2
    done
    after=$(unregistered --count 3)
    api=$(tally demo client http://api.example.com:8080/ --connect "${external_ip}:8080" --count 3)
    mesh=$(tally demo client http://echo.demo:8080/ --count 3)
    ok_mesh=$(echo "${mesh}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    pod=$(kubectl -n demo get pod -l app=client -o jsonpath='{.items[0].metadata.name}')
    blocked=$(stats "${pod}" | grep '^plexus_outbound_blocked_total' | awk '{ n += $2 } END { print n + 0 }')
    echo "  unregistered host before: ${before}"
    echo "  unregistered host after: ${after}"
    echo "  api.example.com through the gateway: ${api}"
    echo "  mesh service: ${ok_mesh} of 3 got 200"
    echo "  plexus_outbound_blocked_total on ${pod}: ${blocked}"
    [ "${before}" = '3 200 external' ] && [ "${after}" = '3 error' ] &&
        [ "${api}" = '3 200 external' ] && [ "${ok_mesh}" -eq 3 ] && [ "${blocked}" -ge 4 ]
}

# Runs last: it replaces the echo-callers policy with request-level rules.
request_policy() {
    issuer=https://issuer.example.com
    minted=$(docker run --rm plexus-echo:dev mint-jwt --issuer "${issuer}" --subject admin --audience echo)
    jwks=$(echo "${minted}" | sed -n 1p)
    admin=$(echo "${minted}" | sed -n 2p)
    forged=$(docker run --rm plexus-echo:dev mint-jwt --issuer "${issuer}" --subject admin --audience echo | sed -n 2p)
    kubectl apply -f - <<EOF || return 1
apiVersion: mesh.plexus.dev/v1alpha1
kind: JwtPolicy
metadata: { name: echo-users, namespace: demo }
spec:
  selector: { matchLabels: { app: echo } }
  issuers: [{ issuer: "${issuer}", audiences: [echo], jwks: '${jwks}' }]
---
apiVersion: mesh.plexus.dev/v1alpha1
kind: AccessPolicy
metadata: { name: echo-callers, namespace: demo }
spec:
  selector: { matchLabels: { app: echo } }
  rules:
    - from: [{ principals: ["spiffe://cluster.local/ns/demo/sa/client"] }]
      methods: [GET]
      paths: ["/public/*"]
    - from: [{ requestPrincipals: ["${issuer}/admin"] }]
EOF
    i=0
    while :; do
        out=$(tally demo client http://echo.demo:8080/private --count 10)
        refused=$(echo "${out}" | awk '$2 == 403 { n += $1 } END { print n + 0 }')
        [ "${refused}" -ne 10 ] || break
        i=$((i + 1)); [ "${i}" -lt 30 ] || return 1
        sleep 2
    done
    public=$(tally demo client http://echo.demo:8080/public/a --count 5)
    private=$(tally demo client http://echo.demo:8080/private --count 5)
    with_admin=$(tally demo client http://echo.demo:8080/private --count 5 --header "authorization=Bearer ${admin}")
    with_forged=$(tally demo client http://echo.demo:8080/private --count 5 --header "authorization=Bearer ${forged}")
    intruder=$(tally demo intruder http://echo.demo:8080/public/a --count 5)
    echo "${public}" | sed 's/^/  client GET \/public\/a: /'
    echo "${private}" | sed 's/^/  client GET \/private: /'
    echo "${with_admin}" | sed 's/^/  client GET \/private with the admin token: /'
    echo "${with_forged}" | sed 's/^/  client GET \/private with a forged token: /'
    echo "${intruder}" | sed 's/^/  intruder GET \/public\/a: /'
    summary=$(printf '%s\n' "${public}" '--' "${private}" '--' "${with_admin}" '--' \
        "${with_forged}" '--' "${intruder}" |
        awk 'BEGIN { i = 0 } $1 == "--" { i++; next } { n[i "," $2] += $1 } END { print n["0,200"] + 0, n["1,403"] + 0, n["2,200"] + 0, n["3,401"] + 0, n["4,403"] + 0 }')
    echo "  expected answers: ${summary} (of 5 each)"
    [ "${summary}" = "5 5 5 5 5" ]
}

control_stats() {
    kubectl -n plexus-system port-forward deploy/plexus-control 25014:15014 >/dev/null 2>&1 &
    pf=$!
    sleep 2
    curl -fsS http://127.0.0.1:25014/metrics || true
    kill "${pf}" 2>/dev/null || true
    wait "${pf}" 2>/dev/null || true
}

control_counter() {
    echo "$1" | awk -v name="$2" '$1 == name { print $2 }'
}

deltas() {
    before=$(control_stats)
    kubectl -n demo scale deploy/echo-v2 --replicas=2 >/dev/null || return 1
    kubectl -n demo rollout status deploy/echo-v2 --timeout=120s >/dev/null || return 1
    # The new pod's endpoint reaches the control plane once the pod is ready.
    sleep 5
    after=$(control_stats)
    pushes=$(($(control_counter "${after}" plexus_control_pushes_total) - $(control_counter "${before}" plexus_control_pushes_total)))
    sent=$(($(control_counter "${after}" plexus_control_delta_pushes_total) - $(control_counter "${before}" plexus_control_delta_pushes_total)))
    bytes=$(($(control_counter "${after}" plexus_control_push_bytes_total) - $(control_counter "${before}" plexus_control_push_bytes_total)))
    joined=$(($(control_counter "${after}" plexus_control_connected_proxies) - $(control_counter "${before}" plexus_control_connected_proxies)))
    replicas=$(kubectl -n demo get pod -l app=echo,version=v2 -o name | wc -l)
    echo "  echo-v2 pods: ${replicas}; new proxies: ${joined}; pushes: ${pushes}, of them deltas: ${sent}, bytes: ${bytes}"
    out=$(tally demo client http://echo.demo:8080/public/a --count 20)
    echo "${out}" | sed 's/^/  /'
    ok=$(echo "${out}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    # Only the new pod's sidecar starts with a complete config.
    [ "${replicas}" -eq 2 ] && [ "${joined}" -eq 1 ] && [ "${sent}" -gt 0 ] &&
        [ "$((pushes - sent))" -eq "${joined}" ] && [ "${ok}" -eq 20 ]
}

client_clusters() {
    pod=$(kubectl -n demo get pod -l app=client -o jsonpath='{.items[0].metadata.name}')
    kubectl -n demo port-forward "pod/${pod}" 25000:15000 >/dev/null 2>&1 &
    pf=$!
    sleep 2
    curl -fsS http://127.0.0.1:25000/config_dump | grep -o '"lb":' | wc -l
    kill "${pf}" 2>/dev/null || true
    wait "${pf}" 2>/dev/null || true
}

control_proxies() {
    kubectl -n plexus-system port-forward deploy/plexus-control 25015:15015 >/dev/null 2>&1 &
    pf=$!
    sleep 2
    curl -fsS http://127.0.0.1:25015/debug/proxies || true
    kill "${pf}" 2>/dev/null || true
    wait "${pf}" 2>/dev/null || true
}

# Runs last: it scopes the client to the echo service.
scoping() {
    before=$(client_clusters)
    kubectl apply -f - <<EOF >/dev/null || return 1
apiVersion: mesh.plexus.dev/v1alpha1
kind: ProxyScope
metadata: { name: client, namespace: demo }
spec:
  selector: { matchLabels: { app: client } }
  hosts: ["./echo"]
EOF
    i=0
    while :; do
        after=$(client_clusters)
        [ "${after}" -ge "${before}" ] || break
        i=$((i + 1)); [ "${i}" -lt 30 ] || return 1
        sleep 2
    done
    scopes=$(control_proxies | grep -o '"scope":"demo/client"' | wc -l)
    # STRICT mode and the echo-callers policy admit only the client's mTLS identity.
    out=$(tally demo client http://echo.demo:8080/public/a --count 20)
    ok=$(echo "${out}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    echo "  client clusters before the scope: ${before}, after: ${after}"
    echo "  proxies with scope demo/client on /debug/proxies: ${scopes}"
    echo "${out}" | sed 's/^/  /'
    [ "${after}" -lt "${before}" ] && [ "${after}" -gt 0 ] && [ "${scopes}" -ge 1 ] && [ "${ok}" -eq 20 ]
}

# Ambient mode: node proxies on both nodes, ambient pods in namespace ambient.
cp_node=plexus-control-plane
worker_node=plexus-worker

amb() {
    pod=$1
    shift
    kubectl -n ambient exec "${pod}" -c app -- /plexus-echo "$@"
}

# amb_or_error POD ARGS...: like amb, but prints error when the command fails.
amb_or_error() {
    pod=$1
    shift
    kubectl -n ambient exec "${pod}" -c app -- /plexus-echo "$@" 2>/dev/null || echo error
}

pod_ip() {
    kubectl -n "$1" get pod "$2" -o jsonpath='{.status.podIP}'
}

node_pod() {
    kubectl -n plexus-system get pod -l app=plexus-node --field-selector "spec.nodeName=$1" \
        -o jsonpath='{.items[0].metadata.name}'
}

node_stats() {
    pod=$(node_pod "$1")
    ns_stats plexus-system "${pod}"
}

# node_count NODE PATTERN...: the sum of the node proxy's samples whose line
# contains every pattern.
node_count() {
    node=$1
    shift
    all=$(node_stats "${node}")
    lines=$(echo "${all}" | grep '^plexus_tcp_connections_total' || true)
    for p in "$@"; do
        lines=$(echo "${lines}" | grep -F -- "${p}" || true)
    done
    echo "${lines}" | awk '{ n += $2 } END { print n + 0 }'
}

nft_table() {
    pod=$(node_pod "$1")
    kubectl -n plexus-system exec "${pod}" -- nft list table ip plexus_mesh
}

ambient_setup() {
    kubectl apply -f plexus-node.yaml
    kubectl -n plexus-system rollout status ds/plexus-node --timeout=180s
    kubectl apply -f ambient.yaml
    kubectl -n ambient wait --for=condition=Ready pod --all --timeout=180s
    kubectl -n outside wait --for=condition=Ready pod/spoofer --timeout=120s
    kubectl get pods -n ambient -o wide
}

ambient_captured() {
    bad=0
    for pod in amb-client amb-local amb-remote; do
        label=$(kubectl -n ambient get pod "${pod}" -o jsonpath='{.metadata.labels.plexus\.dev/dataplane}')
        init=$(kubectl -n ambient get pod "${pod}" -o jsonpath='{.status.initContainerStatuses[0].name} {.status.initContainerStatuses[0].state.terminated.exitCode}')
        node=$(kubectl -n ambient get pod "${pod}" -o jsonpath='{.spec.nodeName}')
        ip=$(pod_ip ambient "${pod}")
        table=$(nft_table "${node}")
        captured=$(echo "${table}" | grep -c -w -F "${ip}" || true)
        echo "  ${pod} on ${node} (${ip}): label ${label}, init ${init}, in the capture set: ${captured}"
        [ "${label}" = ambient ] && [ "${init}" = "plexus-ambient-wait 0" ] && [ "${captured}" -ge 1 ] || bad=1
    done
    nft_table "${cp_node}" | sed 's/^/    /'
    [ "${bad}" -eq 0 ]
}

echo_peer_count() {
    total=0
    for pod in $(kubectl -n demo get pod -l app=echo -o jsonpath='{.items[*].metadata.name}'); do
        n=$(stats "${pod}" | grep 'plexus_tcp_connections_total' | grep 'mtls="true"' |
            grep 'peer_identity="spiffe://cluster.local/ns/ambient/sa/amb-client"' | awk '{ n += $2 } END { print n + 0 }')
        total=$((total + n))
    done
    echo "${total}"
}

ambient_to_sidecar() {
    before=$(echo_peer_count)
    out=$(amb amb-client tally http://echo.demo:8080/ --count 5)
    echo "${out}" | sed 's/^/  /'
    after=$(echo_peer_count)
    echo "  echo sidecars' mTLS connections from sa/amb-client: ${before} -> ${after}"
    ok=$(echo "${out}" | awk '$2 == 200 { n += $1 } END { print n + 0 }')
    [ "${ok}" -eq 5 ] && [ "${after}" -gt "${before}" ]
}

sidecar_to_ambient() {
    client_node=$(kubectl -n demo get pod -l app=client -o jsonpath='{.items[0].spec.nodeName}')
    if [ "${client_node}" = "${worker_node}" ]; then
        target=amb-client target_node=${cp_node}
    else
        target=amb-remote target_node=${worker_node}
    fi
    id='spiffe://cluster.local/ns/demo/sa/client'
    before=$(node_count "${target_node}" 'listener="inbound"' 'mtls="true"' "${id}")
    out=$(tally demo client "http://${target}.ambient:8080/" --count 5)
    echo "${out}" | sed 's/^/  /'
    after=$(node_count "${target_node}" 'listener="inbound"' 'mtls="true"' "${id}")
    echo "  client on ${client_node} -> ${target} on ${target_node}; mTLS from sa/client at that node proxy: ${before} -> ${after}"
    [ "${out}" = "5 200 ${target}" ] && [ "${after}" -gt "${before}" ]
}

ambient_two_nodes() {
    id='spiffe://cluster.local/ns/ambient/sa/amb-client'
    client_ip=$(pod_ip ambient amb-client)
    before=$(node_count "${worker_node}" 'listener="inbound"' 'mtls="true"' "${id}")
    out=$(amb amb-client peer http://amb-remote.ambient:8080/)
    after=$(node_count "${worker_node}" 'listener="inbound"' 'mtls="true"' "${id}")
    echo "  amb-client (${client_ip}) -> amb-remote: ${out}; mTLS from sa/amb-client at ${worker_node}: ${before} -> ${after}"
    [ "${out}" = "200 ${client_ip}" ] && [ "${after}" -gt "${before}" ]
}

ambient_one_node() {
    id='spiffe://cluster.local/ns/ambient/sa/amb-client'
    client_ip=$(pod_ip ambient amb-client)
    before=$(node_count "${cp_node}" 'listener="outbound"' 'mtls="local"' "${id}")
    out=$(amb amb-client peer http://amb-local.ambient:8080/)
    after=$(node_count "${cp_node}" 'listener="outbound"' 'mtls="local"' "${id}")
    other=$(amb_or_error amb-remote peer http://amb-local.ambient:8080/ --timeout 5)
    echo "  amb-client (${client_ip}) -> amb-local: ${out}; local connections from sa/amb-client at ${cp_node}: ${before} -> ${after}"
    echo "  amb-remote -> amb-local, which admits only amb-client: ${other}"
    [ "${out}" = "200 ${client_ip}" ] && [ "${after}" -gt "${before}" ] && [ "${other}" = error ]
}

ambient_plaintext() {
    before=$(node_count "${worker_node}" 'listener="inbound"' 'mtls="rejected"')
    out=$(tally outside outsider http://amb-remote.ambient:8080/ --count 3)
    after=$(node_count "${worker_node}" 'listener="inbound"' 'mtls="rejected"')
    echo "  outsider -> amb-remote: ${out}; rejected plaintext at ${worker_node}: ${before} -> ${after}"
    [ "${out}" = "3 error" ] && [ "$((after - before))" -ge 3 ]
}

# The spoofer's network namespace, as a path inside the control-plane node.
spoofer_netns() {
    sandbox=$(docker exec "${cp_node}" crictl pods --name '^spoofer$' --namespace outside --state ready -q | head -1)
    docker exec "${cp_node}" crictl inspectp -o go-template \
        --template '{{range .info.runtimeSpec.linux.namespaces}}{{if eq .type "network"}}{{.path}}{{end}}{{end}}' "${sandbox}"
}

# rule_counter COMMENT: the packets counted by the control-plane node's
# capture rule with that comment.
rule_counter() {
    nft_table "${cp_node}" | awk -v c="\"$1\"" 'index($0, c) { for (i = 1; i < NF; i++) if ($i == "packets") print $(i + 1) }'
}

spoof_counter() {
    rule_counter 'spoofed ambient source'
}

# spoof NETNS [PORT]: call amb-local (on port 8080, or PORT) from amb-client's
# address inside the spoofer.
spoof() {
    docker exec "${cp_node}" nsenter --net="$1" /usr/local/bin/plexus-echo peer --bind "${client_ip}" \
        --connect "${local_ip}:${2:-8080}" http://amb-local.ambient:8080/ --timeout 5 2>/dev/null || echo error
}

agent_policy() {
    kubectl -n kube-system set env ds/plexus-agent -c agent "PLEXUS_POLICY=$1" >/dev/null ||
        echo "  could not set PLEXUS_POLICY=$1"
    kubectl -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null ||
        echo '  the plexus agents did not roll out'
}

# Also sets spoof_port_ok: spoofed packets to amb-local's port 15006, which
# the node proxy's inbound listener would match, are dropped as spoofed.
ambient_spoof() {
    spoof_port_ok=0
    id='spiffe://cluster.local/ns/ambient/sa/amb-client'
    client_ip=$(pod_ip ambient amb-client)
    local_ip=$(pod_ip ambient amb-local)
    netns=$(spoofer_netns)
    [ -n "${netns}" ] || return 1
    docker cp ./plexus-echo "${cp_node}:/usr/local/bin/plexus-echo" || return 1
    docker exec "${cp_node}" nsenter --net="${netns}" ip addr add "${client_ip}/32" dev eth0 || return 1
    local_before=$(node_count "${cp_node}" 'listener="outbound"' 'mtls="local"' "${id}")
    with_policy=$(spoof "${netns}")
    agent_policy false
    sleep 5
    counter_before=$(spoof_counter)
    without_policy=$(spoof "${netns}")
    counter_after=$(spoof_counter)
    to_port=$(spoof "${netns}" 15006)
    port_after=$(spoof_counter)
    agent_policy true
    echo "  spoofer with amb-client's address -> amb-local:15006, policy off: ${to_port}; spoofed-source drops: ${counter_after:-?} -> ${port_after:-?}"
    [ "${to_port}" = error ] && [ "${port_after:-0}" -gt "${counter_after:-0}" ] && spoof_port_ok=1
    local_after=$(node_count "${cp_node}" 'listener="outbound"' 'mtls="local"' "${id}")
    docker exec "${cp_node}" nsenter --net="${netns}" ip addr del "${client_ip}/32" dev eth0 || true
    genuine=$(amb amb-client peer http://amb-local.ambient:8080/)
    echo "  spoofer with amb-client's address ${client_ip} -> amb-local, policy on: ${with_policy}; policy off: ${without_policy}"
    echo "  capture's spoofed-source drops with policy off: ${counter_before:-?} -> ${counter_after:-?}"
    echo "  local connections from sa/amb-client at ${cp_node} during the attempts: ${local_before} -> ${local_after}"
    echo "  amb-client itself -> amb-local afterwards: ${genuine}"
    [ "${with_policy}" = error ] && [ "${without_policy}" = error ] &&
        [ "${counter_after:-0}" -gt "${counter_before:-0}" ] &&
        [ "${local_after}" -eq "${local_before}" ] && [ "${genuine}" = "200 ${client_ip}" ]
}

node_unknown() {
    node_stats "$1" | awk '/^plexus_node_unknown_connections_total/ { n += $2 } END { print n + 0 }'
}

# The spoofer, not ambient, calls its node's address on the node proxy's
# outbound port.
node_proxy_port() {
    cp_ip=$(kubectl get node "${cp_node}" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}')
    dropped_before=$(rule_counter 'node proxy port')
    unknown_before=$(node_unknown "${cp_node}")
    out=$(kubectl -n outside exec spoofer -c app -- /plexus-echo peer "http://${cp_ip}:15001/" --timeout 5 2>/dev/null ||
        echo error)
    dropped_after=$(rule_counter 'node proxy port')
    unknown_after=$(node_unknown "${cp_node}")
    echo "  spoofer -> ${cp_node} (${cp_ip}):15001: ${out}; capture's node proxy port drops: ${dropped_before:-?} -> ${dropped_after:-?}; unknown connections at the node proxy: ${unknown_before} -> ${unknown_after}"
    [ "${out}" = error ] && [ "${dropped_after:-0}" -gt "${dropped_before:-0}" ] &&
        [ "${unknown_after}" -eq "${unknown_before}" ]
}

# The outsider calls the spoofer's transit container on port 15001; the
# spoofer's node has a node proxy listening on that port.
transit_port() {
    spoofer_ip=$(pod_ip outside spoofer)
    out=$(tally outside outsider "http://${spoofer_ip}:15001/" --count 3)
    echo "  outsider -> spoofer (${spoofer_ip}):15001 on ${cp_node}: ${out}"
    [ "${out}" = "3 200 transit" ]
}

# A pod labelled ambient where the ambient webhook does not run, with a
# plexus-ambient-wait container that runs the proxy image but exits at once
# (`ambient-wait --help`), is not captured, while amb-local on the same node
# is.
fake_wait() {
    kubectl apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: fake-wait
  namespace: outside
  labels: { app: fake-wait, plexus.dev/dataplane: ambient }
spec:
  nodeName: ${cp_node}
  securityContext:
    runAsNonRoot: true
    runAsUser: 65532
    runAsGroup: 65532
    seccompProfile: { type: RuntimeDefault }
  initContainers:
    - name: plexus-ambient-wait
      image: plexus-proxy:dev
      imagePullPolicy: Never
      args: [ambient-wait, --help]
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: { drop: [ALL] }
  containers:
    - name: app
      image: plexus-echo:dev
      imagePullPolicy: Never
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: { drop: [ALL] }
      args: [serve, --addr, "0.0.0.0:8080", --name, fake-wait]
YAML
    ready=no
    kubectl -n outside wait --for=condition=Ready pod/fake-wait --timeout=120s >/dev/null && ready=yes
    sleep 10
    ip=$(pod_ip outside fake-wait)
    local_ip=$(pod_ip ambient amb-local)
    init=$(kubectl -n outside get pod fake-wait -o jsonpath='{.status.initContainerStatuses[0].name} {.status.initContainerStatuses[0].state.terminated.exitCode}')
    table=$(nft_table "${cp_node}")
    fake_in=$(echo "${table}" | grep -c -w -F "${ip:-none}" || true)
    local_in=$(echo "${table}" | grep -c -w -F "${local_ip}" || true)
    kubectl -n outside delete pod fake-wait --wait=false >/dev/null
    echo "  fake-wait (${ip}) on ${cp_node}: ready ${ready}, init ${init}, in the capture set: ${fake_in}; amb-local (${local_ip}) in it: ${local_in}"
    [ "${ready}" = yes ] && [ "${init}" = "plexus-ambient-wait 0" ] && [ -n "${ip}" ] &&
        [ "${fake_in}" -eq 0 ] && [ "${local_in}" -ge 1 ]
}

# The spoofer, not ambient, sends UDP datagrams to its node's address on the
# node proxy's ports, where nothing listens on UDP.
udp_node_proxy_port() {
    cp_ip=$(kubectl get node "${cp_node}" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}')
    netns=$(spoofer_netns)
    [ -n "${netns}" ] || return 1
    dropped_before=$(rule_counter 'node proxy port')
    docker exec "${cp_node}" nsenter --net="${netns}" bash -c \
        "for p in 15001 15006; do for i in 1 2 3; do echo x > /dev/udp/${cp_ip}/\$p; sleep 0.2; done; done" || true
    dropped_after=$(rule_counter 'node proxy port')
    echo "  spoofer -> ${cp_node} (${cp_ip}) UDP 15001 and 15006, 3 datagrams each; capture's node proxy port drops: ${dropped_before:-?} -> ${dropped_after:-?}"
    [ "$((${dropped_after:-0} - ${dropped_before:-0}))" -ge 6 ]
}

# Removes the node proxies, checks that ambient pods fail closed and that a new
# one waits, then brings them back. Sets closed_ok and wait_ok.
without_node_proxy() {
    closed_ok=0
    wait_ok=0
    kubectl -n plexus-system patch ds plexus-node --type merge \
        -p '{"spec":{"template":{"spec":{"nodeSelector":{"plexus.dev/no-node-proxy":"true"}}}}}' >/dev/null
    i=0
    while :; do
        pods=$(kubectl -n plexus-system get pod -l app=plexus-node -o name)
        [ -n "${pods}" ] || break
        i=$((i + 1)); [ "${i}" -lt 60 ] || break
        sleep 2
    done
    down=$(amb_or_error amb-client peer http://amb-remote.ambient:8080/ --timeout 5)
    kubectl apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata: { name: amb-late, namespace: ambient, labels: { app: amb-late } }
spec:
  nodeName: ${cp_node}
  securityContext:
    runAsNonRoot: true
    runAsUser: 65532
    runAsGroup: 65532
    seccompProfile: { type: RuntimeDefault }
  containers:
    - name: app
      image: plexus-echo:dev
      imagePullPolicy: Never
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: { drop: [ALL] }
      args: [serve, --addr, "0.0.0.0:8080", --name, amb-late]
YAML
    sleep 20
    waiting=$(kubectl -n ambient get pod amb-late -o jsonpath='{.status.phase} {.status.initContainerStatuses[0].name} {.status.initContainerStatuses[0].ready}')
    running_init=$(kubectl -n ambient get pod amb-late -o jsonpath='{.status.initContainerStatuses[0].state.running.startedAt}')
    kubectl -n plexus-system patch ds plexus-node --type merge \
        -p '{"spec":{"template":{"spec":{"nodeSelector":{"plexus.dev/no-node-proxy":null}}}}}' >/dev/null
    kubectl -n plexus-system rollout status ds/plexus-node --timeout=180s >/dev/null || true
    late_ready=no
    kubectl -n ambient wait --for=condition=Ready pod/amb-late --timeout=120s >/dev/null && late_ready=yes
    up=$(amb_or_error amb-client peer http://amb-remote.ambient:8080/ --timeout 5)
    client_ip=$(pod_ip ambient amb-client)
    echo "  without node proxies: amb-client -> amb-remote: ${down}; amb-late after 20 s: ${waiting}, wait container running since ${running_init:-never}"
    echo "  node proxies back: amb-late ready: ${late_ready}; amb-client -> amb-remote: ${up}"
    [ "${down}" = error ] && [ "${up}" = "200 ${client_ip}" ] && closed_ok=1
    [ "${waiting}" = "Pending plexus-ambient-wait false" ] && [ -n "${running_init}" ] &&
        [ "${late_ready}" = yes ] && wait_ok=1
    return 0
}

check 'Pod in an enabled namespace is injected' injected
check 'Pod that opts out is not injected' opted_out
check 'Kubelet probes work in STRICT mode' probes_work
check 'TrafficRoute splits traffic in kind' split
check 'Mesh pod reaches mesh service over mTLS in kind' mesh_mtls
check 'Mesh traffic in kind negotiates hybrid post-quantum key exchange' post_quantum
check 'HTTP/2 between proxies in kind' http2_between_proxies
check 'Non-mesh pod is rejected in STRICT mode' outsider_rejected
check 'Unknown captured destination passes through' passthrough
check 'Meshed client reaches a meshed pod by IP over mTLS' pod_ip_mtls
ambient_setup
check 'Node proxies capture their ambient pods in kind' ambient_captured
check 'An ambient pod reaches a sidecar in kind' ambient_to_sidecar
check 'A sidecar reaches an ambient pod in kind' sidecar_to_ambient
check 'Ambient pods on two nodes in kind' ambient_two_nodes
check 'Ambient pods on one node in kind' ambient_one_node
check 'Plaintext to an ambient pod is refused in kind' ambient_plaintext
check "A pod cannot connect with an ambient pod's address" ambient_spoof
check "Spoofed packets to the node proxy's ports are dropped in kind" test "${spoof_port_ok}" = 1
check "Pods cannot connect to the node proxy's ports in kind" node_proxy_port
check 'Traffic to port 15001 of other pods passes ambient nodes in kind' transit_port
check "UDP to the node proxy's ports is dropped in kind" udp_node_proxy_port
check 'A pod whose wait container does not wait is not captured in kind' fake_wait
without_node_proxy
check 'Capture fails closed without the node proxy in kind' test "${closed_ok}" = 1
check 'Ambient pods wait for their node proxy in kind' test "${wait_ok}" = 1
check 'Running init-iptables twice adds each jump once' iptables_twice
check 'AccessPolicy refuses another meshed identity in kind' intruder_refused
check 'Ingress gateway serves HTTP and HTTPS in kind' ingress_gateway
check 'Gateway checks tokens in kind' gateway_tokens
check 'Gateway limits hold in kind' gateway_limits
check 'Egress gateway carries external traffic in kind' egress_gateway
check 'Registry-only mesh refuses unregistered destinations in kind' registry_only
check 'Request conditions and JWT work in kind' request_policy
check 'Endpoint changes in kind are sent as deltas' deltas
check 'Proxy scoping in kind' scoping

echo "passed=${passed} failed=${failed}"
if [ "${failed}" -ne 0 ]; then
    kubectl -n plexus-system logs deploy/plexus-control --tail=50 || true
    kubectl -n demo logs deploy/client -c plexus-proxy --tail=50 || true
    kubectl -n plexus-egress logs deploy/plexus-egress --tail=50 || true
    kubectl -n plexus-system logs ds/plexus-node --tail=50 || true
    kubectl get pods -A -o wide || true
    exit 1
fi
