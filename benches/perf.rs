use criterion::{black_box, criterion_group, criterion_main, Criterion};
use enterprise_coin_flip::crypto::calculate_sha257sum;
use enterprise_coin_flip::iam::{mint_jwt, verify_jwt, OidcClaims, DEFAULT_AUDIENCE, DEFAULT_LOCAL_ISSUER};
use enterprise_coin_flip::keys::{KeyRing, SigningAlg, JWT_TYP_ACCESS_TOKEN};
use enterprise_coin_flip::ledger::{
    compute_audit_entry_hash, compute_commitment_hash, compute_ledger_entry_hash, GENESIS_HASH,
};
use enterprise_coin_flip::quantum_simulator::simulate_coin_flips;
use enterprise_coin_flip::receipts::{issue_flip_receipt, verify_flip_receipt_signature};
use std::time::{SystemTime, UNIX_EPOCH};

fn bench_crypto(c: &mut Criterion) {
    c.bench_function("crypto/sha257sum", |b| {
        b.iter(|| calculate_sha257sum(black_box("111111111111111111111")))
    });
}

fn bench_quantum_simulator(c: &mut Criterion) {
    c.bench_function("quantum_simulator/simulate_1000", |b| {
        b.iter(|| simulate_coin_flips(black_box(1000)))
    });
}

fn bench_keys_and_jwt(c: &mut Criterion) {
    let ring = KeyRing::global();
    let payload = br#"{"sub":"ceo","iss":"http://localhost:8080/oauth2/default","aud":"api://quantum-coin-flip","exp":4102444800}"#;

    let ed_token = ring
        .sign_jws(SigningAlg::EdDsa, JWT_TYP_ACCESS_TOKEN, payload)
        .unwrap();
    let rsa_token = ring
        .sign_jws(SigningAlg::Rs256, JWT_TYP_ACCESS_TOKEN, payload)
        .unwrap();

    c.bench_function("keys/sign_jws_eddsa", |b| {
        b.iter(|| {
            ring.sign_jws(
                SigningAlg::EdDsa,
                JWT_TYP_ACCESS_TOKEN,
                black_box(payload),
            )
            .unwrap()
        })
    });

    c.bench_function("keys/sign_jws_rs256", |b| {
        b.iter(|| {
            ring.sign_jws(
                SigningAlg::Rs256,
                JWT_TYP_ACCESS_TOKEN,
                black_box(payload),
            )
            .unwrap()
        })
    });

    c.bench_function("keys/verify_jws_eddsa", |b| {
        b.iter(|| {
            ring.verify_jws(black_box(&ed_token), Some(JWT_TYP_ACCESS_TOKEN))
                .unwrap()
        })
    });

    c.bench_function("keys/verify_jws_rs256", |b| {
        b.iter(|| {
            ring.verify_jws(black_box(&rsa_token), Some(JWT_TYP_ACCESS_TOKEN))
                .unwrap()
        })
    });

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = OidcClaims {
        sub: "ceo".to_string(),
        iss: DEFAULT_LOCAL_ISSUER.to_string(),
        aud: DEFAULT_AUDIENCE.to_string(),
        exp: now + 3600,
        iat: now,
        email: Some("ceo@jordanlenchitz.com".to_string()),
        groups: vec!["Quantum-Executives".to_string()],
        scp: vec!["flip:execute".to_string()],
        amr: vec!["pwd".to_string(), "mfa".to_string()],
        department: Some("Executive".to_string()),
        cost_center: Some("CC-1001-EXEC".to_string()),
        org_id: None,
        qpu_entitled: Some(true),
        max_batch_shots: Some(1000),
    };
    let jwt = mint_jwt(&claims);

    c.bench_function("iam/verify_jwt_eddsa", |b| {
        b.iter(|| verify_jwt(black_box(&jwt)).unwrap())
    });
}

fn bench_receipts(c: &mut Criterion) {
    let receipt = issue_flip_receipt(
        SigningAlg::EdDsa,
        42,
        "ceo",
        "HEADS",
        1,
        "Pure-Rust Fallback State Vector Simulator",
        "0.0000",
        "executive-tier",
        GENESIS_HASH,
        "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
        Some("nonce-12345"),
    )
    .unwrap();

    c.bench_function("receipts/issue_eddsa", |b| {
        b.iter(|| {
            issue_flip_receipt(
                SigningAlg::EdDsa,
                black_box(42),
                "ceo",
                "HEADS",
                1,
                "Pure-Rust Fallback State Vector Simulator",
                "0.0000",
                "executive-tier",
                GENESIS_HASH,
                "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                Some("nonce-12345"),
            )
            .unwrap()
        })
    });

    c.bench_function("receipts/verify_eddsa", |b| {
        b.iter(|| verify_flip_receipt_signature(black_box(&receipt.token)).unwrap())
    });
}

fn bench_ledger_hashing(c: &mut Criterion) {
    c.bench_function("ledger/compute_entry_hash", |b| {
        b.iter(|| {
            compute_ledger_entry_hash(
                black_box(GENESIS_HASH),
                Some(1),
                "Pure-Rust Fallback State Vector Simulator",
                "0.0000",
                "HEADS",
                Some("nonce-12345"),
            )
        })
    });

    c.bench_function("ledger/compute_audit_hash", |b| {
        b.iter(|| {
            compute_audit_entry_hash(
                black_box(GENESIS_HASH),
                Some(1),
                "ceo",
                "IAM_POLICY_ALLOW",
                "AUTHZ",
                "Executive tier authorized",
            )
        })
    });

    c.bench_function("ledger/compute_commitment_hash", |b| {
        b.iter(|| {
            compute_commitment_hash(
                black_box(GENESIS_HASH),
                "nonce-12345",
                "HEADS",
            )
        })
    });

    c.bench_function("ledger/chain_1000_entries", |b| {
        b.iter(|| {
            let mut prev = GENESIS_HASH.to_string();
            for i in 0..1000 {
                let outcome = if i % 2 == 0 { "HEADS" } else { "TAILS" };
                prev = compute_ledger_entry_hash(
                    &prev,
                    Some(1),
                    "Pure-Rust Fallback State Vector Simulator",
                    "0.0000",
                    outcome,
                    Some("nonce-12345"),
                );
            }
            prev
        })
    });
}

criterion_group!(
    benches,
    bench_crypto,
    bench_quantum_simulator,
    bench_keys_and_jwt,
    bench_receipts,
    bench_ledger_hashing
);
criterion_main!(benches);
