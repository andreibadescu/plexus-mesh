use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, SanType, SerialNumber,
};
use time::OffsetDateTime;

use crate::SpiffeId;

/// Validity of a generated root.
const ROOT_LIFETIME: Duration = Duration::from_secs(10 * 365 * 24 * 3600);
/// Backdating protects against small clock differences between nodes.
const BACKDATE: Duration = Duration::from_secs(60);

/// A certificate with its private key, both PEM encoded.
#[derive(Clone, Debug)]
pub struct IssuedKey {
    pub cert_pem: String,
    pub key_pem: String,
}

/// The mesh certificate authority. It signs workload certificates whose only
/// identity is the SPIFFE ID it was given, whatever the CSR asks for.
pub struct Ca {
    root_pem: String,
    root_key_pem: String,
    issuer: Issuer<'static, KeyPair>,
}

impl std::fmt::Debug for Ca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ca").finish_non_exhaustive()
    }
}

fn random_serial() -> SerialNumber {
    use aws_lc_rs::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    // Only fails when the OS random number generator is unavailable, which is fatal anyway.
    #[allow(clippy::expect_used)]
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("OS random number generator");
    // Positive, non-zero leading byte keeps the DER integer exactly 16 bytes.
    bytes[0] = (bytes[0] & 0x7f) | 0x01;
    SerialNumber::from_slice(&bytes)
}

fn validity(params: &mut CertificateParams, ttl: Duration) {
    let now = OffsetDateTime::now_utc();
    params.not_before = now - BACKDATE;
    params.not_after = now + ttl;
}

impl Ca {
    /// Create a new self-signed ECDSA P-256 root for `trust_domain`.
    pub fn generate(trust_domain: &str) -> Result<Self> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::OrganizationName, "plexus-mesh");
        dn.push(
            DnType::CommonName,
            format!("plexus-mesh root CA {trust_domain}"),
        );
        params.distinguished_name = dn;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.serial_number = Some(random_serial());
        validity(&mut params, ROOT_LIFETIME);
        let cert = params.self_signed(&key)?;
        Self::from_pem(&cert.pem(), &key.serialize_pem())
    }

    /// Load a root from PEM certificate and PKCS#8 key.
    pub fn from_pem(root_pem: &str, root_key_pem: &str) -> Result<Self> {
        let key = KeyPair::from_pem(root_key_pem).context("parse CA key")?;
        let issuer = Issuer::from_ca_cert_pem(root_pem, key).context("parse CA certificate")?;
        Ok(Self {
            root_pem: root_pem.to_owned(),
            root_key_pem: root_key_pem.to_owned(),
            issuer,
        })
    }

    /// Load `root.pem` and `root-key.pem` from `dir`, or create them (key mode 0600).
    pub fn load_or_create_dir(dir: &Path, trust_domain: &str) -> Result<Self> {
        let cert_path = dir.join("root.pem");
        let key_path = dir.join("root-key.pem");
        match (cert_path.exists(), key_path.exists()) {
            (true, true) => Self::from_pem(
                &std::fs::read_to_string(&cert_path)?,
                &std::fs::read_to_string(&key_path)?,
            ),
            (false, false) => {
                let ca = Self::generate(trust_domain)?;
                std::fs::create_dir_all(dir)?;
                write_private(&key_path, ca.root_key_pem.as_bytes())?;
                std::fs::write(&cert_path, ca.root_pem.as_bytes())?;
                Ok(ca)
            }
            _ => bail!(
                "{} has only one of root.pem and root-key.pem; restore both or remove both",
                dir.display()
            ),
        }
    }

    pub fn root_pem(&self) -> &str {
        &self.root_pem
    }

    pub fn root_key_pem(&self) -> &str {
        &self.root_key_pem
    }

    /// Sign a workload CSR. Every name in the CSR is discarded: the certificate
    /// gets exactly one URI SAN, `id`, and is valid for client and server auth.
    pub fn sign_workload(&self, csr_pem: &str, id: &SpiffeId, ttl: Duration) -> Result<String> {
        let csr = CertificateSigningRequestParams::from_pem(csr_pem).context("parse CSR")?;
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.subject_alt_names = vec![SanType::URI(id.to_string().try_into()?)];
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params.use_authority_key_identifier_extension = true;
        params.serial_number = Some(random_serial());
        validity(&mut params, ttl);
        Ok(params.signed_by(&csr.public_key, &self.issuer)?.pem())
    }

    /// Issue a TLS server certificate and key for DNS names, used by the
    /// control plane's gRPC port and admission webhook.
    pub fn issue_server(&self, dns_names: &[String], ttl: Duration) -> Result<IssuedKey> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::new(dns_names.to_vec())?;
        let mut dn = DistinguishedName::new();
        if let Some(first) = dns_names.first() {
            dn.push(DnType::CommonName, first.as_str());
        }
        params.distinguished_name = dn;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        params.serial_number = Some(random_serial());
        validity(&mut params, ttl);
        let cert = params.signed_by(&key, &self.issuer)?;
        Ok(IssuedKey {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        })
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("create {}", path.display()))?
        .write_all(data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_csr, uri_sans};
    use x509_parser::prelude::{FromDer, X509Certificate};

    fn der(pem: &str) -> Vec<u8> {
        crate::parse_certs(pem).unwrap().remove(0).to_vec()
    }

    #[test]
    fn workload_cert_has_only_authenticated_identity() {
        let ca = Ca::generate("cluster.local").unwrap();
        // The CSR claims a different identity and a DNS name; both must be ignored.
        let (_key, csr) =
            generate_csr(&["spiffe://cluster.local/ns/kube-system/sa/admin"]).unwrap();
        let id = SpiffeId::new("cluster.local", "shop", "web");
        let pem = ca
            .sign_workload(&csr, &id, Duration::from_secs(3600))
            .unwrap();
        let leaf = der(&pem);
        assert_eq!(
            uri_sans(&leaf),
            vec!["spiffe://cluster.local/ns/shop/sa/web"]
        );
        let (_, cert) = X509Certificate::from_der(&leaf).unwrap();
        let root_der = der(ca.root_pem());
        let (_, root) = X509Certificate::from_der(&root_der).unwrap();
        assert_eq!(cert.issuer(), root.subject());
        assert!(cert.verify_signature(Some(root.public_key())).is_ok());
        let lifetime =
            cert.validity().not_after.timestamp() - cert.validity().not_before.timestamp();
        assert_eq!(lifetime, 3600 + 60);
    }

    #[test]
    fn rejects_garbage_csr() {
        let ca = Ca::generate("cluster.local").unwrap();
        let id = SpiffeId::new("cluster.local", "a", "b");
        assert!(
            ca.sign_workload("not a csr", &id, Duration::from_secs(60))
                .is_err()
        );
    }

    #[test]
    fn dir_round_trip_keeps_root() {
        let dir = std::env::temp_dir().join(format!("plexus-ca-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = Ca::load_or_create_dir(&dir, "cluster.local").unwrap();
        let second = Ca::load_or_create_dir(&dir, "cluster.local").unwrap();
        assert_eq!(first.root_pem(), second.root_pem());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("root-key.pem"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_file(dir.join("root.pem")).unwrap();
        assert!(Ca::load_or_create_dir(&dir, "cluster.local").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
