use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{
    Signature as Ed25519Signature, SigningKey as Ed25519SigningKey,
    VerifyingKey as Ed25519VerifyingKey, pkcs8::DecodePrivateKey as _,
};
use rand::rngs::OsRng;
use rsa::{
    BigUint, RsaPrivateKey, RsaPublicKey,
    pkcs1::DecodeRsaPrivateKey as _,
    pkcs1v15::{
        Signature as RsaSignature, SigningKey as RsaSigningKey, VerifyingKey as RsaVerifyingKey,
    },
    traits::PublicKeyParts as _,
};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use signature::{SignatureEncoding as _, Signer as _, Verifier as _};
use std::env;
use std::error::Error;
use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;
use tracing::{info, warn};

pub const DEFAULT_ED25519_KID: &str = "jordanlenchitz-ed25519-2026-01";
pub const DEFAULT_RSA_KID: &str = "jordanlenchitz-rsa-2026-01";

pub const JWT_TYP_ACCESS_TOKEN: &str = "JWT";
pub const JWT_TYP_FLIP_RECEIPT: &str = "quantum-flip-receipt+jwt";

/// Structured cryptographic and JWS/JWKS verification errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    UnsupportedAlgorithm(String),
    MalformedJws(&'static str),
    UnexpectedTyp {
        found: Option<String>,
        expected: String,
    },
    UnknownKeyId(String),
    AlgorithmConfusion {
        header_alg: SigningAlg,
        kid: String,
        key_alg: String,
    },
    NoMatchingJwk(SigningAlg),
    KeyTypeMismatch,
    InvalidJwk(String),
    InvalidSignature(SigningAlg),
    Serialization(String),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedAlgorithm(alg) => write!(
                f,
                "Unsupported signing algorithm '{alg}'; expected 'EdDSA' or 'RS256'"
            ),
            Self::MalformedJws(msg) => f.write_str(msg),
            Self::UnexpectedTyp { found, expected } => {
                write!(
                    f,
                    "Unexpected JWS 'typ' header {found:?}; expected '{expected}'"
                )
            }
            Self::UnknownKeyId(kid) => write!(f, "Unknown JWS key ID (kid): '{kid}'"),
            Self::AlgorithmConfusion {
                header_alg,
                kid,
                key_alg,
            } => write!(
                f,
                "JWS algorithm confusion rejected: header alg '{header_alg}' does not match JWK '{kid}' alg '{key_alg}'"
            ),
            Self::NoMatchingJwk(alg) => {
                write!(f, "No matching public JWK found for alg '{alg}'")
            }
            Self::KeyTypeMismatch => {
                f.write_str("JWK key type does not match JWS header algorithm")
            }
            Self::InvalidJwk(msg) => f.write_str(msg),
            Self::InvalidSignature(alg) => {
                write!(f, "Invalid {alg} cryptographic signature")
            }
            Self::Serialization(msg) => write!(f, "Failed to serialize JWS header: {msg}"),
        }
    }
}

impl Error for KeyError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SigningAlg {
    #[serde(rename = "EdDSA")]
    EdDsa,
    #[serde(rename = "RS256")]
    Rs256,
}

impl SigningAlg {
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            SigningAlg::EdDsa => "EdDSA",
            SigningAlg::Rs256 => "RS256",
        }
    }

    /// Parses a supported asymmetric JWS signing algorithm (`EdDSA` or `RS256`),
    /// rejecting symmetric or unknown algorithms such as `HS256` and `none`.
    ///
    /// ```
    /// use enterprise_coin_flip::keys::SigningAlg;
    ///
    /// assert_eq!(SigningAlg::parse("EdDSA").unwrap(), SigningAlg::EdDsa);
    /// assert_eq!("rs256".parse::<SigningAlg>().unwrap(), SigningAlg::Rs256);
    /// assert!(SigningAlg::parse("HS256").is_err());
    /// assert!(SigningAlg::parse("none").is_err());
    /// ```
    pub fn parse(s: &str) -> Result<Self, KeyError> {
        s.parse()
    }
}

impl fmt::Display for SigningAlg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SigningAlg {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "EdDSA" | "eddsa" | "EDDSA" | "Ed25519" | "ed25519" => Ok(SigningAlg::EdDsa),
            "RS256" | "rs256" => Ok(SigningAlg::Rs256),
            other => Err(KeyError::UnsupportedAlgorithm(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwsHeader {
    pub alg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typ: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
}

/// Public-only JSON Web Key (RFC 7517 / RFC 8037). Never contains private key material.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Jwk {
    pub kty: String,
    #[serde(rename = "use")]
    pub key_use: String,
    pub alg: String,
    pub kid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crv: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwkSet {
    pub keys: Vec<Jwk>,
}

/// Pure-Rust asymmetric public key reconstructed from an RFC 7517 / RFC 8037 JWK.
pub enum PublicVerifyKey {
    Ed25519(Ed25519VerifyingKey),
    Rsa(RsaVerifyingKey<Sha256>),
}

pub struct KeyRing {
    ed25519_key: Ed25519SigningKey,
    ed25519_verifying_key: Ed25519VerifyingKey,
    ed25519_kid: String,
    ed25519_jwt_header_b64: String,
    ed25519_receipt_header_b64: String,
    rsa_signing_key: RsaSigningKey<Sha256>,
    rsa_verifying_key: RsaVerifyingKey<Sha256>,
    rsa_kid: String,
    rsa_jwt_header_b64: String,
    rsa_receipt_header_b64: String,
    jwks: JwkSet,
}

fn encode_jws_header_b64(alg: SigningAlg, typ: &str, kid: &str) -> String {
    let header = JwsHeader {
        alg: alg.as_str().to_string(),
        typ: Some(typ.to_string()),
        kid: Some(kid.to_string()),
    };
    let header_json = serde_json::to_vec(&header).expect("JwsHeader serialization failed");
    URL_SAFE_NO_PAD.encode(&header_json)
}

fn normalize_pem_env(raw: &str) -> String {
    raw.replace("\\n", "\n")
}

fn load_or_generate_ed25519() -> Ed25519SigningKey {
    if let Ok(raw_pem) = env::var("OIDC_ED25519_PRIVATE_KEY_PEM") {
        let trimmed = raw_pem.trim();
        if !trimmed.is_empty() {
            let pem = normalize_pem_env(trimmed);
            match Ed25519SigningKey::from_pkcs8_pem(&pem) {
                Ok(key) => {
                    info!(
                        "Loaded persistent Ed25519 signing key from OIDC_ED25519_PRIVATE_KEY_PEM"
                    );
                    return key;
                }
                Err(e) => {
                    warn!(
                        "Failed to parse OIDC_ED25519_PRIVATE_KEY_PEM ({}); generating ephemeral Ed25519 keypair",
                        e
                    );
                }
            }
        }
    }

    info!("Generating ephemeral Ed25519 keypair for asymmetric EdDSA signing (pure-Rust)");
    Ed25519SigningKey::generate(&mut OsRng)
}

fn load_or_generate_rsa() -> RsaPrivateKey {
    if let Ok(raw_pem) = env::var("OIDC_RSA_PRIVATE_KEY_PEM") {
        let trimmed = raw_pem.trim();
        if !trimmed.is_empty() {
            let pem = normalize_pem_env(trimmed);
            if let Ok(key) = RsaPrivateKey::from_pkcs8_pem(&pem) {
                info!("Loaded persistent PKCS#8 RSA signing key from OIDC_RSA_PRIVATE_KEY_PEM");
                return key;
            }
            match RsaPrivateKey::from_pkcs1_pem(&pem) {
                Ok(key) => {
                    info!("Loaded persistent PKCS#1 RSA signing key from OIDC_RSA_PRIVATE_KEY_PEM");
                    return key;
                }
                Err(e) => {
                    warn!(
                        "Failed to parse OIDC_RSA_PRIVATE_KEY_PEM ({}); generating ephemeral RSA-2048 keypair",
                        e
                    );
                }
            }
        }
    }

    info!("Generating ephemeral RSA-2048 keypair for asymmetric RS256 signing (pure-Rust)");
    RsaPrivateKey::new(&mut OsRng, 2048).expect("Pure-Rust RSA-2048 keygen failed")
}

impl KeyRing {
    pub fn global() -> &'static KeyRing {
        static RING: OnceLock<KeyRing> = OnceLock::new();
        RING.get_or_init(KeyRing::init)
    }

    fn init() -> Self {
        let ed25519_key = load_or_generate_ed25519();
        let ed25519_verifying_key = ed25519_key.verifying_key();
        let ed25519_kid = env::var("OIDC_ED25519_KID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ED25519_KID.to_string());

        let raw_pub = ed25519_verifying_key.to_bytes();
        let ed25519_jwk = Jwk {
            kty: "OKP".to_string(),
            key_use: "sig".to_string(),
            alg: SigningAlg::EdDsa.as_str().to_string(),
            kid: ed25519_kid.clone(),
            crv: Some("Ed25519".to_string()),
            x: Some(URL_SAFE_NO_PAD.encode(raw_pub)),
            n: None,
            e: None,
        };

        let rsa_key = load_or_generate_rsa();
        let rsa_kid = env::var("OIDC_RSA_KID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RSA_KID.to_string());

        let n_bytes = rsa_key.n().to_bytes_be();
        let e_bytes = rsa_key.e().to_bytes_be();
        let rsa_jwk = Jwk {
            kty: "RSA".to_string(),
            key_use: "sig".to_string(),
            alg: SigningAlg::Rs256.as_str().to_string(),
            kid: rsa_kid.clone(),
            crv: None,
            x: None,
            n: Some(URL_SAFE_NO_PAD.encode(&n_bytes)),
            e: Some(URL_SAFE_NO_PAD.encode(&e_bytes)),
        };

        let rsa_public_key = RsaPublicKey::from(&rsa_key);
        let rsa_signing_key = RsaSigningKey::<Sha256>::new(rsa_key);
        let rsa_verifying_key = RsaVerifyingKey::<Sha256>::new(rsa_public_key);

        let ed25519_jwt_header_b64 =
            encode_jws_header_b64(SigningAlg::EdDsa, JWT_TYP_ACCESS_TOKEN, &ed25519_kid);
        let ed25519_receipt_header_b64 =
            encode_jws_header_b64(SigningAlg::EdDsa, JWT_TYP_FLIP_RECEIPT, &ed25519_kid);
        let rsa_jwt_header_b64 =
            encode_jws_header_b64(SigningAlg::Rs256, JWT_TYP_ACCESS_TOKEN, &rsa_kid);
        let rsa_receipt_header_b64 =
            encode_jws_header_b64(SigningAlg::Rs256, JWT_TYP_FLIP_RECEIPT, &rsa_kid);
        let jwks = JwkSet {
            keys: vec![ed25519_jwk, rsa_jwk],
        };

        Self {
            ed25519_key,
            ed25519_verifying_key,
            ed25519_kid,
            ed25519_jwt_header_b64,
            ed25519_receipt_header_b64,
            rsa_signing_key,
            rsa_verifying_key,
            rsa_kid,
            rsa_jwt_header_b64,
            rsa_receipt_header_b64,
            jwks,
        }
    }

    pub fn kid_for(&self, alg: SigningAlg) -> &str {
        match alg {
            SigningAlg::EdDsa => &self.ed25519_kid,
            SigningAlg::Rs256 => &self.rsa_kid,
        }
    }

    /// Returns a reference to the RFC 7517 / RFC 8037 JWKS document containing ONLY public keys.
    pub fn jwks_ref(&self) -> &JwkSet {
        &self.jwks
    }

    /// Returns the RFC 7517 / RFC 8037 JWKS document containing ONLY public keys.
    pub fn jwks_document(&self) -> JwkSet {
        self.jwks.clone()
    }

    /// Signs a compact JWS (`header.payload.signature`) with the requested asymmetric algorithm.
    ///
    /// ```
    /// use enterprise_coin_flip::keys::{
    ///     verify_jws_with_jwks, KeyRing, SigningAlg, JWT_TYP_FLIP_RECEIPT,
    /// };
    ///
    /// let ring = KeyRing::global();
    /// let token = ring
    ///     .sign_jws(SigningAlg::EdDsa, JWT_TYP_FLIP_RECEIPT, br#"{"result":"HEADS"}"#)
    ///     .unwrap();
    /// let (header, payload) =
    ///     verify_jws_with_jwks(&token, ring.jwks_ref(), Some(JWT_TYP_FLIP_RECEIPT)).unwrap();
    /// assert_eq!(header.alg, "EdDSA");
    /// assert_eq!(payload, br#"{"result":"HEADS"}"#);
    /// ```
    pub fn sign_jws(
        &self,
        alg: SigningAlg,
        typ: &str,
        payload_bytes: &[u8],
    ) -> Result<String, KeyError> {
        let cached_header = match (alg, typ) {
            (SigningAlg::EdDsa, JWT_TYP_ACCESS_TOKEN) => Some(self.ed25519_jwt_header_b64.as_str()),
            (SigningAlg::EdDsa, JWT_TYP_FLIP_RECEIPT) => {
                Some(self.ed25519_receipt_header_b64.as_str())
            }
            (SigningAlg::Rs256, JWT_TYP_ACCESS_TOKEN) => Some(self.rsa_jwt_header_b64.as_str()),
            (SigningAlg::Rs256, JWT_TYP_FLIP_RECEIPT) => Some(self.rsa_receipt_header_b64.as_str()),
            _ => None,
        };

        let dynamic_header;
        let header_b64 = if let Some(cached) = cached_header {
            cached
        } else {
            let header = JwsHeader {
                alg: alg.as_str().to_string(),
                typ: Some(typ.to_string()),
                kid: Some(self.kid_for(alg).to_string()),
            };
            let header_json =
                serde_json::to_vec(&header).map_err(|e| KeyError::Serialization(e.to_string()))?;
            dynamic_header = URL_SAFE_NO_PAD.encode(&header_json);
            dynamic_header.as_str()
        };

        let payload_b64_len = base64::encoded_len(payload_bytes.len(), false).unwrap_or(0);
        let sig_b64_len = match alg {
            SigningAlg::EdDsa => 86,
            SigningAlg::Rs256 => 342,
        };
        let mut out =
            String::with_capacity(header_b64.len() + 1 + payload_b64_len + 1 + sig_b64_len);
        out.push_str(header_b64);
        out.push('.');
        URL_SAFE_NO_PAD.encode_string(payload_bytes, &mut out);

        match alg {
            SigningAlg::EdDsa => {
                let sig = self.ed25519_key.sign(out.as_bytes());
                out.push('.');
                URL_SAFE_NO_PAD.encode_string(sig.to_bytes(), &mut out);
            }
            SigningAlg::Rs256 => {
                let sig = self.rsa_signing_key.sign(out.as_bytes());
                out.push('.');
                URL_SAFE_NO_PAD.encode_string(sig.to_bytes(), &mut out);
            }
        }

        Ok(out)
    }

    /// Verifies a compact JWS directly against this keyring's pre-loaded asymmetric keys.
    /// Strictly rejects `alg: "none"`, symmetric `HS256`, and mismatched `kid`/`alg` pairs.
    pub fn verify_jws(
        &self,
        token: &str,
        expected_typ: Option<&str>,
    ) -> Result<(JwsHeader, Vec<u8>), KeyError> {
        let (header_b64, payload_b64, sig_b64) = split_jws_segments(token)?;

        // Zero-parse fast path when the base64url header matches one of our cached headers.
        let cached_match = if header_b64 == self.ed25519_jwt_header_b64 {
            Some((
                SigningAlg::EdDsa,
                JWT_TYP_ACCESS_TOKEN,
                self.ed25519_kid.as_str(),
            ))
        } else if header_b64 == self.ed25519_receipt_header_b64 {
            Some((
                SigningAlg::EdDsa,
                JWT_TYP_FLIP_RECEIPT,
                self.ed25519_kid.as_str(),
            ))
        } else if header_b64 == self.rsa_jwt_header_b64 {
            Some((
                SigningAlg::Rs256,
                JWT_TYP_ACCESS_TOKEN,
                self.rsa_kid.as_str(),
            ))
        } else if header_b64 == self.rsa_receipt_header_b64 {
            Some((
                SigningAlg::Rs256,
                JWT_TYP_FLIP_RECEIPT,
                self.rsa_kid.as_str(),
            ))
        } else {
            None
        };

        let (header, header_alg) = if let Some((alg, typ, kid)) = cached_match {
            if let Some(required_typ) = expected_typ
                && typ != required_typ
            {
                return Err(KeyError::UnexpectedTyp {
                    found: Some(typ.to_string()),
                    expected: required_typ.to_string(),
                });
            }
            (
                JwsHeader {
                    alg: alg.as_str().to_string(),
                    typ: Some(typ.to_string()),
                    kid: Some(kid.to_string()),
                },
                alg,
            )
        } else {
            let (header, header_alg) = parse_and_validate_header(header_b64, expected_typ)?;

            if let Some(kid) = header.kid.as_deref() {
                let expected_kid_alg = if kid == self.ed25519_kid {
                    SigningAlg::EdDsa
                } else if kid == self.rsa_kid {
                    SigningAlg::Rs256
                } else {
                    return Err(KeyError::UnknownKeyId(kid.to_string()));
                };

                if expected_kid_alg != header_alg {
                    return Err(KeyError::AlgorithmConfusion {
                        header_alg,
                        kid: kid.to_string(),
                        key_alg: expected_kid_alg.as_str().to_string(),
                    });
                }
            }
            (header, header_alg)
        };

        let signing_input = &token.as_bytes()[..header_b64.len() + 1 + payload_b64.len()];
        match header_alg {
            SigningAlg::EdDsa => {
                verify_ed25519_signature(&self.ed25519_verifying_key, signing_input, sig_b64)?
            }
            SigningAlg::Rs256 => {
                verify_rsa_signature(&self.rsa_verifying_key, signing_input, sig_b64)?
            }
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| KeyError::MalformedJws("Malformed JWS payload base64url"))?;

        Ok((header, payload_bytes))
    }
}

/// Reconstructs a pure-Rust public verifying key directly from an RFC 7517 / RFC 8037 JWK.
pub fn public_key_from_jwk(jwk: &Jwk) -> Result<(SigningAlg, PublicVerifyKey), KeyError> {
    match jwk.kty.as_str() {
        "OKP" => {
            if jwk.crv.as_deref() != Some("Ed25519") {
                return Err(KeyError::InvalidJwk(format!(
                    "Unsupported OKP curve: {:?}",
                    jwk.crv
                )));
            }
            let x_b64 = jwk.x.as_deref().ok_or_else(|| {
                KeyError::InvalidJwk("Ed25519 JWK missing 'x' public coordinate".to_string())
            })?;
            let x_bytes = URL_SAFE_NO_PAD.decode(x_b64).map_err(|_| {
                KeyError::InvalidJwk("Malformed base64url in Ed25519 JWK 'x'".to_string())
            })?;
            let key_bytes: [u8; 32] = x_bytes.try_into().map_err(|_| {
                KeyError::InvalidJwk(
                    "Invalid Ed25519 public key length; expected 32 bytes".to_string(),
                )
            })?;
            let vk = Ed25519VerifyingKey::from_bytes(&key_bytes).map_err(|e| {
                KeyError::InvalidJwk(format!("Invalid Ed25519 public key bytes: {e}"))
            })?;
            Ok((SigningAlg::EdDsa, PublicVerifyKey::Ed25519(vk)))
        }
        "RSA" => {
            let n_b64 = jwk
                .n
                .as_deref()
                .ok_or_else(|| KeyError::InvalidJwk("RSA JWK missing 'n' modulus".to_string()))?;
            let e_b64 = jwk
                .e
                .as_deref()
                .ok_or_else(|| KeyError::InvalidJwk("RSA JWK missing 'e' exponent".to_string()))?;
            let n_bytes = URL_SAFE_NO_PAD.decode(n_b64).map_err(|_| {
                KeyError::InvalidJwk("Malformed base64url in RSA JWK 'n'".to_string())
            })?;
            let e_bytes = URL_SAFE_NO_PAD.decode(e_b64).map_err(|_| {
                KeyError::InvalidJwk("Malformed base64url in RSA JWK 'e'".to_string())
            })?;
            let n = BigUint::from_bytes_be(&n_bytes);
            let e = BigUint::from_bytes_be(&e_bytes);
            let pub_key = RsaPublicKey::new(n, e)
                .map_err(|e| KeyError::InvalidJwk(format!("Invalid RSA public components: {e}")))?;
            Ok((
                SigningAlg::Rs256,
                PublicVerifyKey::Rsa(RsaVerifyingKey::<Sha256>::new(pub_key)),
            ))
        }
        other => Err(KeyError::InvalidJwk(format!(
            "Unsupported JWK key type '{other}'; only asymmetric OKP (Ed25519) and RSA are permitted"
        ))),
    }
}

#[inline]
fn split_jws_segments(token: &str) -> Result<(&str, &str, &str), KeyError> {
    let mut parts = token.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(h), Some(p), Some(s), None) if !h.is_empty() && !p.is_empty() && !s.is_empty() => {
            Ok((h, p, s))
        }
        _ => Err(KeyError::MalformedJws(
            "Malformed JWS: expected 3 non-empty dot-separated segments",
        )),
    }
}

fn parse_and_validate_header(
    header_b64: &str,
    expected_typ: Option<&str>,
) -> Result<(JwsHeader, SigningAlg), KeyError> {
    let mut stack_buf = [0u8; 256];
    let heap_buf;
    let header_bytes: &[u8] = if header_b64.len() <= 340 {
        let len = URL_SAFE_NO_PAD
            .decode_slice(header_b64, &mut stack_buf)
            .map_err(|_| KeyError::MalformedJws("Malformed JWS header base64url"))?;
        &stack_buf[..len]
    } else {
        heap_buf = URL_SAFE_NO_PAD
            .decode(header_b64)
            .map_err(|_| KeyError::MalformedJws("Malformed JWS header base64url"))?;
        &heap_buf
    };

    let header: JwsHeader = serde_json::from_slice(header_bytes)
        .map_err(|_| KeyError::MalformedJws("Malformed JWS header JSON"))?;

    // Strict asymmetric algorithm pinning: reject 'none', 'HS256', or unknown algorithms.
    let header_alg = match header.alg.as_str() {
        "EdDSA" => SigningAlg::EdDsa,
        "RS256" => SigningAlg::Rs256,
        other => return Err(KeyError::UnsupportedAlgorithm(other.to_string())),
    };

    if let Some(required_typ) = expected_typ
        && header.typ.as_deref() != Some(required_typ)
    {
        return Err(KeyError::UnexpectedTyp {
            found: header.typ,
            expected: required_typ.to_string(),
        });
    }

    Ok((header, header_alg))
}

fn parse_and_validate_jws<'a>(
    token: &'a str,
    expected_typ: Option<&str>,
) -> Result<(&'a str, &'a str, &'a str, JwsHeader, SigningAlg), KeyError> {
    let (header_b64, payload_b64, sig_b64) = split_jws_segments(token)?;
    let (header, header_alg) = parse_and_validate_header(header_b64, expected_typ)?;
    Ok((header_b64, payload_b64, sig_b64, header, header_alg))
}

fn verify_ed25519_signature(
    verifying_key: &Ed25519VerifyingKey,
    signing_input: &[u8],
    sig_b64: &str,
) -> Result<(), KeyError> {
    if sig_b64.len() > 88 {
        return Err(KeyError::InvalidSignature(SigningAlg::EdDsa));
    }
    let mut sig_buf = [0u8; 72];
    let len = URL_SAFE_NO_PAD
        .decode_slice(sig_b64, &mut sig_buf)
        .map_err(|_| KeyError::MalformedJws("Malformed JWS signature base64url"))?;
    let sig_arr: [u8; 64] = sig_buf[..len]
        .try_into()
        .map_err(|_| KeyError::InvalidSignature(SigningAlg::EdDsa))?;
    let sig = Ed25519Signature::from_bytes(&sig_arr);
    verifying_key
        .verify_strict(signing_input, &sig)
        .map_err(|_| KeyError::InvalidSignature(SigningAlg::EdDsa))
}

fn verify_rsa_signature(
    verifying_key: &RsaVerifyingKey<Sha256>,
    signing_input: &[u8],
    sig_b64: &str,
) -> Result<(), KeyError> {
    let mut stack_buf = [0u8; 264];
    let heap_buf;
    let sig_bytes: &[u8] = if sig_b64.len() <= 344 {
        let len = URL_SAFE_NO_PAD
            .decode_slice(sig_b64, &mut stack_buf)
            .map_err(|_| KeyError::MalformedJws("Malformed JWS signature base64url"))?;
        &stack_buf[..len]
    } else {
        heap_buf = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| KeyError::MalformedJws("Malformed JWS signature base64url"))?;
        &heap_buf
    };
    let sig = RsaSignature::try_from(sig_bytes)
        .map_err(|_| KeyError::InvalidSignature(SigningAlg::Rs256))?;
    verifying_key
        .verify(signing_input, &sig)
        .map_err(|_| KeyError::InvalidSignature(SigningAlg::Rs256))
}

/// Verifies a compact JWS strictly against a public `JwkSet` (used both locally and for offline/external JWKS).
pub fn verify_jws_with_jwks(
    token: &str,
    jwks: &JwkSet,
    expected_typ: Option<&str>,
) -> Result<(JwsHeader, Vec<u8>), KeyError> {
    let (header_b64, payload_b64, sig_b64, header, header_alg) =
        parse_and_validate_jws(token, expected_typ)?;

    let jwk = if let Some(kid) = header.kid.as_deref() {
        jwks.keys
            .iter()
            .find(|k| k.kid == kid)
            .ok_or_else(|| KeyError::UnknownKeyId(kid.to_string()))?
    } else {
        jwks.keys
            .iter()
            .find(|k| k.alg == header_alg.as_str())
            .ok_or(KeyError::NoMatchingJwk(header_alg))?
    };

    if jwk.alg != header_alg.as_str() {
        return Err(KeyError::AlgorithmConfusion {
            header_alg,
            kid: jwk.kid.clone(),
            key_alg: jwk.alg.clone(),
        });
    }

    let (key_alg, pub_key) = public_key_from_jwk(jwk)?;
    if key_alg != header_alg {
        return Err(KeyError::KeyTypeMismatch);
    }

    let signing_input = &token.as_bytes()[..header_b64.len() + 1 + payload_b64.len()];
    match pub_key {
        PublicVerifyKey::Ed25519(vk) => verify_ed25519_signature(&vk, signing_input, sig_b64)?,
        PublicVerifyKey::Rsa(vk) => verify_rsa_signature(&vk, signing_input, sig_b64)?,
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| KeyError::MalformedJws("Malformed JWS payload base64url"))?;

    Ok((header, payload_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keyring_sign_verify_and_security_guards() {
        let ring = KeyRing::global();
        let payload = br#"{"hello":"quantum"}"#;

        for alg in [SigningAlg::EdDsa, SigningAlg::Rs256] {
            for typ in [JWT_TYP_ACCESS_TOKEN, JWT_TYP_FLIP_RECEIPT, "custom+jwt"] {
                let token = ring.sign_jws(alg, typ, payload).unwrap();
                let (header, decoded) = ring.verify_jws(&token, Some(typ)).unwrap();
                assert_eq!(header.alg, alg.as_str());
                assert_eq!(header.typ.as_deref(), Some(typ));
                assert_eq!(decoded, payload);

                // Also verify offline via JWKS reconstruction
                let (jwks_header, jwks_decoded) =
                    verify_jws_with_jwks(&token, ring.jwks_ref(), Some(typ)).unwrap();
                assert_eq!(jwks_header.alg, alg.as_str());
                assert_eq!(jwks_decoded, payload);

                // Wrong expected typ must fail
                assert!(ring.verify_jws(&token, Some("wrong+typ")).is_err());

                // Tampered payload must fail
                let parts: Vec<&str> = token.split('.').collect();
                let tampered = format!("{}.e30.{}", parts[0], parts[2]);
                assert!(ring.verify_jws(&tampered, Some(typ)).is_err());
            }
        }

        // Cross-algorithm kid confusion must be rejected
        let mismatched_header = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&JwsHeader {
                alg: "EdDSA".to_string(),
                typ: Some(JWT_TYP_ACCESS_TOKEN.to_string()),
                kid: Some(ring.kid_for(SigningAlg::Rs256).to_string()),
            })
            .unwrap(),
        );
        let confused_token = format!("{}.e30.AAAA", mismatched_header);
        assert!(ring.verify_jws(&confused_token, None).is_err());

        assert_eq!(ring.jwks_ref().keys.len(), 2);
    }

    #[test]
    fn test_key_error_display_and_signing_alg_parsing() {
        assert_eq!(SigningAlg::parse("EdDSA").unwrap(), SigningAlg::EdDsa);
        assert_eq!(SigningAlg::parse("ed25519").unwrap(), SigningAlg::EdDsa);
        assert_eq!(SigningAlg::parse("RS256").unwrap(), SigningAlg::Rs256);
        assert_eq!(SigningAlg::parse("rs256").unwrap(), SigningAlg::Rs256);
        assert_eq!(SigningAlg::EdDsa.to_string(), "EdDSA");
        assert_eq!(SigningAlg::Rs256.to_string(), "RS256");
        assert!(SigningAlg::parse("HS256").is_err());
        assert!(SigningAlg::parse("none").is_err());
        assert_eq!(normalize_pem_env("a\\nb\\nc"), "a\nb\nc");

        let errors = [
            KeyError::UnsupportedAlgorithm("HS256".to_string()),
            KeyError::MalformedJws("bad"),
            KeyError::UnexpectedTyp {
                found: Some("foo".to_string()),
                expected: "JWT".to_string(),
            },
            KeyError::UnknownKeyId("kid-1".to_string()),
            KeyError::AlgorithmConfusion {
                header_alg: SigningAlg::EdDsa,
                kid: "kid-rsa".to_string(),
                key_alg: "RS256".to_string(),
            },
            KeyError::NoMatchingJwk(SigningAlg::EdDsa),
            KeyError::KeyTypeMismatch,
            KeyError::InvalidJwk("bad jwk".to_string()),
            KeyError::InvalidSignature(SigningAlg::Rs256),
            KeyError::Serialization("ser".to_string()),
        ];
        for err in errors {
            assert!(!err.to_string().is_empty());
        }
    }

    #[test]
    fn test_public_key_from_jwk_and_jws_edge_cases() {
        let ring = KeyRing::global();

        // Invalid JWK variants
        let bad_jwks = [
            Jwk {
                kty: "oct".to_string(),
                key_use: "sig".to_string(),
                alg: "HS256".to_string(),
                kid: "k1".to_string(),
                crv: None,
                x: None,
                n: None,
                e: None,
            },
            Jwk {
                kty: "OKP".to_string(),
                key_use: "sig".to_string(),
                alg: "EdDSA".to_string(),
                kid: "k2".to_string(),
                crv: Some("Ed448".to_string()),
                x: None,
                n: None,
                e: None,
            },
            Jwk {
                kty: "OKP".to_string(),
                key_use: "sig".to_string(),
                alg: "EdDSA".to_string(),
                kid: "k3".to_string(),
                crv: Some("Ed25519".to_string()),
                x: None,
                n: None,
                e: None,
            },
            Jwk {
                kty: "OKP".to_string(),
                key_use: "sig".to_string(),
                alg: "EdDSA".to_string(),
                kid: "k4".to_string(),
                crv: Some("Ed25519".to_string()),
                x: Some("!!!not-base64!!!".to_string()),
                n: None,
                e: None,
            },
            Jwk {
                kty: "OKP".to_string(),
                key_use: "sig".to_string(),
                alg: "EdDSA".to_string(),
                kid: "k5".to_string(),
                crv: Some("Ed25519".to_string()),
                x: Some(URL_SAFE_NO_PAD.encode([1u8; 16])),
                n: None,
                e: None,
            },
            Jwk {
                kty: "RSA".to_string(),
                key_use: "sig".to_string(),
                alg: "RS256".to_string(),
                kid: "k6".to_string(),
                crv: None,
                x: None,
                n: None,
                e: None,
            },
            Jwk {
                kty: "RSA".to_string(),
                key_use: "sig".to_string(),
                alg: "RS256".to_string(),
                kid: "k7".to_string(),
                crv: None,
                x: None,
                n: Some("AQAB".to_string()),
                e: None,
            },
            Jwk {
                kty: "RSA".to_string(),
                key_use: "sig".to_string(),
                alg: "RS256".to_string(),
                kid: "k8".to_string(),
                crv: None,
                x: None,
                n: Some("!!!".to_string()),
                e: Some("AQAB".to_string()),
            },
            Jwk {
                kty: "RSA".to_string(),
                key_use: "sig".to_string(),
                alg: "RS256".to_string(),
                kid: "k9".to_string(),
                crv: None,
                x: None,
                n: Some("AQAB".to_string()),
                e: Some("!!!".to_string()),
            },
        ];
        for jwk in &bad_jwks {
            assert!(matches!(
                public_key_from_jwk(jwk),
                Err(KeyError::InvalidJwk(_))
            ));
        }

        // Malformed segments & headers
        assert!(matches!(
            split_jws_segments("only-one"),
            Err(KeyError::MalformedJws(_))
        ));
        assert!(matches!(
            split_jws_segments("a..c"),
            Err(KeyError::MalformedJws(_))
        ));
        assert!(matches!(
            split_jws_segments("a.b.c.d"),
            Err(KeyError::MalformedJws(_))
        ));

        // Heap header path (> 340 chars) with invalid JSON
        let long_b64 = URL_SAFE_NO_PAD.encode(vec![b'a'; 300]);
        assert!(long_b64.len() > 340);
        assert!(matches!(
            parse_and_validate_header(&long_b64, None),
            Err(KeyError::MalformedJws(_))
        ));

        // Unsupported alg in header
        let hs256_hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        assert!(matches!(
            parse_and_validate_header(&hs256_hdr, None),
            Err(KeyError::UnsupportedAlgorithm(_))
        ));

        // Unknown kid & empty JWKS no-matching-JWK
        let valid_ed = ring
            .sign_jws(SigningAlg::EdDsa, JWT_TYP_ACCESS_TOKEN, b"{}")
            .unwrap();
        let empty_jwks = JwkSet { keys: vec![] };
        assert!(matches!(
            verify_jws_with_jwks(&valid_ed, &empty_jwks, None),
            Err(KeyError::UnknownKeyId(_))
        ));

        let no_kid_hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","typ":"JWT"}"#);
        let no_kid_tok = format!("{no_kid_hdr}.e30.AAAA");
        assert!(matches!(
            verify_jws_with_jwks(&no_kid_tok, &empty_jwks, None),
            Err(KeyError::NoMatchingJwk(SigningAlg::EdDsa))
        ));

        // Oversized Ed25519 signature (>88 chars) & oversized RSA signature (>344 chars)
        let oversized_sig = "A".repeat(400);
        let parts: Vec<&str> = valid_ed.split('.').collect();
        let bad_ed = format!("{}.{}.{}", parts[0], parts[1], oversized_sig);
        assert!(matches!(
            ring.verify_jws(&bad_ed, None),
            Err(KeyError::InvalidSignature(SigningAlg::EdDsa))
        ));

        let valid_rsa = ring
            .sign_jws(SigningAlg::Rs256, JWT_TYP_ACCESS_TOKEN, b"{}")
            .unwrap();
        let rparts: Vec<&str> = valid_rsa.split('.').collect();
        let bad_rsa = format!("{}.{}.{}", rparts[0], rparts[1], oversized_sig);
        assert!(matches!(
            ring.verify_jws(&bad_rsa, None),
            Err(KeyError::InvalidSignature(SigningAlg::Rs256))
        ));
    }

    proptest::proptest! {
        #[test]
        fn prop_jws_verification_never_panics_on_arbitrary_input(token in ".*") {
            let ring = KeyRing::global();
            let _ = ring.verify_jws(&token, None);
            let _ = verify_jws_with_jwks(&token, ring.jwks_ref(), Some(JWT_TYP_ACCESS_TOKEN));
        }
    }
}
