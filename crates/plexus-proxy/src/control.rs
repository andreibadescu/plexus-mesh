//! Talking to the control plane: workload certificates and PXDS config.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use plexus_api::v1::certificates_client::CertificatesClient;
use plexus_api::v1::discovery_client::DiscoveryClient;
use plexus_api::v1::{DiscoveryRequest, Node, SignRequest};
use plexus_identity::{WorkloadCert, generate_csr};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

use crate::ProxyState;
use crate::config::Config;

const MIN_BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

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

    fn authorize<T>(&self, req: &mut tonic::Request<T>) -> Result<()> {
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
    let mut req = tonic::Request::new(SignRequest {
        csr_pem: csr,
        ttl_seconds: u32::try_from(ttl.as_secs()).unwrap_or(u32::MAX),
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

/// Run the PXDS stream forever, reconnecting with backoff.
pub async fn discovery(state: Arc<ProxyState>, channel: Channel, token: TokenSource, node: Node) {
    let mut backoff = MIN_BACKOFF;
    loop {
        match stream_once(&state, &channel, &token, &node).await {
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
        let applied = match resp.config {
            Some(pc) => match Config::try_from(pc) {
                Ok(cfg) => state.apply(&resp.version_info, cfg).await,
                Err(e) => Err(anyhow!(e)),
            },
            None => Err(anyhow!("response without config")),
        };
        let reply = match applied {
            Ok(()) => {
                tracing::info!(version = %resp.version_info, "config applied");
                DiscoveryRequest {
                    version_info: resp.version_info,
                    response_nonce: resp.nonce,
                    ..Default::default()
                }
            }
            Err(e) => {
                state.metrics.config_nacks.inc();
                tracing::warn!(version = %resp.version_info, error = %format!("{e:#}"), "config rejected");
                DiscoveryRequest {
                    version_info: state.version.load().to_string(),
                    response_nonce: resp.nonce,
                    error_detail: format!("{e:#}"),
                    ..Default::default()
                }
            }
        };
        if tx.send(reply).await.is_err() {
            return Ok(received);
        }
    }
}
