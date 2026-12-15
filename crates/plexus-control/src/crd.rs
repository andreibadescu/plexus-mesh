//! `TrafficRoute` and `DestinationPolicy` (group `mesh.plexus.dev`). The same
//! spec types are used by the local YAML file source.

use std::collections::BTreeMap;

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Routing rules for traffic to one or more services.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "TrafficRoute",
    namespaced,
    shortname = "tr"
)]
#[serde(rename_all = "camelCase")]
pub struct TrafficRouteSpec {
    /// Services this route applies to: `name`, `name.namespace` or the full DNS name.
    pub hosts: Vec<String>,
    /// Ordered HTTP rules; the first matching rule wins.
    #[serde(default)]
    pub http: Vec<HttpRule>,
    /// Gateways that serve this route: `name` (in this namespace) or
    /// `namespace/name`. With gateways, `hosts` are the host names clients use at
    /// those gateways, and the route no longer applies inside the mesh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gateways: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HttpRule {
    /// Any of these must match; empty matches every request.
    #[serde(default)]
    pub matches: Vec<HttpMatch>,
    pub route: Vec<RouteDestination>,
    /// Timeout for the whole request including retries, such as `500ms` or `5s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<Retries>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HttpMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathMatch>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, HeaderMatch>,
}

/// Set `exact` or `prefix`; `exact` wins when both are set.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PathMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HeaderMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<String>,
    /// Match when the header is present, whatever its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present: Option<bool>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RouteDestination {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Relative weight; defaults to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Retries {
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_try_timeout: Option<String>,
    /// Comma-separated: `5xx`, `gateway-error`, `connect-failure`, `reset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_on: Option<String>,
}

/// Traffic policy for one service.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "DestinationPolicy",
    namespaced,
    shortname = "dp"
)]
#[serde(rename_all = "camelCase")]
pub struct DestinationPolicySpec {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_balancer: Option<LoadBalancer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_pool: Option<ConnectionPool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outlier_detection: Option<OutlierDetection>,
    #[serde(default)]
    pub subsets: Vec<Subset>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LoadBalancer {
    RoundRobin,
    LeastRequest,
    Random,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionPool {
    #[serde(default)]
    pub max_connections: u32,
    #[serde(default)]
    pub max_pending_requests: u32,
    #[serde(default)]
    pub max_requests: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutlierDetection {
    pub consecutive_errors: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ejection_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ejection_percent: Option<u32>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subset {
    pub name: String,
    pub labels: BTreeMap<String, String>,
}

/// Workloads a policy applies to: pods in the policy's namespace (or every
/// namespace, for the root namespace) with all of these labels. Empty selects all.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadSelector {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub match_labels: BTreeMap<String, String>,
}

impl WorkloadSelector {
    pub fn is_empty(&self) -> bool {
        self.match_labels.is_empty()
    }

    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        self.match_labels
            .iter()
            .all(|(k, v)| labels.get(k) == Some(v))
    }
}

/// Who may call the selected workloads: per connection, or per request for rules
/// with request fields on HTTP ports.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "AccessPolicy",
    namespaced,
    shortname = "ap"
)]
#[serde(rename_all = "camelCase")]
pub struct AccessPolicySpec {
    #[serde(default)]
    pub selector: WorkloadSelector,
    #[serde(default)]
    pub action: AccessAction,
    /// Any rule may match. An ALLOW policy without rules admits nothing.
    #[serde(default)]
    pub rules: Vec<AccessRule>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AccessAction {
    #[default]
    Allow,
    Deny,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccessRule {
    /// Any source may match; empty matches every peer.
    #[serde(default)]
    pub from: Vec<AccessSource>,
    /// Destination ports; empty matches every port.
    #[serde(default)]
    #[schemars(inner(range(min = 1)))]
    pub ports: Vec<u16>,
    /// HTTP methods; empty matches every method. Checked per request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    /// Request paths, exact or with a `*` prefix or suffix wildcard. Checked per request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Header name to allowed values (same wildcards; `*` only asks for presence).
    /// Every listed header must match. Checked per request.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Vec<String>>,
    /// Destination host names: exact, `*.suffix` or `*`. Checked per request
    /// against the Host without its port, and at egress gateway listeners
    /// against the host of each tunnel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
}

impl AccessRule {
    /// Whether the rule needs HTTP request details to be evaluated.
    pub fn has_request_fields(&self) -> bool {
        !self.methods.is_empty()
            || !self.paths.is_empty()
            || !self.headers.is_empty()
            || !self.hosts.is_empty()
            || self.from.iter().any(|s| !s.request_principals.is_empty())
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccessSource {
    /// SPIFFE IDs; a trailing `*` matches by prefix.
    #[serde(default)]
    pub principals: Vec<String>,
    /// Peer namespaces, from the SPIFFE ID.
    #[serde(default)]
    pub namespaces: Vec<String>,
    /// `<issuer>/<subject>` of a validated JWT, with the same wildcards. Checked per request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_principals: Vec<String>,
}

/// mTLS mode for a namespace or selected workloads.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "MtlsPolicy",
    namespaced,
    shortname = "mp"
)]
#[serde(rename_all = "camelCase")]
pub struct MtlsPolicySpec {
    /// Empty applies to the whole namespace.
    #[serde(default)]
    pub selector: WorkloadSelector,
    pub mode: crate::model::MtlsMode,
}

/// JWT issuers whose bearer tokens the selected workloads accept.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "JwtPolicy",
    namespaced,
    shortname = "jp"
)]
#[serde(rename_all = "camelCase")]
pub struct JwtPolicySpec {
    #[serde(default)]
    pub selector: WorkloadSelector,
    #[serde(default)]
    pub issuers: Vec<JwtIssuer>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct JwtIssuer {
    /// Value of the token's `iss` claim.
    pub issuer: String,
    /// When set, the token's `aud` must contain one of these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audiences: Vec<String>,
    /// The issuer's public keys as a JSON Web Key Set.
    pub jwks: String,
    /// Accept tokens without `exp`, which then never expire. By default they are refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_missing_expiry: bool,
}

/// Listeners on gateway pods, which take requests from outside the mesh.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "Gateway",
    namespaced,
    shortname = "gw"
)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySpec {
    /// Gateway pods (annotated `plexus.dev/inject: gateway`) in this namespace
    /// with all of these labels.
    #[serde(default)]
    pub selector: WorkloadSelector,
    /// Namespaces whose TrafficRoutes may bind to this Gateway; `*` admits every
    /// namespace. Empty admits this namespace only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_namespaces: Vec<String>,
    #[serde(default)]
    pub listeners: Vec<GatewayListener>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GatewayListener {
    pub name: String,
    /// Port on the gateway pod. One listener per port: a later Gateway's listener
    /// on a port already in use is skipped. Only the first `EGRESS` listener of a
    /// Gateway is used.
    #[schemars(range(min = 1))]
    pub port: u16,
    #[serde(default)]
    pub protocol: GatewayProtocol,
    /// Host names served: exact, `*.suffix` or `*`. Empty serves every host. On
    /// an `EGRESS` listener, the ExternalService hosts it connects to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    /// Required for HTTPS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<GatewayTls>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GatewayProtocol {
    #[default]
    Http,
    Https,
    /// Tunnels from sidecars, over mesh mTLS, to the ExternalServices that name
    /// this Gateway as their egress gateway.
    Egress,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GatewayTls {
    /// Directory under the gateway proxy's certificate directory
    /// (`/etc/plexus/certs`) that holds `tls.crt` and `tls.key`: mount the TLS
    /// Secret there. Lowercase letters, digits, `-` and `.`.
    pub credential_name: String,
}

/// Hosts outside the mesh that workloads call by name, directly or through an
/// egress gateway.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "ExternalService",
    namespaced,
    shortname = "es"
)]
#[serde(rename_all = "camelCase")]
pub struct ExternalServiceSpec {
    /// DNS names, as clients use them. Each host and port belongs to the first
    /// ExternalService in namespace and name order that lists it.
    pub hosts: Vec<String>,
    pub ports: Vec<ExternalPort>,
    /// IP addresses to connect to instead of resolving the host names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    /// Gateway whose `EGRESS` listener carries this traffic: `name` (in this
    /// namespace) or `namespace/name`. Without it, sidecars connect directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_gateway: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPort {
    #[serde(default)]
    pub name: String,
    #[schemars(range(min = 1))]
    pub port: u16,
    pub protocol: ExternalProtocol,
}

/// How a sidecar learns the host of a captured connection.
#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExternalProtocol {
    /// Plaintext HTTP/1: the Host of the first request.
    Http,
    /// The application's own TLS: the server name of its ClientHello.
    Tls,
}

/// The services and external hosts that the selected sidecars get.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[kube(
    group = "mesh.plexus.dev",
    version = "v1alpha1",
    kind = "ProxyScope",
    namespaced,
    shortname = "ps"
)]
#[serde(rename_all = "camelCase")]
pub struct ProxyScopeSpec {
    /// Empty applies to the whole namespace, or, in the root namespace, to
    /// every namespace without a scope of its own.
    #[serde(default)]
    pub selector: WorkloadSelector,
    /// `namespace/host` entries. The namespace is a name, `.` for the proxy's
    /// own namespace or `*` for any. The host is `*`, a service name or an
    /// ExternalService host, exactly or as `*.suffix`.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// Every CRD manifest, as written to `deploy/crds.yaml`.
pub fn manifests() -> anyhow::Result<String> {
    use kube::CustomResourceExt;
    let mut out = String::from("# Generated by `plexus-control crds`. Do not edit.\n");
    for crd in [
        TrafficRoute::crd(),
        DestinationPolicy::crd(),
        AccessPolicy::crd(),
        MtlsPolicy::crd(),
        JwtPolicy::crd(),
        Gateway::crd(),
        ExternalService::crd(),
        ProxyScope::crd(),
    ] {
        out.push_str("---\n");
        out.push_str(&serde_yaml::to_string(&crd)?);
    }
    Ok(out)
}
