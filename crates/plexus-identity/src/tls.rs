use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use arc_swap::{ArcSwap, ArcSwapOption};
use rcgen::{CertificateParams, DistinguishedName, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};
use rustls::client::ResolvesClientCert;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, TrustAnchor, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName as RustlsDn, Error,
    ServerConfig, SignatureScheme,
};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::{SpiffeId, uri_sans};

/// ALPN protocol that marks mesh mTLS between proxies.
pub const MESH_ALPN: &[u8] = b"plexus-mesh";
/// ALPN protocol for HTTP/2 between proxies, carrying requests that the
/// application receives as HTTP/1.1. Offered together with [`MESH_ALPN`], so
/// peers that do not know it settle on that.
pub const MESH_H2_ALPN: &[u8] = b"plexus-mesh-h2";

/// The process-wide rustls crypto provider: aws-lc-rs, whose key exchange
/// prefers the hybrid post-quantum group X25519MLKEM768 and falls back to
/// classical groups for peers that do not offer it.
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .clone()
}

/// Make [`provider`] the process default, which libraries that build their
/// own TLS configs (the gRPC and Kubernetes clients) use. Call once at start.
pub fn install_default_provider() {
    // Fails only if a default is already installed, which is then kept.
    let _ = CryptoProvider::install_default(provider().as_ref().clone());
}

/// Name of the key exchange group a TLS connection negotiated, such as
/// `X25519MLKEM768`, or `unknown`.
pub fn key_exchange_group(conn: &rustls::CommonState) -> &'static str {
    match conn.negotiated_key_exchange_group().map(|g| g.name()) {
        Some(rustls::NamedGroup::X25519MLKEM768) => "X25519MLKEM768",
        Some(rustls::NamedGroup::X25519) => "X25519",
        Some(rustls::NamedGroup::secp256r1) => "secp256r1",
        Some(rustls::NamedGroup::secp384r1) => "secp384r1",
        Some(rustls::NamedGroup::secp521r1) => "secp521r1",
        Some(rustls::NamedGroup::MLKEM768) => "MLKEM768",
        Some(rustls::NamedGroup::secp256r1MLKEM768) => "secp256r1MLKEM768",
        _ => "unknown",
    }
}

/// Parse every certificate in a PEM string.
pub fn parse_certs(pem: &str) -> Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .context("parse PEM certificates")?;
    if certs.is_empty() {
        return Err(anyhow!("no certificate in PEM"));
    }
    Ok(certs)
}

/// Generate an ECDSA P-256 key and a CSR. The SANs are only a hint; the CA
/// replaces them with the authenticated identity.
pub fn generate_csr(uri_sans: &[&str]) -> Result<(KeyPair, String)> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.subject_alt_names = uri_sans
        .iter()
        .map(|u| Ok(SanType::URI((*u).try_into()?)))
        .collect::<Result<_, rcgen::Error>>()?;
    let csr = params.serialize_request(&key)?.pem()?;
    Ok((key, csr))
}

/// A workload certificate chain with its key, ready for rustls.
#[derive(Debug)]
pub struct WorkloadCert {
    pub certified: Arc<CertifiedKey>,
    pub identity: String,
    pub serial: String,
    pub not_before: SystemTime,
    pub not_after: SystemTime,
    /// When this process received the certificate.
    pub received: SystemTime,
}

impl WorkloadCert {
    pub fn from_pem(chain_pem: &str, key_pem: &str) -> Result<Self> {
        let chain = parse_certs(chain_pem)?;
        let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).context("parse private key")?;
        let signing = provider()
            .key_provider
            .load_private_key(key)
            .context("load private key")?;
        let (_, leaf) = X509Certificate::from_der(&chain[0]).context("parse leaf certificate")?;
        let ts = |t: i64| UNIX_EPOCH + Duration::from_secs(u64::try_from(t).unwrap_or(0));
        Ok(Self {
            identity: uri_sans(&chain[0]).into_iter().next().unwrap_or_default(),
            serial: leaf.raw_serial_as_string(),
            not_before: ts(leaf.validity().not_before.timestamp()),
            not_after: ts(leaf.validity().not_after.timestamp()),
            received: SystemTime::now(),
            certified: Arc::new(CertifiedKey::new(chain, signing)),
        })
    }

    /// When to renew: half way through the remaining lifetime at receipt. The CA
    /// backdates `not_before`, so measuring from there would renew far too early
    /// for short lifetimes.
    pub fn renew_at(&self) -> SystemTime {
        let start = self.received.max(self.not_before);
        let remaining = self.not_after.duration_since(start).unwrap_or_default();
        start + remaining / 2
    }
}

#[derive(Debug, Default)]
struct Roots {
    anchors: Vec<TrustAnchor<'static>>,
}

/// The current workload certificate and trust bundle. Both can be replaced
/// at any time; new handshakes see the new values immediately.
#[derive(Debug)]
pub struct CertStore {
    trust_domain: String,
    cert: ArcSwapOption<WorkloadCert>,
    roots: ArcSwap<Roots>,
}

impl CertStore {
    pub fn new(trust_domain: &str) -> Arc<Self> {
        Arc::new(Self {
            trust_domain: trust_domain.to_owned(),
            cert: ArcSwapOption::empty(),
            roots: ArcSwap::from_pointee(Roots::default()),
        })
    }

    pub fn trust_domain(&self) -> &str {
        &self.trust_domain
    }

    pub fn set_cert(&self, cert: WorkloadCert) {
        self.cert.store(Some(Arc::new(cert)));
    }

    pub fn cert(&self) -> Option<Arc<WorkloadCert>> {
        self.cert.load_full()
    }

    pub fn set_trust_bundle(&self, pem: &str) -> Result<()> {
        let anchors = parse_certs(pem)?
            .iter()
            .map(|der| {
                webpki::anchor_from_trusted_cert(der)
                    .map(|a| a.to_owned())
                    .map_err(|e| anyhow!("invalid trust anchor: {e}"))
            })
            .collect::<Result<Vec<_>>>()?;
        self.roots.store(Arc::new(Roots { anchors }));
        Ok(())
    }

    fn verify_chain(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
        usage: webpki::KeyUsage,
    ) -> Result<(), Error> {
        let roots = self.roots.load();
        let ee = webpki::EndEntityCert::try_from(end_entity)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        ee.verify_for_usage(
            provider().signature_verification_algorithms.all,
            &roots.anchors,
            intermediates,
            now,
            usage,
            None,
            None,
        )
        .map(|_| ())
        .map_err(|e| {
            Error::InvalidCertificate(CertificateError::Other(rustls::OtherError(Arc::new(e))))
        })
    }
}

#[derive(Debug)]
struct Resolver(Arc<CertStore>);

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.cert().map(|c| c.certified.clone())
    }
}

impl ResolvesClientCert for Resolver {
    fn resolve(&self, _hints: &[&[u8]], _schemes: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.0.cert().map(|c| c.certified.clone())
    }

    fn has_certs(&self) -> bool {
        self.0.cert().is_some()
    }
}

fn verify_sig12(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    rustls::crypto::verify_tls12_signature(
        message,
        cert,
        dss,
        &provider().signature_verification_algorithms,
    )
}

fn verify_sig13(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    rustls::crypto::verify_tls13_signature(
        message,
        cert,
        dss,
        &provider().signature_verification_algorithms,
    )
}

/// Client-side verifier: the server must chain to the bundle and present one
/// of the SPIFFE IDs the control plane allowed for the endpoint.
#[derive(Debug)]
struct SpiffeServerVerifier {
    store: Arc<CertStore>,
    expected: Vec<String>,
}

impl ServerCertVerifier for SpiffeServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.store.verify_chain(
            end_entity,
            intermediates,
            now,
            webpki::KeyUsage::server_auth(),
        )?;
        let sans = uri_sans(end_entity);
        if sans.iter().any(|s| self.expected.contains(s)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::NotValidForNameContext {
                    expected: ServerName::try_from("spiffe.identity")
                        .map_err(|_| Error::General("name".into()))?
                        .to_owned(),
                    presented: sans,
                },
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_sig12(m, c, d)
    }

    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_sig13(m, c, d)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Server-side verifier: the client must chain to the bundle and present a
/// SPIFFE ID in our trust domain.
#[derive(Debug)]
struct SpiffeClientVerifier {
    store: Arc<CertStore>,
}

impl ClientCertVerifier for SpiffeClientVerifier {
    fn root_hint_subjects(&self) -> &[RustlsDn] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.store.verify_chain(
            end_entity,
            intermediates,
            now,
            webpki::KeyUsage::client_auth(),
        )?;
        let ok = uri_sans(end_entity).iter().any(|s| {
            s.parse::<SpiffeId>()
                .is_ok_and(|id| id.trust_domain == self.store.trust_domain)
        });
        if ok {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_sig12(m, c, d)
    }

    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_sig13(m, c, d)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// TLS 1.3 client config for calling a mesh endpoint that must present one of `expected`.
pub fn client_config(store: &Arc<CertStore>, expected: Vec<String>) -> Result<Arc<ClientConfig>> {
    client_config_with(store, expected, provider(), &[MESH_ALPN])
}

/// As [`client_config`], also offering HTTP/2 between proxies ([`MESH_H2_ALPN`]),
/// for HTTP/1.1 requests to a mesh endpoint.
pub fn http_client_config(
    store: &Arc<CertStore>,
    expected: Vec<String>,
) -> Result<Arc<ClientConfig>> {
    client_config_with(store, expected, provider(), &[MESH_H2_ALPN, MESH_ALPN])
}

fn client_config_with(
    store: &Arc<CertStore>,
    expected: Vec<String>,
    provider: Arc<CryptoProvider>,
    alpn: &[&[u8]],
) -> Result<Arc<ClientConfig>> {
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(SpiffeServerVerifier {
            store: store.clone(),
            expected,
        }))
        .with_client_cert_resolver(Arc::new(Resolver(store.clone())));
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(cfg))
}

/// TLS 1.3 server config for mesh mTLS with [`MESH_ALPN`] only, as egress
/// listeners use; client certificates are mandatory.
pub fn server_config(store: &Arc<CertStore>) -> Result<Arc<ServerConfig>> {
    server_config_with(store, &[MESH_ALPN])
}

/// As [`server_config`], also accepting HTTP/2 between proxies: the inbound
/// listener's config. rustls picks the first of these that the client offers.
pub fn inbound_server_config(store: &Arc<CertStore>) -> Result<Arc<ServerConfig>> {
    server_config_with(store, &[MESH_H2_ALPN, MESH_ALPN])
}

fn server_config_with(store: &Arc<CertStore>, alpn: &[&[u8]]) -> Result<Arc<ServerConfig>> {
    let mut cfg = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(SpiffeClientVerifier {
            store: store.clone(),
        }))
        .with_cert_resolver(Arc::new(Resolver(store.clone())));
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(cfg))
}

/// SPIFFE ID of the peer's leaf certificate, if any.
pub fn peer_identity(conn: &rustls::CommonState) -> Option<String> {
    conn.peer_certificates()
        .and_then(|c| c.first())
        .and_then(|leaf| uri_sans(leaf).into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ca;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn workload(ca: &Ca, sa: &str) -> Arc<CertStore> {
        let store = CertStore::new("cluster.local");
        let (key, csr) = generate_csr(&[]).unwrap();
        let id = SpiffeId::new("cluster.local", "default", sa);
        let chain = ca
            .sign_workload(&csr, &id, Duration::from_secs(600))
            .unwrap();
        store.set_cert(WorkloadCert::from_pem(&chain, &key.serialize_pem()).unwrap());
        store.set_trust_bundle(ca.root_pem()).unwrap();
        store
    }

    /// What a completed handshake looked like from each side.
    #[derive(Debug, PartialEq)]
    struct Seen {
        /// The client's SPIFFE ID as the server saw it.
        client_identity: String,
        /// The server's SPIFFE ID as the client saw it.
        server_identity: String,
        client_group: &'static str,
        server_group: &'static str,
    }

    async fn handshake_with(
        client: Arc<ClientConfig>,
        server: &Arc<CertStore>,
    ) -> Result<Seen, String> {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(server).unwrap());
        let connector = tokio_rustls::TlsConnector::from(client);
        let srv = tokio::spawn(async move {
            let mut s = acceptor.accept(b).await.map_err(|e| e.to_string())?;
            let peer = peer_identity(s.get_ref().1).unwrap_or_default();
            let group = key_exchange_group(s.get_ref().1);
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
            Ok::<_, String>((peer, group))
        });
        let name = ServerName::try_from("mesh").unwrap();
        let cli = connector.connect(name, a).await;
        match cli {
            Ok(mut c) => {
                c.write_all(b"ping").await.unwrap();
                c.flush().await.unwrap();
                let (client_identity, server_group) = srv.await.unwrap()?;
                Ok(Seen {
                    client_identity,
                    server_identity: peer_identity(c.get_ref().1).unwrap_or_default(),
                    client_group: key_exchange_group(c.get_ref().1),
                    server_group,
                })
            }
            Err(e) => Err(e.to_string()),
        }
    }

    async fn handshake(
        client: &Arc<CertStore>,
        server: &Arc<CertStore>,
        expected: &str,
    ) -> Result<String, String> {
        let cfg = client_config(client, vec![expected.into()]).unwrap();
        handshake_with(cfg, server).await.map(|s| s.client_identity)
    }

    /// Scenario: Mesh mTLS negotiates hybrid post-quantum key exchange
    #[tokio::test]
    async fn mesh_mtls_prefers_hybrid_post_quantum_key_exchange() {
        let ca = Ca::generate("cluster.local").unwrap();
        let (client, server) = (workload(&ca, "web"), workload(&ca, "api"));
        let (web, api) = (
            "spiffe://cluster.local/ns/default/sa/web",
            "spiffe://cluster.local/ns/default/sa/api",
        );
        let classical = Arc::new(CryptoProvider {
            kx_groups: vec![rustls::crypto::aws_lc_rs::kx_group::X25519],
            ..rustls::crypto::aws_lc_rs::default_provider()
        });
        let configs = [
            (
                client_config(&client, vec![api.into()]).unwrap(),
                "X25519MLKEM768",
            ),
            (
                client_config_with(&client, vec![api.into()], classical, &[MESH_ALPN]).unwrap(),
                "X25519",
            ),
        ];
        for (cfg, group) in configs {
            let seen = handshake_with(cfg, &server).await.unwrap();
            assert_eq!(
                seen,
                Seen {
                    client_identity: web.into(),
                    server_identity: api.into(),
                    client_group: group,
                    server_group: group,
                }
            );
        }
    }

    /// Part of scenarios: A server proxy without HTTP/2 gets HTTP/1.1, and A
    /// client proxy without HTTP/2 is still served
    #[tokio::test]
    async fn http2_between_proxies_is_negotiated_only_when_both_offer_it() {
        let ca = Ca::generate("cluster.local").unwrap();
        let (client, server) = (workload(&ca, "web"), workload(&ca, "api"));
        let api = || vec!["spiffe://cluster.local/ns/default/sa/api".to_owned()];
        let negotiated = |cfg: Arc<ClientConfig>, srv: Arc<ServerConfig>| async move {
            let (a, b) = tokio::io::duplex(64 * 1024);
            let accept =
                tokio::spawn(async move { tokio_rustls::TlsAcceptor::from(srv).accept(b).await });
            let c = tokio_rustls::TlsConnector::from(cfg)
                .connect(ServerName::try_from("mesh").unwrap(), a)
                .await
                .unwrap();
            let s = accept.await.unwrap().unwrap();
            let (cp, sp) = (c.get_ref().1.alpn_protocol(), s.get_ref().1.alpn_protocol());
            assert_eq!(cp, sp);
            cp.map(<[u8]>::to_vec)
        };
        let both = http_client_config(&client, api()).unwrap();
        let mesh_only = client_config(&client, api()).unwrap();
        let cases = [
            (
                both.clone(),
                inbound_server_config(&server).unwrap(),
                MESH_H2_ALPN,
            ),
            (both, server_config(&server).unwrap(), MESH_ALPN),
            (
                mesh_only,
                inbound_server_config(&server).unwrap(),
                MESH_ALPN,
            ),
        ];
        for (cfg, srv, want) in cases {
            assert_eq!(negotiated(cfg, srv).await.as_deref(), Some(want));
        }
    }

    #[tokio::test]
    async fn mutual_tls_with_expected_identity() {
        let ca = Ca::generate("cluster.local").unwrap();
        let (client, server) = (workload(&ca, "web"), workload(&ca, "api"));
        let peer = handshake(&client, &server, "spiffe://cluster.local/ns/default/sa/api").await;
        assert_eq!(peer.unwrap(), "spiffe://cluster.local/ns/default/sa/web");
    }

    #[tokio::test]
    async fn wrong_server_identity_is_rejected() {
        let ca = Ca::generate("cluster.local").unwrap();
        let (client, server) = (workload(&ca, "web"), workload(&ca, "other"));
        let res = handshake(&client, &server, "spiffe://cluster.local/ns/default/sa/api").await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn foreign_ca_is_rejected() {
        let ca = Ca::generate("cluster.local").unwrap();
        let rogue = Ca::generate("cluster.local").unwrap();
        let (client, server) = (workload(&rogue, "web"), workload(&ca, "api"));
        client.set_trust_bundle(ca.root_pem()).unwrap();
        let res = handshake(&client, &server, "spiffe://cluster.local/ns/default/sa/api").await;
        assert!(
            res.is_err(),
            "server must reject a client cert from another CA"
        );
    }

    #[test]
    fn renew_at_half_life() {
        let ca = Ca::generate("cluster.local").unwrap();
        let store = workload(&ca, "web");
        let cert = store.cert().unwrap();
        let half = cert
            .renew_at()
            .duration_since(cert.received)
            .unwrap()
            .as_secs();
        assert!((299..=300).contains(&half), "{half}");
    }
}
