//! plexus-proxy: the plexus-mesh sidecar proxy (mTLS, routing, policy).

pub mod admin;
pub mod authz;
pub mod capture;
pub mod cluster;
pub mod config;
pub mod control;
pub mod dial;
pub mod egress;
pub mod gateway;
pub mod http;
pub mod inbound;
pub mod inbound_http;
pub mod iptables;
pub mod listener;
pub mod metrics;
pub mod node;
pub mod router;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use plexus_api::v1::Node;
use plexus_identity::CertStore;
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::cluster::ClusterManager;
use crate::config::{Config, ListenerCfg, ListenerKind};
pub use crate::control::TokenSource;
pub use crate::gateway::GatewayLimits;
use crate::gateway::TlsCredential;
use crate::metrics::Metrics;

struct Running {
    cfg: Arc<ArcSwap<ListenerCfg>>,
    task: JoinHandle<()>,
}

/// Everything a running proxy shares between listeners and control loops.
pub struct ProxyState {
    pub config: ArcSwap<Config>,
    pub version: ArcSwap<String>,
    pub clusters: ClusterManager,
    pub metrics: Arc<Metrics>,
    pub certs: Arc<CertStore>,
    /// Mesh mTLS on the inbound listener, with HTTP/2 between proxies.
    pub(crate) inbound_tls: Arc<ServerConfig>,
    /// Mesh mTLS with `plexus-mesh` only, for listeners that carry bytes:
    /// egress tunnels and node proxies.
    pub(crate) mesh_tls: Arc<ServerConfig>,
    listeners: tokio::sync::Mutex<HashMap<SocketAddr, Running>>,
    /// Client TLS configs by allowed identities; the certificate is read per handshake.
    client_tls: std::sync::Mutex<HashMap<Vec<String>, Arc<rustls::ClientConfig>>>,
    /// Where gateway TLS credentials are read from.
    cert_dir: PathBuf,
    /// Gateway TLS credentials of the applied config, by name.
    credentials: std::sync::Mutex<HashMap<String, Arc<TlsCredential>>>,
    pub(crate) gateway_limits: GatewayLimits,
    pub(crate) h2_limits: Http2Limits,
    /// Where the connections this state opens come from.
    pub(crate) source: dial::Source,
    /// The pod a node proxy acts for, named in certificate requests.
    pub(crate) pod: Option<PodRef>,
    /// Bumped after every applied config, so open connections can re-check policy.
    config_changes: tokio::sync::watch::Sender<u64>,
    ready: AtomicBool,
}

/// Limits of the inbound HTTP/2 server between proxies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Http2Limits {
    /// Concurrent streams per connection.
    pub max_concurrent_streams: u32,
    /// A connection quiet for this long is pinged.
    pub keep_alive_interval: Duration,
    /// A ping not answered within this closes the connection.
    pub keep_alive_timeout: Duration,
}

impl Default for Http2Limits {
    fn default() -> Self {
        Self {
            max_concurrent_streams: 1000,
            keep_alive_interval: Duration::from_secs(30),
            keep_alive_timeout: Duration::from_secs(20),
        }
    }
}

/// A pod that a node proxy acts for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PodRef {
    pub namespace: String,
    pub name: String,
}

/// How a [`ProxyState`] is built.
#[derive(Debug, Clone, Default)]
pub struct StateOptions {
    /// Where gateway TLS credentials are read from.
    pub cert_dir: PathBuf,
    pub gateway_limits: GatewayLimits,
    pub h2_limits: Http2Limits,
    /// Metrics shared with other states; a new registry when `None`.
    pub metrics: Option<Arc<Metrics>>,
    /// Where the connections of this state come from.
    pub source: dial::Source,
    /// The pod a node proxy acts for.
    pub pod: Option<PodRef>,
}

impl ProxyState {
    pub fn new(
        certs: Arc<CertStore>,
        cert_dir: PathBuf,
        gateway_limits: GatewayLimits,
    ) -> Result<Arc<Self>> {
        Self::with_options(
            certs,
            StateOptions {
                cert_dir,
                gateway_limits,
                ..Default::default()
            },
        )
    }

    pub fn with_options(certs: Arc<CertStore>, opts: StateOptions) -> Result<Arc<Self>> {
        let metrics = opts.metrics.unwrap_or_default();
        Ok(Arc::new(Self {
            config: ArcSwap::from_pointee(Config::default()),
            version: ArcSwap::from_pointee(String::new()),
            clusters: ClusterManager::with_source(certs.clone(), metrics.clone(), opts.source),
            metrics,
            inbound_tls: plexus_identity::inbound_server_config(&certs)?,
            mesh_tls: plexus_identity::server_config(&certs)?,
            certs,
            listeners: tokio::sync::Mutex::new(HashMap::new()),
            client_tls: std::sync::Mutex::new(HashMap::new()),
            cert_dir: opts.cert_dir,
            credentials: std::sync::Mutex::new(HashMap::new()),
            gateway_limits: opts.gateway_limits,
            h2_limits: opts.h2_limits,
            source: opts.source,
            pod: opts.pod,
            config_changes: tokio::sync::watch::channel(0).0,
            ready: AtomicBool::new(false),
        }))
    }

    /// Mesh mTLS client config accepting only `identities`.
    pub fn client_tls(&self, identities: &[String]) -> Result<Arc<rustls::ClientConfig>> {
        let mut cache = self
            .client_tls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(c) = cache.get(identities) {
            return Ok(c.clone());
        }
        let c = plexus_identity::client_config(&self.certs, identities.to_vec())?;
        cache.insert(identities.to_vec(), c.clone());
        Ok(c)
    }

    /// A gateway TLS credential of the applied config.
    pub fn credential(&self, name: &str) -> Option<Arc<TlsCredential>> {
        self.credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    /// The credentials `cfg` uses: those already loaded, and new ones read now.
    fn prepare_credentials(&self, cfg: &Config) -> Result<HashMap<String, Arc<TlsCredential>>> {
        let current = self
            .credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut wanted = HashMap::new();
        for l in &cfg.listeners {
            let ListenerKind::Gateway {
                tls: Some(name), ..
            } = &l.kind
            else {
                continue;
            };
            if wanted.contains_key(name) {
                continue;
            }
            let credential = match current.get(name) {
                Some(c) => c.clone(),
                None => Arc::new(
                    TlsCredential::load(&self.cert_dir, name)
                        .with_context(|| format!("listener {}: TLS credential {name}", l.name))?,
                ),
            };
            wanted.insert(name.clone(), credential);
        }
        Ok(wanted)
    }

    /// Notified after every applied config.
    pub fn config_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.config_changes.subscribe()
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Apply a config atomically. New listeners are bound before anything
    /// changes; on any error the previous config stays in effect.
    pub async fn apply(self: &Arc<Self>, version: &str, cfg: Config) -> Result<()> {
        let mut running = self.listeners.lock().await;
        let prepared = self.clusters.prepare(&cfg.clusters)?;
        let credentials = self.prepare_credentials(&cfg)?;
        let mut bound = Vec::new();
        for l in &cfg.listeners {
            if !running.contains_key(&l.addr) {
                let socket = TcpListener::bind(l.addr)
                    .await
                    .with_context(|| format!("listener {}: bind {}", l.name, l.addr))?;
                bound.push((l.clone(), socket));
            }
        }

        self.clusters.publish(prepared);
        *self
            .credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = credentials;
        let wanted: HashSet<SocketAddr> = cfg.listeners.iter().map(|l| l.addr).collect();
        for l in &cfg.listeners {
            if let Some(r) = running.get(&l.addr) {
                r.cfg.store(Arc::new(l.clone()));
            }
        }
        running.retain(|addr, r| {
            let keep = wanted.contains(addr);
            if !keep {
                // Stops accepting; connections already accepted keep running.
                r.task.abort();
            }
            keep
        });
        self.config.store(Arc::new(cfg));
        self.config_changes
            .send_modify(|generation| *generation += 1);
        for (l, socket) in bound {
            let shared = Arc::new(ArcSwap::from_pointee(l.clone()));
            let task = listener::spawn(self.clone(), socket, shared.clone());
            running.insert(l.addr, Running { cfg: shared, task });
        }
        self.version.store(Arc::new(version.to_owned()));
        self.metrics.set_version(version);
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    async fn stop_listeners(&self) {
        for (_, r) in self.listeners.lock().await.drain() {
            r.task.abort();
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProxyOptions {
    pub node: Node,
    /// `https://host:port` of the control plane.
    pub control_plane: String,
    /// DNS name in the control plane's serving certificate.
    pub control_plane_name: String,
    /// Root that signed the control plane's certificate.
    pub ca_root_pem: String,
    pub token: TokenSource,
    pub trust_domain: String,
    pub admin_addr: SocketAddr,
    pub health_addr: Option<SocketAddr>,
    pub cert_ttl: Duration,
    pub drain: Duration,
    /// Application probes served on the health port (`/app-health/...`).
    pub app_probes: admin::AppProbes,
    /// Gateway TLS credentials are read from `<cert_dir>/<name>/tls.{crt,key}`.
    pub cert_dir: PathBuf,
    pub gateway_limits: GatewayLimits,
    pub h2_limits: Http2Limits,
}

/// Run a proxy until `shutdown` resolves.
pub async fn run(opts: ProxyOptions, shutdown: impl Future<Output = ()>) -> Result<()> {
    let certs = CertStore::new(&opts.trust_domain);
    certs.set_trust_bundle(&opts.ca_root_pem)?;
    let state = ProxyState::with_options(
        certs,
        StateOptions {
            cert_dir: opts.cert_dir.clone(),
            gateway_limits: opts.gateway_limits,
            h2_limits: opts.h2_limits,
            ..Default::default()
        },
    )?;

    let mut tasks = vec![tokio::spawn(admin::serve(
        state.clone(),
        admin::bind(opts.admin_addr).await?,
        true,
        Arc::new(admin::AppProbes::new()),
    ))];
    if let Some(addr) = opts.health_addr {
        tasks.push(tokio::spawn(admin::serve(
            state.clone(),
            admin::bind(addr).await?,
            false,
            Arc::new(opts.app_probes.clone()),
        )));
    }

    let channel = control::channel(
        &opts.control_plane,
        &opts.control_plane_name,
        &opts.ca_root_pem,
    )?;
    let work = async {
        control::first_cert(&state, &channel, &opts.token, opts.cert_ttl).await;
        tasks.push(tokio::spawn(control::rotate(
            state.clone(),
            channel.clone(),
            opts.token.clone(),
            opts.cert_ttl,
        )));
        control::discovery(
            state.clone(),
            channel.clone(),
            opts.token.clone(),
            opts.node.clone(),
        )
        .await;
    };
    tokio::select! {
        () = work => {}
        () = shutdown => {}
    }
    tracing::info!(drain = ?opts.drain, "shutting down");
    state.stop_listeners().await;
    tokio::time::sleep(opts.drain).await;
    for t in tasks {
        t.abort();
    }
    Ok(())
}
