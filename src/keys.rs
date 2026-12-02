use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use openssl::bn::BigNum;
use openssl::hash::MessageDigest;
use openssl::pkey::{HasPublic, Id, PKey, Private, Public};
use openssl::rsa::Rsa;
use openssl::sign::{Signer, Verifier};
use serde::{Deserialize, Serialize};
use std::env;
use std::sync::OnceLock;
use tracing::{info, warn};

pub const DEFAULT_ED25519_KID: &str = "jordanlenchitz-ed25519-2026-01";
pub const DEFAULT_RSA_KID: &str = "jordanlenchitz-rsa-2026-01";

pub const JWT_TYP_ACCESS_TOKEN: &str = "JWT";
pub const JWT_TYP_FLIP_RECEIPT: &str = "quantum-flip-receipt+jwt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SigningAlg {
    #[serde(rename = "EdDSA")]
    EdDsa,
    #[serde(rename = "RS256")]
    Rs256,
}

impl SigningAlg {
    pub fn as_str(self) -> &'static str {
        match self {
            SigningAlg::EdDsa => "EdDSA",
            SigningAlg::Rs256 => "RS256",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "EdDSA" | "eddsa" | "EDDSA" | "Ed25519" | "ed25519" => Ok(SigningAlg::EdDsa),
            "RS256" | "rs256" => Ok(SigningAlg::Rs256),
            other => Err(format!(
                "Unsupported signing algorithm '{}'; expected 'EdDSA' or 'RS256'",
                other
            )),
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

pub struct KeyRing {
    ed25519_key: PKey<Private>,
    ed25519_kid: String,
    ed25519_jwt_header_b64: String,
    ed25519_receipt_header_b64: String,
    rsa_key: PKey<Private>,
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

fn load_or_generate_ed25519() -> PKey<Private> {
    if let Ok(raw_pem) = env::var("OIDC_ED25519_PRIVATE_KEY_PEM") {
        let trimmed = raw_pem.trim();
        if !trimmed.is_empty() {
            let pem = normalize_pem_env(trimmed);
            match PKey::private_key_from_pem(pem.as_bytes()) {
                Ok(pkey) if pkey.id() == Id::ED25519 => {
                    info!("Loaded persistent Ed25519 signing key from OIDC_ED25519_PRIVATE_KEY_PEM");
                    return pkey;
                }
                Ok(_) => {
                    warn!("OIDC_ED25519_PRIVATE_KEY_PEM is not an Ed25519 key; generating ephemeral Ed25519 keypair");
                }
                Err(e) => {
                    warn!("Failed to parse OIDC_ED25519_PRIVATE_KEY_PEM ({}); generating ephemeral Ed25519 keypair", e);
                }
            }
        }
    }

    info!("Generating ephemeral Ed25519 keypair for asymmetric EdDSA signing");
    PKey::generate_ed25519().expect("OpenSSL Ed25519 keygen failed")
}

fn load_or_generate_rsa() -> PKey<Private> {
    if let Ok(raw_pem) = env::var("OIDC_RSA_PRIVATE_KEY_PEM") {
        let trimmed = raw_pem.trim();
        if !trimmed.is_empty() {
            let pem = normalize_pem_env(trimmed);
            match PKey::private_key_from_pem(pem.as_bytes()) {
                Ok(pkey) if pkey.id() == Id::RSA => {
                    info!("Loaded persistent RSA signing key from OIDC_RSA_PRIVATE_KEY_PEM");
                    return pkey;
                }
                Ok(_) => {
                    warn!("OIDC_RSA_PRIVATE_KEY_PEM is not an RSA key; generating ephemeral RSA-2048 keypair");
                }
                Err(e) => {
                    warn!("Failed to parse OIDC_RSA_PRIVATE_KEY_PEM ({}); generating ephemeral RSA-2048 keypair", e);
                }
            }
        }
    }

    info!("Generating ephemeral RSA-2048 keypair for asymmetric RS256 signing");
    let rsa = Rsa::generate(2048).expect("OpenSSL RSA-2048 keygen failed");
    PKey::from_rsa(rsa).expect("OpenSSL PKey::from_rsa failed")
}

impl KeyRing {
    pub fn global() -> &'static KeyRing {
        static RING: OnceLock<KeyRing> = OnceLock::new();
        RING.get_or_init(KeyRing::init)
    }

    fn init() -> Self {
        let ed25519_key = load_or_generate_ed25519();
        let ed25519_kid = env::var("OIDC_ED25519_KID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ED25519_KID.to_string());

        let raw_pub = ed25519_key
            .raw_public_key()
            .expect("Ed25519 raw public key extraction failed");
        let ed25519_jwk = Jwk {
            kty: "OKP".to_string(),
            key_use: "sig".to_string(),
            alg: SigningAlg::EdDsa.as_str().to_string(),
            kid: ed25519_kid.clone(),
            crv: Some("Ed25519".to_string()),
            x: Some(URL_SAFE_NO_PAD.encode(&raw_pub)),
            n: None,
            e: None,
        };

        let rsa_key = load_or_generate_rsa();
        let rsa_kid = env::var("OIDC_RSA_KID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RSA_KID.to_string());

        let rsa_ref = rsa_key.rsa().expect("RSA key extraction failed");
        let n_bytes = rsa_ref.n().to_vec();
        let e_bytes = rsa_ref.e().to_vec();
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
            ed25519_kid,
            ed25519_jwt_header_b64,
            ed25519_receipt_header_b64,
            rsa_key,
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
    pub fn sign_jws(
        &self,
        alg: SigningAlg,
        typ: &str,
        payload_bytes: &[u8],
    ) -> Result<String, String> {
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
            let header_json = serde_json::to_vec(&header)
                .map_err(|e| format!("Failed to serialize JWS header: {}", e))?;
            dynamic_header = URL_SAFE_NO_PAD.encode(&header_json);
            dynamic_header.as_str()
        };

        let payload_b64_len = base64::encoded_len(payload_bytes.len(), false).unwrap_or(0);
        let sig_b64_len = match alg {
            SigningAlg::EdDsa => 86,
            SigningAlg::Rs256 => 342,
        };
        let mut out = String::with_capacity(header_b64.len() + 1 + payload_b64_len + 1 + sig_b64_len);
        out.push_str(header_b64);
        out.push('.');
        URL_SAFE_NO_PAD.encode_string(payload_bytes, &mut out);

        match alg {
            SigningAlg::EdDsa => {
                let mut signer = Signer::new_without_digest(&self.ed25519_key)
                    .map_err(|e| format!("Failed to initialize Ed25519 signer: {}", e))?;
                let mut sig_buf = [0u8; 64];
                let sig_len = signer
                    .sign_oneshot(&mut sig_buf, out.as_bytes())
                    .map_err(|e| format!("Ed25519 signing failed: {}", e))?;
                out.push('.');
                URL_SAFE_NO_PAD.encode_string(&sig_buf[..sig_len], &mut out);
            }
            SigningAlg::Rs256 => {
                let mut signer = Signer::new(MessageDigest::sha256(), &self.rsa_key)
                    .map_err(|e| format!("Failed to initialize RS256 signer: {}", e))?;
                signer
                    .update(out.as_bytes())
                    .map_err(|e| format!("RS256 signer update failed: {}", e))?;
                let key_size = self.rsa_key.size();
                if key_size <= 256 {
                    let mut sig_buf = [0u8; 256];
                    let sig_len = signer
                        .sign(&mut sig_buf)
                        .map_err(|e| format!("RS256 signing failed: {}", e))?;
                    out.push('.');
                    URL_SAFE_NO_PAD.encode_string(&sig_buf[..sig_len], &mut out);
                } else {
                    let signature = signer
                        .sign_to_vec()
                        .map_err(|e| format!("RS256 signing failed: {}", e))?;
                    out.push('.');
                    URL_SAFE_NO_PAD.encode_string(&signature, &mut out);
                }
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
    ) -> Result<(JwsHeader, Vec<u8>), String> {
        let (header_b64, payload_b64, sig_b64, header, header_alg) =
            parse_and_validate_jws(token, expected_typ)?;

        if let Some(kid) = header.kid.as_deref() {
            let expected_kid_alg = if kid == self.ed25519_kid {
                SigningAlg::EdDsa
            } else if kid == self.rsa_kid {
                SigningAlg::Rs256
            } else {
                return Err(format!("Unknown JWS key ID (kid): '{}'", kid));
            };

            if expected_kid_alg != header_alg {
                return Err(format!(
                    "JWS algorithm confusion rejected: header alg '{}' does not match JWK '{}' alg '{}'",
                    header_alg.as_str(),
                    kid,
                    expected_kid_alg.as_str()
                ));
            }
        }

        let signing_input = &token.as_bytes()[..header_b64.len() + 1 + payload_b64.len()];
        match header_alg {
            SigningAlg::EdDsa => {
                verify_jws_signature(&self.ed25519_key, header_alg, signing_input, sig_b64)?
            }
            SigningAlg::Rs256 => {
                verify_jws_signature(&self.rsa_key, header_alg, signing_input, sig_b64)?
            }
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| "Malformed JWS payload base64url".to_string())?;

        Ok((header, payload_bytes))
    }
}

/// Reconstructs an OpenSSL public key directly from an RFC 7517 / RFC 8037 JWK.
pub fn public_key_from_jwk(jwk: &Jwk) -> Result<(SigningAlg, PKey<Public>), String> {
    match jwk.kty.as_str() {
        "OKP" => {
            if jwk.crv.as_deref() != Some("Ed25519") {
                return Err(format!("Unsupported OKP curve: {:?}", jwk.crv));
            }
            let x_b64 = jwk
                .x
                .as_deref()
                .ok_or_else(|| "Ed25519 JWK missing 'x' public coordinate".to_string())?;
            let x_bytes = URL_SAFE_NO_PAD
                .decode(x_b64)
                .map_err(|_| "Malformed base64url in Ed25519 JWK 'x'".to_string())?;
            let pkey = PKey::public_key_from_raw_bytes(&x_bytes, Id::ED25519)
                .map_err(|e| format!("Invalid Ed25519 public key bytes: {}", e))?;
            Ok((SigningAlg::EdDsa, pkey))
        }
        "RSA" => {
            let n_b64 = jwk
                .n
                .as_deref()
                .ok_or_else(|| "RSA JWK missing 'n' modulus".to_string())?;
            let e_b64 = jwk
                .e
                .as_deref()
                .ok_or_else(|| "RSA JWK missing 'e' exponent".to_string())?;
            let n_bytes = URL_SAFE_NO_PAD
                .decode(n_b64)
                .map_err(|_| "Malformed base64url in RSA JWK 'n'".to_string())?;
            let e_bytes = URL_SAFE_NO_PAD
                .decode(e_b64)
                .map_err(|_| "Malformed base64url in RSA JWK 'e'".to_string())?;
            let n = BigNum::from_slice(&n_bytes)
                .map_err(|e| format!("Invalid RSA modulus BigNum: {}", e))?;
            let e = BigNum::from_slice(&e_bytes)
                .map_err(|e| format!("Invalid RSA exponent BigNum: {}", e))?;
            let rsa = Rsa::from_public_components(n, e)
                .map_err(|e| format!("Invalid RSA public components: {}", e))?;
            let pkey = PKey::from_rsa(rsa)
                .map_err(|e| format!("Failed to wrap RSA public key: {}", e))?;
            Ok((SigningAlg::Rs256, pkey))
        }
        other => Err(format!(
            "Unsupported JWK key type '{}'; only asymmetric OKP (Ed25519) and RSA are permitted",
            other
        )),
    }
}

fn parse_and_validate_jws<'a>(
    token: &'a str,
    expected_typ: Option<&str>,
) -> Result<(&'a str, &'a str, &'a str, JwsHeader, SigningAlg), String> {
    let (header_b64, payload_b64, sig_b64) = {
        let mut parts = token.split('.');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(h), Some(p), Some(s), None) if !h.is_empty() && !p.is_empty() && !s.is_empty() => {
                (h, p, s)
            }
            _ => return Err("Malformed JWS: expected 3 non-empty dot-separated segments".to_string()),
        }
    };

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| "Malformed JWS header base64url".to_string())?;
    let header: JwsHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| "Malformed JWS header JSON".to_string())?;

    // Strict asymmetric algorithm pinning: reject 'none', 'HS256', or unknown algorithms.
    let header_alg = match header.alg.as_str() {
        "EdDSA" => SigningAlg::EdDsa,
        "RS256" => SigningAlg::Rs256,
        other => {
            return Err(format!(
                "Unsupported JWT/JWS signing algorithm '{}'; only asymmetric EdDSA and RS256 are accepted",
                other
            ));
        }
    };

    if let Some(required_typ) = expected_typ
        && header.typ.as_deref() != Some(required_typ)
    {
        return Err(format!(
            "Unexpected JWS 'typ' header {:?}; expected '{}'",
            header.typ, required_typ
        ));
    }

    Ok((header_b64, payload_b64, sig_b64, header, header_alg))
}

fn verify_jws_signature<T: HasPublic>(
    pub_key: &PKey<T>,
    header_alg: SigningAlg,
    signing_input: &[u8],
    sig_b64: &str,
) -> Result<(), String> {
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "Malformed JWS signature base64url".to_string())?;

    let valid = match header_alg {
        SigningAlg::EdDsa => {
            let mut verifier = Verifier::new_without_digest(pub_key)
                .map_err(|e| format!("Failed to initialize Ed25519 verifier: {}", e))?;
            verifier
                .verify_oneshot(&sig_bytes, signing_input)
                .map_err(|e| format!("Ed25519 verification error: {}", e))?
        }
        SigningAlg::Rs256 => {
            let mut verifier = Verifier::new(MessageDigest::sha256(), pub_key)
                .map_err(|e| format!("Failed to initialize RS256 verifier: {}", e))?;
            verifier
                .update(signing_input)
                .map_err(|e| format!("RS256 verifier update error: {}", e))?;
            verifier
                .verify(&sig_bytes)
                .map_err(|e| format!("RS256 verification error: {}", e))?
        }
    };

    if !valid {
        return Err(format!(
            "Invalid {} cryptographic signature",
            header_alg.as_str()
        ));
    }

    Ok(())
}

/// Verifies a compact JWS strictly against a public `JwkSet` (used both locally and for offline/external JWKS).
pub fn verify_jws_with_jwks(
    token: &str,
    jwks: &JwkSet,
    expected_typ: Option<&str>,
) -> Result<(JwsHeader, Vec<u8>), String> {
    let (header_b64, payload_b64, sig_b64, header, header_alg) =
        parse_and_validate_jws(token, expected_typ)?;

    let jwk = if let Some(kid) = header.kid.as_deref() {
        jwks.keys
            .iter()
            .find(|k| k.kid == kid)
            .ok_or_else(|| format!("Unknown JWS key ID (kid): '{}'", kid))?
    } else {
        jwks.keys
            .iter()
            .find(|k| k.alg == header_alg.as_str())
            .ok_or_else(|| format!("No matching public JWK found for alg '{}'", header_alg.as_str()))?
    };

    if jwk.alg != header_alg.as_str() {
        return Err(format!(
            "JWS algorithm confusion rejected: header alg '{}' does not match JWK '{}' alg '{}'",
            header_alg.as_str(),
            jwk.kid,
            jwk.alg
        ));
    }

    let (key_alg, pub_key) = public_key_from_jwk(jwk)?;
    if key_alg != header_alg {
        return Err("JWK key type does not match JWS header algorithm".to_string());
    }

    let signing_input = &token.as_bytes()[..header_b64.len() + 1 + payload_b64.len()];
    verify_jws_signature(&pub_key, header_alg, signing_input, sig_b64)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "Malformed JWS payload base64url".to_string())?;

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
}
