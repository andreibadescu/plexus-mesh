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

/// The process-wide rustls crypto provider (ring).
///
/// rustls deprecates ring for lacking post-quantum key exchange. ring keeps the
/// static musl builds free of the aws-lc C toolchain; moving to aws-lc-rs for
/// hybrid key exchange is a follow-up.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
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
    let mut cfg = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(SpiffeServerVerifier {
            store: store.clone(),
            expected,
        }))
        .with_client_cert_resolver(Arc::new(Resolver(store.clone())));
    cfg.alpn_protocols = vec![MESH_ALPN.to_vec()];
    Ok(Arc::new(cfg))
}

/// TLS 1.3 server config for the inbound listener; client certificates are mandatory.
pub fn server_config(store: &Arc<CertStore>) -> Result<Arc<ServerConfig>> {
    let mut cfg = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(SpiffeClientVerifier {
            store: store.clone(),
        }))
        .with_cert_resolver(Arc::new(Resolver(store.clone())));
    cfg.alpn_protocols = vec![MESH_ALPN.to_vec()];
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

    async fn handshake(
        client: &Arc<CertStore>,
        server: &Arc<CertStore>,
        expected: &str,
    ) -> Result<String, String> {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config(server).unwrap());
        let connector =
            tokio_rustls::TlsConnector::from(client_config(client, vec![expected.into()]).unwrap());
        let srv = tokio::spawn(async move {
            let mut s = acceptor.accept(b).await.map_err(|e| e.to_string())?;
            let peer = peer_identity(s.get_ref().1).unwrap_or_default();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
            Ok::<_, String>(peer)
        });
        let name = ServerName::try_from("mesh").unwrap();
        let cli = connector.connect(name, a).await;
        match cli {
            Ok(mut c) => {
                c.write_all(b"ping").await.unwrap();
                c.flush().await.unwrap();
                srv.await.unwrap()
            }
            Err(e) => Err(e.to_string()),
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
