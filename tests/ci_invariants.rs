#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::env;

use enterprise_coin_flip::audit::collect_audited_endpoints;
use enterprise_coin_flip::init_db;
use sqlx::postgres::PgPoolOptions;

/// Verifies that every compile-time `#[enterprise_audited]` endpoint registered
/// via `inventory` is also documented under `paths:` in `docs/openapi.yaml`.
#[test]
fn test_audited_endpoints_documented_in_openapi() {
    let openapi = include_str!("../docs/openapi.yaml");
    let mut documented_paths = BTreeSet::new();
    let mut in_paths = false;

    for line in openapi.lines() {
        if line == "paths:" {
            in_paths = true;
            continue;
        }
        if in_paths {
            // Top-level key ends the `paths:` section.
            if !line.is_empty() && !line.starts_with(' ') && !line.starts_with('#') {
                break;
            }
            if let Some(rest) = line.strip_prefix("  /")
                && let Some(path) = rest.strip_suffix(':')
            {
                documented_paths.insert(format!("/{path}"));
            }
        }
    }

    let audited = collect_audited_endpoints();
    assert!(
        !audited.is_empty(),
        "expected at least one #[enterprise_audited] endpoint"
    );

    for endpoint in &audited {
        assert!(
            !endpoint.soc2_control.is_empty(),
            "endpoint {} {} has empty soc2_control",
            endpoint.method,
            endpoint.path
        );
        assert!(
            !endpoint.policy_tier.is_empty(),
            "endpoint {} {} has empty policy_tier",
            endpoint.method,
            endpoint.path
        );
        assert!(
            documented_paths.contains(endpoint.path),
            "audited endpoint `{} {}` is missing from docs/openapi.yaml (documented: {:?})",
            endpoint.method,
            endpoint.path,
            documented_paths
        );
    }
}

/// Verifies that `src/db/init.sql` can be executed repeatedly without failing
/// (required for safe Cloud Run cold starts and container restarts).
#[actix_web::test]
async fn test_db_init_sql_is_idempotent() {
    let database_url = env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgresql://admin:password@localhost:5432/coinflip".to_string());

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await
        .expect("Failed to connect to Postgres for DB idempotency test");

    init_db(&pool)
        .await
        .expect("first init_db execution should succeed");
    init_db(&pool)
        .await
        .expect("second init_db execution should be idempotent");

    let ceo_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts WHERE username = 'ceo'")
        .fetch_one(&pool)
        .await
        .expect("querying seeded ceo account should succeed");
    assert_eq!(ceo_count, 1, "seeded ceo account must exist exactly once");
}
