//! Test-only JWT signing: an ES256 key generated at run time, its JSON Web Key
//! Set and signed tokens. No private key is ever written down.

use anyhow::{Result, anyhow};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub struct Signer {
    pair: EcdsaKeyPair,
    kid: String,
}

impl Signer {
    /// Generate a new P-256 key identified by `kid`.
    pub fn generate(kid: &str) -> Result<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| anyhow!("key generation failed"))?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref())
            .map_err(|e| anyhow!("key: {e}"))?;
        Ok(Self {
            pair,
            kid: kid.to_owned(),
        })
    }

    /// The public key as a JSON Web Key Set.
    pub fn jwks(&self) -> String {
        let point = self.pair.public_key().as_ref();
        serde_json::json!({ "keys": [{
            "kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": self.kid,
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..]),
        }]})
        .to_string()
    }

    /// A compact JWS over `claims`.
    pub fn sign(&self, claims: &serde_json::Value) -> Result<String> {
        let header = serde_json::json!({ "alg": "ES256", "typ": "JWT", "kid": self.kid });
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let sig = self
            .pair
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| anyhow!("signing failed"))?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref())))
    }

    /// A token for `issuer`, `subject` and `audience` valid for `ttl_secs` from now.
    pub fn token(
        &self,
        issuer: &str,
        subject: &str,
        audience: &str,
        ttl_secs: i64,
    ) -> Result<String> {
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs(),
        )?;
        self.sign(&serde_json::json!({
            "iss": issuer, "sub": subject, "aud": audience,
            "iat": now, "exp": now + ttl_secs,
        }))
    }
}
