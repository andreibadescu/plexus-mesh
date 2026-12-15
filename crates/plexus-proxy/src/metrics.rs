//! Prometheus metrics exposed on the admin port.

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RequestLabels {
    pub listener: String,
    pub cluster: String,
    pub code: u16,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ClusterLabels {
    pub cluster: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct OverflowLabels {
    pub cluster: String,
    pub kind: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct UpstreamConnectionLabels {
    pub cluster: String,
    /// `http1` or `http2`.
    pub protocol: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TcpLabels {
    pub listener: String,
    pub mtls: String,
    pub peer_identity: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ListenerLabels {
    pub listener: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TlsLabels {
    pub listener: String,
    /// Key exchange group, such as `X25519MLKEM768`.
    pub group: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ExternalLabels {
    pub listener: String,
    /// `host:port`.
    pub destination: String,
    /// The tunnel's peer at an egress listener; empty at a sidecar.
    pub peer_identity: String,
    /// `ok`, `failed`, and at egress listeners `unknown` and `denied`.
    pub result: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct VersionLabels {
    pub version: String,
}

type HistogramFamily = Family<ClusterLabels, Histogram, fn() -> Histogram>;

#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    pub requests: Family<RequestLabels, Counter>,
    pub request_duration: HistogramFamily,
    pub retries: Family<ClusterLabels, Counter>,
    pub overflow: Family<OverflowLabels, Counter>,
    pub ejections: Family<ClusterLabels, Counter>,
    pub upstream_connections: Family<UpstreamConnectionLabels, Counter>,
    pub tcp_connections: Family<TcpLabels, Counter>,
    pub tls_handshakes: Family<TlsLabels, Counter>,
    pub authz_denied: Family<ListenerLabels, Counter>,
    pub jwt_rejected: Family<ListenerLabels, Counter>,
    pub connections_overflow: Family<ListenerLabels, Counter>,
    pub external_connections: Family<ExternalLabels, Counter>,
    pub outbound_blocked: Family<ListenerLabels, Counter>,
    pub node_unknown: Family<ListenerLabels, Counter>,
    pub node_retired: Family<ListenerLabels, Counter>,
    pub config_version: Family<VersionLabels, Gauge>,
    pub config_nacks: Counter,
    pub cert_expiry: Gauge,
}

fn duration_histogram() -> Histogram {
    Histogram::new(exponential_buckets(0.0005, 2.0, 16))
}

impl Default for Metrics {
    fn default() -> Self {
        let mut registry = Registry::default();
        let requests = Family::<RequestLabels, Counter>::default();
        let request_duration: HistogramFamily = Family::new_with_constructor(duration_histogram);
        let retries = Family::<ClusterLabels, Counter>::default();
        let overflow = Family::<OverflowLabels, Counter>::default();
        let ejections = Family::<ClusterLabels, Counter>::default();
        let upstream_connections = Family::<UpstreamConnectionLabels, Counter>::default();
        let tcp_connections = Family::<TcpLabels, Counter>::default();
        let tls_handshakes = Family::<TlsLabels, Counter>::default();
        let authz_denied = Family::<ListenerLabels, Counter>::default();
        let jwt_rejected = Family::<ListenerLabels, Counter>::default();
        let connections_overflow = Family::<ListenerLabels, Counter>::default();
        let external_connections = Family::<ExternalLabels, Counter>::default();
        let outbound_blocked = Family::<ListenerLabels, Counter>::default();
        let node_unknown = Family::<ListenerLabels, Counter>::default();
        let node_retired = Family::<ListenerLabels, Counter>::default();
        let config_version = Family::<VersionLabels, Gauge>::default();
        let config_nacks = Counter::default();
        let cert_expiry = Gauge::default();
        registry.register(
            "plexus_requests",
            "HTTP requests by listener, cluster and status",
            requests.clone(),
        );
        registry.register(
            "plexus_request_duration_seconds",
            "Time to upstream response headers",
            request_duration.clone(),
        );
        registry.register(
            "plexus_upstream_retries",
            "Retried upstream attempts",
            retries.clone(),
        );
        registry.register(
            "plexus_upstream_overflow",
            "Requests rejected by circuit breakers",
            overflow.clone(),
        );
        registry.register(
            "plexus_outlier_ejections",
            "Endpoints ejected by outlier detection",
            ejections.clone(),
        );
        registry.register(
            "plexus_upstream_connections",
            "HTTP connections opened to upstream endpoints by cluster and protocol",
            upstream_connections.clone(),
        );
        registry.register(
            "plexus_tcp_connections",
            "Accepted TCP connections by listener and peer identity",
            tcp_connections.clone(),
        );
        registry.register(
            "plexus_tls_handshakes",
            "TLS handshakes accepted by listener and key exchange group",
            tls_handshakes.clone(),
        );
        registry.register(
            "plexus_authz_denied",
            "Inbound connections or requests refused by access policies",
            authz_denied.clone(),
        );
        registry.register(
            "plexus_jwt_rejected",
            "Inbound requests rejected for an invalid bearer token",
            jwt_rejected.clone(),
        );
        registry.register(
            "plexus_connections_overflow",
            "Gateway connections closed at accept because the listener was at its cap",
            connections_overflow.clone(),
        );
        registry.register(
            "plexus_external_connections",
            "Connections to external destinations by destination, peer and result",
            external_connections.clone(),
        );
        registry.register(
            "plexus_outbound_blocked",
            "Captured connections to unregistered destinations closed under REGISTRY_ONLY",
            outbound_blocked.clone(),
        );
        registry.register(
            "plexus_node_unknown_connections",
            "Node proxy connections closed because their source or destination is not a serving ambient workload",
            node_unknown.clone(),
        );
        registry.register(
            "plexus_node_retired_connections",
            "Node proxy connections closed because a workload they carry left the node",
            node_retired.clone(),
        );
        registry.register(
            "plexus_config_version_info",
            "Applied config version",
            config_version.clone(),
        );
        registry.register(
            "plexus_config_nacks",
            "Rejected config versions",
            config_nacks.clone(),
        );
        registry.register(
            "plexus_cert_expiry_timestamp_seconds",
            "Expiry of the current workload certificate",
            cert_expiry.clone(),
        );
        Self {
            registry,
            requests,
            request_duration,
            retries,
            overflow,
            ejections,
            upstream_connections,
            tcp_connections,
            tls_handshakes,
            authz_denied,
            jwt_rejected,
            connections_overflow,
            external_connections,
            outbound_blocked,
            node_unknown,
            node_retired,
            config_version,
            config_nacks,
            cert_expiry,
        }
    }
}

impl Metrics {
    pub fn encode(&self) -> String {
        let mut out = String::new();
        // Writing to a String cannot fail.
        let _ = prometheus_client::encoding::text::encode(&mut out, &self.registry);
        out
    }

    /// Count a TLS handshake accepted on `listener`.
    pub fn handshake(&self, listener: &str, conn: &rustls::CommonState) {
        self.tls_handshakes
            .get_or_create(&TlsLabels {
                listener: listener.to_owned(),
                group: plexus_identity::key_exchange_group(conn).to_owned(),
            })
            .inc();
    }

    pub fn set_version(&self, version: &str) {
        self.config_version.clear();
        self.config_version
            .get_or_create(&VersionLabels {
                version: version.to_owned(),
            })
            .set(1);
    }
}
