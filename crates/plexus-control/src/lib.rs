//! plexus-control: the plexus-mesh control plane (model, PXDS, CA and injector).

pub mod auth;
pub mod ca_store;
pub mod crd;
pub mod file_source;
pub mod inject;
pub mod kube_source;
pub mod model;
pub mod server;
pub mod translate;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use plexus_api::v1::certificates_server::CertificatesServer;
use plexus_api::v1::discovery_server::DiscoveryServer;
use plexus_identity::Ca;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Identity, Server, ServerTlsConfig};

use crate::auth::{Authenticator, StaticTokens, TokenReviewer};
use crate::model::{MeshSettings, MtlsMode, OutboundPolicy};
use crate::server::{CertificateService, ControlState, DiscoveryService};

/// Lifetime of the control plane's own serving certificates.
const SERVING_CERT_TTL: Duration = Duration::from_secs(365 * 24 * 3600);

/// The control plane's listening sockets.
#[derive(Debug)]
pub struct Listeners {
    /// PXDS and CA (gRPC over TLS).
    pub grpc: TcpListener,
    /// `/ready` and `/metrics`, reachable by probes and scrapers.
    pub debug: TcpListener,
    /// Also `/debug/proxies`; bind it to localhost.
    pub admin: TcpListener,
}

/// Serve PXDS and the CA over TLS, readiness and metrics on the debug port and
/// the proxy list on the admin port.
pub async fn run_servers(
    state: Arc<ControlState>,
    server_names: &[String],
    l: Listeners,
) -> Result<()> {
    let Listeners { grpc, debug, admin } = l;
    let serving = state.ca.issue_server(server_names, SERVING_CERT_TTL)?;
    let tls =
        ServerTlsConfig::new().identity(Identity::from_pem(&serving.cert_pem, &serving.key_pem));
    let grpc_server = Server::builder()
        .tls_config(tls)?
        .add_service(DiscoveryServer::new(DiscoveryService(state.clone())))
        .add_service(CertificatesServer::new(CertificateService(state.clone())))
        .serve_with_incoming(TcpListenerStream::new(grpc));
    tokio::select! {
        r = grpc_server => r.context("gRPC server")?,
        () = server::serve_debug(state.clone(), debug, false) => {}
        () = server::serve_debug(state, admin, true) => {}
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LocalOptions {
    pub mesh_file: PathBuf,
    pub tokens_file: PathBuf,
    pub ca_dir: PathBuf,
    pub server_names: Vec<String>,
    pub max_cert_ttl: Duration,
    pub poll: Duration,
}

/// Local mode: mesh from a YAML file, static tokens, CA in a directory.
/// Dropping the future stops every server it started.
pub async fn run_local(opts: LocalOptions, listeners: Listeners) -> Result<()> {
    let mesh = file_source::load(&opts.mesh_file)?;
    let trust_domain = mesh.settings.trust_domain.clone();
    let ca = Arc::new(Ca::load_or_create_dir(&opts.ca_dir, &trust_domain)?);
    let auth: Arc<dyn Authenticator> = Arc::new(StaticTokens::load(&opts.tokens_file)?);
    let (tx, rx) = watch::channel(Arc::new(mesh));
    let state = ControlState::new(rx, auth, ca, trust_domain, opts.max_cert_ttl);
    tokio::select! {
        r = run_servers(state, &opts.server_names, listeners) => r,
        () = file_source::watch_file(opts.mesh_file.clone(), tx, opts.poll) => Ok(()),
    }
}

#[derive(Debug, Clone)]
pub struct KubeOptions {
    pub namespace: String,
    pub service_name: String,
    pub trust_domain: String,
    pub cluster_domain: String,
    pub mtls_mode: MtlsMode,
    pub outbound_policy: OutboundPolicy,
    pub max_cert_ttl: Duration,
    pub proxy_image: String,
    pub image_pull_policy: String,
    pub webhook_config: String,
    pub grpc_port: u16,
}

async fn patch_ca_bundle(client: kube::Client, name: &str, root_pem: &str) -> Result<()> {
    use k8s_openapi::ByteString;
    use k8s_openapi::api::admissionregistration::v1::MutatingWebhookConfiguration;
    let api: kube::Api<MutatingWebhookConfiguration> = kube::Api::all(client);
    for attempt in 0..5 {
        let mut cfg = api
            .get(name)
            .await
            .with_context(|| format!("get webhook config {name}"))?;
        for wh in cfg.webhooks.iter_mut().flatten() {
            wh.client_config.ca_bundle = Some(ByteString(root_pem.as_bytes().to_vec()));
        }
        match api
            .replace(name, &kube::api::PostParams::default(), &cfg)
            .await
        {
            Ok(_) => return Ok(()),
            Err(kube::Error::Api(e)) if e.code == 409 && attempt < 4 => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Kubernetes mode: watch the cluster, TokenReview authentication, CA in a
/// Secret and the injection webhook.
pub async fn run_kubernetes(
    opts: KubeOptions,
    listeners: Listeners,
    webhook: TcpListener,
) -> Result<()> {
    let client = kube::Client::try_default()
        .await
        .context("kubernetes client")?;
    let ca = Arc::new(
        ca_store::load_or_create(client.clone(), &opts.namespace, &opts.trust_domain).await?,
    );
    let svc = format!("{}.{}.svc", opts.service_name, opts.namespace);
    let server_names = vec![
        opts.service_name.clone(),
        format!("{}.{}", opts.service_name, opts.namespace),
        svc.clone(),
        format!("{svc}.{}", opts.cluster_domain),
    ];
    patch_ca_bundle(client.clone(), &opts.webhook_config, ca.root_pem()).await?;
    ca_store::publish_root(client.clone(), &opts.namespace, ca.root_pem()).await?;

    let settings = MeshSettings {
        trust_domain: opts.trust_domain.clone(),
        cluster_domain: opts.cluster_domain.clone(),
        mtls_mode: opts.mtls_mode,
        capture: true,
        root_namespace: opts.namespace.clone(),
        outbound_policy: opts.outbound_policy,
    };
    let (tx, rx) = watch::channel(Arc::new(model::Mesh {
        settings: settings.clone(),
        ..Default::default()
    }));
    let auth: Arc<dyn Authenticator> = Arc::new(TokenReviewer(client.clone()));
    let state = ControlState::new(
        rx,
        auth,
        ca.clone(),
        opts.trust_domain.clone(),
        opts.max_cert_ttl,
    );

    let webhook_cert = ca.issue_server(&server_names, SERVING_CERT_TTL)?;
    let chain = plexus_identity::parse_certs(&webhook_cert.cert_pem)?;
    let key = {
        use rustls::pki_types::pem::PemObject;
        rustls::pki_types::PrivateKeyDer::from_pem_slice(webhook_cert.key_pem.as_bytes())
            .context("parse webhook key")?
    };
    let webhook_tls = Arc::new(
        rustls::ServerConfig::builder_with_provider(plexus_identity::provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(chain, key)?,
    );
    let inject_cfg = Arc::new(inject::InjectConfig {
        proxy_image: opts.proxy_image.clone(),
        image_pull_policy: opts.image_pull_policy.clone(),
        control_plane_url: format!("https://{svc}:{}", opts.grpc_port),
        control_plane_name: svc,
        ca_root_pem: ca.root_pem().to_owned(),
        trust_domain: opts.trust_domain.clone(),
    });

    tokio::select! {
        r = run_servers(state, &server_names, listeners) => r,
        r = kube_source::run(client, settings, opts.proxy_image.clone(), tx) => r,
        () = inject::serve(webhook, webhook_tls, inject_cfg) => Ok(()),
    }
}
