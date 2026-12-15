//! Gateway listeners: requests from outside the mesh, in plaintext or over TLS
//! with a credential read from the proxy's certificate directory.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use arc_swap::ArcSwap;
use rustls::ServerConfig;
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;
use tokio::net::TcpStream;

use crate::ProxyState;
use crate::config::ListenerCfg;
use crate::http::{self, Edge, HttpCtx};

/// How often a credential's files are re-read, at most.
pub const RELOAD_CHECK: Duration = Duration::from_secs(5);

/// Limits for connections on gateway listeners, which come from outside the mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatewayLimits {
    /// A connection with no request in progress for this long is closed,
    /// including one that has not completed its first request headers.
    pub idle_timeout: Duration,
    /// Connections each gateway listener holds at once; further ones are
    /// closed as soon as they are accepted.
    pub max_connections: usize,
    /// Timeout for requests on HTTP and HTTPS gateway listeners whose route
    /// sets none, until the response starts; `None` turns it off.
    pub request_timeout: Option<Duration>,
    /// An egress tunnel that moves no bytes in either direction for this long
    /// is closed; `None` turns it off.
    pub tunnel_idle_timeout: Option<Duration>,
}

impl Default for GatewayLimits {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(30),
            max_connections: 10_000,
            request_timeout: Some(Duration::from_secs(60)),
            tunnel_idle_timeout: Some(Duration::from_secs(3600)),
        }
    }
}
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CERT_FILE: &str = "tls.crt";
const KEY_FILE: &str = "tls.key";

struct Loaded {
    cert: Vec<u8>,
    key: Vec<u8>,
    config: Arc<ServerConfig>,
}

impl Loaded {
    fn read(dir: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
        let read = |name: &str| {
            let path = dir.join(name);
            std::fs::read(&path).with_context(|| format!("read {}", path.display()))
        };
        Ok((read(CERT_FILE)?, read(KEY_FILE)?))
    }

    fn build(cert: Vec<u8>, key: Vec<u8>) -> Result<Self> {
        let chain = plexus_identity::parse_certs(
            std::str::from_utf8(&cert).context("tls.crt is not PEM text")?,
        )
        .context("parse tls.crt")?;
        let key_der = PrivateKeyDer::from_pem_slice(&key).context("parse tls.key")?;
        let mut config = ServerConfig::builder_with_provider(plexus_identity::provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(chain, key_der)
            .context("tls.crt and tls.key do not form a usable pair")?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Self {
            cert,
            key,
            config: Arc::new(config),
        })
    }
}

/// A gateway TLS certificate and key from `<cert dir>/<name>/tls.{crt,key}`,
/// as a mounted Kubernetes TLS Secret lays them out.
pub struct TlsCredential {
    name: String,
    dir: PathBuf,
    current: ArcSwap<Loaded>,
    checked: Mutex<Instant>,
}

impl std::fmt::Debug for TlsCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsCredential")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl TlsCredential {
    /// Load the credential; fails when its files are missing or unusable.
    pub fn load(cert_dir: &Path, name: &str) -> Result<Self> {
        if !plexus_api::valid_credential_name(name) {
            bail!("invalid credential name {name:?}");
        }
        let dir = cert_dir.join(name);
        let (cert, key) = Loaded::read(&dir)?;
        Ok(Self {
            name: name.to_owned(),
            current: ArcSwap::from_pointee(Loaded::build(cert, key)?),
            dir,
            checked: Mutex::new(Instant::now()),
        })
    }

    /// The server config for a new connection. At most every `RELOAD_CHECK`, the
    /// files are re-read and a changed pair is swapped in; a pair that does not
    /// load keeps the previous certificate.
    pub fn server_config(&self) -> Arc<ServerConfig> {
        let due = {
            let mut checked = self
                .checked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let due = checked.elapsed() >= RELOAD_CHECK;
            if due {
                *checked = Instant::now();
            }
            due
        };
        if due {
            self.refresh();
        }
        self.current.load().config.clone()
    }

    fn refresh(&self) {
        let (cert, key) = match Loaded::read(&self.dir) {
            Ok(files) => files,
            Err(e) => {
                tracing::warn!(credential = %self.name, error = %format!("{e:#}"), "keeping the previous certificate");
                return;
            }
        };
        let current = self.current.load();
        if current.cert == cert && current.key == key {
            return;
        }
        match Loaded::build(cert, key) {
            Ok(loaded) => {
                tracing::info!(credential = %self.name, "certificate reloaded");
                self.current.store(Arc::new(loaded));
            }
            Err(e) => {
                tracing::warn!(credential = %self.name, error = %format!("{e:#}"), "keeping the previous certificate");
            }
        }
    }
}

/// Serve one connection on a gateway listener.
pub async fn serve(
    state: Arc<ProxyState>,
    cfg: &ListenerCfg,
    route_table: &str,
    tls: Option<&str>,
    stream: TcpStream,
    client: SocketAddr,
) {
    let ctx = |https: bool| {
        Arc::new(HttpCtx {
            listener: cfg.name.clone(),
            route_table: route_table.to_owned(),
            edge: Some(Edge {
                port: cfg.addr.port(),
                client: client.ip(),
                https,
            }),
        })
    };
    let Some(name) = tls else {
        http::serve(state, ctx(false), stream).await;
        return;
    };
    let Some(credential) = state.credential(name) else {
        tracing::debug!(listener = %cfg.name, credential = name, "credential not loaded; closing");
        return;
    };
    let acceptor = tokio_rustls::TlsAcceptor::from(credential.server_config());
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => {
            state.metrics.handshake(&cfg.name, tls.get_ref().1);
            http::serve(state, ctx(true), tls).await;
        }
        Ok(Err(e)) => tracing::debug!(listener = %cfg.name, error = %e, "TLS handshake failed"),
        Err(_) => tracing::debug!(listener = %cfg.name, "TLS handshake timed out"),
    }
}
