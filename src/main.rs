//! enterprise coin flip
//!
//! this microservice implements a secure high-throughput audited system for executing
//! 1-bit quantum entropy collapse via the IonQ Forte physical quantum processing unit (QPU)
//! or falling back to a deterministic local pure-rust state vector simulator

#![forbid(unsafe_code)]

use enterprise_coin_flip::{audit, handlers, iam, init_db, ledger, receipts, scim, telemetry};

use actix_web::{App, HttpServer, web};
use std::env;
use tracing::info;
use tracing_actix_web::TracingLogger;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    telemetry::init_telemetry();

    let db_url = env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://admin:password@localhost:5432/coinflip".to_string());
    let max_connections: u32 = env::var("DB_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect(&db_url)
        .await
        .expect("Failed to connect to PostgreSQL");
    info!("Successfully connected to PostgreSQL");

    init_db(&pool)
        .await
        .expect("Failed to initialize database schema");
    info!("Database schema verified");

    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    let addr = format!("0.0.0.0:{}", port);
    info!("Starting Enterprise Quantum Coin Flip on {}", addr);

    let app_data = web::Data::new(pool);
    let app_config = web::Data::new(handlers::AppConfig::from_env());

    HttpServer::new(move || {
        App::new()
            .wrap(TracingLogger::default())
            .app_data(app_data.clone())
            .app_data(app_config.clone())
            .service(handlers::get_ui)
            .service(handlers::flip_coin)
            .service(handlers::flip_coin_batch)
            .service(iam::issue_demo_oidc_token)
            .service(iam::openid_configuration)
            .service(iam::jwks_endpoint)
            .service(scim::list_scim_users)
            .service(scim::get_scim_user)
            .service(scim::create_scim_user)
            .service(scim::patch_scim_user)
            .service(scim::delete_scim_user)
            .service(scim::get_access_review)
            .service(scim::certify_access)
            .service(scim::dispute_superposition)
            .service(ledger::verify_ledger_endpoint)
            .service(receipts::verify_receipt_endpoint)
            .service(audit::compliance_matrix_endpoint)
            .service(handlers::get_metrics)
            .service(handlers::healthz)
            .service(handlers::readyz)
    })
    .bind(addr)?
    .run()
    .await
}

#[cfg(test)]
mod tests {
    use actix_web::{App, test, web};

    #[actix_web::test]
    async fn test_run_quantum_flip_fallback() {
        let cfg = enterprise_coin_flip::handlers::AppConfig::simulator_only();
        let (bit, env) =
            enterprise_coin_flip::handlers::run_quantum_flip_with_config(true, &cfg).await;
        assert!(bit == 0 || bit == 1);
        assert_eq!(env, "Pure-Rust Fallback State Vector Simulator");
    }

    #[actix_web::test]
    async fn test_get_ui() {
        let cfg = web::Data::new(enterprise_coin_flip::handlers::AppConfig::simulator_only());
        let app = test::init_service(
            App::new()
                .app_data(cfg)
                .service(enterprise_coin_flip::handlers::get_ui),
        )
        .await;
        let req = test::TestRequest::get().uri("/").to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());
        let body = test::read_body(resp).await;
        let body_str = String::from_utf8(body.to_vec()).unwrap();
        assert!(body_str.contains("QUANTUM ENTROPY"));
        assert!(body_str.contains("SIMULATOR ACTIVE: NO API KEY DETECTED"));
    }

    async fn get_test_pool() -> sqlx::PgPool {
        static INIT: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
        let db_url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://admin:password@localhost:5432/coinflip".to_string());
        let pool = sqlx::PgPool::connect(&db_url).await.unwrap();
        INIT.get_or_init(|| async {
            enterprise_coin_flip::init_db(&pool).await.unwrap();
        })
        .await;
        pool
    }

    #[actix_web::test]
    async fn test_flip_unauthorized() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool))
                .service(enterprise_coin_flip::handlers::flip_coin),
        )
        .await;
        let req = test::TestRequest::post().uri("/flip").to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), actix_web::http::StatusCode::UNAUTHORIZED);
    }

    #[actix_web::test]
    async fn test_flip_incorrect_credentials() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool))
                .service(enterprise_coin_flip::handlers::flip_coin),
        )
        .await;
        let req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Basic Y2VvOndyb25ncGFzc3dvcmQ=",
            ))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), actix_web::http::StatusCode::UNAUTHORIZED);
    }

    #[actix_web::test]
    async fn test_flip_success() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool))
                .app_data(web::Data::new(
                    enterprise_coin_flip::handlers::AppConfig::simulator_only(),
                ))
                .service(enterprise_coin_flip::handlers::flip_coin),
        )
        .await;
        let req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Basic Y2VvOjExMTExMTExMTExMTExMTExMTExMQ==",
            ))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());

        let body = test::read_body(resp).await;
        let resp_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp_json["status"], "success");
        assert!(resp_json["result"] == "HEADS" || resp_json["result"] == "TAILS");
        assert_eq!(
            resp_json["metadata"]["environment"],
            "Pure-Rust Fallback State Vector Simulator"
        );
    }

    #[actix_web::test]
    async fn test_healthz() {
        let app =
            test::init_service(App::new().service(enterprise_coin_flip::handlers::healthz)).await;
        let req = test::TestRequest::get().uri("/healthz").to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());
        let body = test::read_body(resp).await;
        let resp_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp_json["status"], "alive");
    }

    #[actix_web::test]
    async fn test_readyz() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool))
                .service(enterprise_coin_flip::handlers::readyz),
        )
        .await;
        let req = test::TestRequest::get().uri("/readyz").to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());
        let body = test::read_body(resp).await;
        let resp_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp_json["status"], "ready");
        assert_eq!(resp_json["database"], "connected");
    }

    #[actix_web::test]
    async fn test_oidc_rbac_abac_and_hardware_qpu_gate() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool))
                .app_data(web::Data::new(
                    enterprise_coin_flip::handlers::AppConfig::simulator_only(),
                ))
                .service(enterprise_coin_flip::iam::issue_demo_oidc_token)
                .service(enterprise_coin_flip::handlers::flip_coin)
                .service(enterprise_coin_flip::handlers::flip_coin_batch),
        )
        .await;

        // 1. Issue an Analyst OIDC token (no cost_center, qpu_entitled=false, max_batch_shots=50)
        let token_req = test::TestRequest::post()
            .uri("/oauth2/token")
            .set_json(serde_json::json!({ "persona": "analyst" }))
            .to_request();
        let token_resp = test::call_service(&app, token_req).await;
        assert!(token_resp.status().is_success());
        let token_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(token_resp).await).unwrap();
        let analyst_jwt = token_json["access_token"].as_str().unwrap();

        // 2. Analyst can execute simulator flip via Bearer OIDC token
        let flip_req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", analyst_jwt),
            ))
            .to_request();
        let flip_resp = test::call_service(&app, flip_req).await;
        assert!(flip_resp.status().is_success());
        let flip_body: serde_json::Value =
            serde_json::from_slice(&test::read_body(flip_resp).await).unwrap();
        assert_eq!(
            flip_body["metadata"]["policy_tier"],
            "Simulator-Only (ABAC Cost-Control Tier)"
        );

        // 3. Analyst is denied when demanding physical $25.79 QPU (X-Require-Hardware-QPU: true)
        let qpu_req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", analyst_jwt),
            ))
            .insert_header(("X-Require-Hardware-QPU", "true"))
            .to_request();
        let qpu_resp = test::call_service(&app, qpu_req).await;
        assert_eq!(qpu_resp.status(), actix_web::http::StatusCode::FORBIDDEN);

        // 4. Analyst is denied when requesting batch count > max_batch_shots (50)
        let batch_req = test::TestRequest::post()
            .uri("/flip/batch")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", analyst_jwt),
            ))
            .set_json(serde_json::json!({ "count": 200 }))
            .to_request();
        let batch_resp = test::call_service(&app, batch_req).await;
        assert_eq!(batch_resp.status(), actix_web::http::StatusCode::FORBIDDEN);
    }

    #[actix_web::test]
    async fn test_scim_jml_lifecycle_and_oig_governance() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool))
                .service(enterprise_coin_flip::iam::issue_demo_oidc_token)
                .service(enterprise_coin_flip::handlers::flip_coin)
                .service(enterprise_coin_flip::scim::create_scim_user)
                .service(enterprise_coin_flip::scim::patch_scim_user)
                .service(enterprise_coin_flip::scim::delete_scim_user)
                .service(enterprise_coin_flip::scim::get_access_review)
                .service(enterprise_coin_flip::scim::certify_access),
        )
        .await;

        // 1. JOINER: Provision a user via SCIM 2.0 POST /scim/v2/Users
        let joiner_req = test::TestRequest::post()
            .uri("/scim/v2/Users")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .set_json(serde_json::json!({
                "schemas": [
                    "urn:ietf:params:scim:schemas:core:2.0:User",
                    "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User"
                ],
                "externalId": "wd-emp-99402",
                "userName": "jlenchitz.sre",
                "active": true,
                "emails": [{ "value": "jlenchitz@jordanlenchitz.com", "primary": true }],
                "roles": ["Quantum-Analysts"],
                "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User": {
                    "department": "SRE & IAM Infrastructure",
                    "costCenter": "CC-4010-IAM",
                    "qpuEntitled": false,
                    "maxBatchShots": 75
                }
            }))
            .to_request();
        let joiner_resp = test::call_service(&app, joiner_req).await;
        assert_eq!(joiner_resp.status(), actix_web::http::StatusCode::CREATED);
        let joiner_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(joiner_resp).await).unwrap();
        let user_id = joiner_json["id"].as_str().unwrap().to_string();

        // Mint an OIDC token for this newly provisioned user
        let tok_req = test::TestRequest::post()
            .uri("/oauth2/token")
            .set_json(serde_json::json!({
                "persona": "analyst",
                "sub": "jlenchitz.sre"
            }))
            .to_request();
        let tok_resp = test::call_service(&app, tok_req).await;
        let tok_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(tok_resp).await).unwrap();
        let user_jwt = tok_json["access_token"].as_str().unwrap().to_string();

        // 2. MOVER: Promote user via SCIM 2.0 PATCH to Quantum-Executives + qpuEntitled=true
        let mover_req = test::TestRequest::patch()
            .uri(&format!("/scim/v2/Users/{}", user_id))
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .set_json(serde_json::json!({
                "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
                "Operations": [
                    { "op": "replace", "path": "roles", "value": ["Quantum-Executives"] },
                    { "op": "replace", "path": "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User:qpuEntitled", "value": true },
                    { "op": "replace", "path": "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User:maxBatchShots", "value": 500 }
                ]
            }))
            .to_request();
        let mover_resp = test::call_service(&app, mover_req).await;
        assert!(mover_resp.status().is_success());

        // 3. LEAVER: Soft-deprovision via SCIM DELETE /scim/v2/Users/{id}
        let leaver_req = test::TestRequest::delete()
            .uri(&format!("/scim/v2/Users/{}", user_id))
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .to_request();
        let leaver_resp = test::call_service(&app, leaver_req).await;
        assert_eq!(
            leaver_resp.status(),
            actix_web::http::StatusCode::NO_CONTENT
        );

        // 4. Verify in-flight OIDC JWT is immediately blocked after SCIM Leaver deprovisioning
        let revoked_flip_req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", user_jwt),
            ))
            .to_request();
        let revoked_flip_resp = test::call_service(&app, revoked_flip_req).await;
        assert_eq!(
            revoked_flip_resp.status(),
            actix_web::http::StatusCode::FORBIDDEN
        );

        // 5. OIG Governance Access Review Report includes audit log & entitlements
        let oig_req = test::TestRequest::get()
            .uri("/governance/access-review")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .to_request();
        let oig_resp = test::call_service(&app, oig_req).await;
        assert!(oig_resp.status().is_success());
    }

    #[actix_web::test]
    async fn test_cab_two_person_integrity_tail_risk_and_disputes() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool.clone()))
                .app_data(web::Data::new(
                    enterprise_coin_flip::handlers::AppConfig::simulator_only(),
                ))
                .service(enterprise_coin_flip::iam::issue_demo_oidc_token)
                .service(enterprise_coin_flip::handlers::flip_coin)
                .service(enterprise_coin_flip::scim::create_scim_user)
                .service(enterprise_coin_flip::scim::get_access_review)
                .service(enterprise_coin_flip::scim::dispute_superposition),
        )
        .await;

        // Provision an analyst with an inflated batch quota (150 > 100) to trigger Entropy Hoarding
        let joiner_req = test::TestRequest::post()
            .uri("/scim/v2/Users")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .set_json(serde_json::json!({
                "schemas": [
                    "urn:ietf:params:scim:schemas:core:2.0:User",
                    "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User"
                ],
                "externalId": "wd-emp-77101",
                "userName": "tailrisk.analyst",
                "active": true,
                "roles": ["Quantum-Analysts"],
                "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User": {
                    "department": "Actuarial Risk",
                    "costCenter": "CC-3020-RISK",
                    "qpuEntitled": false,
                    "maxBatchShots": 150
                }
            }))
            .to_request();
        let joiner_resp = test::call_service(&app, joiner_req).await;
        assert_eq!(joiner_resp.status(), actix_web::http::StatusCode::CREATED);
        let joiner_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(joiner_resp).await).unwrap();
        let account_id: i32 = joiner_json["id"].as_str().unwrap().parse().unwrap();

        // Seed 3 consecutive TAILS for this analyst in the ledger
        for _ in 0..3 {
            sqlx::query(
                "INSERT INTO ledger (account_id, environment, cost, result) VALUES ($1, 'Simulator', 0.0, 'TAILS')",
            )
            .bind(account_id)
            .execute(&pool)
            .await
            .unwrap();
        }

        // Issue OIDC token for tailrisk.analyst
        let tok_req = test::TestRequest::post()
            .uri("/oauth2/token")
            .set_json(serde_json::json!({
                "persona": "analyst",
                "sub": "tailrisk.analyst",
                "max_batch_shots": 150
            }))
            .to_request();
        let tok_resp = test::call_service(&app, tok_req).await;
        let tok_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(tok_resp).await).unwrap();
        let jwt = tok_json["access_token"].as_str().unwrap();

        // 1. Tail-risk enforcement blocks 4th flip after 3 consecutive TAILS without CAB sign-off
        let freeze_req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", jwt),
            ))
            .insert_header(("X-Enforce-Tail-Risk", "true"))
            .to_request();
        let freeze_resp = test::call_service(&app, freeze_req).await;
        assert_eq!(freeze_resp.status(), actix_web::http::StatusCode::FORBIDDEN);

        // 2. Self-countersigning CAB ticket violates Two-Person Integrity
        let self_cab_req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", jwt),
            ))
            .insert_header(("X-High-Stakes-Decision", "true"))
            .insert_header(("X-CAB-Ticket", "CAB-2026-0404"))
            .insert_header(("X-CAB-Countersigner", "tailrisk.analyst"))
            .to_request();
        let self_cab_resp = test::call_service(&app, self_cab_req).await;
        assert_eq!(
            self_cab_resp.status(),
            actix_web::http::StatusCode::FORBIDDEN
        );

        // 3. Distinct countersigner satisfies CAB Two-Person Integrity and unblocks flip
        let valid_cab_req = test::TestRequest::post()
            .uri("/flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", jwt),
            ))
            .insert_header(("X-High-Stakes-Decision", "true"))
            .insert_header(("X-CAB-Ticket", "CAB-2026-0404"))
            .insert_header(("X-CAB-Countersigner", "vp.actuarial"))
            .to_request();
        let valid_cab_resp = test::call_service(&app, valid_cab_req).await;
        assert!(valid_cab_resp.status().is_success());

        // 4. Filing a 50/50 superposition dispute upholds the original eigenstate with $0.00 refund
        let dispute_req = test::TestRequest::post()
            .uri("/governance/dispute-flip")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", jwt),
            ))
            .set_json(serde_json::json!({
                "contested_outcome": "TAILS",
                "grounds": "Suspected Decoherence",
                "cab_ticket": "CAB-2026-0999",
                "countersigner": "vp.actuarial"
            }))
            .to_request();
        let dispute_resp = test::call_service(&app, dispute_req).await;
        assert!(dispute_resp.status().is_success());
        let dispute_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(dispute_resp).await).unwrap();
        assert_eq!(dispute_json["ruling"], "UPHELD_ORIGINAL_EIGENSTATE");
        assert_eq!(dispute_json["refund_approved_usd"], 0.0);

        // 5. OIG Access Review surfaces Bureaucratic Findings (Entropy Hoarding)
        let oig_req = test::TestRequest::get()
            .uri("/governance/access-review")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .to_request();
        let oig_resp = test::call_service(&app, oig_req).await;
        assert!(oig_resp.status().is_success());
        let oig_body = String::from_utf8(test::read_body(oig_resp).await.to_vec()).unwrap();
        assert!(oig_body.contains("Unauthorized Entropy Hoarding"));
    }

    #[actix_web::test]
    async fn test_flip_batch_bulk_ledger_insert_and_jwt_checks() {
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool.clone()))
                .app_data(web::Data::new(
                    enterprise_coin_flip::handlers::AppConfig::simulator_only(),
                ))
                .service(enterprise_coin_flip::iam::issue_demo_oidc_token)
                .service(enterprise_coin_flip::handlers::flip_coin_batch)
                .service(enterprise_coin_flip::scim::create_scim_user),
        )
        .await;

        // Provision a dedicated user so we can assert exact bulk ledger row count
        let joiner_req = test::TestRequest::post()
            .uri("/scim/v2/Users")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                "Bearer okta-scim-secret-token-2026",
            ))
            .set_json(serde_json::json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
                "userName": "batch.verifier",
                "active": true,
                "roles": ["Quantum-Executives"],
                "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User": {
                    "department": "Verification",
                    "costCenter": "CC-9000-QA",
                    "qpuEntitled": false,
                    "maxBatchShots": 200
                }
            }))
            .to_request();
        let joiner_resp = test::call_service(&app, joiner_req).await;
        assert_eq!(joiner_resp.status(), actix_web::http::StatusCode::CREATED);
        let joiner_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(joiner_resp).await).unwrap();
        let account_id: i32 = joiner_json["id"].as_str().unwrap().parse().unwrap();

        let before_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ledger WHERE account_id = $1")
                .bind(account_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        let tok_req = test::TestRequest::post()
            .uri("/oauth2/token")
            .set_json(serde_json::json!({
                "persona": "executive",
                "sub": "batch.verifier"
            }))
            .to_request();
        let tok_resp = test::call_service(&app, tok_req).await;
        let tok_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(tok_resp).await).unwrap();
        let jwt = tok_json["access_token"].as_str().unwrap().to_string();

        // Verify valid and tampered JWT error paths
        assert!(enterprise_coin_flip::iam::verify_jwt(&jwt).is_ok());
        assert!(enterprise_coin_flip::iam::verify_jwt("not.a.valid.jwt").is_err());
        let tampered = format!("{}x", &jwt[..jwt.len() - 1]);
        assert!(enterprise_coin_flip::iam::verify_jwt(&tampered).is_err());

        // Trigger a 25-shot batch and poll briefly until background bulk UNNEST insert commits
        let batch_req = test::TestRequest::post()
            .uri("/flip/batch")
            .insert_header((
                actix_web::http::header::AUTHORIZATION,
                format!("Bearer {}", jwt),
            ))
            .set_json(serde_json::json!({ "count": 25 }))
            .to_request();
        let batch_resp = test::call_service(&app, batch_req).await;
        assert_eq!(batch_resp.status(), actix_web::http::StatusCode::ACCEPTED);

        let mut inserted_count: i64 = 0;
        for _ in 0..40 {
            inserted_count =
                sqlx::query_scalar("SELECT COUNT(*) FROM ledger WHERE account_id = $1")
                    .bind(account_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            if inserted_count == before_count + 25 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(inserted_count, before_count + 25);
    }

    static LEDGER_TAMPER_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[actix_web::test]
    async fn test_asymmetric_jwks_ed25519_rs256_and_security_rejections() {
        let app = test::init_service(
            App::new()
                .service(enterprise_coin_flip::iam::issue_demo_oidc_token)
                .service(enterprise_coin_flip::iam::openid_configuration)
                .service(enterprise_coin_flip::iam::jwks_endpoint),
        )
        .await;

        // 1. /.well-known/openid-configuration advertises only asymmetric algs (EdDSA, RS256)
        let cfg_resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/.well-known/openid-configuration")
                .to_request(),
        )
        .await;
        assert!(cfg_resp.status().is_success());
        let cfg_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(cfg_resp).await).unwrap();
        let algs = cfg_json["id_token_signing_alg_values_supported"]
            .as_array()
            .unwrap();
        assert!(algs.iter().any(|v| v == "EdDSA"));
        assert!(algs.iter().any(|v| v == "RS256"));
        assert!(!algs.iter().any(|v| v == "HS256"));

        // 2. /.well-known/jwks.json publishes ONLY public keys (OKP/Ed25519 + RSA), never private components
        let jwks_resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/.well-known/jwks.json")
                .to_request(),
        )
        .await;
        assert!(jwks_resp.status().is_success());
        let jwks_bytes = test::read_body(jwks_resp).await;
        let jwks_raw: serde_json::Value = serde_json::from_slice(&jwks_bytes).unwrap();
        let keys = jwks_raw["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        for key in keys {
            // Confirm zero private key parameters are ever leaked
            for forbidden in ["d", "p", "q", "dp", "dq", "qi", "k"] {
                assert!(
                    key.get(forbidden).is_none(),
                    "JWKS must never expose private field '{}'",
                    forbidden
                );
            }
        }
        let jwks: enterprise_coin_flip::keys::JwkSet = serde_json::from_slice(&jwks_bytes).unwrap();

        // 3. Mint EdDSA token (default) and verify offline using published JWKS
        let ed_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/oauth2/token")
                .set_json(serde_json::json!({ "persona": "executive" }))
                .to_request(),
        )
        .await;
        assert!(ed_resp.status().is_success());
        let ed_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(ed_resp).await).unwrap();
        assert_eq!(ed_json["alg"], "EdDSA");
        let ed_token = ed_json["access_token"].as_str().unwrap();
        assert!(enterprise_coin_flip::iam::verify_jwt(ed_token).is_ok());
        assert!(
            enterprise_coin_flip::keys::verify_jws_with_jwks(ed_token, &jwks, Some("JWT")).is_ok()
        );

        // 4. Mint RS256 token and verify offline using published JWKS
        let rsa_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/oauth2/token")
                .set_json(serde_json::json!({ "persona": "b2b_partner", "alg": "RS256" }))
                .to_request(),
        )
        .await;
        assert!(rsa_resp.status().is_success());
        let rsa_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(rsa_resp).await).unwrap();
        assert_eq!(rsa_json["alg"], "RS256");
        let rsa_token = rsa_json["access_token"].as_str().unwrap();
        assert!(enterprise_coin_flip::iam::verify_jwt(rsa_token).is_ok());
        assert!(
            enterprise_coin_flip::keys::verify_jws_with_jwks(rsa_token, &jwks, Some("JWT")).is_ok()
        );

        // 5. Requesting HS256 or 'none' at /oauth2/token is rejected with 400
        let hs_req_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/oauth2/token")
                .set_json(serde_json::json!({ "persona": "executive", "alg": "HS256" }))
                .to_request(),
        )
        .await;
        assert_eq!(
            hs_req_resp.status(),
            actix_web::http::StatusCode::BAD_REQUEST
        );

        // 6. Forged HS256 and alg=none tokens are strictly rejected by verify_jwt
        use base64::Engine as _;
        let hs_header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"HS256","typ":"JWT","kid":"jordanlenchitz-ed25519-2026-01"}"#);
        let none_header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"none","typ":"JWT"}"#);
        let payload = ed_token.split('.').nth(1).unwrap();
        assert!(
            enterprise_coin_flip::iam::verify_jwt(&format!("{}.{}.fakesig", hs_header, payload))
                .is_err()
        );
        assert!(
            enterprise_coin_flip::iam::verify_jwt(&format!("{}.{}.fakesig", none_header, payload))
                .is_err()
        );
    }

    #[actix_web::test]
    async fn test_signed_flip_receipts_commit_reveal_and_ledger_tamper_detection() {
        let _guard = LEDGER_TAMPER_TEST_LOCK.lock().await;
        let pool = get_test_pool().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(pool.clone()))
                .app_data(web::Data::new(
                    enterprise_coin_flip::handlers::AppConfig::simulator_only(),
                ))
                .service(enterprise_coin_flip::iam::issue_demo_oidc_token)
                .service(enterprise_coin_flip::iam::jwks_endpoint)
                .service(enterprise_coin_flip::handlers::flip_coin)
                .service(enterprise_coin_flip::ledger::verify_ledger_endpoint)
                .service(enterprise_coin_flip::receipts::verify_receipt_endpoint),
        )
        .await;

        // Mint an RS256 executive token to exercise RS256 Bearer auth end-to-end
        let tok_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/oauth2/token")
                .set_json(serde_json::json!({ "persona": "executive", "alg": "RS256" }))
                .to_request(),
        )
        .await;
        assert!(tok_resp.status().is_success());
        let tok_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(tok_resp).await).unwrap();
        let jwt = tok_json["access_token"].as_str().unwrap();

        // 1. Execute flip with commit-reveal client nonce and default EdDSA receipt
        let flip_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/flip")
                .insert_header((
                    actix_web::http::header::AUTHORIZATION,
                    format!("Bearer {}", jwt),
                ))
                .insert_header(("X-Client-Nonce", "partner-audit-nonce-2026-alpha"))
                .to_request(),
        )
        .await;
        assert!(flip_resp.status().is_success());
        let flip_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(flip_resp).await).unwrap();
        let receipt_token = flip_json["receipt"]["token"].as_str().unwrap().to_string();
        let ledger_id = flip_json["receipt"]["ledger_id"].as_i64().unwrap() as i32;
        let original_result = flip_json["result"].as_str().unwrap().to_string();
        assert_eq!(flip_json["receipt"]["alg"], "EdDSA");
        assert_eq!(
            flip_json["receipt"]["client_nonce"],
            "partner-audit-nonce-2026-alpha"
        );
        assert!(flip_json["receipt"]["commitment_hash"].is_string());

        // 2. Also test requesting an RS256 receipt via X-Receipt-Alg
        let rs_flip_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/flip")
                .insert_header((
                    actix_web::http::header::AUTHORIZATION,
                    format!("Bearer {}", jwt),
                ))
                .insert_header(("X-Receipt-Alg", "RS256"))
                .to_request(),
        )
        .await;
        assert!(rs_flip_resp.status().is_success());
        let rs_flip_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(rs_flip_resp).await).unwrap();
        let rs_receipt_token = rs_flip_json["receipt"]["token"].as_str().unwrap();
        assert_eq!(rs_flip_json["receipt"]["alg"], "RS256");

        // 3. Cross-context safety: a signed flip receipt MUST NOT be accepted as an OIDC Bearer token
        assert!(enterprise_coin_flip::iam::verify_jwt(&receipt_token).is_err());

        // 4. Verify both EdDSA and RS256 receipts via POST /verify-receipt
        for tok in [receipt_token.as_str(), rs_receipt_token] {
            let v_resp = test::call_service(
                &app,
                test::TestRequest::post()
                    .uri("/verify-receipt")
                    .set_json(serde_json::json!({ "receipt": tok }))
                    .to_request(),
            )
            .await;
            assert!(v_resp.status().is_success());
            let v_json: serde_json::Value =
                serde_json::from_slice(&test::read_body(v_resp).await).unwrap();
            assert_eq!(v_json["valid"], true);
            assert_eq!(v_json["signature_verified"], true);
            assert_eq!(v_json["ledger_anchored"], true);
        }

        // 5. Verify tampered receipt signature is rejected (400)
        let bad_receipt = format!("{}Z", &receipt_token[..receipt_token.len() - 1]);
        let bad_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/verify-receipt")
                .set_json(serde_json::json!({ "receipt": bad_receipt }))
                .to_request(),
        )
        .await;
        assert_eq!(bad_resp.status(), actix_web::http::StatusCode::BAD_REQUEST);

        // 6. Verify entire ledger + iam_audit_log chain is intact via GET /ledger/verify
        let chain_resp = test::call_service(
            &app,
            test::TestRequest::get().uri("/ledger/verify").to_request(),
        )
        .await;
        assert!(chain_resp.status().is_success());
        let chain_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(chain_resp).await).unwrap();
        assert_eq!(chain_json["status"], "VERIFIED");
        assert_eq!(chain_json["ledger"]["valid"], true);
        assert_eq!(chain_json["iam_audit_log"]["valid"], true);

        // 7. Simulate insider DB tamper: silently flip HEADS <-> TAILS directly in PostgreSQL
        let forged_result = if original_result == "HEADS" {
            "TAILS"
        } else {
            "HEADS"
        };
        sqlx::query("UPDATE ledger SET result = $1 WHERE id = $2")
            .bind(forged_result)
            .bind(ledger_id)
            .execute(&pool)
            .await
            .unwrap();

        // Both GET /ledger/verify and POST /verify-receipt MUST detect tampering (409 Conflict)
        let tampered_chain_resp = test::call_service(
            &app,
            test::TestRequest::get().uri("/ledger/verify").to_request(),
        )
        .await;
        let tampered_receipt_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/verify-receipt")
                .set_json(serde_json::json!({ "receipt": receipt_token }))
                .to_request(),
        )
        .await;

        // Always restore the row immediately so the shared DB remains clean for other tests
        sqlx::query("UPDATE ledger SET result = $1 WHERE id = $2")
            .bind(&original_result)
            .bind(ledger_id)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(
            tampered_chain_resp.status(),
            actix_web::http::StatusCode::CONFLICT
        );
        let tampered_chain_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(tampered_chain_resp).await).unwrap();
        assert_eq!(tampered_chain_json["status"], "TAMPER_DETECTED");
        assert_eq!(tampered_chain_json["ledger"]["valid"], false);

        assert_eq!(
            tampered_receipt_resp.status(),
            actix_web::http::StatusCode::CONFLICT
        );
        let tampered_receipt_json: serde_json::Value =
            serde_json::from_slice(&test::read_body(tampered_receipt_resp).await).unwrap();
        assert_eq!(tampered_receipt_json["valid"], false);
        assert_eq!(tampered_receipt_json["signature_verified"], true);
        assert_eq!(tampered_receipt_json["ledger_anchored"], false);
    }

    #[actix_web::test]
    async fn test_compliance_matrix_meta_endpoint() {
        let app = test::init_service(
            App::new().service(enterprise_coin_flip::audit::compliance_matrix_endpoint),
        )
        .await;
        let req = test::TestRequest::get()
            .uri("/meta/compliance-matrix")
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());
        assert_eq!(
            resp.headers()
                .get("X-Memory-Safety")
                .and_then(|v| v.to_str().ok()),
            Some("forbid(unsafe_code)")
        );

        let body: serde_json::Value = serde_json::from_slice(&test::read_body(resp).await).unwrap();
        assert_eq!(body["memory_safety"], "#![forbid(unsafe_code)]");
        assert_eq!(body["rust_edition"], "2024");
        assert_eq!(body["total_audited_endpoints"], 5);

        let paths: Vec<&str> = body["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(paths.contains(&"/flip"));
        assert!(paths.contains(&"/flip/batch"));
        assert!(paths.contains(&"/verify-receipt"));
        assert!(paths.contains(&"/ledger/verify"));
        assert!(paths.contains(&"/governance/dispute-flip"));
    }
}
