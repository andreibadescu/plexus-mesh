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

use crate::crd::{DestinationPolicy, TrafficRoute};
use crate::model::{AppProtocol, Endpoint, Mesh, MeshSettings, Named, Service, ServicePort};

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

/// Pure translation from Kubernetes objects to the mesh model.
pub fn build_mesh(
    settings: &MeshSettings,
    services: &[Arc<KubeService>],
    slices: &[Arc<EndpointSlice>],
    pods: &[Arc<Pod>],
    routes: &[Arc<TrafficRoute>],
    policies: &[Arc<DestinationPolicy>],
) -> Mesh {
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
                    mesh: pod.is_some_and(|p| has_sidecar(p)),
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
    let named = |name: String, ns: Option<String>| {
        (name, ns.unwrap_or_else(crate::model::default_namespace))
    };
    let mut mesh = Mesh {
        settings: settings.clone(),
        services: out,
        routes: routes
            .iter()
            .map(|r| {
                let (name, namespace) = named(r.name_any(), r.namespace());
                Named {
                    name,
                    namespace,
                    spec: r.spec.clone(),
                }
            })
            .collect(),
        policies: policies
            .iter()
            .map(|p| {
                let (name, namespace) = named(p.name_any(), p.namespace());
                Named {
                    name,
                    namespace,
                    spec: p.spec.clone(),
                }
            })
            .collect(),
        proxies: Vec::new(),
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
}

/// Watch the cluster and publish a new model after each burst of changes.
pub async fn run(
    client: Client,
    settings: MeshSettings,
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
    watch_into(Api::<DestinationPolicy>::all(client), w, notify.clone());
    let stores = Stores {
        services,
        slices,
        pods,
        routes,
        policies,
    };
    stores.services.wait_until_ready().await?;
    stores.slices.wait_until_ready().await?;
    stores.pods.wait_until_ready().await?;
    stores.routes.wait_until_ready().await?;
    stores.policies.wait_until_ready().await?;
    tracing::info!("kubernetes caches synced");
    loop {
        let mesh = build_mesh(
            &settings,
            &stores.services.state(),
            &stores.slices.state(),
            &stores.pods.state(),
            &stores.routes.state(),
            &stores.policies.state(),
        );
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
