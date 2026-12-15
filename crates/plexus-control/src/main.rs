use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use plexus_control::model::{MtlsMode, OutboundPolicy};
use plexus_control::{KubeOptions, Listeners, LocalOptions};
use tokio::net::TcpListener;

/// plexus-mesh control plane.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run against a local YAML mesh file (no Kubernetes).
    Local(LocalArgs),
    /// Run in a Kubernetes cluster.
    Kubernetes(KubeArgs),
    /// Print the CRD manifests.
    Crds,
}

#[derive(Parser)]
struct Common {
    #[arg(long, env = "PLEXUS_GRPC_ADDR", default_value = "0.0.0.0:15010")]
    grpc_addr: SocketAddr,
    /// Readiness and metrics.
    #[arg(long, env = "PLEXUS_DEBUG_ADDR", default_value = "0.0.0.0:15014")]
    debug_addr: SocketAddr,
    /// Also the connected-proxy list; keep it on localhost.
    #[arg(long, env = "PLEXUS_ADMIN_ADDR", default_value = "127.0.0.1:15015")]
    admin_addr: SocketAddr,
    /// Longest workload certificate lifetime in seconds.
    #[arg(long, env = "PLEXUS_MAX_CERT_TTL", default_value_t = 86_400)]
    max_cert_ttl: u64,
}

#[derive(Parser)]
struct LocalArgs {
    #[command(flatten)]
    common: Common,
    #[arg(long)]
    mesh_file: PathBuf,
    #[arg(long)]
    tokens_file: PathBuf,
    #[arg(long)]
    ca_dir: PathBuf,
    /// DNS names for the serving certificate.
    #[arg(long, value_delimiter = ',', default_value = "localhost")]
    server_names: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Permissive,
    Strict,
}

#[derive(Clone, Copy, ValueEnum)]
enum Outbound {
    AllowAny,
    RegistryOnly,
}

#[derive(Parser)]
struct KubeArgs {
    #[command(flatten)]
    common: Common,
    #[arg(long, env = "PLEXUS_WEBHOOK_ADDR", default_value = "0.0.0.0:15017")]
    webhook_addr: SocketAddr,
    #[arg(long, env = "POD_NAMESPACE", default_value = "plexus-system")]
    namespace: String,
    #[arg(long, env = "PLEXUS_SERVICE_NAME", default_value = "plexus-control")]
    service_name: String,
    #[arg(long, env = "PLEXUS_TRUST_DOMAIN", default_value = "cluster.local")]
    trust_domain: String,
    #[arg(long, env = "PLEXUS_CLUSTER_DOMAIN", default_value = "cluster.local")]
    cluster_domain: String,
    #[arg(
        long,
        env = "PLEXUS_MTLS_MODE",
        value_enum,
        default_value = "permissive"
    )]
    mtls_mode: Mode,
    /// What sidecars do with captured connections to unknown destinations.
    #[arg(
        long,
        env = "PLEXUS_OUTBOUND_POLICY",
        value_enum,
        default_value = "allow-any"
    )]
    outbound_policy: Outbound,
    #[arg(long, env = "PLEXUS_PROXY_IMAGE")]
    proxy_image: String,
    #[arg(long, env = "PLEXUS_IMAGE_PULL_POLICY", default_value = "IfNotPresent")]
    image_pull_policy: String,
    #[arg(
        long,
        env = "PLEXUS_WEBHOOK_CONFIG",
        default_value = "plexus-sidecar-injector"
    )]
    webhook_config: String,
}

async fn bind(addr: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))
}

async fn listeners(c: &Common) -> Result<Listeners> {
    Ok(Listeners {
        grpc: bind(c.grpc_addr).await?,
        debug: bind(c.debug_addr).await?,
        admin: bind(c.admin_addr).await?,
    })
}

async fn run(cmd: Command) -> Result<()> {
    match cmd {
        Command::Crds => {
            print!("{}", plexus_control::crd::manifests()?);
            Ok(())
        }
        Command::Local(a) => {
            let l = listeners(&a.common).await?;
            plexus_control::run_local(
                LocalOptions {
                    mesh_file: a.mesh_file,
                    tokens_file: a.tokens_file,
                    ca_dir: a.ca_dir,
                    server_names: a.server_names,
                    max_cert_ttl: Duration::from_secs(a.common.max_cert_ttl),
                    poll: Duration::from_secs(1),
                },
                l,
            )
            .await
        }
        Command::Kubernetes(a) => {
            let grpc_port = a.common.grpc_addr.port();
            let (l, webhook) = (listeners(&a.common).await?, bind(a.webhook_addr).await?);
            plexus_control::run_kubernetes(
                KubeOptions {
                    namespace: a.namespace,
                    service_name: a.service_name,
                    trust_domain: a.trust_domain,
                    cluster_domain: a.cluster_domain,
                    mtls_mode: match a.mtls_mode {
                        Mode::Permissive => MtlsMode::Permissive,
                        Mode::Strict => MtlsMode::Strict,
                    },
                    outbound_policy: match a.outbound_policy {
                        Outbound::AllowAny => OutboundPolicy::AllowAny,
                        Outbound::RegistryOnly => OutboundPolicy::RegistryOnly,
                    },
                    max_cert_ttl: Duration::from_secs(a.common.max_cert_ttl),
                    proxy_image: a.proxy_image,
                    image_pull_policy: a.image_pull_policy,
                    webhook_config: a.webhook_config,
                    grpc_port,
                },
                l,
                webhook,
            )
            .await
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    plexus_identity::install_default_provider();
    let cmd = Cli::parse().command;
    tokio::runtime::Runtime::new()?.block_on(async {
        tokio::select! {
            r = run(cmd) => r,
            _ = tokio::signal::ctrl_c() => Ok(()),
        }
    })
}
