//! JWT verification for request authentication: JSON Web Key Sets and compact
//! JWS tokens signed with RSA, ECDSA or Ed25519 keys, verified with `ring`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

/// Longest token accepted, in bytes.
pub const MAX_TOKEN_LEN: usize = 16 * 1024;
/// Clock skew allowed for `exp`, `nbf` and `iat`, in seconds.
pub const CLOCK_SKEW_SECS: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Alg {
    RS256,
    RS384,
    RS512,
    PS256,
    PS384,
    PS512,
    ES256,
    ES384,
    EdDSA,
}

impl Alg {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "RS256" => Self::RS256,
            "RS384" => Self::RS384,
            "RS512" => Self::RS512,
            "PS256" => Self::PS256,
            "PS384" => Self::PS384,
            "PS512" => Self::PS512,
            "ES256" => Self::ES256,
            "ES384" => Self::ES384,
            "EdDSA" => Self::EdDSA,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyMaterial {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    /// Uncompressed point `04 || x || y`.
    P256(Vec<u8>),
    P384(Vec<u8>),
    Ed25519(Vec<u8>),
}

impl KeyMaterial {
    fn kty(&self) -> &'static str {
        match self {
            Self::Rsa { .. } => "RSA",
            Self::P256(_) | Self::P384(_) => "EC",
            Self::Ed25519(_) => "OKP",
        }
    }

    fn verify(&self, alg: Alg, message: &[u8], sig: &[u8]) -> bool {
        let rsa = |params: &'static signature::RsaParameters, n: &[u8], e: &[u8]| {
            RsaPublicKeyComponents { n, e }
                .verify(params, message, sig)
                .is_ok()
        };
        let unparsed = |alg: &'static dyn signature::VerificationAlgorithm, key: &[u8]| {
            UnparsedPublicKey::new(alg, key)
                .verify(message, sig)
                .is_ok()
        };
        match (self, alg) {
            (Self::Rsa { n, e }, Alg::RS256) => rsa(&signature::RSA_PKCS1_2048_8192_SHA256, n, e),
            (Self::Rsa { n, e }, Alg::RS384) => rsa(&signature::RSA_PKCS1_2048_8192_SHA384, n, e),
            (Self::Rsa { n, e }, Alg::RS512) => rsa(&signature::RSA_PKCS1_2048_8192_SHA512, n, e),
            (Self::Rsa { n, e }, Alg::PS256) => rsa(&signature::RSA_PSS_2048_8192_SHA256, n, e),
            (Self::Rsa { n, e }, Alg::PS384) => rsa(&signature::RSA_PSS_2048_8192_SHA384, n, e),
            (Self::Rsa { n, e }, Alg::PS512) => rsa(&signature::RSA_PSS_2048_8192_SHA512, n, e),
            (Self::P256(k), Alg::ES256) => unparsed(&signature::ECDSA_P256_SHA256_FIXED, k),
            (Self::P384(k), Alg::ES384) => unparsed(&signature::ECDSA_P384_SHA384_FIXED, k),
            (Self::Ed25519(k), Alg::EdDSA) => unparsed(&signature::ED25519, k),
            _ => false,
        }
    }

    fn fits(&self, alg: Alg) -> bool {
        matches!(
            (self, alg),
            (
                Self::Rsa { .. },
                Alg::RS256 | Alg::RS384 | Alg::RS512 | Alg::PS256 | Alg::PS384 | Alg::PS512
            ) | (Self::P256(_), Alg::ES256)
                | (Self::P384(_), Alg::ES384)
                | (Self::Ed25519(_), Alg::EdDSA)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Jwk {
    kid: Option<String>,
    alg: Option<Alg>,
    key: KeyMaterial,
}

#[derive(Deserialize)]
struct RawJwks {
    keys: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawJwk {
    kty: String,
    kid: Option<String>,
    alg: Option<String>,
    #[serde(rename = "use")]
    use_: Option<String>,
    crv: Option<String>,
    n: Option<String>,
    e: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

fn b64(field: &str, v: Option<&String>) -> Result<Vec<u8>, String> {
    let v = v.ok_or_else(|| format!("missing {field:?}"))?;
    URL_SAFE_NO_PAD
        .decode(v)
        .map_err(|e| format!("{field:?} is not base64url: {e}"))
}

fn parse_key(raw: RawJwk) -> Result<Option<Jwk>, String> {
    if raw.use_.as_deref().is_some_and(|u| u != "sig") {
        return Ok(None);
    }
    let alg = match raw.alg.as_deref() {
        None => None,
        Some(a) => match Alg::parse(a) {
            Some(a) => Some(a),
            None => return Ok(None),
        },
    };
    let ec = |len: usize, x: &[u8], y: &[u8]| -> Result<Vec<u8>, String> {
        if x.len() != len || y.len() != len {
            return Err(format!("EC coordinates must be {len} bytes"));
        }
        Ok([&[4u8][..], x, y].concat())
    };
    let key = match (raw.kty.as_str(), raw.crv.as_deref()) {
        ("RSA", _) => {
            let mut n = b64("n", raw.n.as_ref())?;
            let e = b64("e", raw.e.as_ref())?;
            let zeros = n.iter().take_while(|b| **b == 0).count();
            n.drain(..zeros);
            if n.len() < 256 {
                return Err("RSA keys need at least 2048 bits".into());
            }
            KeyMaterial::Rsa { n, e }
        }
        ("EC", Some("P-256")) => KeyMaterial::P256(ec(
            32,
            &b64("x", raw.x.as_ref())?,
            &b64("y", raw.y.as_ref())?,
        )?),
        ("EC", Some("P-384")) => KeyMaterial::P384(ec(
            48,
            &b64("x", raw.x.as_ref())?,
            &b64("y", raw.y.as_ref())?,
        )?),
        ("OKP", Some("Ed25519")) => {
            let x = b64("x", raw.x.as_ref())?;
            if x.len() != 32 {
                return Err("Ed25519 keys must be 32 bytes".into());
            }
            KeyMaterial::Ed25519(x)
        }
        _ => return Ok(None),
    };
    if alg.is_some_and(|a| !key.fits(a)) {
        return Err(format!("key type {} cannot sign {alg:?}", key.kty()));
    }
    Ok(Some(Jwk {
        kid: raw.kid,
        alg,
        key,
    }))
}

/// One trusted token issuer and its signing keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issuer {
    pub issuer: String,
    pub audiences: Vec<String>,
    /// Accept tokens without `exp`, which then never expire.
    pub allow_missing_expiry: bool,
    keys: Vec<Jwk>,
}

#[derive(Serialize)]
struct KeySummary<'a> {
    kty: &'static str,
    kid: Option<&'a str>,
    alg: Option<Alg>,
}

impl Serialize for Issuer {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Summary<'a> {
            issuer: &'a str,
            audiences: &'a [String],
            allow_missing_expiry: bool,
            keys: Vec<KeySummary<'a>>,
        }
        Summary {
            issuer: &self.issuer,
            audiences: &self.audiences,
            allow_missing_expiry: self.allow_missing_expiry,
            keys: self
                .keys
                .iter()
                .map(|k| KeySummary {
                    kty: k.key.kty(),
                    kid: k.kid.as_deref(),
                    alg: k.alg,
                })
                .collect(),
        }
        .serialize(s)
    }
}

impl Issuer {
    /// Parse the issuer's JSON Web Key Set. Keys for other uses or unsupported
    /// types are skipped; a malformed key or a set without usable keys is an error.
    /// Tokens must carry `exp` unless `allow_missing_expiry` is set afterwards.
    pub fn new(issuer: &str, audiences: &[String], jwks: &str) -> Result<Self, String> {
        if issuer.is_empty() {
            return Err("empty issuer".into());
        }
        let raw: RawJwks = serde_json::from_str(jwks).map_err(|e| format!("JWKS: {e}"))?;
        let mut keys = Vec::new();
        for (i, k) in raw.keys.into_iter().enumerate() {
            let raw: RawJwk =
                serde_json::from_value(k).map_err(|e| format!("JWKS key {i}: {e}"))?;
            if let Some(key) = parse_key(raw).map_err(|e| format!("JWKS key {i}: {e}"))? {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return Err("JWKS has no usable signing keys".into());
        }
        Ok(Self {
            issuer: issuer.to_owned(),
            audiences: audiences.to_vec(),
            allow_missing_expiry: false,
            keys,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JwtError {
    #[error("malformed token: {0}")]
    Malformed(&'static str),
    #[error("unsupported algorithm")]
    Algorithm,
    #[error("issuer is not trusted")]
    UnknownIssuer,
    #[error("no matching key")]
    NoKey,
    #[error("signature does not verify")]
    Signature,
    #[error("token has expired")]
    Expired,
    #[error("token has no expiry")]
    MissingExpiry,
    #[error("token is not valid yet")]
    NotYetValid,
    #[error("audience is not accepted")]
    Audience,
}

/// The identity a verified token carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub issuer: String,
    /// The `sub` claim; `None` when it is missing or empty, so the token carries
    /// no request principal.
    pub subject: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: Option<String>,
    crit: Option<serde_json::Value>,
}

fn decode_part(part: &str) -> Result<Vec<u8>, JwtError> {
    URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| JwtError::Malformed("part is not base64url"))
}

/// Verify a compact JWS against the trusted issuers at `now` (seconds since the epoch).
pub fn verify(issuers: &[Issuer], token: &str, now: u64) -> Result<Verified, JwtError> {
    if token.len() > MAX_TOKEN_LEN {
        return Err(JwtError::Malformed("too long"));
    }
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(JwtError::Malformed("expected three parts"));
    };
    let header: Header = serde_json::from_slice(&decode_part(h)?)
        .map_err(|_| JwtError::Malformed("header is not JSON"))?;
    if header.crit.is_some() {
        return Err(JwtError::Malformed("critical header parameters"));
    }
    let alg = Alg::parse(&header.alg).ok_or(JwtError::Algorithm)?;
    let claims: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&decode_part(p)?)
            .map_err(|_| JwtError::Malformed("payload is not a JSON object"))?;
    let iss = claims
        .get("iss")
        .and_then(|v| v.as_str())
        .ok_or(JwtError::UnknownIssuer)?;
    let issuer = issuers
        .iter()
        .find(|i| i.issuer == iss)
        .ok_or(JwtError::UnknownIssuer)?;
    let sig = decode_part(s)?;
    let signed = &token[..h.len() + 1 + p.len()];
    let mut candidates = issuer
        .keys
        .iter()
        .filter(|k| header.kid.is_none() || k.kid == header.kid)
        .filter(|k| k.alg.is_none_or(|a| a == alg) && k.key.fits(alg))
        .peekable();
    if candidates.peek().is_none() {
        return Err(JwtError::NoKey);
    }
    if !candidates.any(|k| k.key.verify(alg, signed.as_bytes(), &sig)) {
        return Err(JwtError::Signature);
    }

    #[allow(clippy::cast_precision_loss)]
    let now = now as f64;
    let time = |name: &str| -> Result<Option<f64>, JwtError> {
        match claims.get(name) {
            None => Ok(None),
            Some(v) => v
                .as_f64()
                .map(Some)
                .ok_or(JwtError::Malformed("time claim is not a number")),
        }
    };
    match time("exp")? {
        None if !issuer.allow_missing_expiry => return Err(JwtError::MissingExpiry),
        Some(exp) if now > exp + CLOCK_SKEW_SECS => return Err(JwtError::Expired),
        _ => {}
    }
    // A token issued in the future is not valid yet, whatever its `nbf`.
    for claim in ["nbf", "iat"] {
        if time(claim)?.is_some_and(|t| now + CLOCK_SKEW_SECS < t) {
            return Err(JwtError::NotYetValid);
        }
    }
    if !issuer.audiences.is_empty() {
        let accepted = |a: &serde_json::Value| {
            a.as_str()
                .is_some_and(|a| issuer.audiences.iter().any(|x| x == a))
        };
        let ok = match claims.get("aud") {
            Some(serde_json::Value::Array(list)) => list.iter().any(accepted),
            Some(a) => accepted(a),
            None => false,
        };
        if !ok {
            return Err(JwtError::Audience);
        }
    }
    let subject = match claims.get("sub") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .ok_or(JwtError::Malformed("sub is not a string"))?,
        )
        .filter(|s| !s.is_empty())
        .map(str::to_owned),
    };
    Ok(Verified {
        issuer: iss.to_owned(),
        subject,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

    // RFC 7515 appendix A.2 and A.3: public keys and the signed examples.
    const RSA_JWKS: &str = r#"{"keys":[{"kty":"RSA","n":"ofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd_wWJcyQoTbji9k0l8W26mPddxHmfHQp-Vaw-4qPCJrcS2mJPMEzP1Pt0Bm4d4QlL-yRT-SFd2lZS-pCgNMsD1W_YpRPEwOWvG6b32690r2jZ47soMZo9wGzjb_7OMg0LOL-bSf63kpaSHSXndS5z5rexMdbBYUsLA9e-KXBdQOS-UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uDZlxvb3qCo5ZwKh9kG4LT6_I5IhlJH7aGhyxXFvUK-DWNmoudF8NAco9_h9iaGNj8q2ethFkMLs91kzk2PAcDTW9gb54h4FRWyuXpoQ","e":"AQAB"}]}"#;
    /// Kept in parts and joined at run time: they are public examples, not secrets.
    const RS256_TOKEN_PARTS: [&str; 3] = [
        "eyJhbGciOiJSUzI1NiJ9",
        "eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ",
        "cC4hiUPoj9Eetdgtv3hF80EGrhuB__dzERat0XF9g2VtQgr9PJbu3XOiZj5RZmh7AAuHIm4Bh-0Qc_lF5YKt_O8W2Fp5jujGbds9uJdbF9CUAr7t1dnZcAcQjbKBYNX4BAynRFdiuB--f_nZLgrnbyTyWzO75vRK5h6xBArLIARNPvkSjtQBMHlb1L07Qe7K0GarZRmB_eSN9383LcOLn6_dO--xi12jzDwusC-eOkHWEsqtFZESc6BfI7noOPqvhJ1phCnvWh6IeYI2w9QOYEUipUTI8np6LbgGY9Fs98rqVt5AXLIhWkWywlVmtVrBp0igcN_IoypGlUPQGe77Rw",
    ];
    const EC_JWKS: &str = r#"{"keys":[{"kty":"EC","crv":"P-256","x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU","y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}"#;
    /// Kept in parts and joined at run time: they are public examples, not secrets.
    const ES256_TOKEN_PARTS: [&str; 3] = [
        "eyJhbGciOiJFUzI1NiJ9",
        "eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ",
        "DtEhU3ljbEg8L38VWAfUAqOyKAM6-Xx-F4GawxaepmXFCgfTjDxw5djxLa8ISlSApmWQxfKTUJqPP3-Kg6NU1Q",
    ];
    /// Before the examples' `exp` (1300819380).
    const THEN: u64 = 1_300_819_000;

    fn issuer(jwks: &str) -> Issuer {
        Issuer::new("joe", &[], jwks).unwrap()
    }

    fn enc(v: &serde_json::Value) -> String {
        URL_SAFE_NO_PAD.encode(v.to_string())
    }

    /// An ES256 key generated for the test, with its JWKS and a signer.
    struct TestKey {
        pair: EcdsaKeyPair,
        jwks: String,
    }

    impl TestKey {
        fn new(kid: &str) -> Self {
            let rng = SystemRandom::new();
            let pkcs8 =
                EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            let pair =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                    .unwrap();
            let point = pair.public_key().as_ref();
            let jwks = serde_json::json!({ "keys": [{
                "kty": "EC", "crv": "P-256", "kid": kid, "alg": "ES256",
                "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
                "y": URL_SAFE_NO_PAD.encode(&point[33..]),
            }]})
            .to_string();
            Self { pair, jwks }
        }

        fn sign(&self, header: &serde_json::Value, claims: &serde_json::Value) -> String {
            let input = format!("{}.{}", enc(header), enc(claims));
            let sig = self
                .pair
                .sign(&SystemRandom::new(), input.as_bytes())
                .unwrap();
            format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
        }
    }

    /// Scenario: Token verification checks algorithm, key, issuer, audience and time
    #[test]
    fn rfc_examples_verify() {
        let v = verify(&[issuer(RSA_JWKS)], &RS256_TOKEN_PARTS.join("."), THEN).unwrap();
        assert_eq!(v.issuer, "joe");
        assert_eq!(v.subject, None, "the examples have no sub");
        verify(&[issuer(EC_JWKS)], &ES256_TOKEN_PARTS.join("."), THEN).unwrap();
        assert_eq!(
            verify(&[issuer(EC_JWKS)], &RS256_TOKEN_PARTS.join("."), THEN),
            Err(JwtError::NoKey),
            "an EC key cannot verify RS256"
        );
        assert_eq!(
            verify(
                &[issuer(RSA_JWKS)],
                &RS256_TOKEN_PARTS.join("."),
                THEN + 3600
            ),
            Err(JwtError::Expired)
        );
        assert!(
            verify(
                &[issuer(RSA_JWKS)],
                &RS256_TOKEN_PARTS.join("."),
                1_300_819_380 + 59
            )
            .is_ok(),
            "60 seconds of clock skew"
        );
        let mut tampered = RS256_TOKEN_PARTS.join(".");
        tampered.replace_range(30..31, "x");
        assert!(verify(&[issuer(RSA_JWKS)], &tampered, THEN).is_err());
        assert_eq!(
            verify(
                &[Issuer::new("ann", &[], RSA_JWKS).unwrap()],
                &RS256_TOKEN_PARTS.join("."),
                THEN
            ),
            Err(JwtError::UnknownIssuer)
        );
    }

    #[test]
    fn algorithms_keys_and_claims_are_checked() {
        let key = TestKey::new("k1");
        let iss =
            || Issuer::new("https://issuer.example.com", &["api".to_owned()], &key.jwks).unwrap();
        let header = serde_json::json!({ "alg": "ES256", "kid": "k1" });
        let claims = |extra: serde_json::Value| {
            let mut c = serde_json::json!({
                "iss": "https://issuer.example.com", "sub": "alice", "aud": ["web", "api"],
                "exp": 2_000_000_000u64, "nbf": 1_000_000_000u64
            });
            for (k, v) in extra.as_object().unwrap() {
                c[k] = v.clone();
            }
            c
        };
        let now = 1_500_000_000;
        let ok = key.sign(&header, &claims(serde_json::json!({})));
        assert_eq!(
            verify(&[iss()], &ok, now).unwrap(),
            Verified {
                issuer: "https://issuer.example.com".into(),
                subject: Some("alice".into())
            }
        );
        assert_eq!(
            verify(
                &[iss()],
                &key.sign(&header, &claims(serde_json::json!({ "aud": "web" }))),
                now
            ),
            Err(JwtError::Audience)
        );
        assert_eq!(
            verify(
                &[iss()],
                &key.sign(&header, &claims(serde_json::json!({ "nbf": now + 120 }))),
                now
            ),
            Err(JwtError::NotYetValid)
        );
        assert_eq!(
            verify(
                &[iss()],
                &key.sign(
                    &serde_json::json!({ "alg": "ES256", "kid": "k2" }),
                    &claims(serde_json::json!({}))
                ),
                now
            ),
            Err(JwtError::NoKey),
            "unknown kid"
        );
        assert!(matches!(
            verify(
                &[iss()],
                &key.sign(
                    &serde_json::json!({ "alg": "ES256", "crit": ["exp"] }),
                    &claims(serde_json::json!({}))
                ),
                now
            ),
            Err(JwtError::Malformed(_))
        ));
        let other = TestKey::new("k1");
        assert_eq!(
            verify(
                &[iss()],
                &other.sign(&header, &claims(serde_json::json!({}))),
                now
            ),
            Err(JwtError::Signature),
            "signed by another key"
        );
        // alg "none" and HMAC are refused before any key is used.
        let unsigned = format!(
            "{}.{}.",
            enc(&serde_json::json!({ "alg": "none" })),
            enc(&claims(serde_json::json!({})))
        );
        assert_eq!(verify(&[iss()], &unsigned, now), Err(JwtError::Algorithm));
        let hmac = format!(
            "{}.{}.c2ln",
            enc(&serde_json::json!({ "alg": "HS256" })),
            enc(&claims(serde_json::json!({})))
        );
        assert_eq!(verify(&[iss()], &hmac, now), Err(JwtError::Algorithm));
        assert!(verify(&[iss()], "a.b", now).is_err());
        assert!(verify(&[iss()], &"a".repeat(MAX_TOKEN_LEN + 1), now).is_err());
    }

    /// Scenario: Tokens without an expiry or issued in the future are refused
    #[test]
    fn expiry_issue_time_and_subject_are_checked() {
        let key = TestKey::new("k1");
        let mut iss = Issuer::new("https://issuer.example.com", &[], &key.jwks).unwrap();
        let header = serde_json::json!({ "alg": "ES256", "kid": "k1" });
        let now = 1_500_000_000u64;
        let sign = |claims: serde_json::Value| key.sign(&header, &claims);
        let no_exp = sign(serde_json::json!({ "iss": "https://issuer.example.com", "sub": "svc" }));
        assert_eq!(
            verify(std::slice::from_ref(&iss), &no_exp, now),
            Err(JwtError::MissingExpiry)
        );
        let future_iat = sign(serde_json::json!({
            "iss": "https://issuer.example.com", "sub": "a", "exp": now + 600, "iat": now + 120
        }));
        assert_eq!(
            verify(std::slice::from_ref(&iss), &future_iat, now),
            Err(JwtError::NotYetValid)
        );
        let skewed_iat = sign(serde_json::json!({
            "iss": "https://issuer.example.com", "sub": "a", "exp": now + 600, "iat": now + 30
        }));
        assert!(
            verify(std::slice::from_ref(&iss), &skewed_iat, now).is_ok(),
            "iat within the clock skew"
        );
        iss.allow_missing_expiry = true;
        assert_eq!(
            verify(std::slice::from_ref(&iss), &no_exp, now)
                .unwrap()
                .subject
                .as_deref(),
            Some("svc")
        );
        assert_eq!(
            verify(std::slice::from_ref(&iss), &future_iat, now),
            Err(JwtError::NotYetValid),
            "allowing a missing expiry does not skip iat"
        );
        let iat_text = sign(serde_json::json!({
            "iss": "https://issuer.example.com", "exp": now + 600, "iat": "now"
        }));
        assert!(matches!(
            verify(std::slice::from_ref(&iss), &iat_text, now),
            Err(JwtError::Malformed(_))
        ));
    }

    /// Scenario: Tokens without a subject carry no request principal
    #[test]
    fn tokens_without_a_subject_have_none() {
        let key = TestKey::new("k1");
        let iss = Issuer::new("https://issuer.example.com", &[], &key.jwks).unwrap();
        let header = serde_json::json!({ "alg": "ES256", "kid": "k1" });
        let now = 1_500_000_000u64;
        for claims in [
            serde_json::json!({ "iss": "https://issuer.example.com", "exp": now + 60 }),
            serde_json::json!({ "iss": "https://issuer.example.com", "exp": now + 60, "sub": "" }),
        ] {
            let v = verify(std::slice::from_ref(&iss), &key.sign(&header, &claims), now).unwrap();
            assert_eq!(v.subject, None, "{claims}");
        }
    }

    #[test]
    fn key_sets_are_validated() {
        assert!(Issuer::new("i", &[], "not json").is_err());
        assert!(
            Issuer::new("i", &[], r#"{"keys":[]}"#).is_err(),
            "no usable keys"
        );
        assert!(
            Issuer::new("i", &[], r#"{"keys":[{"kty":"oct","k":"c2VjcmV0"}]}"#).is_err(),
            "symmetric keys are skipped, leaving none"
        );
        assert!(
            Issuer::new(
                "i",
                &[],
                r#"{"keys":[{"kty":"RSA","n":"AQAB","e":"AQAB"}]}"#
            )
            .is_err(),
            "short RSA modulus"
        );
        let ec_as_rsa = EC_JWKS.replace(r#""kty":"EC""#, r#""kty":"EC","alg":"RS256""#);
        assert!(
            Issuer::new("i", &[], &ec_as_rsa).is_err(),
            "a key whose alg does not fit its type"
        );
        let enc_key = EC_JWKS.replace(r#""kty":"EC""#, r#""kty":"EC","use":"enc""#);
        assert!(
            Issuer::new("i", &[], &enc_key).is_err(),
            "encryption keys are skipped"
        );
        let both = format!(
            r#"{{"keys":[{},{}]}}"#,
            &RSA_JWKS[9..RSA_JWKS.len() - 2],
            &EC_JWKS[9..EC_JWKS.len() - 2]
        );
        let i = Issuer::new("joe", &[], &both).unwrap();
        verify(std::slice::from_ref(&i), &RS256_TOKEN_PARTS.join("."), THEN).unwrap();
        verify(&[i], &ES256_TOKEN_PARTS.join("."), THEN).unwrap();
    }
}
