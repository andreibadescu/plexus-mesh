use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use plexus_api::v1::Node;
use plexus_proxy::iptables::{self, CaptureOpts};
use plexus_proxy::{GatewayLimits, ProxyOptions, TokenSource};

/// plexus-mesh sidecar proxy.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the proxy, configured by the control plane.
    Run(Box<RunArgs>),
    /// Install iptables capture rules in the current network namespace.
    InitIptables(IptablesArgs),
}

#[derive(Parser)]
struct RunArgs {
    /// Control plane URL, for example https://plexus-control.plexus-system.svc:15010.
    #[arg(long, env = "PLEXUS_CONTROL_PLANE")]
    control_plane: String,
    /// DNS name in the control plane's certificate.
    #[arg(long, env = "PLEXUS_CONTROL_PLANE_NAME")]
    control_plane_name: String,
    /// Mesh root certificate (PEM).
    #[arg(long, env = "PLEXUS_CA_ROOT_PEM", conflicts_with = "ca_root_file")]
    ca_root_pem: Option<String>,
    #[arg(long, env = "PLEXUS_CA_ROOT_FILE")]
    ca_root_file: Option<PathBuf>,
    /// File holding the workload token (re-read on every call).
    #[arg(long, env = "PLEXUS_TOKEN_FILE", conflicts_with = "token")]
    token_file: Option<PathBuf>,
    #[arg(long, env = "PLEXUS_TOKEN", hide_env_values = true)]
    token: Option<String>,
    #[arg(long, env = "POD_NAMESPACE", default_value = "default")]
    namespace: String,
    #[arg(long, env = "POD_NAME", default_value = "")]
    pod_name: String,
    #[arg(long, env = "POD_IP", default_value = "")]
    pod_ip: String,
    /// Proxy id; defaults to <pod>.<namespace>.
    #[arg(long, env = "PLEXUS_NODE_ID")]
    node_id: Option<String>,
    #[arg(long, env = "PLEXUS_TRUST_DOMAIN", default_value = "cluster.local")]
    trust_domain: String,
    #[arg(long, env = "PLEXUS_ADMIN_ADDR", default_value = "127.0.0.1:15000")]
    admin_addr: SocketAddr,
    #[arg(long, env = "PLEXUS_HEALTH_ADDR", default_value = "0.0.0.0:15021")]
    health_addr: SocketAddr,
    /// Requested certificate lifetime in seconds.
    #[arg(long, env = "PLEXUS_CERT_TTL", default_value_t = 86_400)]
    cert_ttl: u64,
    /// JSON map of `/app-health/...` paths to application probes.
    #[arg(long, env = "PLEXUS_APP_PROBES", default_value = "{}")]
    app_probes: String,
    /// Seconds to keep serving open connections after SIGTERM.
    #[arg(long, env = "PLEXUS_DRAIN_SECONDS", default_value_t = 5)]
    drain: u64,
    /// Gateway TLS credentials: `<dir>/<name>/tls.crt` and `tls.key`.
    #[arg(long, env = "PLEXUS_CERT_DIR", default_value = "/etc/plexus/certs")]
    cert_dir: PathBuf,
    /// Seconds a gateway connection may go without a request in progress.
    #[arg(long, env = "PLEXUS_GATEWAY_IDLE_SECONDS", default_value_t = 30,
        value_parser = clap::value_parser!(u64).range(1..))]
    gateway_idle_seconds: u64,
    /// Connections each gateway listener holds at once.
    #[arg(long, env = "PLEXUS_GATEWAY_MAX_CONNECTIONS", default_value_t = 10_000,
        value_parser = clap::value_parser!(u32).range(1..))]
    gateway_max_connections: u32,
    /// Seconds a gateway request whose route sets no timeout may wait for its
    /// response to start; 0 turns the limit off.
    #[arg(
        long,
        env = "PLEXUS_GATEWAY_REQUEST_TIMEOUT_SECONDS",
        default_value_t = 60
    )]
    gateway_request_timeout_seconds: u64,
    /// Seconds an egress tunnel may move no bytes before it is closed; 0 turns
    /// the limit off.
    #[arg(
        long,
        env = "PLEXUS_GATEWAY_TUNNEL_IDLE_SECONDS",
        default_value_t = 3600
    )]
    gateway_tunnel_idle_seconds: u64,
}

#[derive(Parser)]
struct IptablesArgs {
    #[arg(long, default_value_t = 1337)]
    proxy_uid: u32,
    #[arg(long, default_value_t = 15006)]
    inbound_port: u16,
    #[arg(long, default_value_t = 15001)]
    outbound_port: u16,
    /// Comma-separated inbound ports that bypass the proxy.
    #[arg(long, env = "PLEXUS_EXCLUDE_INBOUND_PORTS", value_delimiter = ',')]
    exclude_inbound_ports: Vec<u16>,
    /// Print the rules instead of installing them.
    #[arg(long)]
    dry_run: bool,
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn run(a: RunArgs) -> Result<()> {
    let ca_root_pem = match (a.ca_root_pem, a.ca_root_file) {
        (Some(p), _) => p,
        (None, Some(f)) => {
            std::fs::read_to_string(&f).with_context(|| format!("read {}", f.display()))?
        }
        (None, None) => bail!("set --ca-root-pem or --ca-root-file"),
    };
    let token = match (a.token_file, a.token) {
        (Some(f), _) => TokenSource::File(f),
        (None, Some(t)) => TokenSource::Static(t),
        (None, None) => bail!("set --token-file or --token"),
    };
    let node = Node {
        id: a
            .node_id
            .unwrap_or_else(|| format!("{}.{}", a.pod_name, a.namespace)),
        namespace: a.namespace,
        pod_name: a.pod_name,
        pod_ip: a.pod_ip,
        labels: Vec::new(),
        service_account: String::new(),
        accepts_deltas: true,
        ..Default::default()
    };
    plexus_proxy::run(
        ProxyOptions {
            node,
            control_plane: a.control_plane,
            control_plane_name: a.control_plane_name,
            ca_root_pem,
            token,
            trust_domain: a.trust_domain,
            admin_addr: a.admin_addr,
            health_addr: Some(a.health_addr),
            cert_ttl: Duration::from_secs(a.cert_ttl),
            drain: Duration::from_secs(a.drain),
            app_probes: serde_json::from_str(&a.app_probes).context("parse PLEXUS_APP_PROBES")?,
            cert_dir: a.cert_dir,
            gateway_limits: GatewayLimits {
                idle_timeout: Duration::from_secs(a.gateway_idle_seconds),
                max_connections: usize::try_from(a.gateway_max_connections)?,
                request_timeout: Some(Duration::from_secs(a.gateway_request_timeout_seconds))
                    .filter(|t| !t.is_zero()),
                tunnel_idle_timeout: Some(Duration::from_secs(a.gateway_tunnel_idle_seconds))
                    .filter(|t| !t.is_zero()),
            },
            h2_limits: plexus_proxy::Http2Limits::default(),
        },
        shutdown_signal(),
    )
    .await
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    plexus_identity::install_default_provider();
    match Cli::parse().command {
        Command::Run(a) => tokio::runtime::Runtime::new()?.block_on(run(*a)),
        Command::InitIptables(a) => {
            let opts = CaptureOpts {
                proxy_uid: a.proxy_uid,
                inbound_port: a.inbound_port,
                outbound_port: a.outbound_port,
                exclude_inbound: a.exclude_inbound_ports,
            };
            if a.dry_run {
                print!(
                    "{}",
                    iptables::rules(&opts, iptables::ExistingJumps::default())
                );
                Ok(())
            } else {
                iptables::apply(&opts)
            }
        }
    }
}
