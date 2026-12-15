//! Talking to the control plane: workload certificates and PXDS config.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use plexus_api::v1::certificates_client::CertificatesClient;
use plexus_api::v1::discovery_client::DiscoveryClient;
use plexus_api::v1::{self as pb, DiscoveryRequest, DiscoveryResponse, Node, SignRequest};
use plexus_identity::{WorkloadCert, generate_csr};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

use crate::ProxyState;
use crate::config::Config;

pub(crate) const MIN_BACKOFF: Duration = Duration::from_millis(200);
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Where the workload token comes from. Files are re-read on every call
/// because kubelet rotates projected tokens.
#[derive(Debug, Clone)]
pub enum TokenSource {
    File(PathBuf),
    Static(String),
}

impl TokenSource {
    fn read(&self) -> Result<String> {
        match self {
            Self::File(p) => Ok(std::fs::read_to_string(p)
                .with_context(|| format!("read token {}", p.display()))?
                .trim()
                .to_owned()),
            Self::Static(t) => Ok(t.clone()),
        }
    }

    pub(crate) fn authorize<T>(&self, req: &mut tonic::Request<T>) -> Result<()> {
        let value = format!("Bearer {}", self.read()?)
            .parse()
            .map_err(|_| anyhow!("token is not a valid header value"))?;
        req.metadata_mut().insert(plexus_api::AUTHORIZATION, value);
        Ok(())
    }
}

/// A lazily connected TLS channel to the control plane.
pub fn channel(url: &str, server_name: &str, root_pem: &str) -> Result<Channel> {
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(root_pem))
        .domain_name(server_name);
    Ok(Endpoint::from_shared(url.to_owned())?
        .tls_config(tls)?
        .connect_timeout(Duration::from_secs(5))
        .tcp_nodelay(true)
        .connect_lazy())
}

/// Request a new workload certificate and install it with the trust bundle.
pub async fn fetch_cert(
    state: &ProxyState,
    channel: &Channel,
    token: &TokenSource,
    ttl: Duration,
) -> Result<()> {
    let (key, csr) = generate_csr(&[])?;
    let pod = state.pod.clone().unwrap_or_default();
    let mut req = tonic::Request::new(SignRequest {
        csr_pem: csr,
        ttl_seconds: u32::try_from(ttl.as_secs()).unwrap_or(u32::MAX),
        namespace: pod.namespace,
        pod_name: pod.name,
    });
    token.authorize(&mut req)?;
    let resp = CertificatesClient::new(channel.clone())
        .sign(req)
        .await
        .context("sign certificate")?
        .into_inner();
    let cert = WorkloadCert::from_pem(&resp.cert_chain_pem, &key.serialize_pem())?;
    state.certs.set_trust_bundle(&resp.trust_bundle_pem)?;
    let expiry = cert
        .not_after
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    state
        .metrics
        .cert_expiry
        .set(i64::try_from(expiry).unwrap_or(i64::MAX));
    tracing::info!(identity = %cert.identity, serial = %cert.serial, "workload certificate installed");
    state.certs.set_cert(cert);
    Ok(())
}

/// Keep retrying until the first certificate is installed.
pub async fn first_cert(state: &ProxyState, channel: &Channel, token: &TokenSource, ttl: Duration) {
    let mut backoff = MIN_BACKOFF;
    while let Err(e) = fetch_cert(state, channel, token, ttl).await {
        tracing::warn!(error = %format!("{e:#}"), "certificate request failed; retrying");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// Renew at half life, forever.
pub async fn rotate(state: Arc<ProxyState>, channel: Channel, token: TokenSource, ttl: Duration) {
    loop {
        let wait = state
            .certs
            .cert()
            .and_then(|c| c.renew_at().duration_since(SystemTime::now()).ok())
            .unwrap_or_default()
            .max(Duration::from_millis(500));
        tokio::time::sleep(wait).await;
        first_cert(&state, &channel, &token, ttl).await;
    }
}

/// The PXDS config of the version the proxy applied: the base of deltas.
#[derive(Debug, Default)]
pub struct Applied {
    pub version: String,
    pub config: Option<pb::ProxyConfig>,
}

/// The complete config a response gives: its config, or its delta applied to
/// the config of the version the proxy runs.
fn complete_config(applied: &Applied, resp: DiscoveryResponse) -> Result<pb::ProxyConfig> {
    match (resp.config, resp.delta) {
        (Some(config), None) => Ok(config),
        (None, Some(delta)) => match &applied.config {
            Some(base) if applied.version == delta.base_version => {
                plexus_api::delta::apply(base, &delta).map_err(|e| anyhow!(e))
            }
            _ => Err(anyhow!(
                "delta for version {:?}, but version {:?} is applied",
                delta.base_version,
                applied.version
            )),
        },
        _ => Err(anyhow!("response needs exactly one of config and delta")),
    }
}

/// Apply one response and build the ACK or NACK for it. `applied` changes only
/// when the config is applied.
pub async fn handle_response(
    state: &Arc<ProxyState>,
    applied: &mut Applied,
    resp: DiscoveryResponse,
) -> DiscoveryRequest {
    let version = resp.version_info.clone();
    let nonce = resp.nonce.clone();
    let result = async {
        let config = complete_config(applied, resp)?;
        let cfg = Config::try_from(config.clone())?;
        state.apply(&version, cfg).await?;
        Ok::<_, anyhow::Error>(config)
    }
    .await;
    match result {
        Ok(config) => {
            tracing::info!(%version, "config applied");
            *applied = Applied {
                version: version.clone(),
                config: Some(config),
            };
            DiscoveryRequest {
                version_info: version,
                response_nonce: nonce,
                ..Default::default()
            }
        }
        Err(e) => {
            state.metrics.config_nacks.inc();
            tracing::warn!(%version, error = %format!("{e:#}"), "config rejected");
            DiscoveryRequest {
                version_info: state.version.load().to_string(),
                response_nonce: nonce,
                error_detail: format!("{e:#}"),
                ..Default::default()
            }
        }
    }
}

/// Run the PXDS stream forever, reconnecting with backoff.
pub async fn discovery(state: Arc<ProxyState>, channel: Channel, token: TokenSource, node: Node) {
    let mut backoff = MIN_BACKOFF;
    // Kept across streams, so a control plane can send deltas on it after a reconnect.
    let mut applied = Applied::default();
    let node = Node {
        accepts_deltas: true,
        ..node
    };
    loop {
        match stream_once(&state, &channel, &token, &node, &mut applied).await {
            Ok(received) => {
                tracing::warn!("discovery stream closed");
                if received {
                    backoff = MIN_BACKOFF;
                }
            }
            Err((e, received)) => {
                tracing::warn!(error = %format!("{e:#}"), "discovery stream failed");
                if received {
                    backoff = MIN_BACKOFF;
                }
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// One stream. Returns whether at least one response arrived.
async fn stream_once(
    state: &Arc<ProxyState>,
    channel: &Channel,
    token: &TokenSource,
    node: &Node,
    applied: &mut Applied,
) -> Result<bool, (anyhow::Error, bool)> {
    let (tx, rx) = mpsc::channel(4);
    let first = DiscoveryRequest {
        node: Some(node.clone()),
        version_info: state.version.load().to_string(),
        ..Default::default()
    };
    tx.send(first)
        .await
        .map_err(|e| (anyhow!(e.to_string()), false))?;
    let mut req = tonic::Request::new(ReceiverStream::new(rx));
    token.authorize(&mut req).map_err(|e| (e, false))?;
    let mut stream = DiscoveryClient::new(channel.clone())
        .stream(req)
        .await
        .map_err(|e| (anyhow!(e), false))?
        .into_inner();
    let mut received = false;
    loop {
        let resp = match stream.message().await {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(received),
            Err(e) => return Err((anyhow!(e), received)),
        };
        received = true;
        let reply = handle_response(state, applied, resp).await;
        if tx.send(reply).await.is_err() {
            return Ok(received);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GatewayLimits;
    use plexus_api::v1::{Cluster, ConfigDelta, InboundPolicy};
    use plexus_identity::CertStore;

    fn response(
        version: &str,
        config: Option<pb::ProxyConfig>,
        delta: Option<ConfigDelta>,
    ) -> DiscoveryResponse {
        DiscoveryResponse {
            version_info: version.into(),
            nonce: version.into(),
            config,
            delta,
        }
    }

    fn cluster(name: &str) -> Cluster {
        Cluster {
            name: name.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_delta_for_another_version_is_rejected() {
        let state = ProxyState::new(
            CertStore::new("cluster.local"),
            std::env::temp_dir(),
            GatewayLimits::default(),
        )
        .unwrap();
        let mut applied = Applied::default();
        let v1 = pb::ProxyConfig {
            clusters: vec![cluster("a")],
            inbound: Some(InboundPolicy::default()),
            ..Default::default()
        };
        let ack = handle_response(&state, &mut applied, response("v1", Some(v1), None)).await;
        assert_eq!(
            (ack.version_info.as_str(), ack.error_detail.as_str()),
            ("v1", "")
        );

        let stale = ConfigDelta {
            base_version: "v0".into(),
            clusters: vec![cluster("b")],
            ..Default::default()
        };
        let nack = handle_response(&state, &mut applied, response("v2", None, Some(stale))).await;
        assert_eq!(nack.version_info, "v1");
        assert_eq!(nack.response_nonce, "v2");
        assert_eq!(
            nack.error_detail,
            r#"delta for version "v0", but version "v1" is applied"#
        );
        assert_eq!(state.version.load().as_str(), "v1");
        assert_eq!(applied.version, "v1");
        let names: Vec<_> = state.config.load().clusters.keys().cloned().collect();
        assert_eq!(names, vec!["a".to_owned()]);

        let both = handle_response(
            &state,
            &mut applied,
            response(
                "v2",
                Some(pb::ProxyConfig::default()),
                Some(ConfigDelta::default()),
            ),
        )
        .await;
        assert_eq!(
            both.error_detail,
            "response needs exactly one of config and delta"
        );

        let good = ConfigDelta {
            base_version: "v1".into(),
            clusters: vec![cluster("b")],
            ..Default::default()
        };
        let ack = handle_response(&state, &mut applied, response("v2", None, Some(good))).await;
        assert_eq!(
            (ack.version_info.as_str(), ack.error_detail.as_str()),
            ("v2", "")
        );
        assert_eq!(state.version.load().as_str(), "v2");
        let mut names: Vec<_> = state.config.load().clusters.keys().cloned().collect();
        names.sort();
        assert_eq!(names, vec!["a".to_owned(), "b".to_owned()]);
    }
}
