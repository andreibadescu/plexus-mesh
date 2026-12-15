//! The mesh model the translator works from, built by the file or Kubernetes source.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::crd::{
    AccessPolicySpec, DestinationPolicySpec, ExternalServiceSpec, GatewaySpec, JwtPolicySpec,
    MtlsPolicySpec, ProxyScopeSpec, TrafficRouteSpec,
};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MtlsMode {
    #[default]
    Permissive,
    Strict,
}

/// What sidecars do with captured connections to unknown destinations.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OutboundPolicy {
    /// Pass them through.
    #[default]
    AllowAny,
    /// Close them: only services, mesh and service endpoints and
    /// ExternalServices are reachable.
    RegistryOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MeshSettings {
    pub trust_domain: String,
    pub cluster_domain: String,
    pub mtls_mode: MtlsMode,
    /// Give every proxy iptables capture listeners (Kubernetes sidecars).
    pub capture: bool,
    /// Namespace whose policies apply mesh-wide.
    pub root_namespace: String,
    pub outbound_policy: OutboundPolicy,
}

impl Default for MeshSettings {
    fn default() -> Self {
        Self {
            trust_domain: "cluster.local".into(),
            cluster_domain: "cluster.local".into(),
            mtls_mode: MtlsMode::Permissive,
            capture: false,
            root_namespace: "plexus-system".into(),
            outbound_policy: OutboundPolicy::AllowAny,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppProtocol {
    Http,
    Http2,
    Tcp,
}

impl AppProtocol {
    pub fn is_http(self) -> bool {
        self != Self::Tcp
    }

    /// Detects the protocol from `appProtocol` or the port name prefix. HTTPS is
    /// TLS to the proxy, so it is TCP.
    pub fn detect(app_protocol: Option<&str>, port_name: &str) -> Self {
        let p = app_protocol.unwrap_or(port_name).to_ascii_lowercase();
        if p.starts_with("http2") || p.starts_with("grpc") || p.starts_with("kubernetes.io/h2c") {
            Self::Http2
        } else if p.starts_with("https") {
            Self::Tcp
        } else if p.starts_with("http") {
            Self::Http
        } else {
            Self::Tcp
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicePort {
    #[serde(default)]
    pub name: String,
    pub port: u16,
    pub protocol: AppProtocol,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub address: IpAddr,
    /// Target port for every service port, unless `ports` names one.
    #[serde(default)]
    pub port: Option<u16>,
    /// Target port by service port name.
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub service_account: Option<String>,
    /// The endpoint runs a plexus-proxy sidecar and accepts mesh mTLS.
    #[serde(default)]
    pub mesh: bool,
}

impl Endpoint {
    pub fn target_port(&self, sp: &ServicePort) -> u16 {
        self.ports
            .get(&sp.name)
            .copied()
            .or(self.port)
            .unwrap_or(sp.port)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub name: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Cluster IP, used to match captured connections.
    #[serde(default)]
    pub vip: Option<IpAddr>,
    pub ports: Vec<ServicePort>,
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
}

pub fn default_namespace() -> String {
    "default".into()
}

impl Service {
    pub fn fqdn(&self, cluster_domain: &str) -> String {
        format!("{}.{}.svc.{cluster_domain}", self.name, self.namespace)
    }
}

/// A namespaced spec, as in Kubernetes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Named<T> {
    pub name: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub spec: T,
}

/// Explicit listeners for a proxy that runs without iptables (local mode).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProxy {
    pub id: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Workload labels, used by policy selectors.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// When set, only a proxy authenticated as this service account gets this entry.
    #[serde(default)]
    pub service_account: Option<String>,
    /// A gateway gets the listeners of the Gateways that select it.
    #[serde(default)]
    pub gateway: bool,
    #[serde(default)]
    pub listeners: Vec<LocalListener>,
    #[serde(default)]
    pub inbound: Vec<LocalInbound>,
    /// Outbound capture listeners with a fixed original destination.
    #[serde(default)]
    pub captures: Vec<LocalCapture>,
}

/// A listener that treats every connection as captured on its way to
/// `original_destination`, as iptables capture would.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCapture {
    pub name: String,
    #[serde(default = "localhost")]
    pub address: String,
    pub port: u16,
    pub original_destination: std::net::SocketAddr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalListener {
    pub name: String,
    #[serde(default = "localhost")]
    pub address: String,
    pub port: u16,
    pub protocol: AppProtocol,
    /// HTTP: serve the route table of this service port. TCP: forward to `service` on this port.
    pub service_port: u16,
    /// TCP only.
    #[serde(default)]
    pub service: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalInbound {
    pub name: String,
    #[serde(default = "localhost")]
    pub address: String,
    pub port: u16,
    pub target_port: u16,
    /// `http` or `http2` lets request-level policy apply to `target_port`.
    #[serde(default = "tcp")]
    pub protocol: AppProtocol,
}

fn tcp() -> AppProtocol {
    AppProtocol::Tcp
}

fn localhost() -> String {
    "127.0.0.1".into()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mesh {
    #[serde(default)]
    pub settings: MeshSettings,
    #[serde(default)]
    pub services: Vec<Service>,
    #[serde(default)]
    pub routes: Vec<Named<TrafficRouteSpec>>,
    #[serde(default)]
    pub policies: Vec<Named<DestinationPolicySpec>>,
    #[serde(default)]
    pub proxies: Vec<LocalProxy>,
    #[serde(default)]
    pub access_policies: Vec<Named<AccessPolicySpec>>,
    #[serde(default)]
    pub mtls_policies: Vec<Named<MtlsPolicySpec>>,
    #[serde(default)]
    pub jwt_policies: Vec<Named<JwtPolicySpec>>,
    #[serde(default)]
    pub gateways: Vec<Named<GatewaySpec>>,
    #[serde(default)]
    pub external_services: Vec<Named<ExternalServiceSpec>>,
    #[serde(default)]
    pub proxy_scopes: Vec<Named<ProxyScopeSpec>>,
    /// Meshed pods and their labels (filled by the Kubernetes source).
    #[serde(default)]
    pub workloads: Vec<Workload>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workload {
    pub namespace: String,
    pub name: String,
    /// The pod's service account; a proxy only gets this pod's labels when its
    /// token belongs to the same account.
    #[serde(default)]
    pub service_account: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// The pod's IP address, to find the Service ports that target it.
    #[serde(default)]
    pub address: Option<IpAddr>,
    /// The pod runs a gateway proxy (annotation `plexus.dev/inject: gateway`).
    #[serde(default)]
    pub gateway: bool,
    /// The pod is ready and not being deleted.
    #[serde(default = "yes")]
    pub ready: bool,
    /// The node the pod runs on.
    #[serde(default)]
    pub node: Option<String>,
    /// The node proxy carries the pod's traffic (ambient mode).
    #[serde(default)]
    pub ambient: bool,
}

fn yes() -> bool {
    true
}

impl Mesh {
    /// Resolve `name`, `name.ns`, `name.ns.svc` or the full name, relative to `ns`.
    pub fn resolve(&self, host: &str, ns: &str) -> Option<&Service> {
        let suffix = format!(".svc.{}", self.settings.cluster_domain);
        let host = host
            .strip_suffix(&suffix)
            .or_else(|| host.strip_suffix(".svc"))
            .unwrap_or(host);
        let (name, namespace) = host.split_once('.').unwrap_or((host, ns));
        self.services
            .iter()
            .find(|s| s.name == name && s.namespace == namespace)
    }

    pub fn policy_for(&self, svc: &Service) -> Option<&Named<DestinationPolicySpec>> {
        self.policies.iter().find(|p| {
            self.resolve(&p.spec.host, &p.namespace)
                .is_some_and(|s| s.name == svc.name && s.namespace == svc.namespace)
        })
    }

    /// Sort everything so that the same input always gives the same config bytes.
    pub fn normalize(&mut self) {
        self.services
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        for s in &mut self.services {
            s.endpoints
                .sort_by(|a, b| (a.address, a.port, &a.ports).cmp(&(b.address, b.port, &b.ports)));
        }
        self.routes
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.policies
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.access_policies
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.mtls_policies
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.jwt_policies
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.gateways
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.external_services
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.proxy_scopes
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        self.workloads
            .sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    }
}

/// Parse `250ms`, `5s`, `2m` or `1h`.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("{s:?}: missing unit (ms, s, m or h)"))?;
    let (num, unit) = s.split_at(split);
    let n: u64 = num.parse().map_err(|_| format!("{s:?}: invalid number"))?;
    match unit {
        "ms" => Ok(Duration::from_millis(n)),
        "s" => Ok(Duration::from_secs(n)),
        "m" => Ok(Duration::from_secs(n * 60)),
        "h" => Ok(Duration::from_secs(n * 3600)),
        _ => Err(format!("{s:?}: unknown unit {unit:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("250ms"), Ok(Duration::from_millis(250)));
        assert_eq!(parse_duration("5s"), Ok(Duration::from_secs(5)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert!(parse_duration("5").is_err());
        assert!(parse_duration("1.5s").is_err());
        assert!(parse_duration("3d").is_err());
    }

    /// Scenario: Ports named https are treated as TCP
    #[test]
    fn protocol_detection() {
        assert_eq!(AppProtocol::detect(None, "http"), AppProtocol::Http);
        assert_eq!(AppProtocol::detect(None, "http-web"), AppProtocol::Http);
        assert_eq!(AppProtocol::detect(None, "grpc"), AppProtocol::Http2);
        assert_eq!(
            AppProtocol::detect(Some("http2"), "web"),
            AppProtocol::Http2
        );
        assert_eq!(AppProtocol::detect(None, "redis"), AppProtocol::Tcp);
        assert_eq!(AppProtocol::detect(None, "https"), AppProtocol::Tcp);
        assert_eq!(AppProtocol::detect(None, "https-web"), AppProtocol::Tcp);
        assert_eq!(AppProtocol::detect(Some("https"), "http"), AppProtocol::Tcp);
    }

    #[test]
    fn host_resolution() {
        let svc = |name: &str, ns: &str| Service {
            name: name.into(),
            namespace: ns.into(),
            vip: None,
            ports: vec![],
            endpoints: vec![],
        };
        let mesh = Mesh {
            services: vec![svc("echo", "demo"), svc("echo", "other")],
            ..Default::default()
        };
        let ns = |h: &str| mesh.resolve(h, "demo").map(|s| s.namespace.clone());
        assert_eq!(ns("echo").as_deref(), Some("demo"));
        assert_eq!(ns("echo.other").as_deref(), Some("other"));
        assert_eq!(ns("echo.other.svc").as_deref(), Some("other"));
        assert_eq!(ns("echo.other.svc.cluster.local").as_deref(), Some("other"));
        assert_eq!(ns("missing"), None);
    }
}
