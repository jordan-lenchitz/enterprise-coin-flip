use actix_web::{HttpResponse, Responder, get, web};
use prometheus::{IntCounterVec, register_int_counter_vec};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::sync::LazyLock;
use tracing::{instrument, warn};

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub static LEDGER_INTEGRITY_CHECKS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "ledger_integrity_checks_total",
        "Total cryptographic hash-chain integrity verifications by chain and outcome",
        &["chain", "outcome"]
    )
    .unwrap()
});

#[derive(Debug, Clone, Serialize)]
pub struct LedgerEntryAnchor {
    pub id: i32,
    pub prev_hash: String,
    pub entry_hash: String,
    pub cost_canonical: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TamperedEntry {
    pub id: i32,
    pub reason: String,
    pub expected_prev_hash: String,
    pub stored_prev_hash: String,
    pub expected_entry_hash: String,
    pub stored_entry_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChainVerificationSummary {
    pub valid: bool,
    pub verified_rows: usize,
    pub legacy_unhashed_rows: usize,
    pub head_hash: String,
    pub tampered_entries: Vec<TamperedEntry>,
}

/// Formats a USD cost to the canonical 4-decimal string used in hash-chain commitments.
///
/// ```
/// use enterprise_coin_flip::ledger::format_cost_canonical;
///
/// assert_eq!(format_cost_canonical(12.42), "12.4200");
/// assert_eq!(format_cost_canonical(0.0), "0.0000");
/// ```
#[inline]
pub fn format_cost_canonical(cost: f64) -> String {
    format!("{:.4}", cost)
}

struct Sha256Writer {
    hasher: Sha256,
    buf: [u8; 512],
    pos: usize,
}

impl Sha256Writer {
    #[inline]
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            buf: [0u8; 512],
            pos: 0,
        }
    }

    #[inline]
    fn flush_buf(&mut self) {
        if self.pos > 0 {
            self.hasher.update(&self.buf[..self.pos]);
            self.pos = 0;
        }
    }

    #[inline]
    fn finish_hex(mut self) -> String {
        self.flush_buf();
        let digest = self.hasher.finalize();
        let mut hex_buf = [0u8; 64];
        hex::encode_to_slice(digest, &mut hex_buf).expect("32-byte digest encodes to 64 hex bytes");
        String::from_utf8(hex_buf.to_vec()).expect("hex output is valid ASCII/UTF-8")
    }
}

impl std::io::Write for Sha256Writer {
    #[inline]
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let len = data.len();
        if self.pos + len <= self.buf.len() {
            self.buf[self.pos..self.pos + len].copy_from_slice(data);
            self.pos += len;
        } else {
            self.flush_buf();
            if len <= self.buf.len() {
                self.buf[..len].copy_from_slice(data);
                self.pos = len;
            } else {
                self.hasher.update(data);
            }
        }
        Ok(len)
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buf();
        Ok(())
    }
}

#[inline]
fn sha256_json_hex<T: Serialize>(value: &T) -> String {
    let mut writer = Sha256Writer::new();
    serde_json::to_writer(&mut writer, value).expect("canonical JSON serialization failed");
    writer.finish_hex()
}

/// Computes the deterministic SHA-256 hash-chain digest for a `ledger` row.
///
/// ```
/// use enterprise_coin_flip::ledger::{compute_ledger_entry_hash, GENESIS_HASH};
///
/// let h1 = compute_ledger_entry_hash(GENESIS_HASH, Some(1), "sim", "0.0000", "HEADS", None);
/// let h2 = compute_ledger_entry_hash(&h1, Some(1), "sim", "0.0000", "TAILS", Some("nonce-1"));
/// assert_eq!(h1.len(), 64);
/// assert_ne!(h1, h2);
/// ```
pub fn compute_ledger_entry_hash(
    prev_hash: &str,
    account_id: Option<i32>,
    environment: &str,
    cost_canonical: &str,
    result: &str,
    client_nonce: Option<&str>,
) -> String {
    sha256_json_hex(&(
        "ledger-v1",
        prev_hash,
        account_id,
        environment,
        cost_canonical,
        result,
        client_nonce,
    ))
}

/// Computes the deterministic SHA-256 hash-chain digest for an `iam_audit_log` row.
pub fn compute_audit_entry_hash(
    prev_hash: &str,
    account_id: Option<i32>,
    actor: &str,
    event_type: &str,
    lifecycle_stage: &str,
    details: &str,
) -> String {
    sha256_json_hex(&(
        "iam-audit-v1",
        prev_hash,
        account_id,
        actor,
        event_type,
        lifecycle_stage,
        details,
    ))
}

/// Computes the commit-reveal attestation digest binding a caller's nonce to the collapsed outcome.
/// Computes the commit-reveal SHA-256 commitment binding a ledger entry hash, client nonce, and flip outcome.
///
/// ```
/// use enterprise_coin_flip::ledger::{compute_commitment_hash, GENESIS_HASH};
///
/// let c1 = compute_commitment_hash(GENESIS_HASH, "client-nonce-42", "HEADS");
/// let c2 = compute_commitment_hash(GENESIS_HASH, "client-nonce-42", "TAILS");
/// assert_eq!(c1.len(), 64);
/// assert_ne!(c1, c2);
/// ```
pub fn compute_commitment_hash(entry_hash: &str, client_nonce: &str, result: &str) -> String {
    sha256_json_hex(&("commit-reveal-v1", entry_hash, client_nonce, result))
}

/// Appends a single tamper-evident hash-chained row to `ledger` inside an advisory-locked transaction.
pub async fn append_ledger_entry(
    pool: &sqlx::PgPool,
    account_id: i32,
    environment: &str,
    cost: f64,
    result: &str,
    client_nonce: Option<&str>,
    receipt_kid: Option<&str>,
) -> Result<LedgerEntryAnchor, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('enterprise_coin_flip_ledger_chain'))")
        .execute(&mut *tx)
        .await?;

    let prev_hash: String = sqlx::query_scalar(
        "SELECT entry_hash FROM ledger WHERE entry_hash IS NOT NULL ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_else(|| GENESIS_HASH.to_string());

    let cost_canonical = format_cost_canonical(cost);
    let entry_hash = compute_ledger_entry_hash(
        &prev_hash,
        Some(account_id),
        environment,
        &cost_canonical,
        result,
        client_nonce,
    );

    let id: i32 = sqlx::query_scalar(
        "INSERT INTO ledger (account_id, environment, cost, result, prev_hash, entry_hash, client_nonce, receipt_kid) \
         VALUES ($1, $2, $3::NUMERIC(10, 4), $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(account_id)
    .bind(environment)
    .bind(&cost_canonical)
    .bind(result)
    .bind(&prev_hash)
    .bind(&entry_hash)
    .bind(client_nonce)
    .bind(receipt_kid)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(LedgerEntryAnchor {
        id,
        prev_hash,
        entry_hash,
        cost_canonical,
    })
}

/// Appends an entire batch of outcomes as a contiguous hash chain in a single bulk `UNNEST` insert.
pub async fn append_ledger_batch(
    pool: &sqlx::PgPool,
    account_id: i32,
    environment: &str,
    cost_per_shot: f64,
    outcomes: &[&str],
    client_nonce: Option<&str>,
    receipt_kid: Option<&str>,
) -> Result<String, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('enterprise_coin_flip_ledger_chain'))")
        .execute(&mut *tx)
        .await?;

    let mut running_prev: String = sqlx::query_scalar(
        "SELECT entry_hash FROM ledger WHERE entry_hash IS NOT NULL ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_else(|| GENESIS_HASH.to_string());

    let cost_canonical = format_cost_canonical(cost_per_shot);
    let mut prev_hashes = Vec::with_capacity(outcomes.len());
    let mut entry_hashes = Vec::with_capacity(outcomes.len());

    for &outcome in outcomes {
        let next_hash = compute_ledger_entry_hash(
            &running_prev,
            Some(account_id),
            environment,
            &cost_canonical,
            outcome,
            client_nonce,
        );
        prev_hashes.push(running_prev);
        entry_hashes.push(next_hash.clone());
        running_prev = next_hash;
    }

    sqlx::query(
        "INSERT INTO ledger (account_id, environment, cost, result, prev_hash, entry_hash, client_nonce, receipt_kid) \
         SELECT $1, $2, $3::NUMERIC(10, 4), u.outcome, u.prev_h, u.entry_h, $7, $8 \
         FROM UNNEST($4::text[], $5::text[], $6::text[]) AS u(outcome, prev_h, entry_h)",
    )
    .bind(account_id)
    .bind(environment)
    .bind(&cost_canonical)
    .bind(outcomes)
    .bind(&prev_hashes)
    .bind(&entry_hashes)
    .bind(client_nonce)
    .bind(receipt_kid)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(running_prev)
}

/// Appends a tamper-evident hash-chained row to `iam_audit_log`.
pub async fn append_audit_event(
    pool: &sqlx::PgPool,
    account_id: Option<i32>,
    actor: &str,
    event_type: &str,
    lifecycle_stage: &str,
    details: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('enterprise_coin_flip_audit_chain'))")
        .execute(&mut *tx)
        .await?;

    let prev_hash: String = sqlx::query_scalar(
        "SELECT entry_hash FROM iam_audit_log WHERE entry_hash IS NOT NULL ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_else(|| GENESIS_HASH.to_string());

    let entry_hash = compute_audit_entry_hash(
        &prev_hash,
        account_id,
        actor,
        event_type,
        lifecycle_stage,
        details,
    );

    sqlx::query(
        "INSERT INTO iam_audit_log (account_id, actor, event_type, lifecycle_stage, details, prev_hash, entry_hash) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(account_id)
    .bind(actor)
    .bind(event_type)
    .bind(lifecycle_stage)
    .bind(details)
    .bind(&prev_hash)
    .bind(&entry_hash)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

/// Trait unifying tamper-evident hash-chained PostgreSQL tables so chain verification
/// is implemented once and monomorphized per table.
trait HashChainedRow {
    const CHAIN_LABEL: &'static str;
    const REASON_BOTH: &'static str;
    const REASON_BROKEN_LINK: &'static str;
    const REASON_TAMPERED_PAYLOAD: &'static str;

    fn id(&self) -> i32;
    fn stored_prev_hash(&self) -> Option<&str>;
    fn stored_entry_hash(&self) -> Option<&str>;
    fn recompute_hash(&self, stored_prev: &str) -> String;
}

#[derive(Clone)]
struct LedgerChainRow {
    id: i32,
    account_id: Option<i32>,
    environment: String,
    cost_canonical: String,
    result: String,
    prev_hash: Option<String>,
    entry_hash: Option<String>,
    client_nonce: Option<String>,
}

impl HashChainedRow for LedgerChainRow {
    const CHAIN_LABEL: &'static str = "ledger";
    const REASON_BOTH: &'static str =
        "Broken chain link (prev_hash mismatch) AND row payload tampered (entry_hash mismatch)";
    const REASON_BROKEN_LINK: &'static str =
        "Broken chain link (prev_hash mismatch; prior row modified or deleted)";
    const REASON_TAMPERED_PAYLOAD: &'static str =
        "Row payload tampered (stored entry_hash does not match recomputed SHA-256 digest)";

    fn id(&self) -> i32 {
        self.id
    }

    fn stored_prev_hash(&self) -> Option<&str> {
        self.prev_hash.as_deref()
    }

    fn stored_entry_hash(&self) -> Option<&str> {
        self.entry_hash.as_deref()
    }

    fn recompute_hash(&self, stored_prev: &str) -> String {
        compute_ledger_entry_hash(
            stored_prev,
            self.account_id,
            &self.environment,
            &self.cost_canonical,
            &self.result,
            self.client_nonce.as_deref(),
        )
    }
}

struct AuditChainRow {
    id: i32,
    account_id: Option<i32>,
    actor: String,
    event_type: String,
    lifecycle_stage: String,
    details: String,
    prev_hash: Option<String>,
    entry_hash: Option<String>,
}

impl HashChainedRow for AuditChainRow {
    const CHAIN_LABEL: &'static str = "iam_audit_log";
    const REASON_BOTH: &'static str = "Broken audit chain link AND payload tampered";
    const REASON_BROKEN_LINK: &'static str =
        "Broken audit chain link (prior audit row modified or deleted)";
    const REASON_TAMPERED_PAYLOAD: &'static str =
        "Audit log payload tampered (entry_hash mismatch)";

    fn id(&self) -> i32 {
        self.id
    }

    fn stored_prev_hash(&self) -> Option<&str> {
        self.prev_hash.as_deref()
    }

    fn stored_entry_hash(&self) -> Option<&str> {
        self.entry_hash.as_deref()
    }

    fn recompute_hash(&self, stored_prev: &str) -> String {
        compute_audit_entry_hash(
            stored_prev,
            self.account_id,
            &self.actor,
            &self.event_type,
            &self.lifecycle_stage,
            &self.details,
        )
    }
}

fn verify_chain_rows<R: HashChainedRow>(rows: &[R]) -> ChainVerificationSummary {
    let mut expected_prev = GENESIS_HASH.to_string();
    let mut verified_rows = 0usize;
    let mut legacy_unhashed_rows = 0usize;
    let mut tampered_entries = Vec::new();

    for row in rows {
        let Some(stored_entry_hash) = row.stored_entry_hash() else {
            legacy_unhashed_rows += 1;
            continue;
        };

        let stored_prev_hash = row.stored_prev_hash().unwrap_or_default();
        let recomputed = row.recompute_hash(stored_prev_hash);

        let prev_mismatch = stored_prev_hash != expected_prev;
        let hash_mismatch = stored_entry_hash != recomputed;

        if prev_mismatch || hash_mismatch {
            let reason = match (prev_mismatch, hash_mismatch) {
                (true, true) => R::REASON_BOTH,
                (true, false) => R::REASON_BROKEN_LINK,
                (false, true) => R::REASON_TAMPERED_PAYLOAD,
                (false, false) => unreachable!(),
            };
            tampered_entries.push(TamperedEntry {
                id: row.id(),
                reason: reason.to_string(),
                expected_prev_hash: expected_prev.clone(),
                stored_prev_hash: stored_prev_hash.to_string(),
                expected_entry_hash: recomputed,
                stored_entry_hash: stored_entry_hash.to_string(),
            });
        } else {
            verified_rows += 1;
        }

        expected_prev = stored_entry_hash.to_string();
    }

    let valid = tampered_entries.is_empty();
    LEDGER_INTEGRITY_CHECKS
        .with_label_values(&[R::CHAIN_LABEL, if valid { "verified" } else { "tampered" }])
        .inc();

    ChainVerificationSummary {
        valid,
        verified_rows,
        legacy_unhashed_rows,
        head_hash: expected_prev,
        tampered_entries,
    }
}

pub async fn verify_ledger_chain(
    pool: &sqlx::PgPool,
) -> Result<ChainVerificationSummary, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, account_id, environment, TO_CHAR(cost, 'FM999999990.0000') AS cost_canonical, \
                result, prev_hash, entry_hash, client_nonce \
         FROM ledger ORDER BY id ASC",
    )
    .fetch_all(pool)
    .await?;

    let chain_rows: Vec<LedgerChainRow> = rows
        .into_iter()
        .map(|row| -> Result<LedgerChainRow, sqlx::Error> {
            Ok(LedgerChainRow {
                id: row.try_get("id")?,
                account_id: row.try_get("account_id")?,
                environment: row.try_get("environment")?,
                cost_canonical: row.try_get("cost_canonical")?,
                result: row.try_get("result")?,
                prev_hash: row.try_get("prev_hash")?,
                entry_hash: row.try_get("entry_hash")?,
                client_nonce: row.try_get("client_nonce")?,
            })
        })
        .collect::<Result<_, _>>()?;

    Ok(verify_chain_rows(&chain_rows))
}

pub async fn verify_audit_chain(
    pool: &sqlx::PgPool,
) -> Result<ChainVerificationSummary, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, account_id, actor, event_type, lifecycle_stage, details, prev_hash, entry_hash \
         FROM iam_audit_log ORDER BY id ASC",
    )
    .fetch_all(pool)
    .await?;

    let chain_rows: Vec<AuditChainRow> = rows
        .into_iter()
        .map(|row| -> Result<AuditChainRow, sqlx::Error> {
            Ok(AuditChainRow {
                id: row.try_get("id")?,
                account_id: row.try_get("account_id")?,
                actor: row.try_get("actor")?,
                event_type: row.try_get("event_type")?,
                lifecycle_stage: row.try_get("lifecycle_stage")?,
                details: row.try_get("details")?,
                prev_hash: row.try_get("prev_hash")?,
                entry_hash: row.try_get("entry_hash")?,
            })
        })
        .collect::<Result<_, _>>()?;

    Ok(verify_chain_rows(&chain_rows))
}

/// Public cryptographic audit endpoint verifying both `ledger` and `iam_audit_log` hash chains.
#[enterprise_macros::enterprise_audited(
    soc2 = "CC7.2",
    tier = "public-verify",
    description = "Tamper-evident SHA-256 hash-chain integrity check"
)]
#[get("/ledger/verify")]
#[instrument(skip(pool))]
pub async fn verify_ledger_endpoint(pool: web::Data<sqlx::PgPool>) -> impl Responder {
    let (ledger_res, audit_res) = tokio::join!(
        verify_ledger_chain(pool.get_ref()),
        verify_audit_chain(pool.get_ref())
    );

    let ledger_summary = match ledger_res {
        Ok(s) => s,
        Err(e) => {
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "detail": format!("Failed to verify ledger chain: {}", e)
            }));
        }
    };

    let audit_summary = match audit_res {
        Ok(s) => s,
        Err(e) => {
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "detail": format!("Failed to verify iam_audit_log chain: {}", e)
            }));
        }
    };

    let all_valid = ledger_summary.valid && audit_summary.valid;
    if !all_valid {
        warn!(
            "SOX §404 TAMPER ALERT: ledger_tampered={}, audit_tampered={}",
            ledger_summary.tampered_entries.len(),
            audit_summary.tampered_entries.len()
        );
        return HttpResponse::Conflict().json(serde_json::json!({
            "status": "TAMPER_DETECTED",
            "compliance_standard": "SOX §404 / SOC 2 Cryptographic Ledger Integrity",
            "ledger": ledger_summary,
            "iam_audit_log": audit_summary
        }));
    }

    HttpResponse::Ok().json(serde_json::json!({
        "status": "VERIFIED",
        "compliance_standard": "SOX §404 / SOC 2 Cryptographic Ledger Integrity",
        "ledger": ledger_summary,
        "iam_audit_log": audit_summary
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_streaming_ledger_hashes_match_canonical_json_sha256() {
        let entry_hash = compute_ledger_entry_hash(
            GENESIS_HASH,
            Some(42),
            "Pure-Rust Fallback State Vector Simulator",
            "0.0000",
            "HEADS",
            Some("nonce-abc"),
        );
        let expected_entry_canonical = serde_json::to_vec(&(
            "ledger-v1",
            GENESIS_HASH,
            Some(42),
            "Pure-Rust Fallback State Vector Simulator",
            "0.0000",
            "HEADS",
            Some("nonce-abc"),
        ))
        .unwrap();
        assert_eq!(
            entry_hash,
            hex::encode(Sha256::digest(&expected_entry_canonical))
        );

        let audit_hash = compute_audit_entry_hash(
            GENESIS_HASH,
            Some(42),
            "ceo",
            "IAM_POLICY_ALLOW",
            "AUTHZ",
            "Executive tier authorized",
        );
        let expected_audit_canonical = serde_json::to_vec(&(
            "iam-audit-v1",
            GENESIS_HASH,
            Some(42),
            "ceo",
            "IAM_POLICY_ALLOW",
            "AUTHZ",
            "Executive tier authorized",
        ))
        .unwrap();
        assert_eq!(
            audit_hash,
            hex::encode(Sha256::digest(&expected_audit_canonical))
        );

        let commit_hash = compute_commitment_hash(&entry_hash, "nonce-abc", "HEADS");
        let expected_commit_canonical =
            serde_json::to_vec(&("commit-reveal-v1", &entry_hash, "nonce-abc", "HEADS")).unwrap();
        assert_eq!(
            commit_hash,
            hex::encode(Sha256::digest(&expected_commit_canonical))
        );
    }

    #[test]
    fn test_format_cost_canonical_and_large_sha256_writer() {
        use std::io::Write as _;

        assert_eq!(format_cost_canonical(12.42), "12.4200");
        assert_eq!(format_cost_canonical(0.0), "0.0000");

        let large_payload = vec![b'x'; 1024];
        let mut writer = Sha256Writer::new();
        writer.write_all(&large_payload[..300]).unwrap();
        // Overflow internal 512-byte buffer via medium write
        writer.write_all(&large_payload[300..600]).unwrap();
        // Bypass internal buffer via >512-byte write
        writer.write_all(&large_payload).unwrap();
        writer.flush().unwrap();
        let streamed = writer.finish_hex();

        let mut expected_bytes = Vec::new();
        expected_bytes.extend_from_slice(&large_payload[..600]);
        expected_bytes.extend_from_slice(&large_payload);
        assert_eq!(streamed, hex::encode(Sha256::digest(&expected_bytes)));
    }

    #[test]
    fn test_verify_chain_rows_valid_legacy_and_tamper_modes() {
        let h1 = compute_ledger_entry_hash(GENESIS_HASH, Some(1), "sim", "0.0000", "HEADS", None);
        let h2 = compute_ledger_entry_hash(&h1, Some(1), "sim", "0.0000", "TAILS", Some("n1"));

        let rows = vec![
            // Legacy unhashed row
            LedgerChainRow {
                id: 1,
                account_id: Some(1),
                environment: "sim".to_string(),
                cost_canonical: "0.0000".to_string(),
                result: "HEADS".to_string(),
                prev_hash: None,
                entry_hash: None,
                client_nonce: None,
            },
            // Valid row 1
            LedgerChainRow {
                id: 2,
                account_id: Some(1),
                environment: "sim".to_string(),
                cost_canonical: "0.0000".to_string(),
                result: "HEADS".to_string(),
                prev_hash: Some(GENESIS_HASH.to_string()),
                entry_hash: Some(h1.clone()),
                client_nonce: None,
            },
            // Valid row 2
            LedgerChainRow {
                id: 3,
                account_id: Some(1),
                environment: "sim".to_string(),
                cost_canonical: "0.0000".to_string(),
                result: "TAILS".to_string(),
                prev_hash: Some(h1),
                entry_hash: Some(h2.clone()),
                client_nonce: Some("n1".to_string()),
            },
        ];
        let summary = verify_chain_rows(&rows);
        assert!(summary.valid);
        assert_eq!(summary.verified_rows, 2);
        assert_eq!(summary.legacy_unhashed_rows, 1);
        assert_eq!(summary.head_hash, h2);

        // Tampered payload only
        let mut tampered_payload = rows;
        tampered_payload[2].result = "HEADS".to_string();
        let s1 = verify_chain_rows(&tampered_payload);
        assert!(!s1.valid);
        assert_eq!(
            s1.tampered_entries[0].reason,
            LedgerChainRow::REASON_TAMPERED_PAYLOAD
        );

        // Broken prev_hash link only (recomputed hash matches bad prev_hash)
        let bad_prev = "f".repeat(64);
        let h_broken =
            compute_ledger_entry_hash(&bad_prev, Some(1), "sim", "0.0000", "TAILS", None);
        let broken_link_rows = vec![LedgerChainRow {
            id: 10,
            account_id: Some(1),
            environment: "sim".to_string(),
            cost_canonical: "0.0000".to_string(),
            result: "TAILS".to_string(),
            prev_hash: Some(bad_prev),
            entry_hash: Some(h_broken),
            client_nonce: None,
        }];
        let s2 = verify_chain_rows(&broken_link_rows);
        assert!(!s2.valid);
        assert_eq!(
            s2.tampered_entries[0].reason,
            LedgerChainRow::REASON_BROKEN_LINK
        );

        // Both broken link and tampered payload on AuditChainRow
        let audit_bad = vec![AuditChainRow {
            id: 1,
            account_id: Some(1),
            actor: "ceo".to_string(),
            event_type: "TEST".to_string(),
            lifecycle_stage: "AUTHZ".to_string(),
            details: "tampered".to_string(),
            prev_hash: Some("bad-prev".to_string()),
            entry_hash: Some("bad-hash".to_string()),
        }];
        let s3 = verify_chain_rows(&audit_bad);
        assert!(!s3.valid);
        assert_eq!(s3.tampered_entries[0].reason, AuditChainRow::REASON_BOTH);
    }

    proptest::proptest! {
        #[test]
        fn prop_commitment_hash_sensitive_to_outcome(
            entry_hash in "[0-9a-f]{64}",
            nonce in "[a-zA-Z0-9_-]{1,32}",
        ) {
            let h = compute_commitment_hash(&entry_hash, &nonce, "HEADS");
            let t = compute_commitment_hash(&entry_hash, &nonce, "TAILS");
            proptest::prop_assert_eq!(h.len(), 64);
            proptest::prop_assert_eq!(t.len(), 64);
            proptest::prop_assert_ne!(h, t);
        }
    }
}
