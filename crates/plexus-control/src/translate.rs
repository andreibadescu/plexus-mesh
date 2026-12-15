//! Mesh model -> per-proxy `ProxyConfig`.

use std::collections::{BTreeMap, BTreeSet};

use plexus_api::v1 as pb;
use plexus_identity::SpiffeId;
use prost::Message;

use std::collections::BTreeMap as Labels;

use crate::crd::{self, AccessAction, HttpRule, LoadBalancer};
use crate::model::{
    AppProtocol, Mesh, MtlsMode, Named, OutboundPolicy, Service, ServicePort, parse_duration,
};

pub const OUTBOUND_CAPTURE_PORT: u32 = 15001;
pub const INBOUND_CAPTURE_PORT: u32 = 15006;

pub fn cluster_name(port: u16, subset: &str, fqdn: &str) -> String {
    format!("outbound|{port}|{subset}|{fqdn}")
}

pub fn route_table_name(port: u16) -> String {
    format!("outbound|{port}")
}

pub fn gateway_route_table_name(port: u16) -> String {
    format!("gateway|{port}")
}

/// Cluster of the pods of the egress gateway `namespace/name`.
pub fn egress_cluster_name(namespace: &str, name: &str) -> String {
    format!("egress|{namespace}/{name}")
}

/// Stable version string for a config: the first 128 bits of the SHA-256
/// digest of its encoding, in hex.
pub fn version(cfg: &pb::ProxyConfig) -> String {
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &cfg.encode_to_vec());
    digest.as_ref()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn proto(p: AppProtocol) -> pb::Protocol {
    match p {
        AppProtocol::Http => pb::Protocol::Http1,
        AppProtocol::Http2 => pb::Protocol::Http2,
        AppProtocol::Tcp => pb::Protocol::Tcp,
    }
}

fn ms(s: Option<&String>, what: &str) -> u32 {
    s.and_then(|v| match parse_duration(v) {
        Ok(d) => Some(u32::try_from(d.as_millis()).unwrap_or(u32::MAX)),
        Err(e) => {
            tracing::warn!("ignoring {what}: {e}");
            None
        }
    })
    .unwrap_or(0)
}

fn build_cluster(
    mesh: &Mesh,
    svc: &Service,
    sp: &ServicePort,
    policy: Option<&Named<crd::DestinationPolicySpec>>,
    subset: Option<&crd::Subset>,
) -> pb::Cluster {
    let fqdn = svc.fqdn(&mesh.settings.cluster_domain);
    let p = policy.map(|p| &p.spec);
    let endpoints = svc
        .endpoints
        .iter()
        .filter(|e| subset.is_none_or(|s| s.labels.iter().all(|(k, v)| e.labels.get(k) == Some(v))))
        .map(|e| pb::Endpoint {
            address: e.address.to_string(),
            port: u32::from(e.target_port(sp)),
            identities: match (&e.service_account, e.mesh) {
                (Some(sa), true) => {
                    vec![SpiffeId::new(&mesh.settings.trust_domain, &svc.namespace, sa).to_string()]
                }
                _ => Vec::new(),
            },
            labels: e
                .labels
                .iter()
                .map(|(k, v)| pb::Label {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
        })
        .collect();
    let pool = p.and_then(|p| p.connection_pool.as_ref());
    pb::Cluster {
        name: cluster_name(sp.port, subset.map_or("", |s| s.name.as_str()), &fqdn),
        protocol: proto(sp.protocol).into(),
        lb_policy: match p.and_then(|p| p.load_balancer) {
            Some(LoadBalancer::LeastRequest) => pb::LbPolicy::LeastRequest,
            Some(LoadBalancer::Random) => pb::LbPolicy::Random,
            _ => pb::LbPolicy::RoundRobin,
        }
        .into(),
        endpoints,
        connect_timeout_ms: ms(
            pool.and_then(|c| c.connect_timeout.as_ref()),
            "connectTimeout",
        ),
        circuit_breaker: pool.map(|c| pb::CircuitBreaker {
            max_connections: c.max_connections,
            max_pending_requests: c.max_pending_requests,
            max_requests: c.max_requests,
        }),
        outlier_detection: p.and_then(|p| p.outlier_detection.as_ref()).map(|o| {
            pb::OutlierDetection {
                consecutive_errors: o.consecutive_errors,
                base_ejection_ms: ms(o.base_ejection_time.as_ref(), "baseEjectionTime"),
                max_ejection_percent: o.max_ejection_percent.unwrap_or(0),
            }
        }),
    }
}

fn pb_match(m: Option<&crd::HttpMatch>) -> pb::RouteMatch {
    let Some(m) = m else {
        return pb::RouteMatch {
            path: Some(pb::route_match::Path::Prefix("/".into())),
            headers: vec![],
        };
    };
    pb::RouteMatch {
        path: Some(match m.path.as_ref().map(|p| (&p.exact, &p.prefix)) {
            Some((Some(exact), _)) => pb::route_match::Path::Exact(exact.clone()),
            Some((None, Some(prefix))) => pb::route_match::Path::Prefix(prefix.clone()),
            _ => pb::route_match::Path::Prefix("/".into()),
        }),
        headers: m
            .headers
            .iter()
            .map(|(name, h)| pb::HeaderMatch {
                name: name.clone(),
                value: Some(match &h.exact {
                    Some(v) => pb::header_match::Value::Exact(v.clone()),
                    None => pb::header_match::Value::Present(true),
                }),
            })
            .collect(),
    }
}

fn rule_action(
    mesh: &Mesh,
    ns: &str,
    rule: &HttpRule,
    port: u16,
    clusters: &BTreeSet<String>,
) -> Result<pb::RouteAction, String> {
    let mut weighted = Vec::new();
    for d in &rule.route {
        let svc = mesh
            .resolve(&d.host, ns)
            .ok_or_else(|| format!("unknown host {:?}", d.host))?;
        let dport = d.port.unwrap_or_else(|| {
            if svc.ports.iter().any(|p| p.port == port) {
                port
            } else {
                svc.ports.first().map_or(port, |p| p.port)
            }
        });
        let name = cluster_name(
            dport,
            d.subset.as_deref().unwrap_or(""),
            &svc.fqdn(&mesh.settings.cluster_domain),
        );
        if !clusters.contains(&name) {
            return Err(format!("unknown subset or port for {:?}", d.host));
        }
        let weight = d.weight.unwrap_or(1);
        if weight > 0 {
            weighted.push(pb::WeightedCluster {
                cluster: name,
                weight,
            });
        }
    }
    if weighted.is_empty() {
        return Err("no destination with a positive weight".into());
    }
    let parse = |s: Option<&String>| -> Result<u32, String> {
        s.map(|v| parse_duration(v).map(|d| u32::try_from(d.as_millis()).unwrap_or(u32::MAX)))
            .transpose()
            .map(Option::unwrap_or_default)
    };
    Ok(pb::RouteAction {
        clusters: weighted,
        timeout_ms: parse(rule.timeout.as_ref())?,
        retry: rule
            .retries
            .as_ref()
            .map(|r| {
                Ok::<_, String>(pb::RetryPolicy {
                    attempts: r.attempts,
                    per_try_timeout_ms: parse(r.per_try_timeout.as_ref())?,
                    retry_on: r
                        .retry_on
                        .as_deref()
                        .unwrap_or("5xx")
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect(),
                })
            })
            .transpose()?,
    })
}

fn virtual_host(
    mesh: &Mesh,
    svc: &Service,
    sp: &ServicePort,
    clusters: &BTreeSet<String>,
) -> pb::VirtualHost {
    let fqdn = svc.fqdn(&mesh.settings.cluster_domain);
    let mut names = vec![
        svc.name.clone(),
        format!("{}.{}", svc.name, svc.namespace),
        format!("{}.{}.svc", svc.name, svc.namespace),
        fqdn.clone(),
    ];
    if let Some(vip) = svc.vip {
        names.push(vip.to_string());
    }
    let domains = names
        .iter()
        .flat_map(|n| [n.clone(), format!("{n}:{}", sp.port)])
        .collect();

    // Routes bound to gateways do not apply inside the mesh.
    let traffic_route = mesh.routes.iter().find(|r| {
        r.spec.gateways.is_empty()
            && r.spec.hosts.iter().any(|h| {
                mesh.resolve(h, &r.namespace)
                    .is_some_and(|s| s.name == svc.name && s.namespace == svc.namespace)
            })
    });
    let mut routes = traffic_route
        .map(|tr| rule_routes(mesh, tr, sp.port, clusters))
        .unwrap_or_default();
    routes.push(pb::Route {
        r#match: Some(pb_match(None)),
        action: Some(pb::RouteAction {
            clusters: vec![pb::WeightedCluster {
                cluster: cluster_name(sp.port, "", &fqdn),
                weight: 1,
            }],
            ..Default::default()
        }),
    });
    pb::VirtualHost {
        name: format!("{fqdn}:{}", sp.port),
        domains,
        routes,
    }
}

/// The route's rules as routes; rules whose destinations do not resolve are
/// skipped. Destinations default to port `port` when the service has it, else
/// to the service's first port.
fn rule_routes(
    mesh: &Mesh,
    tr: &Named<crd::TrafficRouteSpec>,
    port: u16,
    clusters: &BTreeSet<String>,
) -> Vec<pb::Route> {
    let mut routes = Vec::new();
    for (i, rule) in tr.spec.http.iter().enumerate() {
        match rule_action(mesh, &tr.namespace, rule, port, clusters) {
            Ok(action) => {
                let matches: Vec<Option<&crd::HttpMatch>> = if rule.matches.is_empty() {
                    vec![None]
                } else {
                    rule.matches.iter().map(Some).collect()
                };
                for m in matches {
                    routes.push(pb::Route {
                        r#match: Some(pb_match(m)),
                        action: Some(action.clone()),
                    });
                }
            }
            Err(e) => {
                tracing::warn!(route = %format!("{}/{}", tr.namespace, tr.name), rule = i, "skipping rule: {e}")
            }
        }
    }
    routes
}

/// Whether `route` lists `gw` in its `gateways`.
fn binds(route: &Named<crd::TrafficRouteSpec>, gw: &Named<crd::GatewaySpec>) -> bool {
    route.spec.gateways.iter().any(|g| match g.split_once('/') {
        Some((ns, name)) => ns == gw.namespace && name == gw.name,
        None => route.namespace == gw.namespace && *g == gw.name,
    })
}

/// Whether `gw` admits routes from namespace `ns`.
fn admits(gw: &Named<crd::GatewaySpec>, ns: &str) -> bool {
    ns == gw.namespace || gw.spec.route_namespaces.iter().any(|n| n == "*" || n == ns)
}

/// Whether a listener with `hosts` serves the route host `host` (both lowercase).
fn serves(hosts: &[String], host: &str) -> bool {
    hosts.is_empty()
        || hosts.iter().any(|l| {
            let l = l.to_ascii_lowercase();
            l == "*"
                || l == host
                || l.strip_prefix('*').is_some_and(|suffix| {
                    suffix.starts_with('.') && host.len() > suffix.len() && host.ends_with(suffix)
                })
        })
}

/// Listeners and route tables for a gateway proxy: one listener per port of the
/// Gateways in its namespace that select it, in name order, and the first
/// `EGRESS` listener of each.
fn gateway_config(
    mesh: &Mesh,
    namespace: &str,
    labels: &Labels<String, String>,
    clusters: &BTreeSet<String>,
    registry: &[External<'_>],
) -> (Vec<pb::Listener>, Vec<pb::RouteTable>) {
    let mut listeners = Vec::new();
    let mut tables = Vec::new();
    let mut ports = BTreeSet::new();
    let selected = mesh
        .gateways
        .iter()
        .filter(|g| g.namespace == namespace && g.spec.selector.matches(labels));
    for gw in selected {
        let gw_name = format!("{}/{}", gw.namespace, gw.name);
        let mut egress_seen = false;
        for l in &gw.spec.listeners {
            let tls_credential = match (l.protocol, &l.tls) {
                (crd::GatewayProtocol::Http | crd::GatewayProtocol::Egress, _) => String::new(),
                (crd::GatewayProtocol::Https, Some(t))
                    if plexus_api::valid_credential_name(&t.credential_name) =>
                {
                    t.credential_name.clone()
                }
                (crd::GatewayProtocol::Https, _) => {
                    tracing::warn!(gateway = %gw_name, listener = %l.name, "skipping HTTPS listener without a valid credential name");
                    continue;
                }
            };
            if l.protocol == crd::GatewayProtocol::Egress {
                if egress_seen {
                    tracing::warn!(gateway = %gw_name, listener = %l.name, "skipping listener: only the first EGRESS listener is used");
                    continue;
                }
                egress_seen = true;
            }
            if l.port == 0 || !ports.insert(l.port) {
                tracing::warn!(gateway = %gw_name, listener = %l.name, port = l.port, "skipping listener: port already in use");
                continue;
            }
            if l.protocol == crd::GatewayProtocol::Egress {
                let destinations = registry
                    .iter()
                    .filter(|e| {
                        e.gateway
                            .as_ref()
                            .is_some_and(|(ns, name)| *ns == gw.namespace && *name == gw.name)
                            && admits(gw, &e.service.namespace)
                            && serves(&l.hosts, &e.host)
                    })
                    .map(|e| e.destination(None))
                    .collect();
                listeners.push(pb::Listener {
                    name: format!("{}/{}", gw.name, l.name),
                    address: "0.0.0.0".into(),
                    port: u32::from(l.port),
                    kind: Some(pb::listener::Kind::Egress(pb::EgressListener {
                        destinations,
                    })),
                });
                continue;
            }
            let mut hosts = BTreeSet::new();
            let mut virtual_hosts = Vec::new();
            for tr in mesh
                .routes
                .iter()
                .filter(|r| binds(r, gw) && admits(gw, &r.namespace))
            {
                for host in &tr.spec.hosts {
                    let host = host.to_ascii_lowercase();
                    if !serves(&l.hosts, &host) {
                        continue;
                    }
                    if !hosts.insert(host.clone()) {
                        tracing::warn!(gateway = %gw_name, route = %format!("{}/{}", tr.namespace, tr.name), %host, "skipping host: an earlier route serves it");
                        continue;
                    }
                    virtual_hosts.push(pb::VirtualHost {
                        name: host.clone(),
                        domains: vec![host],
                        routes: rule_routes(mesh, tr, 0, clusters),
                    });
                }
            }
            let route_table = gateway_route_table_name(l.port);
            listeners.push(pb::Listener {
                name: format!("{}/{}", gw.name, l.name),
                address: "0.0.0.0".into(),
                port: u32::from(l.port),
                kind: Some(pb::listener::Kind::Gateway(pb::GatewayListener {
                    route_table: route_table.clone(),
                    tls_credential,
                })),
            });
            tables.push(pb::RouteTable {
                name: route_table,
                virtual_hosts,
            });
        }
    }
    (listeners, tables)
}

/// Whether `host` is a lowercase DNS name: labels of letters, digits and `-`,
/// not starting or ending with `-`, without a trailing dot.
fn is_dns_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// One host and port of an ExternalService.
#[derive(Debug)]
struct External<'a> {
    service: &'a Named<crd::ExternalServiceSpec>,
    host: String,
    port: u16,
    protocol: crd::ExternalProtocol,
    /// The egress gateway as namespace and name.
    gateway: Option<(String, String)>,
}

impl External<'_> {
    fn destination(&self, gateway_cluster: Option<String>) -> pb::ExternalDestination {
        pb::ExternalDestination {
            host: self.host.clone(),
            port: u32::from(self.port),
            protocol: match self.protocol {
                crd::ExternalProtocol::Http => pb::ExternalProtocol::Http,
                crd::ExternalProtocol::Tls => pb::ExternalProtocol::Tls,
            }
            .into(),
            addresses: self.service.spec.addresses.clone(),
            gateway_cluster: gateway_cluster.unwrap_or_default(),
        }
    }
}

/// Every external host and port, each from the first ExternalService in
/// namespace and name order that lists it. Hosts that are not DNS names and
/// services with an address that is not an IP address are skipped.
fn external_registry(mesh: &Mesh) -> Vec<External<'_>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for es in &mesh.external_services {
        let es_name = format!("{}/{}", es.namespace, es.name);
        if let Some(a) = es
            .spec
            .addresses
            .iter()
            .find(|a| a.parse::<std::net::IpAddr>().is_err())
        {
            tracing::warn!(external_service = %es_name, address = %a, "skipping service: address is not an IP address");
            continue;
        }
        let gateway = es
            .spec
            .egress_gateway
            .as_ref()
            .map(|g| match g.split_once('/') {
                Some((ns, name)) => (ns.to_owned(), name.to_owned()),
                None => (es.namespace.clone(), g.clone()),
            });
        for host in &es.spec.hosts {
            let host = host.to_ascii_lowercase();
            if !is_dns_name(&host) {
                tracing::warn!(external_service = %es_name, %host, "skipping host: not a DNS name");
                continue;
            }
            for p in &es.spec.ports {
                if p.port == 0 || !seen.insert((host.clone(), p.port)) {
                    tracing::warn!(external_service = %es_name, %host, port = p.port, "skipping port: invalid or already registered");
                    continue;
                }
                out.push(External {
                    service: es,
                    host: host.clone(),
                    port: p.port,
                    protocol: p.protocol,
                    gateway: gateway.clone(),
                });
            }
        }
    }
    out
}

/// The cluster of an egress gateway: its ready gateway pods, at the port of
/// its first `EGRESS` listener, with their SPIFFE IDs. Empty when the Gateway
/// or the listener is missing, so traffic for it is closed, never sent directly.
fn egress_cluster(mesh: &Mesh, namespace: &str, name: &str) -> pb::Cluster {
    let gw = mesh
        .gateways
        .iter()
        .find(|g| g.namespace == namespace && g.name == name);
    let port = gw.and_then(|g| {
        g.spec
            .listeners
            .iter()
            .find(|l| l.protocol == crd::GatewayProtocol::Egress && l.port > 0)
            .map(|l| l.port)
    });
    let mut endpoints = Vec::new();
    if let (Some(gw), Some(port)) = (gw, port) {
        for w in mesh.workloads.iter().filter(|w| {
            w.gateway && w.ready && w.namespace == namespace && gw.spec.selector.matches(&w.labels)
        }) {
            let (Some(address), Some(sa)) = (w.address, &w.service_account) else {
                continue;
            };
            endpoints.push(pb::Endpoint {
                address: address.to_string(),
                port: u32::from(port),
                identities: vec![
                    SpiffeId::new(&mesh.settings.trust_domain, namespace, sa).to_string(),
                ],
                labels: Vec::new(),
            });
        }
    }
    endpoints.sort_by(|a, b| (&a.address, a.port).cmp(&(&b.address, b.port)));
    pb::Cluster {
        name: egress_cluster_name(namespace, name),
        protocol: pb::Protocol::Tcp.into(),
        lb_policy: pb::LbPolicy::RoundRobin.into(),
        endpoints,
        ..Default::default()
    }
}

/// Whether `node` is a gateway: its local proxy entry says so, or its bound pod
/// is annotated as one.
fn is_gateway(mesh: &Mesh, node: &pb::Node) -> bool {
    match local_proxy(mesh, node) {
        Some(p) => p.gateway,
        None => bound_workload(mesh, node).is_some_and(|w| w.gateway),
    }
}

/// Labels of the workload behind `node`: a local proxy's declared labels, or
/// the labels of its pod.
pub fn workload_labels(mesh: &Mesh, node: &pb::Node) -> Labels<String, String> {
    if let Some(p) = local_proxy(mesh, node) {
        return p.labels.clone();
    }
    bound_workload(mesh, node)
        .map(|w| w.labels.clone())
        .unwrap_or_default()
}

/// The meshed pod behind `node`. The pod name comes from the proxy, so it only
/// counts when the pod runs as the service account the proxy authenticated with.
fn bound_workload<'a>(mesh: &'a Mesh, node: &pb::Node) -> Option<&'a crate::model::Workload> {
    mesh.workloads.iter().find(|w| {
        w.namespace == node.namespace
            && w.name == node.pod_name
            && w.service_account.as_deref() == Some(node.service_account.as_str())
    })
}

/// Workload ports that carry HTTP: the target ports of a local proxy's HTTP
/// inbound listeners, or the pod ports that only HTTP Service ports target.
pub fn http_ports_for(mesh: &Mesh, node: &pb::Node) -> Vec<u32> {
    if let Some(local) = local_proxy(mesh, node) {
        let ports: BTreeSet<u32> = local
            .inbound
            .iter()
            .filter(|i| i.protocol.is_http())
            .map(|i| u32::from(i.target_port))
            .collect();
        return ports.into_iter().collect();
    }
    let Some(addr) = bound_workload(mesh, node).and_then(|w| w.address) else {
        return Vec::new();
    };
    let mut http: BTreeMap<u16, bool> = BTreeMap::new();
    for svc in mesh
        .services
        .iter()
        .filter(|s| s.namespace == node.namespace)
    {
        for e in svc.endpoints.iter().filter(|e| e.address == addr) {
            for sp in &svc.ports {
                *http.entry(e.target_port(sp)).or_insert(true) &= sp.protocol.is_http();
            }
        }
    }
    http.into_iter()
        .filter(|(_, is_http)| *is_http)
        .map(|(port, _)| u32::from(port))
        .collect()
}

/// JWT issuers of the JwtPolicy objects selecting the workload: its namespace's,
/// then the root namespace's, each in name order. Issuers with an invalid key set
/// are dropped; the first policy that names an issuer wins, so a namespace policy
/// overrides a root one.
pub fn jwt_issuers_for(
    mesh: &Mesh,
    namespace: &str,
    labels: &Labels<String, String>,
) -> Vec<pb::JwtIssuer> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let root = mesh.settings.root_namespace.as_str();
    let selected = mesh
        .jwt_policies
        .iter()
        .filter(|p| p.namespace == namespace && p.spec.selector.matches(labels))
        .chain(mesh.jwt_policies.iter().filter(|p| {
            namespace != root && p.namespace == root && p.spec.selector.matches(labels)
        }));
    for p in selected {
        for i in &p.spec.issuers {
            if let Err(e) = plexus_identity::jwt::Issuer::new(&i.issuer, &i.audiences, &i.jwks) {
                tracing::warn!(policy = %format!("{}/{}", p.namespace, p.name), issuer = %i.issuer, "skipping issuer: {e}");
                continue;
            }
            if seen.insert(i.issuer.clone()) {
                out.push(pb::JwtIssuer {
                    issuer: i.issuer.clone(),
                    audiences: i.audiences.clone(),
                    jwks: i.jwks.clone(),
                    allow_missing_expiry: i.allow_missing_expiry,
                });
            }
        }
    }
    out
}

/// The local proxy entry for `node`, honouring its optional service account.
fn local_proxy<'a>(mesh: &'a Mesh, node: &pb::Node) -> Option<&'a crate::model::LocalProxy> {
    mesh.proxies.iter().find(|p| {
        p.id == node.id
            && p.namespace == node.namespace
            && p.service_account
                .as_deref()
                .is_none_or(|sa| sa == node.service_account)
    })
}

/// The most specific mTLS mode: workload policy, namespace policy, root
/// namespace policy, then the mesh default.
pub fn mtls_mode_for(mesh: &Mesh, namespace: &str, labels: &Labels<String, String>) -> MtlsMode {
    fn in_ns<'a>(
        mesh: &'a Mesh,
        ns: &'a str,
    ) -> impl Iterator<Item = &'a Named<crd::MtlsPolicySpec>> + 'a {
        mesh.mtls_policies.iter().filter(move |p| p.namespace == ns)
    }
    let in_ns = |ns| in_ns(mesh, ns);
    in_ns(namespace)
        .find(|p| !p.spec.selector.is_empty() && p.spec.selector.matches(labels))
        .or_else(|| in_ns(namespace).find(|p| p.spec.selector.is_empty()))
        .or_else(|| in_ns(&mesh.settings.root_namespace).find(|p| p.spec.selector.is_empty()))
        .map_or(mesh.settings.mtls_mode, |p| p.spec.mode)
}

/// Access policies selecting the workload: its namespace's and the root namespace's.
pub fn access_policies_for(
    mesh: &Mesh,
    namespace: &str,
    labels: &Labels<String, String>,
) -> Vec<pb::AccessPolicy> {
    mesh.access_policies
        .iter()
        .filter(|p| p.namespace == namespace || p.namespace == mesh.settings.root_namespace)
        .filter(|p| p.spec.selector.matches(labels))
        .map(|p| pb::AccessPolicy {
            name: format!("{}/{}", p.namespace, p.name),
            action: match p.spec.action {
                AccessAction::Allow => pb::AccessAction::Allow,
                AccessAction::Deny => pb::AccessAction::Deny,
            }
            .into(),
            rules: p
                .spec
                .rules
                .iter()
                .map(|r| pb::AccessRule {
                    from: r
                        .from
                        .iter()
                        .map(|s| pb::AccessSource {
                            principals: s.principals.clone(),
                            namespaces: s.namespaces.clone(),
                            request_principals: s.request_principals.clone(),
                        })
                        .collect(),
                    ports: r.ports.iter().map(|p| u32::from(*p)).collect(),
                    methods: r.methods.iter().map(|m| m.to_ascii_uppercase()).collect(),
                    paths: r.paths.clone(),
                    headers: r
                        .headers
                        .iter()
                        .map(|(name, values)| pb::HeaderCondition {
                            name: name.to_ascii_lowercase(),
                            values: values.clone(),
                        })
                        .collect(),
                    hosts: r.hosts.iter().map(|h| h.to_ascii_lowercase()).collect(),
                })
                .collect(),
        })
        .collect()
}

/// The ProxyScope that applies to the sidecar `node`: the first in name order
/// in its namespace whose selector selects it, else the first there without a
/// selector, else the first without a selector in the root namespace. Gateways
/// have none.
pub fn scope_for<'a>(mesh: &'a Mesh, node: &pb::Node) -> Option<&'a Named<crd::ProxyScopeSpec>> {
    if is_gateway(mesh, node) {
        return None;
    }
    let labels = workload_labels(mesh, node);
    let in_ns = |ns: &str| {
        let ns = ns.to_owned();
        mesh.proxy_scopes.iter().filter(move |s| s.namespace == ns)
    };
    in_ns(&node.namespace)
        .find(|s| !s.spec.selector.is_empty() && s.spec.selector.matches(&labels))
        .or_else(|| in_ns(&node.namespace).find(|s| s.spec.selector.is_empty()))
        .or_else(|| in_ns(&mesh.settings.root_namespace).find(|s| s.spec.selector.is_empty()))
}

/// The `namespace/host` entries of a scope as (namespace, host) pairs, with
/// `.` replaced by `proxy_namespace` and hosts in lowercase. Invalid entries
/// are skipped.
fn scope_entries(
    scope: &Named<crd::ProxyScopeSpec>,
    proxy_namespace: &str,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in &scope.spec.hosts {
        match entry.split_once('/') {
            Some((ns, host)) if !ns.is_empty() && !host.is_empty() && !host.contains('/') => {
                let ns = if ns == "." { proxy_namespace } else { ns };
                out.push((ns.to_owned(), host.to_ascii_lowercase()));
            }
            _ => {
                tracing::warn!(scope = %format!("{}/{}", scope.namespace, scope.name), %entry, "skipping scope entry: expected namespace/host");
            }
        }
    }
    out
}

/// Whether the scope entries list `host` (a service name or an external host)
/// in `namespace`.
fn in_scope(entries: &[(String, String)], namespace: &str, host: &str) -> bool {
    entries.iter().any(|(ns, pattern)| {
        (ns == "*" || ns == namespace)
            && (pattern == "*"
                || pattern == host
                || pattern.strip_prefix('*').is_some_and(|suffix| {
                    suffix.starts_with('.') && host.len() > suffix.len() && host.ends_with(suffix)
                }))
    })
}

/// Clusters that the config's route tables, service addresses, listeners and
/// external destinations name.
fn referenced_clusters(
    listeners: &[pb::Listener],
    route_tables: &[pb::RouteTable],
    outbound: &[pb::OutboundService],
    external: &[pb::ExternalDestination],
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for t in route_tables {
        for vh in &t.virtual_hosts {
            for r in &vh.routes {
                for c in r.action.iter().flat_map(|a| &a.clusters) {
                    names.insert(c.cluster.clone());
                }
            }
        }
    }
    for s in outbound {
        names.insert(s.cluster.clone());
    }
    for l in listeners {
        if let Some(pb::listener::Kind::Tcp(t)) = &l.kind {
            names.insert(t.cluster.clone());
        }
    }
    for e in external {
        names.insert(e.gateway_cluster.clone());
    }
    names.remove("");
    names
}

/// The complete config for the proxy described by `node`.
/// The service account node proxies run as, in the root namespace.
pub const NODE_PROXY_SERVICE_ACCOUNT: &str = "plexus-node";

/// The ambient pods on `node_name` that have an address and a service account.
pub fn ambient_workloads<'a>(
    mesh: &'a Mesh,
    node_name: &'a str,
) -> impl Iterator<Item = &'a crate::model::Workload> + 'a {
    mesh.workloads.iter().filter(move |w| {
        w.ambient
            && w.node.as_deref() == Some(node_name)
            && w.address.is_some()
            && w.service_account
                .as_deref()
                .is_some_and(|sa| !sa.is_empty())
    })
}

/// The ambient pod `namespace/pod` on `node_name`.
pub fn ambient_workload<'a>(
    mesh: &'a Mesh,
    node_name: &'a str,
    namespace: &str,
    pod: &str,
) -> Option<&'a crate::model::Workload> {
    ambient_workloads(mesh, node_name).find(|w| w.namespace == namespace && w.name == pod)
}

/// A node stream's config: the node's ambient workloads, in namespace and
/// name order.
fn node_config(mesh: &Mesh, node_name: &str) -> pb::ProxyConfig {
    pb::ProxyConfig {
        ambient_workloads: ambient_workloads(mesh, node_name)
            .map(|w| pb::AmbientWorkload {
                namespace: w.namespace.clone(),
                pod_name: w.name.clone(),
                address: w.address.map(|a| a.to_string()).unwrap_or_default(),
                service_account: w.service_account.clone().unwrap_or_default(),
            })
            .collect(),
        ..Default::default()
    }
}

/// The config of `node`. Ambient workloads get an L4 config: no listeners or
/// route tables, every service port as TCP, nothing checked per request.
pub fn proxy_config(mesh: &Mesh, node: &pb::Node) -> pb::ProxyConfig {
    if node.role() == pb::ProxyRole::Node {
        return node_config(mesh, &node.node_name);
    }
    let l4 = node.role() == pb::ProxyRole::AmbientWorkload;
    let namespace = node.namespace.as_str();
    let labels = workload_labels(mesh, node);
    let mut clusters = BTreeMap::new();
    // The cluster names of each service, in the order of `mesh.services`.
    let mut service_clusters: Vec<Vec<String>> = Vec::with_capacity(mesh.services.len());
    for svc in &mesh.services {
        let policy = mesh.policy_for(svc);
        let mut own = Vec::new();
        for sp in &svc.ports {
            let c = build_cluster(mesh, svc, sp, policy, None);
            own.push(c.name.clone());
            clusters.insert(c.name.clone(), c);
            for subset in policy.iter().flat_map(|p| p.spec.subsets.iter()) {
                let c = build_cluster(mesh, svc, sp, policy, Some(subset));
                own.push(c.name.clone());
                clusters.insert(c.name.clone(), c);
            }
        }
        service_clusters.push(own);
    }
    let names: BTreeSet<String> = clusters.keys().cloned().collect();

    // `None` when no scope applies: the whole mesh.
    let scope = scope_for(mesh, node).map(|s| scope_entries(s, namespace));
    let wanted = |ns: &str, host: &str| scope.as_ref().is_none_or(|e| in_scope(e, ns, host));

    let registry = external_registry(mesh);
    let mut external_destinations = Vec::new();
    for e in registry
        .iter()
        .filter(|e| wanted(&e.service.namespace, &e.host))
    {
        let gateway_cluster = e.gateway.as_ref().map(|(ns, name)| {
            let c = egress_cluster(mesh, ns, name);
            let cluster = c.name.clone();
            clusters.entry(c.name.clone()).or_insert(c);
            cluster
        });
        external_destinations.push(e.destination(gateway_cluster));
    }

    let mut tables: BTreeMap<u16, Vec<pb::VirtualHost>> = BTreeMap::new();
    let mut outbound = Vec::new();
    for svc in mesh
        .services
        .iter()
        .filter(|s| wanted(&s.namespace, &s.name))
    {
        let fqdn = svc.fqdn(&mesh.settings.cluster_domain);
        for sp in &svc.ports {
            let http = sp.protocol.is_http() && !l4;
            if http {
                tables
                    .entry(sp.port)
                    .or_default()
                    .push(virtual_host(mesh, svc, sp, &names));
            }
            if let Some(vip) = svc.vip {
                let (protocol, route_table, cluster) = if http {
                    (proto(sp.protocol), route_table_name(sp.port), String::new())
                } else {
                    (
                        pb::Protocol::Tcp,
                        String::new(),
                        cluster_name(sp.port, "", &fqdn),
                    )
                };
                outbound.push(pb::OutboundService {
                    address: vip.to_string(),
                    port: u32::from(sp.port),
                    protocol: protocol.into(),
                    route_table,
                    cluster,
                });
            }
        }
    }
    outbound.sort_by(|a, b| (&a.address, a.port).cmp(&(&b.address, b.port)));

    let gateway = !l4 && is_gateway(mesh, node);
    let mut listeners = Vec::new();
    // Without iptables, a gateway's inbound capture listener would forward to itself.
    if mesh.settings.capture && !gateway && !l4 {
        listeners.push(pb::Listener {
            name: "outbound".into(),
            address: "0.0.0.0".into(),
            port: OUTBOUND_CAPTURE_PORT,
            kind: Some(pb::listener::Kind::OutboundCapture(
                pb::OutboundCaptureListener::default(),
            )),
        });
        listeners.push(pb::Listener {
            name: "inbound".into(),
            address: "0.0.0.0".into(),
            port: INBOUND_CAPTURE_PORT,
            kind: Some(pb::listener::Kind::Inbound(pb::InboundListener {
                target_port: 0,
            })),
        });
    }
    if let Some(local) = local_proxy(mesh, node).filter(|_| !l4) {
        for l in &local.listeners {
            if scope.is_some() && l.protocol.is_http() {
                // The listener's route table, even without a service in scope.
                tables.entry(l.service_port).or_default();
            }
            let kind = if l.protocol.is_http() {
                pb::listener::Kind::Http(pb::HttpListener {
                    route_table: route_table_name(l.service_port),
                })
            } else {
                let fqdn = l
                    .service
                    .as_deref()
                    .and_then(|s| mesh.resolve(s, namespace))
                    .map(|s| s.fqdn(&mesh.settings.cluster_domain))
                    .unwrap_or_default();
                pb::listener::Kind::Tcp(pb::TcpListener {
                    cluster: cluster_name(l.service_port, "", &fqdn),
                })
            };
            listeners.push(pb::Listener {
                name: l.name.clone(),
                address: l.address.clone(),
                port: u32::from(l.port),
                kind: Some(kind),
            });
        }
        for i in &local.inbound {
            listeners.push(pb::Listener {
                name: i.name.clone(),
                address: i.address.clone(),
                port: u32::from(i.port),
                kind: Some(pb::listener::Kind::Inbound(pb::InboundListener {
                    target_port: u32::from(i.target_port),
                })),
            });
        }
        for c in &local.captures {
            listeners.push(pb::Listener {
                name: c.name.clone(),
                address: c.address.clone(),
                port: u32::from(c.port),
                kind: Some(pb::listener::Kind::OutboundCapture(
                    pb::OutboundCaptureListener {
                        original_destination: c.original_destination.to_string(),
                    },
                )),
            });
        }
    }

    let mut route_tables: Vec<pb::RouteTable> = tables
        .into_iter()
        .map(|(port, virtual_hosts)| pb::RouteTable {
            name: route_table_name(port),
            virtual_hosts,
        })
        .collect();
    if gateway {
        let (gw_listeners, gw_tables) = gateway_config(mesh, namespace, &labels, &names, &registry);
        listeners.extend(gw_listeners);
        route_tables.extend(gw_tables);
    }
    if scope.is_some() {
        let used =
            referenced_clusters(&listeners, &route_tables, &outbound, &external_destinations);
        clusters.retain(|name, _| used.contains(name));
    }

    // Mesh endpoints of the services in scope and of those whose clusters the
    // proxy keeps, such as route targets outside the scope: their pod
    // addresses are known endpoints, so captured connections to them need mTLS.
    let mut mesh_endpoints: BTreeMap<(String, u32), BTreeSet<String>> = BTreeMap::new();
    for (svc, own) in mesh.services.iter().zip(&service_clusters) {
        if !wanted(&svc.namespace, &svc.name) && !own.iter().any(|c| clusters.contains_key(c)) {
            continue;
        }
        for e in &svc.endpoints {
            let (Some(sa), true) = (&e.service_account, e.mesh) else {
                continue;
            };
            let id = SpiffeId::new(&mesh.settings.trust_domain, &svc.namespace, sa).to_string();
            for sp in &svc.ports {
                mesh_endpoints
                    .entry((e.address.to_string(), u32::from(e.target_port(sp))))
                    .or_default()
                    .insert(id.clone());
            }
        }
    }

    pb::ProxyConfig {
        listeners,
        route_tables,
        clusters: clusters.into_values().collect(),
        outbound_services: outbound,
        mesh_endpoints: mesh_endpoints
            .into_iter()
            .map(|((address, port), ids)| pb::MeshEndpoint {
                address,
                port,
                identities: ids.into_iter().collect(),
            })
            .collect(),
        external_destinations,
        outbound_policy: match mesh.settings.outbound_policy {
            OutboundPolicy::AllowAny => pb::OutboundPolicy::AllowAny,
            OutboundPolicy::RegistryOnly => pb::OutboundPolicy::RegistryOnly,
        }
        .into(),
        inbound: Some(pb::InboundPolicy {
            mtls_mode: match mtls_mode_for(mesh, namespace, &labels) {
                MtlsMode::Strict => pb::MtlsMode::Strict,
                MtlsMode::Permissive => pb::MtlsMode::Permissive,
            }
            .into(),
            trust_domain: mesh.settings.trust_domain.clone(),
            access_policies: access_policies_for(mesh, namespace, &labels),
            http_ports: if l4 {
                Vec::new()
            } else {
                http_ports_for(mesh, node)
            },
            jwt_issuers: if l4 {
                Vec::new()
            } else {
                jwt_issuers_for(mesh, namespace, &labels)
            },
        }),
        ambient_workloads: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESH: &str = r#"
settings: { mtlsMode: STRICT }
services:
  - name: echo
    namespace: demo
    vip: 10.96.0.10
    ports: [{ name: http, port: 8080, protocol: http }]
    endpoints:
      - { address: 10.0.0.1, port: 9080, labels: { version: v1 }, serviceAccount: echo, mesh: true }
      - { address: 10.0.0.2, port: 9080, labels: { version: v2 } }
  - name: db
    namespace: demo
    vip: 10.96.0.11
    ports: [{ name: tcp, port: 5432, protocol: tcp }]
    endpoints: [{ address: 10.0.0.3 }]
routes:
  - name: echo
    namespace: demo
    spec:
      hosts: [echo]
      http:
        - matches: [{ path: { prefix: /canary }, headers: { x-canary: { exact: "1" } } }]
          route: [{ host: echo, subset: v2 }]
        - route: [{ host: echo, subset: v1, weight: 80 }, { host: echo, subset: v2, weight: 20 }]
          timeout: 2s
          retries: { attempts: 2, perTryTimeout: 500ms, retryOn: "5xx,connect-failure" }
        - route: [{ host: missing }]
policies:
  - name: echo
    namespace: demo
    spec:
      host: echo.demo.svc.cluster.local
      loadBalancer: LEAST_REQUEST
      connectionPool: { maxRequests: 10 }
      subsets:
        - { name: v1, labels: { version: v1 } }
        - { name: v2, labels: { version: v2 } }
proxies:
  - id: client
    namespace: demo
    listeners: [{ name: echo, port: 15101, protocol: http, servicePort: 8080 }]
"#;

    /// A node whose pod `<sa>-<n>.<ns>` runs as service account `<sa>`.
    fn node(id: &str, ns: &str) -> pb::Node {
        let pod = id.split('.').next().unwrap_or_default();
        pb::Node {
            id: id.into(),
            namespace: ns.into(),
            pod_name: pod.into(),
            service_account: pod.split('-').next().unwrap_or_default().into(),
            ..Default::default()
        }
    }

    #[test]
    fn claimed_pod_name_needs_the_matching_service_account() {
        let mut m: Mesh = serde_yaml::from_str(
            r#"
accessPolicies:
  - { name: quarantine, namespace: shop, spec: { selector: { matchLabels: { app: api } } } }
workloads:
  - { namespace: shop, name: api-1, serviceAccount: api, labels: { app: api } }
proxies:
  - { id: client, namespace: shop, serviceAccount: client, listeners: [{ name: out, port: 15101, protocol: http, servicePort: 8080 }] }
"#,
        )
        .unwrap();
        m.normalize();
        let honest = node("api-1.shop", "shop");
        assert_eq!(
            proxy_config(&m, &honest)
                .inbound
                .unwrap()
                .access_policies
                .len(),
            1
        );
        let spoof = pb::Node {
            service_account: "web".into(),
            ..honest
        };
        assert!(
            proxy_config(&m, &spoof)
                .inbound
                .unwrap()
                .access_policies
                .is_empty(),
            "a proxy may not take another account's pod labels"
        );
        let impostor = pb::Node {
            service_account: "web".into(),
            ..node("client", "shop")
        };
        assert!(
            proxy_config(&m, &impostor).listeners.is_empty(),
            "nor its local listeners"
        );
        assert_eq!(proxy_config(&m, &node("client", "shop")).listeners.len(), 1);
    }

    #[test]
    fn mtls_mode_and_access_policy_precedence() {
        let mut m: Mesh = serde_yaml::from_str(
            r#"
settings: { mtlsMode: PERMISSIVE }
mtlsPolicies:
  - { name: mesh, namespace: plexus-system, spec: { mode: STRICT } }
  - { name: ns, namespace: shop, spec: { mode: PERMISSIVE } }
  - { name: api, namespace: shop, spec: { selector: { matchLabels: { app: api } }, mode: STRICT } }
accessPolicies:
  - { name: root, namespace: plexus-system, spec: { action: DENY, rules: [{ from: [{ namespaces: [evil] }] }] } }
  - { name: z-api, namespace: shop, spec: { selector: { matchLabels: { app: api } }, rules: [{ ports: [8080] }] } }
  - { name: a-web, namespace: shop, spec: { selector: { matchLabels: { app: web } } } }
  - { name: other-ns, namespace: demo, spec: {} }
workloads:
  - { namespace: shop, name: api-1, serviceAccount: api, labels: { app: api } }
  - { namespace: shop, name: web-1, serviceAccount: web, labels: { app: web } }
"#,
        )
        .unwrap();
        m.normalize();
        let inbound = |pod: &str, ns: &str| {
            proxy_config(&m, &node(&format!("{pod}.{ns}"), ns))
                .inbound
                .unwrap()
        };
        let api = inbound("api-1", "shop");
        assert_eq!(
            api.mtls_mode(),
            pb::MtlsMode::Strict,
            "workload policy wins"
        );
        let names: Vec<&str> = api
            .access_policies
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["plexus-system/root", "shop/z-api"]);
        assert_eq!(api.access_policies[0].action(), pb::AccessAction::Deny);
        assert_eq!(api.access_policies[1].rules[0].ports, [8080]);
        let web = inbound("web-1", "shop");
        assert_eq!(
            web.mtls_mode(),
            pb::MtlsMode::Permissive,
            "namespace policy wins over root"
        );
        let names: Vec<&str> = web
            .access_policies
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["plexus-system/root", "shop/a-web"]);
        let other = inbound("x-1", "billing");
        assert_eq!(
            other.mtls_mode(),
            pb::MtlsMode::Strict,
            "root namespace policy wins over the default"
        );
        m.mtls_policies.clear();
        let default = proxy_config(&m, &node("x-1.billing", "billing"))
            .inbound
            .unwrap();
        assert_eq!(
            default.mtls_mode(),
            pb::MtlsMode::Permissive,
            "mesh default"
        );
    }

    /// Scenario: HTTP ports and JWT issuers reach the selected proxy
    #[test]
    fn http_ports_and_jwt_issuers_reach_the_selected_proxy() {
        const JWKS: &str = r#"{"keys":[{"kty":"EC","crv":"P-256","x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU","y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}"#;
        let mut m: Mesh = serde_yaml::from_str(&format!(
            r#"
services:
  - name: api
    namespace: shop
    ports: [{{ name: http, port: 80, protocol: http }}, {{ name: metrics, port: 9090, protocol: tcp }}]
    endpoints: [{{ address: 10.0.0.5, ports: {{ http: 8080, metrics: 9090 }}, serviceAccount: api, mesh: true }}]
  - name: api-grpc
    namespace: shop
    ports: [{{ name: grpc, port: 81, protocol: http2 }}, {{ name: raw, port: 82, protocol: tcp }}]
    endpoints: [{{ address: 10.0.0.5, ports: {{ grpc: 8081, raw: 8080 }}, serviceAccount: api, mesh: true }}]
  - name: web
    namespace: shop
    ports: [{{ name: http, port: 80, protocol: http }}]
    endpoints: [{{ address: 10.0.0.6, port: 7070, serviceAccount: web, mesh: true }}]
jwtPolicies:
  - name: a-users
    namespace: shop
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      issuers:
        - {{ issuer: https://users.example.com, audiences: [api], jwks: '{JWKS}' }}
        - {{ issuer: https://broken.example.com, jwks: '{{"keys":[]}}' }}
  - name: mesh
    namespace: plexus-system
    spec:
      issuers:
        - {{ issuer: https://users.example.com, jwks: '{JWKS}' }}
        - {{ issuer: https://ops.example.com, jwks: '{JWKS}', allowMissingExpiry: true }}
  - name: web-only
    namespace: shop
    spec: {{ selector: {{ matchLabels: {{ app: web }} }}, issuers: [{{ issuer: https://web.example.com, jwks: '{JWKS}' }}] }}
accessPolicies:
  - name: api
    namespace: shop
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules:
        - from: [{{ requestPrincipals: ["https://users.example.com/*"] }}]
          methods: [get]
          paths: ["/public/*"]
          headers: {{ X-Tenant: [a, "b*"] }}
workloads:
  - {{ namespace: shop, name: api-1, serviceAccount: api, labels: {{ app: api }}, address: 10.0.0.5 }}
proxies:
  - id: local
    namespace: shop
    inbound:
      - {{ name: in-http, port: 15101, targetPort: 9001, protocol: http }}
      - {{ name: in-tcp, port: 15102, targetPort: 9002 }}
"#
        ))
        .unwrap();
        m.normalize();
        let api = proxy_config(&m, &node("api-1.shop", "shop"))
            .inbound
            .unwrap();
        assert_eq!(
            api.http_ports,
            [8081],
            "8080 is also targeted by a TCP port, 9090 is TCP, 7070 is another pod's"
        );
        let issuers: Vec<(&str, &[String])> = api
            .jwt_issuers
            .iter()
            .map(|i| (i.issuer.as_str(), i.audiences.as_slice()))
            .collect();
        assert_eq!(
            issuers,
            [
                ("https://users.example.com", &["api".to_owned()][..]),
                ("https://ops.example.com", &[][..]),
            ],
            "namespace policies before root ones, first issuer wins, broken key set dropped"
        );
        let allow_missing: Vec<bool> = api
            .jwt_issuers
            .iter()
            .map(|i| i.allow_missing_expiry)
            .collect();
        assert_eq!(allow_missing, [false, true]);
        let rule = &api.access_policies[0].rules[0];
        assert_eq!(rule.methods, ["GET"]);
        assert_eq!(rule.paths, ["/public/*"]);
        assert_eq!(rule.headers[0].name, "x-tenant");
        assert_eq!(rule.headers[0].values, ["a", "b*"]);
        assert_eq!(
            rule.from[0].request_principals,
            ["https://users.example.com/*"]
        );

        let spoof = pb::Node {
            service_account: "web".into(),
            ..node("api-1.shop", "shop")
        };
        let spoofed = proxy_config(&m, &spoof).inbound.unwrap();
        assert!(spoofed.http_ports.is_empty(), "ports need the bound pod");
        let local = proxy_config(&m, &node("local", "shop")).inbound.unwrap();
        assert_eq!(local.http_ports, [9001]);
        let cfg =
            plexus_proxy::config::Config::try_from(proxy_config(&m, &node("api-1.shop", "shop")))
                .unwrap();
        let allow_missing: Vec<bool> = cfg
            .inbound
            .jwt_issuers
            .iter()
            .map(|i| i.allow_missing_expiry)
            .collect();
        assert_eq!(allow_missing, [false, true], "the proxy keeps the option");
        assert_eq!(
            cfg.inbound.access_policies[0].rules[0].from[0].request_principals,
            [plexus_proxy::authz::PrincipalPattern::Issuer {
                issuer: "https://users.example.com".into(),
                subject: "*".into()
            }],
            "patterns are resolved against the trusted issuers"
        );
    }

    fn mesh() -> Mesh {
        let mut m: Mesh = serde_yaml::from_str(MESH).unwrap();
        m.normalize();
        m
    }

    #[test]
    fn clusters_subsets_and_identities() {
        let cfg = proxy_config(&mesh(), &node("client", "demo"));
        let names: Vec<&str> = cfg.clusters.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "outbound|5432||db.demo.svc.cluster.local",
                "outbound|8080|v1|echo.demo.svc.cluster.local",
                "outbound|8080|v2|echo.demo.svc.cluster.local",
                "outbound|8080||echo.demo.svc.cluster.local",
            ]
        );
        let v1 = &cfg.clusters[1];
        assert_eq!(v1.endpoints.len(), 1);
        assert_eq!(
            v1.endpoints[0].identities,
            ["spiffe://cluster.local/ns/demo/sa/echo"]
        );
        assert_eq!(v1.lb_policy(), pb::LbPolicy::LeastRequest);
        assert_eq!(v1.circuit_breaker.unwrap().max_requests, 10);
        let v2 = &cfg.clusters[2];
        assert!(
            v2.endpoints[0].identities.is_empty(),
            "endpoint without sidecar stays plaintext"
        );
    }

    #[test]
    fn routes_follow_traffic_route_and_skip_invalid_rules() {
        let cfg = proxy_config(&mesh(), &node("client", "demo"));
        assert_eq!(cfg.route_tables.len(), 1);
        let vh = &cfg.route_tables[0].virtual_hosts[0];
        assert!(vh.domains.contains(&"echo.demo:8080".to_string()));
        assert!(vh.domains.contains(&"10.96.0.10:8080".to_string()));
        // canary rule, weighted rule, default; the rule with an unknown host is skipped.
        assert_eq!(vh.routes.len(), 3);
        let split = vh.routes[1].action.as_ref().unwrap();
        let weights: Vec<u32> = split.clusters.iter().map(|c| c.weight).collect();
        assert_eq!(weights, [80, 20]);
        assert_eq!(split.timeout_ms, 2000);
        let retry = split.retry.as_ref().unwrap();
        assert_eq!((retry.attempts, retry.per_try_timeout_ms), (2, 500));
        assert_eq!(retry.retry_on, ["5xx", "connect-failure"]);
    }

    #[test]
    fn listeners_and_outbound_services() {
        let mut m = mesh();
        let local = proxy_config(&m, &node("client", "demo"));
        assert_eq!(local.listeners.len(), 1);
        assert_eq!(local.outbound_services.len(), 2);
        // Only the endpoint with a sidecar is a mesh endpoint.
        assert_eq!(local.mesh_endpoints.len(), 1);
        assert_eq!(local.mesh_endpoints[0].address, "10.0.0.1");
        assert_eq!(local.mesh_endpoints[0].port, 9080);
        assert_eq!(
            local.mesh_endpoints[0].identities,
            ["spiffe://cluster.local/ns/demo/sa/echo"]
        );
        assert_eq!(local.inbound.unwrap().mtls_mode(), pb::MtlsMode::Strict);
        m.settings.capture = true;
        let sidecar = proxy_config(&m, &node("web-1.demo", "demo"));
        let ports: Vec<u32> = sidecar.listeners.iter().map(|l| l.port).collect();
        assert_eq!(ports, [15001, 15006]);
        // Every proxy gets the same bytes for the same model.
        assert_eq!(
            version(&sidecar),
            version(&proxy_config(&m, &node("web-1.demo", "demo")))
        );
    }

    fn listener_summary(cfg: &pb::ProxyConfig) -> Vec<(String, u32, String)> {
        cfg.listeners
            .iter()
            .map(|l| {
                let tls = match &l.kind {
                    Some(pb::listener::Kind::Gateway(g)) => g.tls_credential.clone(),
                    _ => "-".into(),
                };
                (l.name.clone(), l.port, tls)
            })
            .collect()
    }

    fn table<'a>(cfg: &'a pb::ProxyConfig, name: &str) -> &'a pb::RouteTable {
        cfg.route_tables.iter().find(|t| t.name == name).unwrap()
    }

    fn hosts(t: &pb::RouteTable) -> Vec<&str> {
        t.virtual_hosts.iter().map(|v| v.name.as_str()).collect()
    }

    fn first_cluster(r: &pb::Route) -> &str {
        &r.action.as_ref().unwrap().clusters[0].cluster
    }

    const GATEWAY_MESH: &str = r#"
settings: { capture: true }
services:
  - name: shop
    namespace: demo
    vip: 10.96.0.30
    ports: [{ name: http, port: 9080, protocol: http }, { name: admin, port: 9090, protocol: http }]
    endpoints: [{ address: 10.0.0.30, serviceAccount: shop, mesh: true }]
workloads:
  - { namespace: edge, name: ingress-1, serviceAccount: ingress, labels: { app: ingress }, gateway: true }
  - { namespace: edge, name: app-1, serviceAccount: app, labels: { app: ingress } }
"#;

    /// Scenario: Gateway listeners and routes reach only gateway proxies
    #[test]
    fn gateway_listeners_and_routes_reach_only_gateway_proxies() {
        let mut m: Mesh = serde_yaml::from_str(&format!(
            r#"{GATEWAY_MESH}
gateways:
  - name: public
    namespace: edge
    spec:
      selector: {{ matchLabels: {{ app: ingress }} }}
      routeNamespaces: [demo]
      listeners:
        - {{ name: http, port: 8080, protocol: HTTP }}
        - {{ name: https, port: 8443, protocol: HTTPS, hosts: ["*.example.com"], tls: {{ credentialName: shop-cert }} }}
routes:
  - name: shop
    namespace: demo
    spec:
      hosts: [Shop.example.com, shop]
      gateways: [edge/public]
      http:
        - matches: [{{ path: {{ prefix: /admin }} }}]
          route: [{{ host: shop, port: 9090 }}]
        - route: [{{ host: shop }}]
"#
        ))
        .unwrap();
        m.normalize();
        let gw = proxy_config(&m, &node("ingress-1.edge", "edge"));
        assert_eq!(
            listener_summary(&gw),
            [
                ("public/http".into(), 8080, String::new()),
                ("public/https".into(), 8443, "shop-cert".into())
            ],
            "gateway listeners and no capture listeners"
        );
        let plain = table(&gw, "gateway|8080");
        assert_eq!(hosts(plain), ["shop.example.com", "shop"]);
        let routes = &plain.virtual_hosts[0].routes;
        assert_eq!(
            routes.iter().map(first_cluster).collect::<Vec<_>>(),
            [
                "outbound|9090||shop.demo.svc.cluster.local",
                "outbound|9080||shop.demo.svc.cluster.local"
            ],
            "destinations default to the service's first port"
        );
        assert_eq!(
            hosts(table(&gw, "gateway|8443")),
            ["shop.example.com"],
            "the HTTPS listener serves only *.example.com"
        );

        let sidecar = proxy_config(&m, &node("app-1.edge", "edge"));
        assert_eq!(
            listener_summary(&sidecar),
            [
                ("outbound".into(), 15001, "-".into()),
                ("inbound".into(), 15006, "-".into())
            ],
            "a sidecar with the selected labels gets no gateway listener"
        );
        let mesh_vh = &table(&sidecar, "outbound|9080").virtual_hosts[0];
        assert_eq!(
            mesh_vh.routes.len(),
            1,
            "the mesh ignores the gateway-bound route that names the service"
        );
        let spoof = pb::Node {
            service_account: "app".into(),
            ..node("ingress-1.edge", "edge")
        };
        assert!(
            proxy_config(&m, &spoof)
                .listeners
                .iter()
                .all(|l| !matches!(l.kind, Some(pb::listener::Kind::Gateway(_)))),
            "a proxy cannot claim the gateway pod"
        );
        plexus_proxy::config::Config::try_from(gw).unwrap();
    }

    /// Scenario: Routes bind only where the Gateway admits them
    #[test]
    fn routes_bind_only_where_the_gateway_admits_them() {
        let mut m: Mesh = serde_yaml::from_str(&format!(
            r#"{GATEWAY_MESH}
gateways:
  - name: b-second
    namespace: edge
    spec:
      selector: {{ matchLabels: {{ app: ingress }} }}
      listeners:
        - {{ name: taken, port: 8080, protocol: HTTP }}
        - {{ name: extra, port: 8081, protocol: HTTP }}
  - name: a-public
    namespace: edge
    spec:
      selector: {{ matchLabels: {{ app: ingress }} }}
      routeNamespaces: [demo]
      listeners:
        - {{ name: http, port: 8080, protocol: HTTP, hosts: [shop.example.com, "*.example.org"] }}
        - {{ name: no-cert, port: 8443, protocol: HTTPS }}
        - {{ name: bad-cert, port: 8444, protocol: HTTPS, tls: {{ credentialName: ../etc }} }}
routes:
  - name: a-first
    namespace: demo
    spec:
      hosts: [shop.example.com, api.example.org, blocked.example.net]
      gateways: [edge/a-public]
      http: [{{ route: [{{ host: shop }}] }}]
  - name: b-dup
    namespace: demo
    spec:
      hosts: [shop.example.com, dup.example.org]
      gateways: [edge/a-public]
      http: [{{ route: [{{ host: shop, port: 9090 }}] }}]
  - name: c-other
    namespace: team
    spec:
      hosts: [other.example.org]
      gateways: [edge/a-public]
      http: [{{ route: [{{ host: shop.demo }}] }}]
  - name: d-local
    namespace: edge
    spec:
      hosts: [local.example.org]
      gateways: [a-public]
      http: [{{ route: [{{ host: shop.demo }}] }}]
  - name: e-wrong-ns
    namespace: demo
    spec:
      hosts: [short.example.org]
      gateways: [a-public]
      http: [{{ route: [{{ host: shop }}] }}]
"#
        ))
        .unwrap();
        m.normalize();
        let gw = proxy_config(&m, &node("ingress-1.edge", "edge"));
        assert_eq!(
            listener_summary(&gw),
            [
                ("a-public/http".into(), 8080, String::new()),
                ("b-second/extra".into(), 8081, String::new())
            ],
            "HTTPS without a valid credential and a taken port are skipped"
        );
        let t = table(&gw, "gateway|8080");
        assert_eq!(
            hosts(t),
            [
                "shop.example.com",
                "api.example.org",
                "dup.example.org",
                "local.example.org"
            ],
            "listener hosts, admitted namespaces and the gateway's own namespace"
        );
        assert_eq!(
            first_cluster(&t.virtual_hosts[0].routes[0]),
            "outbound|9080||shop.demo.svc.cluster.local",
            "the first route keeps a shared host"
        );
        assert!(table(&gw, "gateway|8081").virtual_hosts.is_empty());
        plexus_proxy::config::Config::try_from(gw).unwrap();
    }

    /// Scenario: Egress listeners and gateway clusters follow ExternalServices
    #[test]
    fn egress_listeners_and_gateway_clusters_follow_external_services() {
        let mut m: Mesh = serde_yaml::from_str(
            r#"
settings: { capture: true }
gateways:
  - name: egress
    namespace: plexus-egress
    spec:
      selector: { matchLabels: { app: egress } }
      routeNamespaces: [shop]
      listeners:
        - { name: tunnels, port: 15443, protocol: EGRESS, hosts: ["*.example.com"] }
        - { name: second, port: 15444, protocol: EGRESS }
externalServices:
  - name: api
    namespace: shop
    spec:
      hosts: [API.example.com, other.example.org]
      ports: [{ name: https, port: 443, protocol: TLS }, { name: http, port: 80, protocol: HTTP }]
      egressGateway: plexus-egress/egress
  - { name: bad, namespace: shop, spec: { hosts: ["bad host", "trailing.example.com."], ports: [{ port: 443, protocol: TLS }] } }
  - { name: bad-address, namespace: shop, spec: { hosts: [x.example.com], addresses: [not-an-ip], ports: [{ port: 443, protocol: TLS }] } }
  - { name: direct, namespace: shop, spec: { hosts: [direct.example.com], addresses: [203.0.113.7], ports: [{ port: 443, protocol: TLS }] } }
  - { name: lost, namespace: shop, spec: { hosts: [lost.example.com], ports: [{ port: 443, protocol: TLS }], egressGateway: missing } }
  - { name: z-dup, namespace: shop, spec: { hosts: [api.example.com], ports: [{ port: 443, protocol: HTTP }] } }
  - { name: blocked, namespace: team, spec: { hosts: [blocked.example.com], ports: [{ port: 443, protocol: TLS }], egressGateway: plexus-egress/egress } }
workloads:
  - { namespace: plexus-egress, name: egress-1, serviceAccount: egress, labels: { app: egress }, address: 10.0.0.20, gateway: true }
  - { namespace: plexus-egress, name: egress-2, serviceAccount: egress, labels: { app: egress }, address: 10.0.0.21, gateway: true, ready: false }
  - { namespace: plexus-egress, name: sidecar-1, serviceAccount: sidecar, labels: { app: egress }, address: 10.0.0.22 }
proxies:
  - id: local
    namespace: shop
    captures: [{ name: capture, port: 15201, originalDestination: "127.0.0.1:9443" }]
"#,
        )
        .unwrap();
        m.normalize();
        let summary = |d: &[pb::ExternalDestination]| -> Vec<String> {
            d.iter()
                .map(|d| {
                    format!(
                        "{}:{} {:?} {:?} {}",
                        d.host,
                        d.port,
                        d.protocol(),
                        d.addresses,
                        d.gateway_cluster
                    )
                })
                .collect()
        };
        let gw = proxy_config(&m, &node("egress-1.plexus-egress", "plexus-egress"));
        assert_eq!(gw.listeners.len(), 1, "no capture, one EGRESS listener");
        let l = &gw.listeners[0];
        assert_eq!((l.name.as_str(), l.port), ("egress/tunnels", 15443));
        let Some(pb::listener::Kind::Egress(egress)) = &l.kind else {
            panic!("expected an egress listener: {l:?}");
        };
        assert_eq!(
            summary(&egress.destinations),
            ["api.example.com:443 Tls [] ", "api.example.com:80 Http [] "],
            "admitted namespaces and served hosts only"
        );

        let sidecar = proxy_config(&m, &node("web-1.shop", "shop"));
        let via = "egress|plexus-egress/egress";
        assert_eq!(
            summary(&sidecar.external_destinations),
            [
                format!("api.example.com:443 Tls [] {via}"),
                format!("api.example.com:80 Http [] {via}"),
                format!("other.example.org:443 Tls [] {via}"),
                format!("other.example.org:80 Http [] {via}"),
                "direct.example.com:443 Tls [\"203.0.113.7\"] ".into(),
                "lost.example.com:443 Tls [] egress|shop/missing".into(),
                format!("blocked.example.com:443 Tls [] {via}"),
            ],
            "bad hosts and addresses are skipped, the first service keeps a host and port"
        );
        let cluster = |name: &str| {
            sidecar
                .clusters
                .iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("no cluster {name}"))
        };
        let eps: Vec<(String, u32, Vec<String>)> = cluster(via)
            .endpoints
            .iter()
            .map(|e| (e.address.clone(), e.port, e.identities.clone()))
            .collect();
        assert_eq!(
            eps,
            [(
                "10.0.0.20".to_owned(),
                15443,
                vec!["spiffe://cluster.local/ns/plexus-egress/sa/egress".to_owned()]
            )],
            "ready gateway pods at the first EGRESS listener's port"
        );
        assert!(cluster("egress|shop/missing").endpoints.is_empty());
        assert_eq!(sidecar.outbound_policy(), pb::OutboundPolicy::AllowAny);
        plexus_proxy::config::Config::try_from(sidecar).unwrap();
        plexus_proxy::config::Config::try_from(gw).unwrap();

        m.settings.outbound_policy = OutboundPolicy::RegistryOnly;
        let local = proxy_config(&m, &node("local", "shop"));
        assert_eq!(local.outbound_policy(), pb::OutboundPolicy::RegistryOnly);
        let capture = local
            .listeners
            .iter()
            .find(|l| l.name == "capture")
            .expect("capture listener");
        assert_eq!(
            capture.kind,
            Some(pb::listener::Kind::OutboundCapture(
                pb::OutboundCaptureListener {
                    original_destination: "127.0.0.1:9443".into()
                }
            ))
        );
        let cfg = plexus_proxy::config::Config::try_from(local).unwrap();
        assert_eq!(
            cfg.outbound_policy,
            plexus_proxy::config::OutboundPolicy::RegistryOnly
        );
    }

    #[test]
    fn proxy_accepts_generated_config() {
        let mut m = mesh();
        plexus_proxy::config::Config::try_from(proxy_config(&m, &node("client", "demo"))).unwrap();
        m.settings.capture = true;
        plexus_proxy::config::Config::try_from(proxy_config(&m, &node("web-1.demo", "demo")))
            .unwrap();
    }

    /// Scenario: Config versions are SHA-256 digests
    #[test]
    fn config_versions_are_sha256_digests() {
        let empty = pb::ProxyConfig::default();
        // SHA-256 of the empty string.
        assert_eq!(version(&empty), "e3b0c44298fc1c149afbf4c8996fb924");
        let cfg = proxy_config(&mesh(), &node("client", "demo"));
        let bytes = cfg.encode_to_vec();
        let want = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &bytes);
        let v = version(&cfg);
        assert_eq!(v.len(), 32);
        assert!(v.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(
            want.as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                .starts_with(&v)
        );
        let mut other = cfg.clone();
        other.clusters.pop();
        assert_ne!(version(&other), v);
    }

    const SCOPED: &str = r#"
settings: { capture: true }
services:
  - { name: echo, namespace: demo, vip: 10.96.0.10, ports: [{ name: http, port: 8080, protocol: http }], endpoints: [{ address: 10.0.0.1, port: 9080, labels: { version: v1 }, serviceAccount: echo, mesh: true }] }
  - { name: backup, namespace: demo, vip: 10.96.0.11, ports: [{ name: http, port: 8080, protocol: http }], endpoints: [{ address: 10.0.0.2, port: 9080, serviceAccount: backup, mesh: true }] }
  - { name: db, namespace: data, vip: 10.96.0.12, ports: [{ name: tcp, port: 5432, protocol: tcp }], endpoints: [{ address: 10.0.0.3, serviceAccount: db, mesh: true }] }
  - { name: web, namespace: shop, vip: 10.96.0.13, ports: [{ name: http, port: 8080, protocol: http }], endpoints: [{ address: 10.0.0.4, port: 9080, serviceAccount: web, mesh: true }] }
routes:
  - name: echo
    namespace: demo
    spec: { hosts: [echo], http: [{ matches: [{ path: { prefix: /backup } }], route: [{ host: backup }] }] }
policies:
  - { name: echo, namespace: demo, spec: { host: echo, subsets: [{ name: v1, labels: { version: v1 } }] } }
externalServices:
  - { name: api, namespace: shop, spec: { hosts: [api.example.com, pay.example.com, other.example.org], ports: [{ port: 443, protocol: TLS }], egressGateway: plexus-egress/egress } }
  - { name: misc, namespace: team, spec: { hosts: [x.example.com], addresses: [203.0.113.7], ports: [{ port: 443, protocol: TLS }] } }
proxyScopes:
  - { name: client, namespace: demo, spec: { selector: { matchLabels: { app: client } }, hosts: ["./echo", "data/db"] } }
  - { name: default, namespace: demo, spec: { hosts: ["./*"] } }
  - { name: z-everything, namespace: demo, spec: { hosts: ["*/*"] } }
  - { name: mesh, namespace: plexus-system, spec: { hosts: ["./web", "shop/api.example.com", "shop/*.example.org"] } }
  - { name: bad, namespace: team, spec: { hosts: [echo, /echo, "demo/", "demo/echo/x", "data/db"] } }
workloads:
  - { namespace: demo, name: client-1, serviceAccount: client, labels: { app: client } }
  - { namespace: demo, name: other-1, serviceAccount: other, labels: { app: other } }
  - { namespace: demo, name: gw-1, serviceAccount: gw, labels: { app: gw }, address: 10.0.0.9, gateway: true }
  - { namespace: shop, name: web-1, serviceAccount: web, labels: { app: web } }
  - { namespace: team, name: t-1, serviceAccount: t, labels: { app: t } }
proxies:
  - id: local
    namespace: team
    listeners: [{ name: web, port: 15101, protocol: http, servicePort: 8080 }]
"#;

    fn scoped_mesh() -> Mesh {
        let mut m: Mesh = serde_yaml::from_str(SCOPED).unwrap();
        m.normalize();
        m
    }

    /// Clusters, route table hosts, service addresses, mesh endpoints and
    /// external destinations of a config.
    fn scope_summary(cfg: &pb::ProxyConfig) -> [Vec<String>; 5] {
        [
            cfg.clusters.iter().map(|c| c.name.clone()).collect(),
            cfg.route_tables
                .iter()
                .flat_map(|t| {
                    t.virtual_hosts
                        .iter()
                        .map(move |v| format!("{} {}", t.name, v.name))
                })
                .collect(),
            cfg.outbound_services
                .iter()
                .map(|o| format!("{}:{}", o.address, o.port))
                .collect(),
            cfg.mesh_endpoints
                .iter()
                .map(|e| format!("{}:{}", e.address, e.port))
                .collect(),
            cfg.external_destinations
                .iter()
                .map(|e| format!("{}:{} {}", e.host, e.port, e.gateway_cluster))
                .collect(),
        ]
    }

    /// Scenario: The most specific scope applies
    #[test]
    fn the_most_specific_scope_applies() {
        let m = scoped_mesh();
        let scope = |id: &str, ns: &str| {
            scope_for(&m, &node(id, ns)).map(|s| format!("{}/{}", s.namespace, s.name))
        };
        assert_eq!(
            scope("client-1.demo", "demo").as_deref(),
            Some("demo/client")
        );
        assert_eq!(
            scope("other-1.demo", "demo").as_deref(),
            Some("demo/default")
        );
        assert_eq!(
            scope("web-1.shop", "shop").as_deref(),
            Some("plexus-system/mesh")
        );
        assert_eq!(scope("t-1.team", "team").as_deref(), Some("team/bad"));
        assert_eq!(scope("gw-1.demo", "demo"), None, "gateways are not scoped");

        // The workload scope replaces the namespace scope: echo, the cluster
        // its route sends to, and db from another namespace.
        let client = proxy_config(&m, &node("client-1.demo", "demo"));
        assert_eq!(
            scope_summary(&client),
            [
                vec![
                    "outbound|5432||db.data.svc.cluster.local".to_owned(),
                    "outbound|8080||backup.demo.svc.cluster.local".into(),
                    "outbound|8080||echo.demo.svc.cluster.local".into(),
                ],
                vec!["outbound|8080 echo.demo.svc.cluster.local:8080".into()],
                vec!["10.96.0.10:8080".into(), "10.96.0.12:5432".into()],
                // backup's pod comes with backup's cluster.
                vec![
                    "10.0.0.1:9080".into(),
                    "10.0.0.2:9080".into(),
                    "10.0.0.3:5432".into(),
                ],
                vec![],
            ]
        );
        plexus_proxy::config::Config::try_from(client).unwrap();

        // The namespace scope, first in name order; `.` is the proxy's namespace.
        let other = proxy_config(&m, &node("other-1.demo", "demo"));
        let [clusters, hosts, ..] = scope_summary(&other);
        assert_eq!(
            hosts,
            [
                "outbound|8080 backup.demo.svc.cluster.local:8080",
                "outbound|8080 echo.demo.svc.cluster.local:8080"
            ]
        );
        assert!(
            !clusters
                .iter()
                .any(|c| c.contains("db.data") || c.contains("web.shop"))
        );

        // The root scope in a namespace without one: `.` is the proxy's namespace there too.
        let web = proxy_config(&m, &node("web-1.shop", "shop"));
        let [_, hosts, outbound, ..] = scope_summary(&web);
        assert_eq!(hosts, ["outbound|8080 web.shop.svc.cluster.local:8080"]);
        assert_eq!(outbound, ["10.96.0.13:8080"]);
    }

    /// Scenario: A route to a service outside the scope keeps working
    #[test]
    fn a_route_to_a_service_outside_the_scope_keeps_its_cluster() {
        let m = scoped_mesh();
        let client = proxy_config(&m, &node("client-1.demo", "demo"));
        let echo = &client.route_tables[0].virtual_hosts[0];
        assert_eq!(
            first_cluster(&echo.routes[0]),
            "outbound|8080||backup.demo.svc.cluster.local",
            "the route still sends /backup to backup"
        );
        assert!(
            client
                .clusters
                .iter()
                .any(|c| c.name.contains("backup.demo"))
        );
        assert!(
            !client
                .outbound_services
                .iter()
                .any(|o| o.address == "10.96.0.11"),
            "backup's service address is not sent"
        );
        assert!(
            !client
                .clusters
                .iter()
                .any(|c| c.name == "outbound|8080|v1|echo.demo.svc.cluster.local"),
            "subset clusters that no route uses are not sent"
        );
    }

    /// Scenario: A route target outside the scope keeps mTLS to its pods
    #[test]
    fn a_route_target_outside_the_scope_keeps_its_mesh_endpoints() {
        let m = scoped_mesh();
        let client = proxy_config(&m, &node("client-1.demo", "demo"));
        let backup: Vec<_> = client
            .mesh_endpoints
            .iter()
            .filter(|e| e.address == "10.0.0.2")
            .map(|e| (e.port, e.identities.clone()))
            .collect();
        assert_eq!(
            backup,
            [(
                9080,
                vec!["spiffe://cluster.local/ns/demo/sa/backup".to_owned()]
            )]
        );
        // web, outside the scope and no route's target, stays unknown.
        assert!(
            !client
                .mesh_endpoints
                .iter()
                .any(|e| e.address == "10.0.0.4")
        );
        let cfg = plexus_proxy::config::Config::try_from(client).unwrap();
        let pod = "10.0.0.2:9080".parse().unwrap();
        assert!(cfg.service_endpoints.contains(&pod));
        assert_eq!(
            cfg.mesh_endpoints.get(&pod).map(Vec::as_slice),
            Some(&["spiffe://cluster.local/ns/demo/sa/backup".to_owned()][..])
        );
    }

    /// Scenario: Proxies without a scope and gateways get the whole mesh
    #[test]
    fn proxies_without_a_scope_and_gateways_get_the_whole_mesh() {
        let m = scoped_mesh();
        let mut unscoped = m.clone();
        unscoped.proxy_scopes.clear();
        let gw = node("gw-1.demo", "demo");
        assert_eq!(proxy_config(&m, &gw), proxy_config(&unscoped, &gw));
        let mut no_root = m.clone();
        no_root
            .proxy_scopes
            .retain(|s| s.namespace != "plexus-system");
        let web = node("web-1.shop", "shop");
        assert_eq!(scope_for(&no_root, &web), None);
        let whole = proxy_config(&no_root, &web);
        assert_eq!(whole, proxy_config(&unscoped, &web));
        assert_eq!(whole.outbound_services.len(), 4, "every service");
        assert!(
            whole
                .clusters
                .iter()
                .any(|c| c.name == "outbound|8080|v1|echo.demo.svc.cluster.local")
        );
    }

    /// Scenario: External hosts follow the scope
    #[test]
    fn external_hosts_follow_the_scope() {
        let m = scoped_mesh();
        let web = proxy_config(&m, &node("web-1.shop", "shop"));
        let [clusters, _, _, _, external] = scope_summary(&web);
        assert_eq!(
            external,
            [
                "api.example.com:443 egress|plexus-egress/egress",
                "other.example.org:443 egress|plexus-egress/egress"
            ],
            "by name and by *.suffix; pay.example.com and x.example.com are not listed"
        );
        assert_eq!(
            clusters,
            [
                "egress|plexus-egress/egress",
                "outbound|8080||web.shop.svc.cluster.local"
            ]
        );
        plexus_proxy::config::Config::try_from(web).unwrap();
    }

    /// Scenario: Invalid scope entries are skipped
    #[test]
    fn invalid_scope_entries_are_skipped() {
        let m = scoped_mesh();
        let t = proxy_config(&m, &node("t-1.team", "team"));
        let [clusters, hosts, outbound, endpoints, external] = scope_summary(&t);
        assert_eq!(clusters, ["outbound|5432||db.data.svc.cluster.local"]);
        assert!(hosts.is_empty() && external.is_empty());
        assert_eq!(outbound, ["10.96.0.12:5432"]);
        assert_eq!(endpoints, ["10.0.0.3:5432"]);
        // A local listener keeps its route table, empty without a service in scope.
        let local = proxy_config(&m, &node("local", "team"));
        assert_eq!(
            local
                .route_tables
                .iter()
                .map(|t| (t.name.as_str(), t.virtual_hosts.len()))
                .collect::<Vec<_>>(),
            [("outbound|8080", 0)]
        );
        plexus_proxy::config::Config::try_from(local).unwrap();
    }

    /// Scenario: Ambient workloads get an L4 config
    #[test]
    fn ambient_workloads_get_an_l4_config() {
        const JWKS: &str = r#"{"keys":[{"kty":"EC","crv":"P-256","x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU","y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}"#;
        let mut m: Mesh = serde_yaml::from_str(&format!(
            r#"
settings: {{ capture: true }}
services:
  - name: api
    namespace: shop
    vip: 10.96.0.20
    ports: [{{ name: http, port: 80, protocol: http }}, {{ name: db, port: 5432, protocol: tcp }}]
    endpoints: [{{ address: 10.0.0.5, ports: {{ http: 8080, db: 5432 }}, serviceAccount: api, mesh: true }}]
routes:
  - name: api
    namespace: shop
    spec: {{ hosts: [api], http: [{{ route: [{{ host: api }}], timeout: 2s }}] }}
jwtPolicies:
  - name: users
    namespace: shop
    spec: {{ issuers: [{{ issuer: https://users.example.com, jwks: '{JWKS}' }}] }}
accessPolicies:
  - name: api
    namespace: shop
    spec:
      selector: {{ matchLabels: {{ app: api }} }}
      rules: [{{ paths: ["/public/*"] }}]
workloads:
  - {{ namespace: shop, name: api-1, serviceAccount: api, labels: {{ app: api }}, address: 10.0.0.5, node: a, ambient: true }}
  - {{ namespace: shop, name: api-2, serviceAccount: api, address: 10.0.0.6, node: b, ambient: true }}
  - {{ namespace: shop, name: web-1, serviceAccount: web, address: 10.0.0.7, node: a }}
  - {{ namespace: alpha, name: job-1, serviceAccount: job, address: 10.0.0.8, node: a, ambient: true }}
"#
        ))
        .unwrap();
        m.normalize();

        let sidecar = proxy_config(&m, &node("api-1.shop", "shop"));
        assert!(!sidecar.listeners.is_empty() && !sidecar.route_tables.is_empty());
        assert_eq!(sidecar.inbound.as_ref().unwrap().http_ports, [8080]);

        let ambient = pb::Node {
            role: pb::ProxyRole::AmbientWorkload.into(),
            node_name: "a".into(),
            ..node("api-1.shop", "shop")
        };
        let cfg = proxy_config(&m, &ambient);
        assert!(
            cfg.listeners.is_empty(),
            "no listeners: {:?}",
            cfg.listeners
        );
        assert!(cfg.route_tables.is_empty());
        let outbound: Vec<_> = cfg
            .outbound_services
            .iter()
            .map(|o| {
                (
                    o.port,
                    o.protocol(),
                    o.cluster.as_str(),
                    o.route_table.as_str(),
                )
            })
            .collect();
        assert_eq!(
            outbound,
            [
                (
                    80,
                    pb::Protocol::Tcp,
                    "outbound|80||api.shop.svc.cluster.local",
                    ""
                ),
                (
                    5432,
                    pb::Protocol::Tcp,
                    "outbound|5432||api.shop.svc.cluster.local",
                    ""
                ),
            ]
        );
        let inbound = cfg.inbound.unwrap();
        assert!(inbound.http_ports.is_empty() && inbound.jwt_issuers.is_empty());
        assert_eq!(
            inbound.access_policies.len(),
            1,
            "the pod's labels select its policies"
        );
        assert!(!cfg.mesh_endpoints.is_empty());
        let local = plexus_proxy::config::Config::try_from(proxy_config(&m, &ambient)).unwrap();
        assert!(!local.inbound.checks_requests(8080));

        let node_cfg = proxy_config(
            &m,
            &pb::Node {
                role: pb::ProxyRole::Node.into(),
                node_name: "a".into(),
                ..Default::default()
            },
        );
        let listed: Vec<_> = node_cfg
            .ambient_workloads
            .iter()
            .map(|w| {
                (
                    w.namespace.as_str(),
                    w.pod_name.as_str(),
                    w.address.as_str(),
                    w.service_account.as_str(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("alpha", "job-1", "10.0.0.8", "job"),
                ("shop", "api-1", "10.0.0.5", "api")
            ]
        );
        assert!(node_cfg.clusters.is_empty() && node_cfg.inbound.is_none());
    }
}
