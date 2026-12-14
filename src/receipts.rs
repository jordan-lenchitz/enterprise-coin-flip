use actix_web::{HttpResponse, Responder, post, web};
use prometheus::{IntCounterVec, register_int_counter_vec};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::error::Error;
use std::fmt;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, instrument, warn};

use crate::iam::DEFAULT_LOCAL_ISSUER;
use crate::keys::{JWT_TYP_FLIP_RECEIPT, JwsHeader, KeyError, KeyRing, SigningAlg};
use crate::ledger::{compute_commitment_hash, compute_ledger_entry_hash};

/// Structured errors for signed flip receipt issuance and offline verification.
#[derive(Debug)]
pub enum ReceiptError {
    Key(KeyError),
    Serialization(String),
    MalformedPayload(String),
    CommitmentMismatch,
}

impl fmt::Display for ReceiptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(e) => write!(f, "{e}"),
            Self::Serialization(e) => write!(f, "Failed to serialize flip receipt claims: {e}"),
            Self::MalformedPayload(e) => write!(f, "Malformed flip receipt payload: {e}"),
            Self::CommitmentMismatch => {
                f.write_str("Commit-reveal commitment_hash mismatch inside receipt")
            }
        }
    }
}

impl Error for ReceiptError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Key(e) => Some(e),
            _ => None,
        }
    }
}

impl From<KeyError> for ReceiptError {
    fn from(err: KeyError) -> Self {
        Self::Key(err)
    }
}

pub static RECEIPTS_ISSUED_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "quantum_receipts_issued_total",
        "Total cryptographically signed quantum flip receipts issued by signing algorithm",
        &["alg"]
    )
    .unwrap()
});
pub static RECEIPT_VERIFICATIONS_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "quantum_receipt_verifications_total",
        "Total flip receipt verification attempts by outcome",
        &["outcome"]
    )
    .unwrap()
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlipReceiptClaims {
    pub iss: String,
    pub iat: u64,
    pub ledger_id: i32,
    pub principal: String,
    pub result: String,
    pub quantum_bit: u8,
    pub environment: String,
    pub cost_usd: String,
    pub policy_tier: String,
    pub prev_hash: String,
    pub entry_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlipReceipt {
    pub token: String,
    pub alg: String,
    pub kid: String,
    pub ledger_id: i32,
    pub prev_hash: String,
    pub entry_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commitment_hash: Option<String>,
}

#[derive(Serialize)]
struct FlipReceiptClaimsRef<'a> {
    iss: &'a str,
    iat: u64,
    ledger_id: i32,
    principal: &'a str,
    result: &'a str,
    quantum_bit: u8,
    environment: &'a str,
    cost_usd: &'a str,
    policy_tier: &'a str,
    prev_hash: &'a str,
    entry_hash: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_nonce: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commitment_hash: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
pub fn issue_flip_receipt(
    alg: SigningAlg,
    ledger_id: i32,
    principal: &str,
    result: &str,
    quantum_bit: u8,
    environment: &str,
    cost_usd: &str,
    policy_tier: &str,
    prev_hash: &str,
    entry_hash: &str,
    client_nonce: Option<&str>,
) -> Result<FlipReceipt, ReceiptError> {
    let iat = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let commitment_hash =
        client_nonce.map(|nonce| compute_commitment_hash(entry_hash, nonce, result));

    let claims = FlipReceiptClaimsRef {
        iss: DEFAULT_LOCAL_ISSUER,
        iat,
        ledger_id,
        principal,
        result,
        quantum_bit,
        environment,
        cost_usd,
        policy_tier,
        prev_hash,
        entry_hash,
        client_nonce,
        commitment_hash: commitment_hash.as_deref(),
    };

    let mut payload_bytes = Vec::with_capacity(512);
    serde_json::to_writer(&mut payload_bytes, &claims)
        .map_err(|e| ReceiptError::Serialization(e.to_string()))?;
    let ring = KeyRing::global();
    let token = ring.sign_jws(alg, JWT_TYP_FLIP_RECEIPT, &payload_bytes)?;
    let kid = ring.kid_for(alg).to_string();

    RECEIPTS_ISSUED_TOTAL
        .with_label_values(&[alg.as_str()])
        .inc();

    Ok(FlipReceipt {
        token,
        alg: alg.as_str().to_string(),
        kid,
        ledger_id,
        prev_hash: prev_hash.to_string(),
        entry_hash: entry_hash.to_string(),
        client_nonce: client_nonce.map(str::to_string),
        commitment_hash,
    })
}

/// Verifies a signed flip receipt JWS offline against the service's public JWKS.
pub fn verify_flip_receipt_signature(
    token: &str,
) -> Result<(JwsHeader, FlipReceiptClaims), ReceiptError> {
    let (header, payload_bytes) =
        KeyRing::global().verify_jws(token, Some(JWT_TYP_FLIP_RECEIPT))?;
    let claims: FlipReceiptClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|e| ReceiptError::MalformedPayload(e.to_string()))?;

    if let Some(nonce) = claims.client_nonce.as_deref() {
        let expected_commitment =
            compute_commitment_hash(&claims.entry_hash, nonce, &claims.result);
        if claims.commitment_hash.as_deref() != Some(expected_commitment.as_str()) {
            return Err(ReceiptError::CommitmentMismatch);
        }
    }

    Ok((header, claims))
}

#[derive(Debug, Deserialize)]
pub struct VerifyReceiptRequest {
    pub receipt: String,
    #[serde(default = "default_true")]
    pub check_ledger: bool,
}

fn default_true() -> bool {
    true
}

/// Public verification endpoint for cryptographically signed quantum flip receipts.
#[enterprise_macros::enterprise_audited(
    soc2 = "CC7.2",
    tier = "public-verify",
    description = "Offline & ledger-backed JWS flip receipt verification"
)]
#[post("/verify-receipt")]
#[instrument(skip(req, pool))]
pub async fn verify_receipt_endpoint(
    req: web::Json<VerifyReceiptRequest>,
    pool: web::Data<sqlx::PgPool>,
) -> impl Responder {
    let (header, claims) = match verify_flip_receipt_signature(req.receipt.trim()) {
        Ok(res) => res,
        Err(reason) => {
            RECEIPT_VERIFICATIONS_TOTAL
                .with_label_values(&["invalid_signature"])
                .inc();
            warn!("Flip receipt signature verification failed: {}", reason);
            return HttpResponse::BadRequest().json(serde_json::json!({
                "valid": false,
                "signature_verified": false,
                "ledger_anchored": false,
                "detail": reason.to_string()
            }));
        }
    };

    if !req.check_ledger {
        RECEIPT_VERIFICATIONS_TOTAL
            .with_label_values(&["verified_offline"])
            .inc();
        return HttpResponse::Ok().json(serde_json::json!({
            "valid": true,
            "signature_verified": true,
            "ledger_anchored": serde_json::Value::Null,
            "alg": header.alg,
            "kid": header.kid,
            "claims": claims
        }));
    }

    let row = sqlx::query(
        "SELECT id, account_id, environment, TO_CHAR(cost, 'FM999999990.0000') AS cost_canonical, \
                result, prev_hash, entry_hash, client_nonce \
         FROM ledger WHERE id = $1",
    )
    .bind(claims.ledger_id)
    .fetch_optional(pool.get_ref())
    .await;

    let row = match row {
        Ok(Some(r)) => r,
        Ok(None) => {
            RECEIPT_VERIFICATIONS_TOTAL
                .with_label_values(&["ledger_row_missing"])
                .inc();
            warn!(
                "Signed receipt references missing ledger_id={}",
                claims.ledger_id
            );
            return HttpResponse::Conflict().json(serde_json::json!({
                "valid": false,
                "signature_verified": true,
                "ledger_anchored": false,
                "alg": header.alg,
                "kid": header.kid,
                "detail": format!("Ledger entry {} no longer exists in PostgreSQL (possible deletion)", claims.ledger_id),
                "claims": claims
            }));
        }
        Err(e) => {
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "detail": format!("Database error verifying ledger anchor: {}", e)
            }));
        }
    };

    let account_id: Option<i32> = row.try_get("account_id").ok().flatten();
    let db_env: String = row.try_get("environment").unwrap_or_default();
    let db_cost: String = row.try_get("cost_canonical").unwrap_or_default();
    let db_result: String = row.try_get("result").unwrap_or_default();
    let db_prev_hash: String = row
        .try_get::<Option<String>, _>("prev_hash")
        .ok()
        .flatten()
        .unwrap_or_default();
    let db_entry_hash: String = row
        .try_get::<Option<String>, _>("entry_hash")
        .ok()
        .flatten()
        .unwrap_or_default();
    let db_nonce: Option<String> = row.try_get("client_nonce").ok().flatten();

    let recomputed_db_hash = compute_ledger_entry_hash(
        &db_prev_hash,
        account_id,
        &db_env,
        &db_cost,
        &db_result,
        db_nonce.as_deref(),
    );

    if db_result != claims.result
        || db_entry_hash != claims.entry_hash
        || db_prev_hash != claims.prev_hash
        || recomputed_db_hash != claims.entry_hash
    {
        RECEIPT_VERIFICATIONS_TOTAL
            .with_label_values(&["ledger_tampered"])
            .inc();
        warn!(
            "Receipt/ledger mismatch on ledger_id={}: receipt_result='{}', db_result='{}'",
            claims.ledger_id, claims.result, db_result
        );
        return HttpResponse::Conflict().json(serde_json::json!({
            "valid": false,
            "signature_verified": true,
            "ledger_anchored": false,
            "alg": header.alg,
            "kid": header.kid,
            "detail": format!(
                "TAMPER DETECTED: Ledger row {} does not match signed receipt (receipt_result='{}', db_result='{}')",
                claims.ledger_id, claims.result, db_result
            ),
            "claims": claims
        }));
    }

    RECEIPT_VERIFICATIONS_TOTAL
        .with_label_values(&["verified"])
        .inc();
    info!(
        "Verified {} flip receipt for ledger_id={} (kid={:?})",
        header.alg, claims.ledger_id, header.kid
    );

    HttpResponse::Ok().json(serde_json::json!({
        "valid": true,
        "signature_verified": true,
        "ledger_anchored": true,
        "alg": header.alg,
        "kid": header.kid,
        "claims": claims
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::GENESIS_HASH;

    #[test]
    fn test_receipt_error_display_and_source() {
        let key_err = ReceiptError::from(KeyError::MalformedJws("bad"));
        assert!(key_err.source().is_some());
        assert!(!key_err.to_string().is_empty());

        let ser_err = ReceiptError::Serialization("boom".to_string());
        assert!(ser_err.source().is_none());
        assert!(ser_err.to_string().contains("boom"));

        let mal_err = ReceiptError::MalformedPayload("bad json".to_string());
        assert!(mal_err.source().is_none());
        assert!(mal_err.to_string().contains("bad json"));

        let cm_err = ReceiptError::CommitmentMismatch;
        assert!(cm_err.source().is_none());
        assert!(cm_err.to_string().contains("commitment_hash"));
    }

    #[test]
    fn test_issue_and_verify_receipt_eddsa_rs256_and_commitment_mismatch() {
        let entry_hash = "a".repeat(64);
        for alg in [SigningAlg::EdDsa, SigningAlg::Rs256] {
            let r = issue_flip_receipt(
                alg,
                7,
                "ceo",
                "HEADS",
                1,
                "Pure-Rust Fallback State Vector Simulator",
                "0.0000",
                "executive-tier",
                GENESIS_HASH,
                &entry_hash,
                Some("nonce-xyz"),
            )
            .unwrap();
            let (hdr, claims) = verify_flip_receipt_signature(&r.token).unwrap();
            assert_eq!(hdr.alg, alg.as_str());
            assert_eq!(claims.ledger_id, 7);
            assert_eq!(claims.client_nonce.as_deref(), Some("nonce-xyz"));
        }

        // Receipt with mismatched commitment_hash must be rejected
        let bad_claims = FlipReceiptClaims {
            iss: DEFAULT_LOCAL_ISSUER.to_string(),
            iat: 1_700_000_000,
            ledger_id: 9,
            principal: "ceo".to_string(),
            result: "HEADS".to_string(),
            quantum_bit: 1,
            environment: "sim".to_string(),
            cost_usd: "0.0000".to_string(),
            policy_tier: "exec".to_string(),
            prev_hash: GENESIS_HASH.to_string(),
            entry_hash,
            client_nonce: Some("nonce-1".to_string()),
            commitment_hash: Some("0".repeat(64)),
        };
        let bad_tok = KeyRing::global()
            .sign_jws(
                SigningAlg::EdDsa,
                JWT_TYP_FLIP_RECEIPT,
                &serde_json::to_vec(&bad_claims).unwrap(),
            )
            .unwrap();
        assert!(matches!(
            verify_flip_receipt_signature(&bad_tok),
            Err(ReceiptError::CommitmentMismatch)
        ));

        // Signed with valid receipt typ but non-JSON payload
        let malformed_tok = KeyRing::global()
            .sign_jws(SigningAlg::EdDsa, JWT_TYP_FLIP_RECEIPT, b"not-json")
            .unwrap();
        assert!(matches!(
            verify_flip_receipt_signature(&malformed_tok),
            Err(ReceiptError::MalformedPayload(_))
        ));
    }

    proptest::proptest! {
        #[test]
        fn prop_verify_flip_receipt_never_panics(input in ".*") {
            let _ = verify_flip_receipt_signature(&input);
        }
    }
}
