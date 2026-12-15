//! Build the mesh model from Kubernetes objects and keep it current.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use k8s_openapi::api::core::v1::{Pod, Service as KubeService};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::runtime::reflector::{self, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, Resource, ResourceExt};
use serde::de::DeserializeOwned;
use tokio::sync::{Notify, watch};

use crate::crd::{
    AccessPolicy, DestinationPolicy, ExternalService, Gateway, JwtPolicy, MtlsPolicy, ProxyScope,
    TrafficRoute,
};
use crate::model::{
    AppProtocol, Endpoint, Mesh, MeshSettings, Named, Service, ServicePort, Workload,
};

/// Name of the sidecar container the injector adds.
pub const PROXY_CONTAINER: &str = "plexus-proxy";
const DEBOUNCE: Duration = Duration::from_millis(100);
const SERVICE_NAME_LABEL: &str = "kubernetes.io/service-name";

fn watch_into<K>(api: Api<K>, writer: reflector::store::Writer<K>, notify: Arc<Notify>)
where
    K: Resource + Clone + DeserializeOwned + std::fmt::Debug + Send + Sync + 'static,
    K::DynamicType: Default + Eq + std::hash::Hash + Clone + Send + Sync,
{
    tokio::spawn(async move {
        let stream = watcher(api, watcher::Config::default())
            .default_backoff()
            .reflect(writer)
            .touched_objects();
        futures::pin_mut!(stream);
        while let Some(ev) = stream.next().await {
            if let Err(e) = ev {
                tracing::warn!(error = %e, kind = %K::kind(&K::DynamicType::default()), "watch error");
            }
            notify.notify_one();
        }
    });
}

pub fn has_sidecar(pod: &Pod) -> bool {
    pod.spec.as_ref().is_some_and(|s| {
        s.init_containers
            .iter()
            .flatten()
            .chain(s.containers.iter())
            .any(|c| c.name == PROXY_CONTAINER)
    })
}

/// Value of the `plexus.dev/inject` annotation for gateway pods.
pub const GATEWAY_INJECTION: &str = "gateway";

/// A pod that runs a gateway proxy: annotated `plexus.dev/inject: gateway`, with
/// a `plexus-proxy` container.
pub fn is_gateway(pod: &Pod) -> bool {
    pod.annotations()
        .get(crate::inject::INJECT_ANNOTATION)
        .is_some_and(|v| v == GATEWAY_INJECTION)
        && has_sidecar(pod)
}

/// A pod whose Ready condition is true and that is not being deleted.
pub fn is_ready(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
}

/// The label that makes a pod ambient, set by the ambient webhook.
pub const DATAPLANE_LABEL: &str = "plexus.dev/dataplane";
pub const AMBIENT: &str = "ambient";

/// A pod whose traffic its node proxy carries: labelled ambient, with the
/// wait container the webhook adds for `proxy_image` (see
/// [`crate::inject::is_ambient_wait`]), without a sidecar, not on the host
/// network, with IPv4 addresses only and not finished.
///
/// The wait container shows that the pod was admitted as ambient: init
/// containers cannot be added later, so a pod labelled after admission, or
/// created with the label where the ambient webhook does not run, never
/// starts uncaptured. Capture is IPv4 only, so a pod with an IPv6 address
/// is not served and stays in its wait container. Readiness does not
/// matter: a pod that is starting or shutting down still needs its traffic
/// carried, and leaving the list would remove its capture.
pub fn is_ambient(pod: &Pod, proxy_image: &str) -> bool {
    let status = pod.status.as_ref();
    let waits = pod
        .spec
        .as_ref()
        .and_then(|s| s.init_containers.as_ref())
        .is_some_and(|c| {
            c.iter()
                .any(|c| crate::inject::is_ambient_wait(c, proxy_image))
        });
    let ipv4_only = status.is_some_and(|s| {
        s.pod_ip
            .iter()
            .map(String::as_str)
            .chain(s.pod_ips.iter().flatten().map(|ip| ip.ip.as_str()))
            .all(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
    });
    pod.labels().get(DATAPLANE_LABEL).map(String::as_str) == Some(AMBIENT)
        && waits
        && !has_sidecar(pod)
        && !crate::inject::host_network(pod)
        && status
            .and_then(|s| s.pod_ip.as_deref())
            .is_some_and(|ip| !ip.is_empty())
        && ipv4_only
        && !matches!(
            status.and_then(|s| s.phase.as_deref()),
            Some("Succeeded" | "Failed")
        )
}

/// A snapshot of the watched Kubernetes objects.
#[derive(Debug, Default)]
pub struct Objects {
    pub services: Vec<Arc<KubeService>>,
    pub slices: Vec<Arc<EndpointSlice>>,
    pub pods: Vec<Arc<Pod>>,
    pub routes: Vec<Arc<TrafficRoute>>,
    pub policies: Vec<Arc<DestinationPolicy>>,
    pub access_policies: Vec<Arc<AccessPolicy>>,
    pub mtls_policies: Vec<Arc<MtlsPolicy>>,
    pub jwt_policies: Vec<Arc<JwtPolicy>>,
    pub gateways: Vec<Arc<Gateway>>,
    pub external_services: Vec<Arc<ExternalService>>,
    pub proxy_scopes: Vec<Arc<ProxyScope>>,
}

fn named<K: Resource, S>(objects: &[Arc<K>], spec: impl Fn(&K) -> S) -> Vec<Named<S>> {
    objects
        .iter()
        .map(|o| Named {
            name: o.name_any(),
            namespace: o
                .namespace()
                .unwrap_or_else(crate::model::default_namespace),
            spec: spec(o),
        })
        .collect()
}

/// Pure translation from Kubernetes objects to the mesh model. `proxy_image`
/// is the injector's proxy image, whose wait container makes a pod ambient.
pub fn build_mesh(settings: &MeshSettings, proxy_image: &str, o: &Objects) -> Mesh {
    let (services, slices, pods) = (&o.services, &o.slices, &o.pods);
    let pods_by_name: BTreeMap<(String, String), &Pod> = pods
        .iter()
        .map(|p| {
            (
                (p.namespace().unwrap_or_default(), p.name_any()),
                p.as_ref(),
            )
        })
        .collect();
    let mut out = Vec::new();
    for svc in services {
        let ns = svc.namespace().unwrap_or_default();
        let name = svc.name_any();
        let Some(spec) = &svc.spec else { continue };
        let vip = spec
            .cluster_ip
            .as_deref()
            .filter(|ip| *ip != "None")
            .and_then(|ip| ip.parse().ok());
        let ports: Vec<ServicePort> = spec
            .ports
            .iter()
            .flatten()
            .filter(|p| p.protocol.as_deref().unwrap_or("TCP") == "TCP")
            .filter_map(|p| {
                let name = p.name.clone().unwrap_or_default();
                Some(ServicePort {
                    protocol: AppProtocol::detect(p.app_protocol.as_deref(), &name),
                    name,
                    port: u16::try_from(p.port).ok()?,
                })
            })
            .collect();
        if ports.is_empty() {
            continue;
        }
        let mut endpoints = Vec::new();
        for slice in slices.iter().filter(|s| {
            s.namespace().as_deref() == Some(ns.as_str())
                && s.labels().get(SERVICE_NAME_LABEL) == Some(&name)
                && s.address_type == "IPv4"
        }) {
            let slice_ports: BTreeMap<String, u16> = slice
                .ports
                .iter()
                .flatten()
                .filter_map(|p| {
                    Some((
                        p.name.clone().unwrap_or_default(),
                        u16::try_from(p.port?).ok()?,
                    ))
                })
                .collect();
            for e in &slice.endpoints {
                if e.conditions.as_ref().and_then(|c| c.ready) == Some(false) {
                    continue;
                }
                let Some(address) = e.addresses.first().and_then(|a| a.parse().ok()) else {
                    continue;
                };
                let pod = e
                    .target_ref
                    .as_ref()
                    .filter(|r| r.kind.as_deref() == Some("Pod"))
                    .and_then(|r| {
                        pods_by_name.get(&(ns.clone(), r.name.clone().unwrap_or_default()))
                    });
                endpoints.push(Endpoint {
                    address,
                    port: None,
                    ports: slice_ports.clone(),
                    labels: pod.map(|p| p.labels().clone()).unwrap_or_default(),
                    service_account: pod.and_then(|p| p.spec.as_ref()).map(|s| {
                        s.service_account_name
                            .clone()
                            .unwrap_or_else(|| "default".into())
                    }),
                    // Gateway listeners serve edge traffic, not mesh mTLS;
                    // ambient pods get it from their node proxy.
                    mesh: pod.is_some_and(|p| {
                        (has_sidecar(p) && !is_gateway(p)) || is_ambient(p, proxy_image)
                    }),
                });
            }
        }
        out.push(Service {
            name,
            namespace: ns,
            vip,
            ports,
            endpoints,
        });
    }
    let mut mesh = Mesh {
        settings: settings.clone(),
        services: out,
        routes: named(&o.routes, |r| r.spec.clone()),
        policies: named(&o.policies, |p| p.spec.clone()),
        proxies: Vec::new(),
        access_policies: named(&o.access_policies, |p| p.spec.clone()),
        mtls_policies: named(&o.mtls_policies, |p| p.spec.clone()),
        jwt_policies: named(&o.jwt_policies, |p| p.spec.clone()),
        gateways: named(&o.gateways, |g| g.spec.clone()),
        external_services: named(&o.external_services, |e| e.spec.clone()),
        proxy_scopes: named(&o.proxy_scopes, |s| s.spec.clone()),
        workloads: pods
            .iter()
            .filter(|p| has_sidecar(p) || is_ambient(p, proxy_image))
            .map(|p| Workload {
                namespace: p.namespace().unwrap_or_default(),
                name: p.name_any(),
                service_account: p.spec.as_ref().map(|s| {
                    s.service_account_name
                        .clone()
                        .unwrap_or_else(|| "default".into())
                }),
                labels: p.labels().clone(),
                address: p
                    .status
                    .as_ref()
                    .and_then(|s| s.pod_ip.as_deref())
                    .and_then(|ip| ip.parse().ok()),
                gateway: is_gateway(p),
                ready: is_ready(p),
                node: p.spec.as_ref().and_then(|s| s.node_name.clone()),
                ambient: is_ambient(p, proxy_image),
            })
            .collect(),
    };
    mesh.normalize();
    mesh
}

struct Stores {
    services: Store<KubeService>,
    slices: Store<EndpointSlice>,
    pods: Store<Pod>,
    routes: Store<TrafficRoute>,
    policies: Store<DestinationPolicy>,
    access_policies: Store<AccessPolicy>,
    mtls_policies: Store<MtlsPolicy>,
    jwt_policies: Store<JwtPolicy>,
    gateways: Store<Gateway>,
    external_services: Store<ExternalService>,
    proxy_scopes: Store<ProxyScope>,
}

impl Stores {
    fn snapshot(&self) -> Objects {
        Objects {
            services: self.services.state(),
            slices: self.slices.state(),
            pods: self.pods.state(),
            routes: self.routes.state(),
            policies: self.policies.state(),
            access_policies: self.access_policies.state(),
            mtls_policies: self.mtls_policies.state(),
            jwt_policies: self.jwt_policies.state(),
            gateways: self.gateways.state(),
            external_services: self.external_services.state(),
            proxy_scopes: self.proxy_scopes.state(),
        }
    }
}

/// Watch the cluster and publish a new model after each burst of changes.
pub async fn run(
    client: Client,
    settings: MeshSettings,
    proxy_image: String,
    tx: watch::Sender<Arc<Mesh>>,
) -> Result<()> {
    let notify = Arc::new(Notify::new());
    let (services, w) = reflector::store();
    watch_into(Api::<KubeService>::all(client.clone()), w, notify.clone());
    let (slices, w) = reflector::store();
    watch_into(Api::<EndpointSlice>::all(client.clone()), w, notify.clone());
    let (pods, w) = reflector::store();
    watch_into(Api::<Pod>::all(client.clone()), w, notify.clone());
    let (routes, w) = reflector::store();
    watch_into(Api::<TrafficRoute>::all(client.clone()), w, notify.clone());
    let (policies, w) = reflector::store();
    watch_into(
        Api::<DestinationPolicy>::all(client.clone()),
        w,
        notify.clone(),
    );
    let (access_policies, w) = reflector::store();
    watch_into(Api::<AccessPolicy>::all(client.clone()), w, notify.clone());
    let (mtls_policies, w) = reflector::store();
    watch_into(Api::<MtlsPolicy>::all(client.clone()), w, notify.clone());
    let (jwt_policies, w) = reflector::store();
    watch_into(Api::<JwtPolicy>::all(client.clone()), w, notify.clone());
    let (gateways, w) = reflector::store();
    watch_into(Api::<Gateway>::all(client.clone()), w, notify.clone());
    let (external_services, w) = reflector::store();
    watch_into(
        Api::<ExternalService>::all(client.clone()),
        w,
        notify.clone(),
    );
    let (proxy_scopes, w) = reflector::store();
    watch_into(Api::<ProxyScope>::all(client), w, notify.clone());
    let stores = Stores {
        services,
        slices,
        pods,
        routes,
        policies,
        access_policies,
        mtls_policies,
        jwt_policies,
        gateways,
        external_services,
        proxy_scopes,
    };
    stores.services.wait_until_ready().await?;
    stores.slices.wait_until_ready().await?;
    stores.pods.wait_until_ready().await?;
    stores.routes.wait_until_ready().await?;
    stores.policies.wait_until_ready().await?;
    stores.access_policies.wait_until_ready().await?;
    stores.mtls_policies.wait_until_ready().await?;
    stores.jwt_policies.wait_until_ready().await?;
    stores.gateways.wait_until_ready().await?;
    stores.external_services.wait_until_ready().await?;
    stores.proxy_scopes.wait_until_ready().await?;
    tracing::info!("kubernetes caches synced");
    loop {
        let mesh = build_mesh(&settings, &proxy_image, &stores.snapshot());
        tx.send_if_modified(|current| {
            if **current == mesh {
                false
            } else {
                *current = Arc::new(mesh);
                true
            }
        });
        notify.notified().await;
        tokio::time::sleep(DEBOUNCE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The proxy image the injector is configured with.
    const PROXY_IMAGE: &str = "ghcr.io/example/plexus-proxy:0.1.0";

    /// The wait container as the webhook adds it, with `image`.
    fn wait_container(image: &str) -> serde_json::Value {
        serde_json::json!({ "name": crate::inject::AMBIENT_WAIT_CONTAINER, "image": image,
                            "args": [crate::inject::AMBIENT_WAIT_ARG],
                            "securityContext": { "runAsNonRoot": true } })
    }

    fn obj<T: DeserializeOwned>(v: serde_json::Value) -> Arc<T> {
        Arc::new(serde_json::from_value(v).unwrap())
    }

    /// Scenario: Pod labels select policies in Kubernetes
    #[test]
    fn pods_and_policies_build_the_model() {
        let pod = |name: &str, meshed: bool| {
            let mut init = vec![];
            if meshed {
                init.push(serde_json::json!({ "name": PROXY_CONTAINER }));
            }
            obj::<Pod>(serde_json::json!({
                "metadata": { "name": name, "namespace": "demo", "labels": { "app": "echo" } },
                "spec": { "serviceAccountName": "echo", "initContainers": init, "containers": [{ "name": "app" }] }
            }))
        };
        let objects = Objects {
            services: vec![obj(serde_json::json!({
                "metadata": { "name": "echo", "namespace": "demo" },
                "spec": { "clusterIP": "10.96.0.10", "ports": [{ "name": "http", "port": 8080 }] }
            }))],
            slices: vec![obj(serde_json::json!({
                "metadata": { "name": "echo-x", "namespace": "demo", "labels": { "kubernetes.io/service-name": "echo" } },
                "addressType": "IPv4",
                "ports": [{ "name": "http", "port": 9080 }],
                "endpoints": [
                    { "addresses": ["10.244.0.8"], "conditions": { "ready": true }, "targetRef": { "kind": "Pod", "name": "echo-1" } },
                    { "addresses": ["10.244.0.9"], "conditions": { "ready": false }, "targetRef": { "kind": "Pod", "name": "plain" } }
                ]
            }))],
            pods: vec![pod("echo-1", true), pod("plain", false)],
            access_policies: vec![obj(serde_json::json!({
                "apiVersion": "mesh.plexus.dev/v1alpha1", "kind": "AccessPolicy",
                "metadata": { "name": "echo", "namespace": "demo" },
                "spec": { "selector": { "matchLabels": { "app": "echo" } }, "rules": [{ "from": [{ "principals": ["spiffe://cluster.local/ns/demo/sa/client"] }] }] }
            }))],
            mtls_policies: vec![obj(serde_json::json!({
                "apiVersion": "mesh.plexus.dev/v1alpha1", "kind": "MtlsPolicy",
                "metadata": { "name": "strict", "namespace": "demo" },
                "spec": { "mode": "STRICT" }
            }))],
            proxy_scopes: vec![obj(serde_json::json!({
                "apiVersion": "mesh.plexus.dev/v1alpha1", "kind": "ProxyScope",
                "metadata": { "name": "client", "namespace": "demo" },
                "spec": { "selector": { "matchLabels": { "app": "client" } }, "hosts": ["./echo"] }
            }))],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        let svc = &mesh.services[0];
        assert_eq!(svc.ports[0].protocol, AppProtocol::Http);
        assert_eq!(
            svc.endpoints.len(),
            1,
            "endpoints that are not ready are skipped"
        );
        let ep = &svc.endpoints[0];
        assert!(ep.mesh);
        assert_eq!(ep.service_account.as_deref(), Some("echo"));
        assert_eq!(ep.ports["http"], 9080);
        assert_eq!(mesh.workloads.len(), 1, "only meshed pods are workloads");
        assert_eq!(mesh.workloads[0].labels["app"], "echo");
        assert_eq!(mesh.workloads[0].service_account.as_deref(), Some("echo"));
        assert_eq!(mesh.access_policies[0].namespace, "demo");
        assert_eq!(
            mesh.access_policies[0].spec.rules[0].from[0]
                .principals
                .len(),
            1
        );
        assert_eq!(
            mesh.mtls_policies[0].spec.mode,
            crate::model::MtlsMode::Strict
        );
        let scope = &mesh.proxy_scopes[0];
        assert_eq!(
            (scope.namespace.as_str(), scope.name.as_str()),
            ("demo", "client")
        );
        assert_eq!(scope.spec.hosts, ["./echo"]);
        assert_eq!(scope.spec.selector.match_labels["app"], "client");
    }

    /// Scenario: Gateway objects and gateway pods build the model
    #[test]
    fn gateways_and_gateway_pods_build_the_model() {
        let objects = Objects {
            services: vec![obj(serde_json::json!({
                "metadata": { "name": "ingress", "namespace": "edge" },
                "spec": { "clusterIP": "10.96.0.20", "ports": [
                    { "name": "http", "port": 80 }, { "name": "https", "port": 443 }
                ] }
            }))],
            slices: vec![obj(serde_json::json!({
                "metadata": { "name": "ingress-x", "namespace": "edge", "labels": { "kubernetes.io/service-name": "ingress" } },
                "addressType": "IPv4",
                "ports": [{ "name": "http", "port": 8080 }, { "name": "https", "port": 8443 }],
                "endpoints": [{ "addresses": ["10.244.0.20"], "conditions": { "ready": true }, "targetRef": { "kind": "Pod", "name": "ingress-1" } }]
            }))],
            pods: vec![obj(serde_json::json!({
                "metadata": { "name": "ingress-1", "namespace": "edge", "labels": { "app": "ingress" },
                              "annotations": { "plexus.dev/inject": "gateway" } },
                "spec": { "serviceAccountName": "ingress", "containers": [{ "name": PROXY_CONTAINER }] },
                "status": { "podIP": "10.244.0.20" }
            }))],
            gateways: vec![obj(serde_json::json!({
                "apiVersion": "mesh.plexus.dev/v1alpha1", "kind": "Gateway",
                "metadata": { "name": "public", "namespace": "edge" },
                "spec": {
                    "selector": { "matchLabels": { "app": "ingress" } },
                    "routeNamespaces": ["demo"],
                    "listeners": [
                        { "name": "http", "port": 8080, "protocol": "HTTP", "hosts": ["shop.example.com"] },
                        { "name": "https", "port": 8443, "protocol": "HTTPS", "tls": { "credentialName": "shop-cert" } }
                    ]
                }
            }))],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        let gw = &mesh.gateways[0];
        assert_eq!(
            (gw.namespace.as_str(), gw.name.as_str()),
            ("edge", "public")
        );
        assert_eq!(gw.spec.selector.match_labels["app"], "ingress");
        assert_eq!(gw.spec.route_namespaces, ["demo"]);
        assert_eq!(gw.spec.listeners[0].hosts, ["shop.example.com"]);
        assert_eq!(
            gw.spec.listeners[1].protocol,
            crate::crd::GatewayProtocol::Https
        );
        assert_eq!(
            gw.spec.listeners[1].tls.as_ref().unwrap().credential_name,
            "shop-cert"
        );
        assert_eq!(mesh.workloads.len(), 1);
        assert!(mesh.workloads[0].gateway, "the annotated pod is a gateway");
        let svc = &mesh.services[0];
        assert!(
            !svc.endpoints[0].mesh,
            "gateway pods are not mesh endpoints"
        );
        assert_eq!(svc.ports[1].protocol, AppProtocol::Tcp, "https is TCP");
    }

    /// Scenario: ExternalService objects and pod readiness build the model
    #[test]
    fn external_services_and_pod_readiness_build_the_model() {
        let pod = |name: &str, conditions: serde_json::Value, deleting: bool| {
            let mut metadata = serde_json::json!({
                "name": name, "namespace": "plexus-egress", "labels": { "app": "egress" },
                "annotations": { "plexus.dev/inject": "gateway" }
            });
            if deleting {
                metadata["deletionTimestamp"] = "2026-12-15T00:00:00Z".into();
            }
            obj(serde_json::json!({
                "metadata": metadata,
                "spec": { "serviceAccountName": "egress", "containers": [{ "name": PROXY_CONTAINER }] },
                "status": { "podIP": "10.244.0.30", "conditions": conditions }
            }))
        };
        let ready = serde_json::json!([{ "type": "Ready", "status": "True" }]);
        let objects = Objects {
            pods: vec![
                pod("egress-1", ready.clone(), false),
                pod(
                    "egress-2",
                    serde_json::json!([{ "type": "Ready", "status": "False" }]),
                    false,
                ),
                pod("egress-3", ready, true),
                pod("egress-4", serde_json::json!([]), false),
            ],
            external_services: vec![obj(serde_json::json!({
                "apiVersion": "mesh.plexus.dev/v1alpha1", "kind": "ExternalService",
                "metadata": { "name": "api", "namespace": "shop" },
                "spec": {
                    "hosts": ["api.example.com"],
                    "ports": [{ "name": "https", "port": 443, "protocol": "TLS" }, { "port": 80, "protocol": "HTTP" }],
                    "addresses": ["203.0.113.7"],
                    "egressGateway": "plexus-egress/egress"
                }
            }))],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        let es = &mesh.external_services[0];
        assert_eq!((es.namespace.as_str(), es.name.as_str()), ("shop", "api"));
        assert_eq!(es.spec.hosts, ["api.example.com"]);
        assert_eq!(es.spec.ports[0].port, 443);
        assert_eq!(es.spec.ports[0].protocol, crate::crd::ExternalProtocol::Tls);
        assert_eq!(
            es.spec.ports[1].protocol,
            crate::crd::ExternalProtocol::Http
        );
        assert_eq!(es.spec.addresses, ["203.0.113.7"]);
        assert_eq!(
            es.spec.egress_gateway.as_deref(),
            Some("plexus-egress/egress")
        );
        let ready: Vec<(&str, bool)> = mesh
            .workloads
            .iter()
            .map(|w| (w.name.as_str(), w.ready))
            .collect();
        assert_eq!(
            ready,
            [
                ("egress-1", true),
                ("egress-2", false),
                ("egress-3", false),
                ("egress-4", false)
            ],
            "ready and not being deleted"
        );
    }

    /// Scenario: JwtPolicy objects and pod addresses build the model
    #[test]
    fn jwt_policies_and_pod_addresses_build_the_model() {
        let objects = Objects {
            pods: vec![obj(serde_json::json!({
                "metadata": { "name": "echo-1", "namespace": "demo", "labels": { "app": "echo" } },
                "spec": { "serviceAccountName": "echo", "initContainers": [{ "name": PROXY_CONTAINER }], "containers": [{ "name": "app" }] },
                "status": { "podIP": "10.244.0.8" }
            }))],
            jwt_policies: vec![obj(serde_json::json!({
                "apiVersion": "mesh.plexus.dev/v1alpha1", "kind": "JwtPolicy",
                "metadata": { "name": "users", "namespace": "demo" },
                "spec": { "selector": { "matchLabels": { "app": "echo" } },
                          "issuers": [{ "issuer": "https://issuer.example.com", "audiences": ["echo"], "jwks": "{\"keys\":[]}" }] }
            }))],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert_eq!(
            mesh.workloads[0].address,
            Some("10.244.0.8".parse().unwrap())
        );
        let jwt = &mesh.jwt_policies[0];
        assert_eq!(
            (jwt.namespace.as_str(), jwt.name.as_str()),
            ("demo", "users")
        );
        assert_eq!(jwt.spec.selector.match_labels["app"], "echo");
        assert_eq!(jwt.spec.issuers[0].issuer, "https://issuer.example.com");
        assert_eq!(jwt.spec.issuers[0].audiences, ["echo"]);
        assert_eq!(jwt.spec.issuers[0].jwks, r#"{"keys":[]}"#);
    }

    /// An ambient pod, as the webhook admitted it, on `node` with `extra`
    /// merged in.
    fn ambient_pod(name: &str, node: &str, ip: &str, extra: serde_json::Value) -> Arc<Pod> {
        let mut pod = serde_json::json!({
            "metadata": { "name": name, "namespace": "shop",
                          "labels": { "app": name, DATAPLANE_LABEL: AMBIENT } },
            "spec": { "serviceAccountName": name, "nodeName": node,
                      "initContainers": [wait_container(PROXY_IMAGE)],
                      "containers": [{ "name": "app" }] },
            "status": { "podIP": ip, "phase": "Running",
                        "conditions": [{ "type": "Ready", "status": "True" }] }
        });
        json_patch::merge(&mut pod, &extra);
        obj(pod)
    }

    fn ambient_names(mesh: &Mesh, node: &str) -> Vec<String> {
        crate::translate::ambient_workloads(mesh, node)
            .map(|w| w.name.clone())
            .collect()
    }

    /// Scenario: Pods of an ambient namespace become ambient workloads
    #[test]
    fn pods_of_an_ambient_namespace_become_ambient_workloads() {
        let objects = Objects {
            pods: vec![
                ambient_pod("api-1", "node-a", "10.244.0.5", serde_json::json!({})),
                ambient_pod("job-1", "node-b", "10.244.1.5", serde_json::json!({})),
            ],
            services: vec![obj(serde_json::json!({
                "metadata": { "name": "api", "namespace": "shop" },
                "spec": { "clusterIP": "10.96.0.20", "ports": [{ "name": "http", "port": 80 }] }
            }))],
            slices: vec![obj(serde_json::json!({
                "metadata": { "name": "api-x", "namespace": "shop", "labels": { SERVICE_NAME_LABEL: "api" } },
                "addressType": "IPv4",
                "ports": [{ "name": "http", "port": 8080 }],
                "endpoints": [{ "addresses": ["10.244.0.5"], "targetRef": { "kind": "Pod", "name": "api-1" } }]
            }))],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert_eq!(ambient_names(&mesh, "node-a"), ["api-1"]);
        assert_eq!(ambient_names(&mesh, "node-b"), ["job-1"]);
        let w = &mesh.workloads[0];
        assert_eq!(
            (w.service_account.as_deref(), w.address, w.gateway),
            (Some("api-1"), Some("10.244.0.5".parse().unwrap()), false)
        );
        let ep = &mesh.services[0].endpoints[0];
        assert!(ep.mesh, "an ambient pod is a meshed endpoint");
        assert_eq!(ep.service_account.as_deref(), Some("api-1"));
    }

    /// Scenario: Pods with a sidecar or on the host network are not ambient
    #[test]
    fn pods_with_a_sidecar_or_on_the_host_network_are_not_ambient() {
        let objects = Objects {
            pods: vec![
                ambient_pod(
                    "sidecar-1",
                    "node-a",
                    "10.244.0.6",
                    serde_json::json!({ "spec": { "initContainers": [{ "name": PROXY_CONTAINER }] } }),
                ),
                ambient_pod(
                    "host-1",
                    "node-a",
                    "172.18.0.2",
                    serde_json::json!({ "spec": { "hostNetwork": true } }),
                ),
                ambient_pod(
                    "unlabelled-1",
                    "node-a",
                    "10.244.0.7",
                    serde_json::json!({ "metadata": { "labels": { DATAPLANE_LABEL: "none" } } }),
                ),
                ambient_pod(
                    "pending-1",
                    "node-a",
                    "",
                    serde_json::json!({ "status": { "phase": "Pending" } }),
                ),
            ],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert!(ambient_names(&mesh, "node-a").is_empty());
        let names: Vec<_> = mesh.workloads.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["sidecar-1"], "only the sidecar pod is a workload");
    }

    /// Scenario: Ambient pods that are not ready stay listed
    #[test]
    fn ambient_pods_that_are_not_ready_stay_listed() {
        let objects = Objects {
            pods: vec![
                ambient_pod(
                    "starting-1",
                    "node-a",
                    "10.244.0.8",
                    serde_json::json!({ "status": { "phase": "Pending",
                        "conditions": [{ "type": "Ready", "status": "False" }] } }),
                ),
                ambient_pod(
                    "stopping-1",
                    "node-a",
                    "10.244.0.9",
                    serde_json::json!({ "metadata": { "deletionTimestamp": "2026-12-15T00:00:00Z" } }),
                ),
                ambient_pod(
                    "done-1",
                    "node-a",
                    "10.244.0.10",
                    serde_json::json!({ "status": { "phase": "Succeeded" } }),
                ),
                ambient_pod(
                    "failed-1",
                    "node-a",
                    "10.244.0.11",
                    serde_json::json!({ "status": { "phase": "Failed" } }),
                ),
            ],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert_eq!(ambient_names(&mesh, "node-a"), ["starting-1", "stopping-1"]);
        assert!(mesh.workloads.iter().all(|w| !w.ready));
    }

    /// Scenario: A pod labelled ambient without the wait container is not ambient
    #[test]
    fn a_pod_labelled_ambient_without_the_wait_container_is_not_ambient() {
        let objects = Objects {
            pods: vec![
                ambient_pod("admitted-1", "node-a", "10.244.0.12", serde_json::json!({})),
                // Labelled after admission: its own init container only.
                ambient_pod(
                    "relabelled-1",
                    "node-a",
                    "10.244.0.13",
                    serde_json::json!({ "spec": { "initContainers": [{ "name": "migrate" }] } }),
                ),
                // Created with the label where the ambient webhook did not run.
                ambient_pod(
                    "unadmitted-1",
                    "node-a",
                    "10.244.0.14",
                    serde_json::json!({ "spec": { "initContainers": null } }),
                ),
            ],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert_eq!(ambient_names(&mesh, "node-a"), ["admitted-1"]);
        let names: Vec<_> = mesh.workloads.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["admitted-1"], "the others are ordinary pods");
    }

    /// Scenario: Ambient pods with an IPv6 address are not served
    #[test]
    fn ambient_pods_with_an_ipv6_address_are_not_served() {
        let objects = Objects {
            pods: vec![
                ambient_pod(
                    "v4-1",
                    "node-a",
                    "10.244.0.15",
                    serde_json::json!({ "status": { "podIPs": [{ "ip": "10.244.0.15" }] } }),
                ),
                ambient_pod(
                    "dual-1",
                    "node-a",
                    "10.244.0.16",
                    serde_json::json!({ "status": { "podIPs": [{ "ip": "10.244.0.16" }, { "ip": "fd00:10:244::16" }] } }),
                ),
                ambient_pod(
                    "v6-1",
                    "node-a",
                    "fd00:10:244::17",
                    serde_json::json!({ "status": { "podIPs": [{ "ip": "fd00:10:244::17" }] } }),
                ),
            ],
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert_eq!(ambient_names(&mesh, "node-a"), ["v4-1"]);
        assert_eq!(mesh.workloads.len(), 1, "the others are not workloads");
    }

    /// Scenario: A pod whose wait container does not wait is not ambient
    #[test]
    fn a_pod_whose_wait_container_does_not_wait_is_not_ambient() {
        let wait = |patch: serde_json::Value| {
            let mut c = wait_container(PROXY_IMAGE);
            json_patch::merge(&mut c, &patch);
            serde_json::json!({ "spec": { "initContainers": [c] } })
        };
        let pods = [
            ("admitted-1", serde_json::json!({})),
            // Another tag or a digest of the proxy repository: an upgrade.
            (
                "older-1",
                wait(serde_json::json!({ "image": "ghcr.io/example/plexus-proxy:0.0.9" })),
            ),
            (
                "digest-1",
                wait(serde_json::json!({ "image": "ghcr.io/example/plexus-proxy@sha256:0123" })),
            ),
            (
                "other-image-1",
                wait(serde_json::json!({ "image": "ghcr.io/example/busybox:0.1.0" })),
            ),
            (
                "other-registry-1",
                wait(serde_json::json!({ "image": "evil.example/example/plexus-proxy:0.1.0" })),
            ),
            ("no-image-1", wait(serde_json::json!({ "image": null }))),
            (
                "command-1",
                wait(serde_json::json!({ "command": ["/bin/true"] })),
            ),
            (
                "help-1",
                wait(serde_json::json!({ "args": ["ambient-wait", "--help"] })),
            ),
            ("run-1", wait(serde_json::json!({ "args": ["run"] }))),
            ("no-args-1", wait(serde_json::json!({ "args": null }))),
            (
                "restartable-1",
                wait(serde_json::json!({ "restartPolicy": "Always" })),
            ),
            (
                "renamed-1",
                wait(serde_json::json!({ "name": "plexus-ambient-wait-2" })),
            ),
        ];
        let objects = Objects {
            pods: pods
                .into_iter()
                .enumerate()
                .map(|(i, (name, extra))| {
                    ambient_pod(name, "node-a", &format!("10.244.0.{}", 20 + i), extra)
                })
                .collect(),
            ..Default::default()
        };
        let mesh = build_mesh(&MeshSettings::default(), PROXY_IMAGE, &objects);
        assert_eq!(
            ambient_names(&mesh, "node-a"),
            ["admitted-1", "digest-1", "older-1"]
        );
        let names: Vec<_> = mesh.workloads.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(
            names,
            ["admitted-1", "digest-1", "older-1"],
            "the others are ordinary pods"
        );
    }
}
