//! The proxy's validated config model, converted from PXDS protobuf.
//! Conversion fails (and the proxy NACKs) when any reference does not resolve.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use plexus_api::v1 as pb;
use serde::Serialize;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(String);

fn err<T>(msg: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(msg.into()))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Config {
    pub listeners: Vec<ListenerCfg>,
    pub route_tables: HashMap<String, Arc<RouteTable>>,
    pub clusters: HashMap<String, Arc<ClusterCfg>>,
    pub outbound: HashMap<SocketAddr, OutboundTarget>,
    /// Meshed pod addresses and the SPIFFE IDs they may present.
    pub mesh_endpoints: HashMap<SocketAddr, Vec<String>>,
    /// Hosts outside the mesh, by `host:port`.
    pub external: Externals,
    pub outbound_policy: OutboundPolicy,
    /// IP endpoints of every cluster: captured connections to them pass through.
    #[serde(skip)]
    pub service_endpoints: HashSet<SocketAddr>,
    pub inbound: InboundCfg,
}

/// External destinations by `host:port`.
pub type Externals = BTreeMap<String, ExternalTarget>;

/// The key of an external destination.
pub fn external_key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OutboundPolicy {
    #[default]
    AllowAny,
    RegistryOnly,
}

/// How a captured connection names its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalProtocol {
    /// The Host of the first HTTP/1 request.
    Http,
    /// The server name of the TLS ClientHello.
    Tls,
}

/// A host outside the mesh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExternalTarget {
    /// Lowercase DNS name.
    pub host: String,
    pub port: u16,
    pub protocol: ExternalProtocol,
    /// Connect here instead of resolving `host`.
    pub addresses: Vec<IpAddr>,
    /// Tunnel through the egress gateway pods of this cluster.
    pub gateway_cluster: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListenerCfg {
    pub name: String,
    pub addr: SocketAddr,
    pub kind: ListenerKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ListenerKind {
    Http {
        route_table: String,
    },
    Tcp {
        cluster: String,
    },
    /// `original_dst` replaces the socket's original destination.
    OutboundCapture {
        original_dst: Option<SocketAddr>,
    },
    Inbound {
        target_port: Option<u16>,
    },
    /// Requests from outside the mesh. `tls` names the credential of an HTTPS listener.
    Gateway {
        route_table: String,
        tls: Option<String>,
    },
    /// Tunnels from sidecars to these destinations.
    Egress {
        destinations: Externals,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundTarget {
    Http { route_table: String },
    Tcp { cluster: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MtlsMode {
    #[default]
    Permissive,
    Strict,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct InboundCfg {
    pub mtls_mode: MtlsMode,
    pub trust_domain: String,
    pub access_policies: Vec<AccessPolicyCfg>,
    /// Workload ports that carry HTTP.
    pub http_ports: BTreeSet<u16>,
    pub jwt_issuers: Vec<plexus_identity::jwt::Issuer>,
}

impl InboundCfg {
    /// Whether connections to `port` are served as HTTP and checked per request:
    /// an HTTP port, with JWT issuers or a policy rule that has request fields.
    pub fn checks_requests(&self, port: u16) -> bool {
        self.http_ports.contains(&port)
            && (!self.jwt_issuers.is_empty()
                || self
                    .access_policies
                    .iter()
                    .any(|p| p.rules.iter().any(AccessRuleCfg::has_request_fields)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccessPolicyCfg {
    pub name: String,
    pub deny: bool,
    pub rules: Vec<AccessRuleCfg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct AccessRuleCfg {
    pub from: Vec<AccessSourceCfg>,
    pub ports: Vec<u16>,
    /// Uppercase HTTP methods.
    pub methods: Vec<String>,
    pub paths: Vec<String>,
    pub headers: Vec<HeaderConditionCfg>,
    /// Lowercase destination host patterns.
    pub hosts: Vec<String>,
}

impl AccessRuleCfg {
    /// Whether the rule needs HTTP request details to be evaluated.
    pub fn has_request_fields(&self) -> bool {
        self.has_http_fields() || !self.hosts.is_empty()
    }

    /// Whether the rule names methods, paths, headers or request principals,
    /// which only an HTTP request carries.
    pub fn has_http_fields(&self) -> bool {
        !self.methods.is_empty()
            || !self.paths.is_empty()
            || !self.headers.is_empty()
            || self.from.iter().any(|s| !s.request_principals.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct AccessSourceCfg {
    pub principals: Vec<String>,
    pub namespaces: Vec<String>,
    pub request_principals: Vec<crate::authz::PrincipalPattern>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeaderConditionCfg {
    /// Lowercase header name.
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteTable {
    pub name: String,
    pub virtual_hosts: Vec<VirtualHost>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VirtualHost {
    pub name: String,
    pub domains: Vec<String>,
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub path: PathMatch,
    pub headers: Vec<HeaderMatch>,
    pub action: RouteAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathMatch {
    Prefix(String),
    Exact(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct HeaderMatch {
    /// Lowercase header name.
    pub name: String,
    /// `None` means the header only has to be present.
    pub exact: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteAction {
    pub clusters: Vec<(String, u32)>,
    pub total_weight: u32,
    pub timeout: Option<Duration>,
    pub retry: RetryPolicy,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub per_try_timeout: Option<Duration>,
    pub on_5xx: bool,
    pub on_gateway_error: bool,
    pub on_connect_failure: bool,
    pub on_reset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamProtocol {
    Http1,
    Http2,
    Tcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LbPolicy {
    #[default]
    RoundRobin,
    LeastRequest,
    Random,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClusterCfg {
    pub name: String,
    pub protocol: UpstreamProtocol,
    pub lb: LbPolicy,
    pub endpoints: Vec<EndpointCfg>,
    pub connect_timeout: Duration,
    pub circuit_breaker: CircuitBreakerCfg,
    pub outlier: Option<OutlierCfg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct EndpointCfg {
    pub addr: SocketAddr,
    /// Non-empty: connect with mesh mTLS and accept only these SPIFFE IDs.
    pub identities: Vec<String>,
}

/// Zero means unlimited.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CircuitBreakerCfg {
    pub max_connections: u32,
    pub max_pending_requests: u32,
    pub max_requests: u32,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct OutlierCfg {
    pub consecutive_errors: u32,
    pub base_ejection: Duration,
    pub max_ejection_percent: u32,
}

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

fn ms(v: u32) -> Option<Duration> {
    (v > 0).then(|| Duration::from_millis(u64::from(v)))
}

fn port(name: &str, p: u32) -> Result<u16, ConfigError> {
    match u16::try_from(p) {
        Ok(p) if p > 0 => Ok(p),
        _ => err(format!("{name}: invalid port {p}")),
    }
}

fn socket(name: &str, address: &str, p: u32) -> Result<SocketAddr, ConfigError> {
    let ip: IpAddr = address
        .parse()
        .map_err(|_| ConfigError(format!("{name}: invalid address {address:?}")))?;
    Ok(SocketAddr::new(ip, port(name, p)?))
}

impl TryFrom<pb::ProxyConfig> for Config {
    type Error = ConfigError;

    fn try_from(pc: pb::ProxyConfig) -> Result<Self, ConfigError> {
        let mut clusters = HashMap::new();
        for c in pc.clusters {
            let cluster = convert_cluster(c)?;
            if clusters
                .insert(cluster.name.clone(), Arc::new(cluster))
                .is_some()
            {
                return err("duplicate cluster name");
            }
        }
        let cluster_ref = |owner: &str, name: &str| -> Result<(), ConfigError> {
            if clusters.contains_key(name) {
                Ok(())
            } else {
                err(format!("{owner}: unknown cluster {name:?}"))
            }
        };

        let mut route_tables = HashMap::new();
        for rt in pc.route_tables {
            let table = convert_route_table(rt)?;
            for vh in &table.virtual_hosts {
                for r in &vh.routes {
                    for (c, _) in &r.action.clusters {
                        cluster_ref(&format!("route table {}", table.name), c)?;
                    }
                }
            }
            if route_tables
                .insert(table.name.clone(), Arc::new(table))
                .is_some()
            {
                return err("duplicate route table name");
            }
        }
        let table_ref = |owner: &str, name: &str| -> Result<(), ConfigError> {
            if route_tables.contains_key(name) {
                Ok(())
            } else {
                err(format!("{owner}: unknown route table {name:?}"))
            }
        };

        let mut listeners = Vec::new();
        let mut names = HashSet::new();
        let mut addrs = HashSet::new();
        for l in pc.listeners {
            let addr = socket(&format!("listener {}", l.name), &l.address, l.port)?;
            let kind = match l.kind {
                Some(pb::listener::Kind::Http(h)) => {
                    table_ref(&l.name, &h.route_table)?;
                    ListenerKind::Http {
                        route_table: h.route_table,
                    }
                }
                Some(pb::listener::Kind::Tcp(t)) => {
                    cluster_ref(&l.name, &t.cluster)?;
                    ListenerKind::Tcp { cluster: t.cluster }
                }
                Some(pb::listener::Kind::OutboundCapture(c)) => ListenerKind::OutboundCapture {
                    original_dst: match c.original_destination.as_str() {
                        "" => None,
                        d => Some(d.parse().map_err(|_| {
                            ConfigError(format!(
                                "listener {}: invalid original destination {d:?}",
                                l.name
                            ))
                        })?),
                    },
                },
                Some(pb::listener::Kind::Inbound(i)) => ListenerKind::Inbound {
                    target_port: match i.target_port {
                        0 => None,
                        p => Some(port(&l.name, p)?),
                    },
                },
                Some(pb::listener::Kind::Gateway(g)) => {
                    table_ref(&l.name, &g.route_table)?;
                    let tls = match g.tls_credential.as_str() {
                        "" => None,
                        name if plexus_api::valid_credential_name(name) => Some(name.to_owned()),
                        name => {
                            return err(format!(
                                "listener {}: invalid TLS credential name {name:?}",
                                l.name
                            ));
                        }
                    };
                    ListenerKind::Gateway {
                        route_table: g.route_table,
                        tls,
                    }
                }
                Some(pb::listener::Kind::Egress(e)) => ListenerKind::Egress {
                    destinations: convert_externals(
                        &format!("listener {}", l.name),
                        e.destinations,
                    )?,
                },
                None => return err(format!("listener {}: missing kind", l.name)),
            };
            if !names.insert(l.name.clone()) || !addrs.insert(addr) {
                return err(format!(
                    "listener {}: duplicate name or address {addr}",
                    l.name
                ));
            }
            listeners.push(ListenerCfg {
                name: l.name,
                addr,
                kind,
            });
        }

        let mut outbound = HashMap::new();
        for s in pc.outbound_services {
            let addr = socket("outbound service", &s.address, s.port)?;
            let target = if s.protocol() == pb::Protocol::Tcp {
                cluster_ref(&format!("outbound {addr}"), &s.cluster)?;
                OutboundTarget::Tcp { cluster: s.cluster }
            } else {
                table_ref(&format!("outbound {addr}"), &s.route_table)?;
                OutboundTarget::Http {
                    route_table: s.route_table,
                }
            };
            outbound.insert(addr, target);
        }

        let external = convert_externals("external destinations", pc.external_destinations)?;
        for t in external.values() {
            if let Some(c) = &t.gateway_cluster {
                cluster_ref(&format!("external {}:{}", t.host, t.port), c)?;
            }
        }
        let outbound_policy =
            match pb::OutboundPolicy::try_from(pc.outbound_policy).unwrap_or_default() {
                pb::OutboundPolicy::RegistryOnly => OutboundPolicy::RegistryOnly,
                _ => OutboundPolicy::AllowAny,
            };
        let service_endpoints = clusters
            .values()
            .flat_map(|c| c.endpoints.iter().map(|e| e.addr))
            .collect();

        let mut mesh_endpoints = HashMap::new();
        for e in pc.mesh_endpoints {
            let addr = socket("mesh endpoint", &e.address, e.port)?;
            if e.identities.is_empty() {
                return err(format!("mesh endpoint {addr}: no identities"));
            }
            mesh_endpoints.insert(addr, e.identities);
        }

        let inbound = match pc.inbound {
            None => InboundCfg::default(),
            Some(i) => {
                let jwt_issuers: Vec<plexus_identity::jwt::Issuer> = i
                    .jwt_issuers
                    .iter()
                    .map(|j| {
                        let mut issuer =
                            plexus_identity::jwt::Issuer::new(&j.issuer, &j.audiences, &j.jwks)
                                .map_err(|e| {
                                    ConfigError(format!("JWT issuer {:?}: {e}", j.issuer))
                                })?;
                        issuer.allow_missing_expiry = j.allow_missing_expiry;
                        Ok(issuer)
                    })
                    .collect::<Result<_, ConfigError>>()?;
                let issuer_names: Vec<&str> =
                    jwt_issuers.iter().map(|j| j.issuer.as_str()).collect();
                InboundCfg {
                    mtls_mode: if i.mtls_mode() == pb::MtlsMode::Strict {
                        MtlsMode::Strict
                    } else {
                        MtlsMode::Permissive
                    },
                    access_policies: i
                        .access_policies
                        .into_iter()
                        .map(|p| convert_access_policy(p, &issuer_names))
                        .collect::<Result<_, _>>()?,
                    http_ports: i
                        .http_ports
                        .iter()
                        .map(|&p| port("inbound HTTP ports", p))
                        .collect::<Result<_, _>>()?,
                    trust_domain: i.trust_domain,
                    jwt_issuers,
                }
            }
        };

        Ok(Self {
            listeners,
            route_tables,
            clusters,
            outbound,
            mesh_endpoints,
            external,
            outbound_policy,
            service_endpoints,
            inbound,
        })
    }
}

/// External destinations by `host:port`; `owner` names them in errors.
fn convert_externals(
    owner: &str,
    destinations: Vec<pb::ExternalDestination>,
) -> Result<Externals, ConfigError> {
    let mut out = Externals::new();
    for d in destinations {
        let protocol = match d.protocol() {
            pb::ExternalProtocol::Http => ExternalProtocol::Http,
            pb::ExternalProtocol::Tls => ExternalProtocol::Tls,
            pb::ExternalProtocol::Unspecified => {
                return err(format!("{owner}: {}: no protocol", d.host));
            }
        };
        let host = d.host.to_ascii_lowercase();
        if host.is_empty() || host.contains(|c: char| c == ':' || c.is_whitespace()) {
            return err(format!("{owner}: invalid host {:?}", d.host));
        }
        let port = port(&format!("{owner}: {host}"), d.port)?;
        let addresses = d
            .addresses
            .iter()
            .map(|a| {
                a.parse()
                    .map_err(|_| ConfigError(format!("{owner}: {host}: invalid address {a:?}")))
            })
            .collect::<Result<_, _>>()?;
        let key = external_key(&host, port);
        let target = ExternalTarget {
            host,
            port,
            protocol,
            addresses,
            gateway_cluster: Some(d.gateway_cluster).filter(|c| !c.is_empty()),
        };
        if out.insert(key.clone(), target).is_some() {
            return err(format!("{owner}: duplicate destination {key}"));
        }
    }
    Ok(out)
}

/// `issuers` are the workload's trusted JWT issuers, which `requestPrincipals`
/// patterns are resolved against.
fn convert_access_policy(
    p: pb::AccessPolicy,
    issuers: &[&str],
) -> Result<AccessPolicyCfg, ConfigError> {
    let deny = match p.action() {
        pb::AccessAction::Allow => false,
        pb::AccessAction::Deny => true,
        pb::AccessAction::Unspecified => {
            return err(format!("access policy {}: no action", p.name));
        }
    };
    let rules = p
        .rules
        .into_iter()
        .map(|r| {
            Ok(AccessRuleCfg {
                ports: r
                    .ports
                    .iter()
                    .map(|&n| port(&format!("access policy {}", p.name), n))
                    .collect::<Result<_, _>>()?,
                from: r
                    .from
                    .into_iter()
                    .map(|s| AccessSourceCfg {
                        principals: s.principals,
                        namespaces: s.namespaces,
                        request_principals: s
                            .request_principals
                            .iter()
                            .map(|r| {
                                crate::authz::PrincipalPattern::resolve(r, issuers.iter().copied())
                            })
                            .collect(),
                    })
                    .collect(),
                methods: r.methods.iter().map(|m| m.to_ascii_uppercase()).collect(),
                paths: r.paths,
                headers: r
                    .headers
                    .into_iter()
                    .map(|h| {
                        http::HeaderName::try_from(h.name.as_str()).map_err(|_| {
                            ConfigError(format!(
                                "access policy {}: invalid header name {:?}",
                                p.name, h.name
                            ))
                        })?;
                        Ok(HeaderConditionCfg {
                            name: h.name.to_ascii_lowercase(),
                            values: h.values,
                        })
                    })
                    .collect::<Result<_, ConfigError>>()?,
                hosts: r.hosts.iter().map(|h| h.to_ascii_lowercase()).collect(),
            })
        })
        .collect::<Result<_, ConfigError>>()?;
    Ok(AccessPolicyCfg {
        name: p.name,
        deny,
        rules,
    })
}

fn convert_cluster(c: pb::Cluster) -> Result<ClusterCfg, ConfigError> {
    if c.name.is_empty() {
        return err("cluster with empty name");
    }
    let protocol = match c.protocol() {
        pb::Protocol::Http2 => UpstreamProtocol::Http2,
        pb::Protocol::Tcp => UpstreamProtocol::Tcp,
        _ => UpstreamProtocol::Http1,
    };
    let lb = match c.lb_policy() {
        pb::LbPolicy::LeastRequest => LbPolicy::LeastRequest,
        pb::LbPolicy::Random => LbPolicy::Random,
        _ => LbPolicy::RoundRobin,
    };
    let endpoints = c
        .endpoints
        .iter()
        .map(|e| {
            Ok(EndpointCfg {
                addr: socket(&format!("cluster {}", c.name), &e.address, e.port)?,
                identities: e.identities.clone(),
            })
        })
        .collect::<Result<Vec<_>, ConfigError>>()?;
    let cb = c.circuit_breaker.unwrap_or_default();
    let outlier = c
        .outlier_detection
        .filter(|o| o.consecutive_errors > 0)
        .map(|o| OutlierCfg {
            consecutive_errors: o.consecutive_errors,
            base_ejection: ms(o.base_ejection_ms).unwrap_or(Duration::from_secs(30)),
            max_ejection_percent: if o.max_ejection_percent == 0 {
                10
            } else {
                o.max_ejection_percent.min(100)
            },
        });
    Ok(ClusterCfg {
        name: c.name,
        protocol,
        lb,
        endpoints,
        connect_timeout: ms(c.connect_timeout_ms).unwrap_or(DEFAULT_CONNECT_TIMEOUT),
        circuit_breaker: CircuitBreakerCfg {
            max_connections: cb.max_connections,
            max_pending_requests: cb.max_pending_requests,
            max_requests: cb.max_requests,
        },
        outlier,
    })
}

fn convert_route_table(rt: pb::RouteTable) -> Result<RouteTable, ConfigError> {
    let mut virtual_hosts = Vec::new();
    for vh in rt.virtual_hosts {
        if vh.domains.is_empty() {
            return err(format!("virtual host {}: no domains", vh.name));
        }
        let mut routes = Vec::new();
        for r in vh.routes {
            let m = r.r#match.unwrap_or_default();
            let path = match m.path {
                Some(pb::route_match::Path::Exact(p)) => PathMatch::Exact(p),
                Some(pb::route_match::Path::Prefix(p)) => PathMatch::Prefix(p),
                None => PathMatch::Prefix("/".into()),
            };
            let headers = m
                .headers
                .into_iter()
                .map(|h| {
                    http::HeaderName::try_from(h.name.as_str())
                        .map_err(|_| ConfigError(format!("invalid header name {:?}", h.name)))?;
                    Ok(HeaderMatch {
                        name: h.name.to_ascii_lowercase(),
                        exact: match h.value {
                            Some(pb::header_match::Value::Exact(v)) => Some(v),
                            _ => None,
                        },
                    })
                })
                .collect::<Result<Vec<_>, ConfigError>>()?;
            let a = r.action.ok_or_else(|| {
                ConfigError(format!("virtual host {}: route without action", vh.name))
            })?;
            let clusters: Vec<(String, u32)> = a
                .clusters
                .into_iter()
                .map(|w| (w.cluster, w.weight))
                .collect();
            let total_weight = clusters.iter().map(|(_, w)| *w).sum::<u32>();
            if total_weight == 0 {
                return err(format!(
                    "virtual host {}: route weights sum to zero",
                    vh.name
                ));
            }
            let retry = a.retry.map_or_else(RetryPolicy::default, |r| RetryPolicy {
                attempts: r.attempts,
                per_try_timeout: ms(r.per_try_timeout_ms),
                on_5xx: r.retry_on.iter().any(|s| s == "5xx"),
                on_gateway_error: r.retry_on.iter().any(|s| s == "gateway-error"),
                on_connect_failure: r.retry_on.iter().any(|s| s == "connect-failure"),
                on_reset: r.retry_on.iter().any(|s| s == "reset"),
            });
            routes.push(Route {
                path,
                headers,
                action: RouteAction {
                    clusters,
                    total_weight,
                    timeout: ms(a.timeout_ms),
                    retry,
                },
            });
        }
        virtual_hosts.push(VirtualHost {
            name: vh.name,
            domains: vh
                .domains
                .into_iter()
                .map(|d| d.to_ascii_lowercase())
                .collect(),
            routes,
        });
    }
    Ok(RouteTable {
        name: rt.name,
        virtual_hosts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cluster(name: &str) -> pb::Cluster {
        pb::Cluster {
            name: name.into(),
            endpoints: vec![pb::Endpoint {
                address: "127.0.0.1".into(),
                port: 8080,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn table(cluster: &str) -> pb::RouteTable {
        pb::RouteTable {
            name: "rt".into(),
            virtual_hosts: vec![pb::VirtualHost {
                name: "vh".into(),
                domains: vec!["*".into()],
                routes: vec![pb::Route {
                    r#match: None,
                    action: Some(pb::RouteAction {
                        clusters: vec![pb::WeightedCluster {
                            cluster: cluster.into(),
                            weight: 1,
                        }],
                        ..Default::default()
                    }),
                }],
            }],
        }
    }

    #[test]
    fn valid_config_converts() {
        let pc = pb::ProxyConfig {
            clusters: vec![cluster("c")],
            route_tables: vec![table("c")],
            listeners: vec![pb::Listener {
                name: "l".into(),
                address: "127.0.0.1".into(),
                port: 15001,
                kind: Some(pb::listener::Kind::Http(pb::HttpListener {
                    route_table: "rt".into(),
                })),
            }],
            ..Default::default()
        };
        let cfg = Config::try_from(pc).unwrap();
        assert_eq!(cfg.listeners.len(), 1);
        assert_eq!(cfg.clusters["c"].endpoints[0].addr.port(), 8080);
    }

    #[test]
    fn unknown_cluster_is_rejected() {
        let pc = pb::ProxyConfig {
            clusters: vec![cluster("c")],
            route_tables: vec![table("missing")],
            ..Default::default()
        };
        let e = Config::try_from(pc).unwrap_err().to_string();
        assert!(e.contains("unknown cluster \"missing\""), "{e}");
    }

    #[test]
    fn duplicate_listener_address_is_rejected() {
        let l = |name: &str| pb::Listener {
            name: name.into(),
            address: "127.0.0.1".into(),
            port: 15001,
            kind: Some(pb::listener::Kind::OutboundCapture(
                pb::OutboundCaptureListener::default(),
            )),
        };
        let pc = pb::ProxyConfig {
            listeners: vec![l("a"), l("b")],
            ..Default::default()
        };
        assert!(Config::try_from(pc).is_err());
    }

    #[test]
    fn external_destinations_are_validated() {
        let dest = |host: &str, address: &str, cluster: &str| pb::ExternalDestination {
            host: host.into(),
            port: 443,
            protocol: pb::ExternalProtocol::Tls.into(),
            addresses: vec![address.into()],
            gateway_cluster: cluster.into(),
        };
        let pc = |d: Vec<pb::ExternalDestination>| pb::ProxyConfig {
            clusters: vec![cluster("egress|gw")],
            external_destinations: d,
            outbound_policy: pb::OutboundPolicy::RegistryOnly.into(),
            ..Default::default()
        };
        let cfg = Config::try_from(pc(vec![dest(
            "API.example.com",
            "203.0.113.7",
            "egress|gw",
        )]))
        .unwrap();
        let t = &cfg.external["api.example.com:443"];
        assert_eq!(t.gateway_cluster.as_deref(), Some("egress|gw"));
        assert_eq!(t.addresses, ["203.0.113.7".parse::<IpAddr>().unwrap()]);
        assert_eq!(cfg.outbound_policy, OutboundPolicy::RegistryOnly);
        assert!(
            cfg.service_endpoints
                .contains(&"127.0.0.1:8080".parse().unwrap())
        );
        for (bad, why) in [
            (
                vec![dest("a.example.com", "not-an-ip", "")],
                "invalid address",
            ),
            (
                vec![dest("a.example.com", "203.0.113.7", "missing")],
                "unknown cluster",
            ),
            (
                vec![dest("a.example.com:1", "203.0.113.7", "")],
                "invalid host",
            ),
            (
                vec![
                    dest("a.example.com", "203.0.113.7", ""),
                    dest("A.example.com", "203.0.113.8", ""),
                ],
                "duplicate destination",
            ),
            (
                vec![pb::ExternalDestination {
                    protocol: 0,
                    ..dest("a.example.com", "203.0.113.7", "")
                }],
                "no protocol",
            ),
        ] {
            let e = Config::try_from(pc(bad)).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
    }
}
