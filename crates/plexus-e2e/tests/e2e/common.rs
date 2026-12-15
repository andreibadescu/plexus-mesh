use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use plexus_api::v1::Node;
use plexus_echo::Reply;
use plexus_proxy::{ProxyOptions, TokenSource};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub const TOKENS: &str = r"
tokens:
  - { token: client-token, namespace: demo, serviceAccount: client }
  - { token: api-token, namespace: demo, serviceAccount: api }
  - { token: other-token, namespace: demo, serviceAccount: other }
  - { token: web-token, namespace: shop, serviceAccount: web }
  - { token: ingress-token, namespace: edge, serviceAccount: ingress }
  - { token: egress-token, namespace: egress, serviceAccount: egress }
  - { token: node-a-token, namespace: plexus-system, serviceAccount: plexus-node, node: a }
  - { token: node-b-token, namespace: plexus-system, serviceAccount: plexus-node, node: b }
  - { token: unbound-node-token, namespace: plexus-system, serviceAccount: plexus-node }
  - { token: demo-node-token, namespace: demo, serviceAccount: plexus-node, node: a }
";

/// A free port for config-declared listeners. Ports come from a per-process
/// counter in 20000-29999, below the ephemeral ranges of Linux and macOS, so
/// neither parallel tests nor outgoing connections can take them meanwhile.
pub fn free_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let base = 20_000 + (std::process::id() % 20) * 500;
    for _ in 0..10_000 {
        let offset = NEXT.fetch_add(1, Ordering::Relaxed) % 10_000;
        let port = u16::try_from(20_000 + (base - 20_000 + offset) % 10_000).expect("port");
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port in 20000-29999")
}

pub fn local(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// Poll `f` until it returns true or `timeout` passes.
pub async fn eventually<F, Fut>(timeout: Duration, mut f: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if f().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A control plane in local mode with its own temporary directory.
pub struct Mesh {
    pub dir: PathBuf,
    pub grpc_port: u16,
    pub debug: SocketAddr,
    /// Localhost admin port with `/debug/proxies`.
    pub admin: SocketAddr,
    pub root_pem: String,
    max_cert_ttl: Duration,
    control: Option<Control>,
}

/// A control plane on its own runtime, so that stopping it closes every
/// connection the way a process exit would.
struct Control {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Control {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Mesh {
    /// Prepare files without starting the control plane.
    pub fn prepare(yaml: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "plexus-e2e-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("mesh.yaml"), yaml).expect("mesh file");
        std::fs::write(dir.join("tokens.yaml"), TOKENS).expect("tokens file");
        Self {
            dir,
            grpc_port: free_port(),
            debug: local(0),
            admin: local(0),
            root_pem: String::new(),
            max_cert_ttl: Duration::from_secs(3600),
            control: None,
        }
    }

    pub async fn start(yaml: &str) -> Self {
        Self::start_with_ttl(yaml, Duration::from_secs(3600)).await
    }

    pub async fn start_with_ttl(yaml: &str, max_cert_ttl: Duration) -> Self {
        let mut m = Self::prepare(yaml);
        m.max_cert_ttl = max_cert_ttl;
        m.start_control().await.expect("control plane");
        m
    }

    pub fn url(&self) -> String {
        format!("https://127.0.0.1:{}", self.grpc_port)
    }

    pub async fn start_control(&mut self) -> Result<()> {
        // The port may still be held briefly after a previous instance stopped.
        let mut grpc = None;
        for _ in 0..100 {
            if let Ok(l) = std::net::TcpListener::bind(local(self.grpc_port)) {
                grpc = Some(l);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let grpc = grpc.context("rebind control plane port")?;
        let debug = std::net::TcpListener::bind(local(0))?;
        let admin = std::net::TcpListener::bind(local(0))?;
        self.debug = debug.local_addr()?;
        self.admin = admin.local_addr()?;
        grpc.set_nonblocking(true)?;
        debug.set_nonblocking(true)?;
        admin.set_nonblocking(true)?;
        let opts = plexus_control::LocalOptions {
            mesh_file: self.dir.join("mesh.yaml"),
            tokens_file: self.dir.join("tokens.yaml"),
            ca_dir: self.dir.join("ca"),
            server_names: vec!["localhost".into()],
            max_cert_ttl: self.max_cert_ttl,
            poll: Duration::from_millis(100),
        };
        let (stop, stop_rx) = oneshot::channel::<()>();
        let error = Arc::new(std::sync::Mutex::new(None));
        let err = error.clone();
        let thread = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let run = async {
                    let listeners = plexus_control::Listeners {
                        grpc: TcpListener::from_std(grpc)?,
                        debug: TcpListener::from_std(debug)?,
                        admin: TcpListener::from_std(admin)?,
                    };
                    plexus_control::run_local(opts, listeners).await
                };
                tokio::select! {
                    r = run => if let Err(e) = r {
                        *err.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!("{e:#}"));
                    },
                    _ = stop_rx => {}
                }
            });
            rt.shutdown_background();
        });
        self.control = Some(Control {
            stop: Some(stop),
            thread: Some(thread),
        });
        let debug = self.debug;
        let ready = eventually(Duration::from_secs(10), || async move {
            plexus_echo::get(debug, "localhost", "/ready", &[])
                .await
                .is_ok_and(|r| r.status == 200)
        })
        .await;
        if !ready {
            let e = error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            bail!(
                "control plane did not become ready: {}",
                e.unwrap_or_default()
            );
        }
        self.root_pem = std::fs::read_to_string(self.dir.join("ca/root.pem"))?;
        Ok(())
    }

    pub fn stop_control(&mut self) {
        self.control.take();
    }

    pub fn write_mesh(&self, yaml: &str) {
        std::fs::write(self.dir.join("mesh.yaml"), yaml).expect("write mesh");
    }

    pub async fn proxies(&self) -> serde_json::Value {
        let r = plexus_echo::get(self.admin, "localhost", "/debug/proxies", &[])
            .await
            .expect("debug endpoint");
        serde_json::from_str(&r.body).expect("json")
    }

    pub fn proxy_options(
        &self,
        id: &str,
        namespace: &str,
        token: &str,
        cert_ttl: Duration,
    ) -> ProxyOptions {
        ProxyOptions {
            node: Node {
                id: id.into(),
                namespace: namespace.into(),
                ..Default::default()
            },
            control_plane: self.url(),
            control_plane_name: "localhost".into(),
            ca_root_pem: self.root_pem.clone(),
            token: TokenSource::Static(token.into()),
            trust_domain: "cluster.local".into(),
            admin_addr: local(free_port()),
            health_addr: Some(local(free_port())),
            cert_ttl,
            drain: Duration::ZERO,
            app_probes: Default::default(),
            cert_dir: self.dir.join("certs"),
            gateway_limits: Default::default(),
            h2_limits: Default::default(),
        }
    }

    pub async fn proxy(&self, id: &str, token: &str) -> Proxy {
        let p = Proxy::spawn(self.proxy_options(id, "demo", token, Duration::from_secs(3600)));
        p.wait_ready().await;
        p
    }
}

impl Drop for Mesh {
    fn drop(&mut self) {
        self.stop_control();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub struct Proxy {
    pub admin: SocketAddr,
    pub health: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    _task: JoinHandle<Result<()>>,
}

impl Proxy {
    pub fn spawn(opts: ProxyOptions) -> Self {
        let (stop, rx) = oneshot::channel();
        let admin = opts.admin_addr;
        let health = opts.health_addr.unwrap_or(admin);
        let task = tokio::spawn(plexus_proxy::run(opts, async {
            let _ = rx.await;
        }));
        Self {
            admin,
            health,
            stop: Some(stop),
            _task: task,
        }
    }

    pub async fn ready_status(&self) -> Option<u16> {
        plexus_echo::get(self.health, "localhost", "/healthz/ready", &[])
            .await
            .ok()
            .map(|r| r.status)
    }

    pub async fn wait_ready(&self) {
        assert!(
            eventually(Duration::from_secs(15), || async {
                self.ready_status().await == Some(200)
            })
            .await,
            "proxy did not become ready"
        );
    }

    pub async fn admin(&self, path: &str) -> Reply {
        plexus_echo::get(self.admin, "localhost", path, &[])
            .await
            .expect("admin")
    }

    pub async fn metrics(&self) -> String {
        self.admin("/stats/prometheus").await.body
    }

    pub async fn version(&self) -> String {
        let dump: serde_json::Value =
            serde_json::from_str(&self.admin("/config_dump").await.body).expect("json");
        dump["version"].as_str().unwrap_or_default().to_owned()
    }

    pub async fn cert_serial(&self) -> String {
        let certs: serde_json::Value =
            serde_json::from_str(&self.admin("/certs").await.body).expect("json");
        certs["serial"].as_str().unwrap_or_default().to_owned()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
    }
}

/// Value of the first metric line containing every fragment.
pub fn metric(text: &str, fragments: &[&str]) -> Option<f64> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .find(|l| fragments.iter().all(|f| l.contains(f)))
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse().ok())
}

/// A crypto provider whose key exchange offers only X25519, as a peer without
/// post-quantum key exchange does.
pub fn classical_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::CryptoProvider {
        kx_groups: vec![rustls::crypto::aws_lc_rs::kx_group::X25519],
        ..rustls::crypto::aws_lc_rs::default_provider()
    })
}

/// A TLS client config with `provider` that trusts only `root_pem`.
pub fn tls_client(
    root_pem: &str,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in plexus_identity::parse_certs(root_pem)? {
        roots.add(cert)?;
    }
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// Complete a TLS handshake with `addr` as `server_name`, offering the key
/// exchange groups of `provider`, and return the group it negotiated.
pub async fn negotiated_group(
    addr: SocketAddr,
    server_name: &str,
    root_pem: &str,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> Result<&'static str> {
    let cfg = tls_client(root_pem, provider)?;
    let tcp = TcpStream::connect(addr).await?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
        .connect(
            rustls::pki_types::ServerName::try_from(server_name.to_owned())?,
            tcp,
        )
        .await?;
    Ok(plexus_identity::key_exchange_group(tls.get_ref().1))
}

/// An HTTP/1.1 keep-alive connection.
pub struct KeepAlive(http1::SendRequest<Empty<Bytes>>);

impl KeepAlive {
    pub async fn connect(addr: SocketAddr) -> Result<Self> {
        let stream = TcpStream::connect(addr).await?;
        let (sender, conn) = http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        Ok(Self(sender))
    }

    pub async fn get(&mut self, host: &str, path: &str) -> Result<Reply> {
        self.0.ready().await?;
        let req = http::Request::get(path)
            .header(http::header::HOST, host)
            .body(Empty::new())?;
        let resp = self.0.send_request(req).await?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp.into_body().collect().await?.to_bytes();
        Ok(Reply {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }
}

/// `services:` entry for a plaintext HTTP service with the given endpoint ports.
pub fn http_service(name: &str, endpoints: &[(u16, &str)]) -> String {
    let eps: Vec<String> = endpoints
        .iter()
        .map(|(port, version)| {
            format!(
                "      - {{ address: 127.0.0.1, port: {port}, labels: {{ version: {version} }} }}"
            )
        })
        .collect();
    format!(
        "  - name: {name}\n    namespace: demo\n    ports: [{{ name: http, port: 8080, protocol: http }}]\n    endpoints:\n{}\n",
        eps.join("\n")
    )
}

/// `proxies:` entry for the client proxy with one HTTP listener for port 8080.
pub fn client_proxy(listen: u16) -> String {
    format!(
        "  - id: client\n    namespace: demo\n    listeners: [{{ name: out, port: {listen}, protocol: http, servicePort: 8080 }}]\n"
    )
}

pub const SUBSETS: &str = "      subsets:
        - { name: v1, labels: { version: v1 } }
        - { name: v2, labels: { version: v2 } }
";
