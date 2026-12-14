# Tasks: harden the plexus-mesh MVP

## 1. Pod-address mTLS

- [x] 1.1 Add `MeshEndpoint` to `ProxyConfig`; emit meshed endpoints in translation, sorted
- [x] 1.2 Proxy: capture order VIP, mesh endpoint (L4 mTLS with cached client configs),
  passthrough, as a pure, unit-tested decision function
- [x] 1.3 Kind check: client to meshed pod IP in STRICT, peer identity on the server proxy

## 2. Control plane

- [x] 2.1 Resend rejected versions after 5 s; integration test with a freed port
- [x] 2.2 Split debug (`/ready`, `/metrics`) from localhost admin (`/debug/proxies`);
  manifests, README and tests

## 3. Injection and capture

- [x] 3.1 `init-iptables` adds only missing jumps; unit test; kind VM runs it twice in a
  scratch network namespace
- [x] 3.2 Probes keep `host` and `httpHeaders`; injector unit test and proxy integration test

## 4. Delivery

- [x] 4.1 Update README and record evidence for every scenario below

## Verification runs

Run on 2026-12-14. Integration tests: `scripts/dev ./check` (30 passed in
`plexus-e2e`, three consecutive green runs). Kubernetes checks: `test/kind/run.sh`
with image archive SHA-256
`c16e0e430d3f63b577e78342c2f50637ff63da20738a37a989fb3d058fef4003`, 9 passed (the 7
MVP checks plus 2 new ones). Evidence rows stay on one line each so that `./flow`
can parse them.

<!-- markdownlint-disable MD013 -->
## Evidence

- PASS | Meshed client reaches a meshed pod by IP over mTLS | kind pod_ip_mtls check | 3 of 3 via headless echo-headless.demo got 200 v1 in STRICT, echo-v1 proxy mTLS connections from sa/client rose from 1 to 4
- PASS | Pod address routing prefers services, then mesh endpoints | unit listener capture_order_service_then_mesh_endpoint_then_passthrough | VIP goes to the service, pod address to mesh mTLS, unknown address to passthrough, VIP wins when listed twice
- PASS | NACKed config is applied after its cause clears | e2e nacked_config_is_applied_after_cause_clears | after the busy port was freed the rejected version was applied within 15 s and the new listener served v2
- PASS | Proxy list is served only on the admin port | e2e proxy_list_is_served_only_on_admin_port | debug port 404 for /debug/proxies, 200 for /ready and /metrics, admin port listed the proxy
- PASS | Running init-iptables twice adds each jump once | kind iptables_twice check and unit existing_jumps_are_not_added_again | after two runs iptables-save shows each jump and each PLEXUS rule once
- PASS | Probe host and headers reach the application | e2e probe_host_and_headers_reach_the_application and unit probe_host_and_headers_are_kept | matching host and header got 200, wrong host 400, injector writes host and headers the proxy parses
