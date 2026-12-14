# Tasks: harden the plexus-mesh MVP

## 1. Pod-address mTLS

- [ ] 1.1 Add `MeshEndpoint` to `ProxyConfig`; emit meshed endpoints in translation, sorted
- [ ] 1.2 Proxy: capture order VIP, mesh endpoint (L4 mTLS with cached client configs),
  passthrough, as a pure, unit-tested decision function
- [ ] 1.3 Kind check: client to meshed pod IP in STRICT, peer identity on the server proxy

## 2. Control plane

- [ ] 2.1 Resend rejected versions after 5 s; integration test with a freed port
- [ ] 2.2 Split debug (`/ready`, `/metrics`) from localhost admin (`/debug/proxies`);
  manifests, README and tests

## 3. Injection and capture

- [ ] 3.1 `init-iptables` adds only missing jumps; unit test; kind VM runs it twice in a
  scratch network namespace
- [ ] 3.2 Probes keep `host` and `httpHeaders`; injector unit test and proxy integration test

## 4. Delivery

- [ ] 4.1 Update README and record evidence for every scenario below

## Evidence
