//! Deltas between two complete proxy configs: what the control plane sends a
//! proxy that asks for them, and how the proxy rebuilds the complete config.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::v1::{
    Cluster, ConfigDelta, ExternalDestination, Listener, MeshEndpoint, OutboundService,
    ProxyConfig, RouteTable,
};

/// Key of a listener.
pub fn listener_key(l: &Listener) -> String {
    l.name.clone()
}

/// Key of a route table.
pub fn route_table_key(t: &RouteTable) -> String {
    t.name.clone()
}

/// Key of a cluster.
pub fn cluster_key(c: &Cluster) -> String {
    c.name.clone()
}

/// Key of an outbound service: `address:port`. The port has no colon, so the
/// key is unique for IPv6 addresses too.
pub fn outbound_service_key(s: &OutboundService) -> String {
    format!("{}:{}", s.address, s.port)
}

/// Key of a mesh endpoint: `address:port`.
pub fn mesh_endpoint_key(e: &MeshEndpoint) -> String {
    format!("{}:{}", e.address, e.port)
}

/// Key of an external destination: `host:port`.
pub fn external_destination_key(e: &ExternalDestination) -> String {
    format!("{}:{}", e.host, e.port)
}

/// Resources of `next` that are new or differ from `base`, and the keys of
/// those `base` has and `next` has not.
fn diff_list<T: PartialEq + Clone>(
    base: &[T],
    next: &[T],
    key: fn(&T) -> String,
) -> (Vec<T>, Vec<String>) {
    let old: HashMap<String, &T> = base.iter().map(|t| (key(t), t)).collect();
    let mut kept = HashSet::new();
    let mut changed = Vec::new();
    for t in next {
        let k = key(t);
        if old.get(&k) != Some(&t) {
            changed.push(t.clone());
        }
        kept.insert(k);
    }
    let mut removed: Vec<String> = old.into_keys().filter(|k| !kept.contains(k)).collect();
    removed.sort();
    (changed, removed)
}

/// `base` with `removed` taken out and `changed` put in, sorted by key.
fn apply_list<T: Clone>(
    what: &str,
    base: &[T],
    changed: &[T],
    removed: &[String],
    key: fn(&T) -> String,
) -> Result<Vec<T>, String> {
    let mut map: BTreeMap<String, T> = base.iter().map(|t| (key(t), t.clone())).collect();
    for k in removed {
        if map.remove(k).is_none() {
            return Err(format!("delta removes unknown {what} {k:?}"));
        }
    }
    let mut seen = HashSet::new();
    for t in changed {
        let k = key(t);
        if !seen.insert(k.clone()) {
            return Err(format!("delta changes {what} {k:?} twice"));
        }
        map.insert(k, t.clone());
    }
    Ok(map.into_values().collect())
}

fn sorted<T>(mut items: Vec<T>, key: fn(&T) -> String) -> Vec<T> {
    items.sort_by_cached_key(key);
    items
}

/// `cfg` with every resource list sorted by key and a missing inbound policy
/// replaced by the default one, as [`apply`] returns it. A config without an
/// inbound policy means the default one.
pub fn canonical(cfg: ProxyConfig) -> ProxyConfig {
    ProxyConfig {
        listeners: sorted(cfg.listeners, listener_key),
        route_tables: sorted(cfg.route_tables, route_table_key),
        clusters: sorted(cfg.clusters, cluster_key),
        outbound_services: sorted(cfg.outbound_services, outbound_service_key),
        mesh_endpoints: sorted(cfg.mesh_endpoints, mesh_endpoint_key),
        external_destinations: sorted(cfg.external_destinations, external_destination_key),
        inbound: Some(cfg.inbound.unwrap_or_default()),
        outbound_policy: cfg.outbound_policy,
        ambient_workloads: cfg.ambient_workloads,
    }
}

/// The delta that turns `base` (of version `base_version`) into `next`.
pub fn diff(base: &ProxyConfig, next: &ProxyConfig, base_version: &str) -> ConfigDelta {
    let (listeners, removed_listeners) = diff_list(&base.listeners, &next.listeners, listener_key);
    let (route_tables, removed_route_tables) =
        diff_list(&base.route_tables, &next.route_tables, route_table_key);
    let (clusters, removed_clusters) = diff_list(&base.clusters, &next.clusters, cluster_key);
    let (outbound_services, removed_outbound_services) = diff_list(
        &base.outbound_services,
        &next.outbound_services,
        outbound_service_key,
    );
    let (mesh_endpoints, removed_mesh_endpoints) = diff_list(
        &base.mesh_endpoints,
        &next.mesh_endpoints,
        mesh_endpoint_key,
    );
    let (external_destinations, removed_external_destinations) = diff_list(
        &base.external_destinations,
        &next.external_destinations,
        external_destination_key,
    );
    ConfigDelta {
        base_version: base_version.to_owned(),
        listeners,
        route_tables,
        clusters,
        outbound_services,
        mesh_endpoints,
        external_destinations,
        removed_listeners,
        removed_route_tables,
        removed_clusters,
        removed_outbound_services,
        removed_mesh_endpoints,
        removed_external_destinations,
        // A complete config without an inbound policy means the default one.
        inbound: (base.inbound.clone().unwrap_or_default()
            != next.inbound.clone().unwrap_or_default())
        .then(|| next.inbound.clone().unwrap_or_default()),
        outbound_policy: (base.outbound_policy != next.outbound_policy)
            .then_some(next.outbound_policy),
    }
}

/// The complete config `delta` makes of `base`, with lists sorted by key. The
/// caller checks that `base` is the config of `delta.base_version`.
pub fn apply(base: &ProxyConfig, delta: &ConfigDelta) -> Result<ProxyConfig, String> {
    Ok(ProxyConfig {
        listeners: apply_list(
            "listener",
            &base.listeners,
            &delta.listeners,
            &delta.removed_listeners,
            listener_key,
        )?,
        route_tables: apply_list(
            "route table",
            &base.route_tables,
            &delta.route_tables,
            &delta.removed_route_tables,
            route_table_key,
        )?,
        clusters: apply_list(
            "cluster",
            &base.clusters,
            &delta.clusters,
            &delta.removed_clusters,
            cluster_key,
        )?,
        outbound_services: apply_list(
            "outbound service",
            &base.outbound_services,
            &delta.outbound_services,
            &delta.removed_outbound_services,
            outbound_service_key,
        )?,
        mesh_endpoints: apply_list(
            "mesh endpoint",
            &base.mesh_endpoints,
            &delta.mesh_endpoints,
            &delta.removed_mesh_endpoints,
            mesh_endpoint_key,
        )?,
        external_destinations: apply_list(
            "external destination",
            &base.external_destinations,
            &delta.external_destinations,
            &delta.removed_external_destinations,
            external_destination_key,
        )?,
        inbound: Some(
            delta
                .inbound
                .clone()
                .or_else(|| base.inbound.clone())
                .unwrap_or_default(),
        ),
        outbound_policy: delta.outbound_policy.unwrap_or(base.outbound_policy),
        // Node streams, the only ones with workloads, never get deltas.
        ambient_workloads: base.ambient_workloads.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v1::{
        Endpoint, InboundPolicy, MtlsMode, OutboundPolicy, Protocol, VirtualHost, listener,
    };

    fn cluster(name: &str, ports: &[u32]) -> Cluster {
        Cluster {
            name: name.into(),
            endpoints: ports
                .iter()
                .map(|&port| Endpoint {
                    address: "10.0.0.1".into(),
                    port,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn config() -> ProxyConfig {
        ProxyConfig {
            listeners: vec![Listener {
                name: "out".into(),
                address: "127.0.0.1".into(),
                port: 15001,
                kind: Some(listener::Kind::OutboundCapture(Default::default())),
            }],
            route_tables: vec![RouteTable {
                name: "8080".into(),
                virtual_hosts: vec![VirtualHost {
                    name: "a".into(),
                    domains: vec!["a".into()],
                    routes: vec![],
                }],
            }],
            clusters: vec![cluster("b", &[80]), cluster("a", &[80])],
            outbound_services: vec![
                OutboundService {
                    address: "10.96.0.1".into(),
                    port: 8080,
                    protocol: Protocol::Http1.into(),
                    route_table: "8080".into(),
                    cluster: String::new(),
                },
                OutboundService {
                    address: "fd00::1".into(),
                    port: 5432,
                    protocol: Protocol::Tcp.into(),
                    route_table: String::new(),
                    cluster: "b".into(),
                },
            ],
            mesh_endpoints: vec![MeshEndpoint {
                address: "10.0.0.1".into(),
                port: 80,
                identities: vec!["spiffe://cluster.local/ns/demo/sa/a".into()],
            }],
            external_destinations: vec![ExternalDestination {
                host: "api.example.com".into(),
                port: 443,
                ..Default::default()
            }],
            inbound: Some(InboundPolicy {
                mtls_mode: MtlsMode::Strict.into(),
                trust_domain: "cluster.local".into(),
                ..Default::default()
            }),
            outbound_policy: OutboundPolicy::AllowAny.into(),
            ambient_workloads: Vec::new(),
        }
    }

    #[test]
    fn unchanged_configs_give_an_empty_delta() {
        let d = diff(&config(), &config(), "v1");
        assert_eq!(
            d,
            ConfigDelta {
                base_version: "v1".into(),
                ..Default::default()
            }
        );
        assert_eq!(apply(&config(), &d).unwrap(), canonical(config()));
    }

    #[test]
    fn a_delta_carries_only_changed_and_removed_resources() {
        let base = config();
        let mut next = config();
        next.clusters[0] = cluster("b", &[80, 81]);
        next.clusters.push(cluster("c", &[80]));
        next.outbound_services.remove(1);
        next.mesh_endpoints.clear();
        next.inbound.as_mut().unwrap().http_ports = vec![8080];
        next.outbound_policy = OutboundPolicy::RegistryOnly.into();
        let d = diff(&base, &next, "v1");
        assert_eq!(
            d.clusters,
            vec![cluster("b", &[80, 81]), cluster("c", &[80])]
        );
        assert_eq!(d.removed_outbound_services, vec!["fd00::1:5432"]);
        assert_eq!(d.removed_mesh_endpoints, vec!["10.0.0.1:80"]);
        assert!(d.listeners.is_empty() && d.route_tables.is_empty());
        assert!(d.outbound_services.is_empty() && d.external_destinations.is_empty());
        assert_eq!(d.inbound, next.inbound);
        assert_eq!(d.outbound_policy, Some(OutboundPolicy::RegistryOnly.into()));
        assert_eq!(apply(&base, &d).unwrap(), canonical(next));
    }

    #[test]
    fn deltas_round_trip_in_both_directions() {
        let a = config();
        let mut b = config();
        b.listeners.clear();
        b.route_tables[0].virtual_hosts.clear();
        b.external_destinations[0].port = 8443;
        b.inbound = None;
        for (from, to) in [(&a, &b), (&b, &a)] {
            let d = diff(from, to, "v");
            assert_eq!(apply(from, &d).unwrap(), canonical(to.clone()));
        }
    }

    #[test]
    fn invalid_deltas_are_refused() {
        let base = config();
        let unknown = ConfigDelta {
            removed_clusters: vec!["nope".into()],
            ..Default::default()
        };
        assert_eq!(
            apply(&base, &unknown).unwrap_err(),
            r#"delta removes unknown cluster "nope""#
        );
        let twice = ConfigDelta {
            clusters: vec![cluster("a", &[1]), cluster("a", &[2])],
            ..Default::default()
        };
        assert_eq!(
            apply(&base, &twice).unwrap_err(),
            r#"delta changes cluster "a" twice"#
        );
    }

    /// Generated configs: small key spaces so that two configs share some
    /// keys, every list in random order and keys unique within a list.
    mod generated {
        use super::*;
        use crate::v1::{HttpListener, Label, Route, RouteAction, WeightedCluster};
        use proptest::collection::{btree_map, vec};
        use proptest::prelude::*;
        use proptest::test_runner::Config;

        const NAMES: [&str; 4] = ["a", "b", "c", "d"];
        const ADDRESSES: [&str; 3] = ["10.0.0.1", "10.0.0.2", "fd00::1"];

        fn name() -> impl Strategy<Value = String> {
            proptest::sample::select(&NAMES[..]).prop_map(str::to_owned)
        }

        fn address_port() -> impl Strategy<Value = (String, u32)> {
            (proptest::sample::select(&ADDRESSES[..]), 1u32..4).prop_map(|(a, p)| (a.to_owned(), p))
        }

        fn listeners() -> impl Strategy<Value = Vec<Listener>> {
            btree_map(name(), (1u32..4, proptest::option::of(name())), 0..4).prop_map(|m| {
                m.into_iter()
                    .map(|(name, (port, table))| Listener {
                        address: "127.0.0.1".into(),
                        port: 15000 + port,
                        kind: Some(match table {
                            Some(route_table) => listener::Kind::Http(HttpListener { route_table }),
                            None => listener::Kind::OutboundCapture(Default::default()),
                        }),
                        name,
                    })
                    .collect()
            })
        }

        fn route_tables() -> impl Strategy<Value = Vec<RouteTable>> {
            btree_map(name(), vec((name(), name(), 0u32..3), 0..3), 0..4).prop_map(|m| {
                m.into_iter()
                    .map(|(name, hosts)| RouteTable {
                        name,
                        virtual_hosts: hosts
                            .into_iter()
                            .map(|(host, cluster, weight)| VirtualHost {
                                domains: vec![host.clone()],
                                name: host,
                                routes: vec![Route {
                                    r#match: None,
                                    action: Some(RouteAction {
                                        clusters: vec![WeightedCluster { cluster, weight }],
                                        ..Default::default()
                                    }),
                                }],
                            })
                            .collect(),
                    })
                    .collect()
            })
        }

        fn clusters() -> impl Strategy<Value = Vec<Cluster>> {
            btree_map(name(), (vec(address_port(), 0..3), 0i32..3), 0..4).prop_map(|m| {
                m.into_iter()
                    .map(|(name, (endpoints, lb))| Cluster {
                        name,
                        lb_policy: lb,
                        endpoints: endpoints
                            .into_iter()
                            .map(|(address, port)| Endpoint {
                                address,
                                port,
                                labels: vec![Label {
                                    key: "version".into(),
                                    value: format!("v{port}"),
                                }],
                                ..Default::default()
                            })
                            .collect(),
                        ..Default::default()
                    })
                    .collect()
            })
        }

        fn outbound_services() -> impl Strategy<Value = Vec<OutboundService>> {
            btree_map(address_port(), (any::<bool>(), name()), 0..4).prop_map(|m| {
                m.into_iter()
                    .map(|((address, port), (tcp, target))| OutboundService {
                        address,
                        port,
                        protocol: if tcp { Protocol::Tcp } else { Protocol::Http1 }.into(),
                        route_table: if tcp { String::new() } else { target.clone() },
                        cluster: if tcp { target } else { String::new() },
                    })
                    .collect()
            })
        }

        fn mesh_endpoints() -> impl Strategy<Value = Vec<MeshEndpoint>> {
            btree_map(address_port(), vec(name(), 1..3), 0..4).prop_map(|m| {
                m.into_iter()
                    .map(|((address, port), ids)| MeshEndpoint {
                        address,
                        port,
                        identities: ids
                            .into_iter()
                            .map(|sa| format!("spiffe://cluster.local/ns/demo/sa/{sa}"))
                            .collect(),
                    })
                    .collect()
            })
        }

        fn external_destinations() -> impl Strategy<Value = Vec<ExternalDestination>> {
            btree_map((name(), 1u32..4), proptest::option::of(name()), 0..4).prop_map(|m| {
                m.into_iter()
                    .map(|((host, port), gateway)| ExternalDestination {
                        host: format!("{host}.example.com"),
                        port: 440 + port,
                        gateway_cluster: gateway.unwrap_or_default(),
                        ..Default::default()
                    })
                    .collect()
            })
        }

        /// No inbound policy, the default one, or a STRICT one with HTTP ports.
        fn inbound() -> impl Strategy<Value = Option<InboundPolicy>> {
            prop_oneof![
                Just(None),
                Just(Some(InboundPolicy::default())),
                vec(1u32..4, 0..3).prop_map(|http_ports| Some(InboundPolicy {
                    mtls_mode: MtlsMode::Strict.into(),
                    trust_domain: "cluster.local".into(),
                    http_ports,
                    ..Default::default()
                })),
            ]
        }

        fn config() -> impl Strategy<Value = ProxyConfig> {
            (
                listeners().prop_shuffle(),
                route_tables().prop_shuffle(),
                clusters().prop_shuffle(),
                outbound_services().prop_shuffle(),
                mesh_endpoints().prop_shuffle(),
                external_destinations().prop_shuffle(),
                inbound(),
                0i32..2,
            )
                .prop_map(
                    |(
                        listeners,
                        route_tables,
                        clusters,
                        outbound_services,
                        mesh_endpoints,
                        external_destinations,
                        inbound,
                        outbound_policy,
                    )| ProxyConfig {
                        listeners,
                        route_tables,
                        clusters,
                        outbound_services,
                        mesh_endpoints,
                        external_destinations,
                        inbound,
                        outbound_policy,
                        ambient_workloads: Vec::new(),
                    },
                )
        }

        fn runner() -> Config {
            Config {
                cases: 512,
                failure_persistence: None,
                ..Config::default()
            }
        }

        proptest! {
            #![proptest_config(runner())]

            /// Scenario: Generated config pairs round trip
            #[test]
            fn generated_config_pairs_round_trip(base in config(), next in config()) {
                let d = diff(&base, &next, "v");
                prop_assert_eq!(apply(&base, &d).unwrap(), canonical(next.clone()));
                // A delta to the same config changes nothing.
                let same = diff(&next, &next, "v");
                prop_assert!(same.clusters.is_empty() && same.removed_clusters.is_empty());
                prop_assert_eq!(apply(&next, &same).unwrap(), canonical(next));
            }

            /// Scenario: Generated deltas with unknown removals are refused
            #[test]
            fn generated_deltas_with_unknown_removals_are_refused(
                base in config(),
                next in config(),
                missing in "[e-z]{1,3}",
            ) {
                let mut d = diff(&base, &next, "v");
                d.removed_clusters.push(missing.clone());
                let e = apply(&base, &d).unwrap_err();
                prop_assert_eq!(e, format!("delta removes unknown cluster {missing:?}"));
            }
        }
    }
}
