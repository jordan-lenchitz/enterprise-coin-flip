use actix_web::{
    HttpRequest, HttpResponse, Responder, ResponseError, get, http::StatusCode, http::header, post,
    web,
};
use base64::Engine as _;
use prometheus::{IntCounterVec, register_int_counter_vec};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::env;
use std::error::Error;
use std::fmt;
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;
use tracing::{info, instrument, warn};

use crate::crypto::sha257sum_digest;
use crate::keys::{
    JWT_TYP_ACCESS_TOKEN, JWT_TYP_FLIP_RECEIPT, JwkSet, KeyError, KeyRing, SigningAlg,
    verify_jws_with_jwks,
};

pub static IAM_AUTHN_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "iam_authn_requests_total",
        "Total authentication attempts by method, identity provider issuer, and outcome",
        &["method", "issuer", "outcome"]
    )
    .unwrap()
});
pub static IAM_AUTHZ_DECISIONS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "iam_authz_decisions_total",
        "Total RBAC and ABAC authorization policy decisions",
        &["policy_layer", "decision", "reason"]
    )
    .unwrap()
});
pub static SCIM_EVENTS_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "scim_provisioning_events_total",
        "Total SCIM 2.0 lifecycle management provisioning events (Joiner, Mover, Leaver)",
        &["operation", "lifecycle_stage"]
    )
    .unwrap()
});
pub static OIG_CERTIFICATIONS_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "governance_certifications_total",
        "Total Okta Identity Governance (OIG) access review certification decisions",
        &["decision"]
    )
    .unwrap()
});

pub const DEFAULT_OKTA_ISSUER: &str = "https://jordanlenchitz.okta.com/oauth2/default";
pub const DEFAULT_AUTH0_ISSUER: &str = "https://identity.jordanlenchitz.com/";
pub const DEFAULT_LOCAL_ISSUER: &str = "http://localhost:8080/oauth2/default";
pub const DEFAULT_AUDIENCE: &str = "api://quantum-coin-flip";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcClaims {
    pub sub: String,
    pub iss: String,
    pub aud: String,
    pub exp: u64,
    pub iat: u64,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub scp: Vec<String>,
    #[serde(default)]
    pub amr: Vec<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub cost_center: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub qpu_entitled: Option<bool>,
    #[serde(default)]
    pub max_batch_shots: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthenticatedPrincipal {
    pub account_id: i32,
    pub username: String,
    pub email: String,
    pub auth_method: String,
    pub issuer: String,
    pub roles: Vec<String>,
    pub scopes: Vec<String>,
    pub amr: Vec<String>,
    pub department: String,
    pub cost_center: String,
    pub org_id: Option<String>,
    pub qpu_entitled: bool,
    pub max_batch_shots: usize,
    pub webhook_url: String,
}

impl AuthenticatedPrincipal {
    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r.eq_ignore_ascii_case(role))
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s.eq_ignore_ascii_case(scope))
    }

    pub fn has_mfa(&self) -> bool {
        self.auth_method == "basic-breakglass"
            || self.amr.iter().any(|m| {
                m.eq_ignore_ascii_case("mfa")
                    || m.eq_ignore_ascii_case("otp")
                    || m.eq_ignore_ascii_case("hwk")
                    || m.eq_ignore_ascii_case("webauthn")
                    || m.eq_ignore_ascii_case("push")
            })
    }
}

/// Structured errors produced while validating OIDC JWTs and remote JWKS.
#[derive(Debug)]
pub enum JwtError {
    Key(KeyError),
    InvalidClaims(String),
    Expired,
    UntrustedIssuer(String),
    InvalidAudience {
        found: String,
        expected: &'static str,
    },
    InvalidTyp(String),
    RemoteJwksFetch(String),
}

impl fmt::Display for JwtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(e) => write!(f, "{e}"),
            Self::InvalidClaims(e) => write!(f, "Invalid OIDC claims schema: {e}"),
            Self::Expired => f.write_str("OIDC access token has expired (exp <= now)"),
            Self::UntrustedIssuer(iss) => write!(f, "Untrusted OIDC issuer: {iss}"),
            Self::InvalidAudience { found, expected } => {
                write!(f, "Invalid OIDC audience '{found}'; expected '{expected}'")
            }
            Self::InvalidTyp(typ) => {
                write!(
                    f,
                    "Invalid JWT 'typ' header '{typ}'; expected 'JWT' or 'at+jwt'"
                )
            }
            Self::RemoteJwksFetch(e) => f.write_str(e),
        }
    }
}

impl Error for JwtError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Key(e) => Some(e),
            _ => None,
        }
    }
}

impl From<KeyError> for JwtError {
    fn from(err: KeyError) -> Self {
        Self::Key(err)
    }
}

/// Authorized execution tier, making the illegal state `(denied, allow_hardware_qpu = true)`
/// unrepresentable at the type level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionTier {
    HardwareQpu { cost_center: String },
    SimulatorOnly,
}

impl ExecutionTier {
    #[inline]
    #[must_use]
    pub const fn allow_hardware_qpu(&self) -> bool {
        matches!(self, Self::HardwareQpu { .. })
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::HardwareQpu { cost_center } => {
                format!("Hardware-QPU-Authorized (cost_center={cost_center})")
            }
            Self::SimulatorOnly => "Simulator-Only (ABAC Cost-Control Tier)".to_string(),
        }
    }
}

/// Algebraic RBAC + ABAC + CAB authorization decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow {
        tier: ExecutionTier,
        effective_max_batch: usize,
    },
    Deny {
        policy_tier: &'static str,
        reason: String,
        effective_max_batch: usize,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct PolicyEvaluation {
    pub allowed: bool,
    pub allow_hardware_qpu: bool,
    pub policy_tier: String,
    pub decision_reason: String,
    pub effective_max_batch: usize,
}

impl From<PolicyDecision> for PolicyEvaluation {
    fn from(decision: PolicyDecision) -> Self {
        match decision {
            PolicyDecision::Allow {
                tier,
                effective_max_batch,
            } => Self {
                allowed: true,
                allow_hardware_qpu: tier.allow_hardware_qpu(),
                policy_tier: tier.label(),
                decision_reason: "Authorized via Hybrid RBAC+ABAC policy engine".to_string(),
                effective_max_batch,
            },
            PolicyDecision::Deny {
                policy_tier,
                reason,
                effective_max_batch,
            } => Self {
                allowed: false,
                allow_hardware_qpu: false,
                policy_tier: policy_tier.to_string(),
                decision_reason: reason,
                effective_max_batch,
            },
        }
    }
}

fn custom_oidc_issuer() -> &'static str {
    static ISSUER: OnceLock<String> = OnceLock::new();
    ISSUER.get_or_init(|| env::var("OIDC_ISSUER_URI").unwrap_or_default())
}

fn remote_jwks_uri() -> &'static str {
    static URI: OnceLock<String> = OnceLock::new();
    URI.get_or_init(|| env::var("OIDC_JWKS_URI").unwrap_or_default())
}

struct CachedJwks {
    jwks: JwkSet,
    fetched_at: Instant,
}

fn remote_jwks_cache() -> &'static RwLock<Option<CachedJwks>> {
    static CACHE: OnceLock<RwLock<Option<CachedJwks>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

fn jwks_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

async fn fetch_remote_jwks(uri: &str) -> Result<JwkSet, JwtError> {
    const TTL: Duration = Duration::from_secs(300);

    {
        let guard = remote_jwks_cache().read().await;
        if let Some(cached) = guard.as_ref()
            && cached.fetched_at.elapsed() < TTL
        {
            return Ok(cached.jwks.clone());
        }
    }

    let resp = jwks_http_client().get(uri).send().await.map_err(|e| {
        JwtError::RemoteJwksFetch(format!("Failed to fetch remote JWKS from '{uri}': {e}"))
    })?;

    let jwks: JwkSet = resp
        .json()
        .await
        .map_err(|e| JwtError::RemoteJwksFetch(format!("Failed to parse remote JWKS JSON: {e}")))?;

    let mut guard = remote_jwks_cache().write().await;
    *guard = Some(CachedJwks {
        jwks: jwks.clone(),
        fetched_at: Instant::now(),
    });
    Ok(jwks)
}

/// Mints an asymmetric OIDC access token signed with Ed25519 (`EdDSA`) by default.
pub fn mint_jwt(claims: &OidcClaims) -> String {
    mint_jwt_with_alg(claims, SigningAlg::EdDsa)
}

/// Mints an asymmetric OIDC access token signed with the specified algorithm (`EdDSA` or `RS256`).
pub fn mint_jwt_with_alg(claims: &OidcClaims, alg: SigningAlg) -> String {
    let claims_bytes = serde_json::to_vec(claims).expect("OidcClaims serialization failed");
    KeyRing::global()
        .sign_jws(alg, JWT_TYP_ACCESS_TOKEN, &claims_bytes)
        .expect("Asymmetric JWT signing failed")
}

fn validate_oidc_claims(payload_bytes: &[u8]) -> Result<OidcClaims, JwtError> {
    let claims: OidcClaims = serde_json::from_slice(payload_bytes)
        .map_err(|e| JwtError::InvalidClaims(e.to_string()))?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    if claims.exp <= now {
        return Err(JwtError::Expired);
    }

    let custom_issuer = custom_oidc_issuer();
    let trusted_issuers = [
        DEFAULT_OKTA_ISSUER,
        DEFAULT_AUTH0_ISSUER,
        DEFAULT_LOCAL_ISSUER,
        custom_issuer,
    ];
    if !trusted_issuers
        .iter()
        .any(|&iss| !iss.is_empty() && iss == claims.iss)
    {
        return Err(JwtError::UntrustedIssuer(claims.iss));
    }

    if claims.aud != DEFAULT_AUDIENCE {
        return Err(JwtError::InvalidAudience {
            found: claims.aud,
            expected: DEFAULT_AUDIENCE,
        });
    }

    Ok(claims)
}

fn validate_jwt_header_and_claims(
    header: &crate::keys::JwsHeader,
    payload_bytes: &[u8],
) -> Result<OidcClaims, JwtError> {
    // Reject flip receipts or other non-access-token JWS payloads to prevent cross-context confusion.
    if let Some(typ) = header.typ.as_deref()
        && (typ.eq_ignore_ascii_case(JWT_TYP_FLIP_RECEIPT)
            || (!typ.eq_ignore_ascii_case(JWT_TYP_ACCESS_TOKEN)
                && !typ.eq_ignore_ascii_case("at+jwt")))
    {
        return Err(JwtError::InvalidTyp(typ.to_string()));
    }

    validate_oidc_claims(payload_bytes)
}

fn verify_jwt_with_jwks(token: &str, jwks: &JwkSet) -> Result<OidcClaims, JwtError> {
    let (header, payload_bytes) = verify_jws_with_jwks(token, jwks, None)?;
    validate_jwt_header_and_claims(&header, &payload_bytes)
}

/// Verifies an asymmetric (`EdDSA` or `RS256`) OIDC JWT against the local keyring.
/// Symmetric `HS256` and `alg: "none"` tokens are strictly rejected.
pub fn verify_jwt(token: &str) -> Result<OidcClaims, JwtError> {
    let (header, payload_bytes) = KeyRing::global().verify_jws(token, None)?;
    validate_jwt_header_and_claims(&header, &payload_bytes)
}

/// Verifies an OIDC JWT against the local keyring first, falling back to `OIDC_JWKS_URI` if configured.
pub async fn verify_jwt_async(token: &str) -> Result<OidcClaims, JwtError> {
    match verify_jwt(token) {
        Ok(claims) => Ok(claims),
        Err(local_err) => {
            let remote_uri = remote_jwks_uri();
            if remote_uri.is_empty() {
                return Err(local_err);
            }
            let remote_jwks = fetch_remote_jwks(remote_uri).await?;
            verify_jwt_with_jwks(token, &remote_jwks)
        }
    }
}

#[derive(Debug)]
pub enum AuthError {
    MissingCredentials,
    InvalidCredentials(String),
    DeprovisionedAccount(String),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCredentials => f.write_str("Missing Authorization header"),
            Self::InvalidCredentials(msg) => f.write_str(msg),
            Self::DeprovisionedAccount(msg) => f.write_str(msg),
        }
    }
}

impl Error for AuthError {}

impl ResponseError for AuthError {
    fn status_code(&self) -> StatusCode {
        match self {
            Self::MissingCredentials | Self::InvalidCredentials(_) => StatusCode::UNAUTHORIZED,
            Self::DeprovisionedAccount(_) => StatusCode::FORBIDDEN,
        }
    }

    fn error_response(&self) -> HttpResponse {
        match self {
            Self::MissingCredentials | Self::InvalidCredentials(_) => {
                warn!("Unauthorized access attempt: {}", self);
                HttpResponse::Unauthorized()
                    .insert_header((
                        header::WWW_AUTHENTICATE,
                        "Bearer realm=\"okta-auth0\", Basic realm=\"enterprise-breakglass\"",
                    ))
                    .json(serde_json::json!({ "detail": "Incorrect enterprise credentials" }))
            }
            Self::DeprovisionedAccount(msg) => {
                warn!("Revoked leaver access attempt: {}", msg);
                HttpResponse::Forbidden().json(serde_json::json!({
                    "detail": msg,
                    "policy_layer": "scim_lifecycle_revocation"
                }))
            }
        }
    }
}

#[instrument(skip(req, pool))]
pub async fn resolve_principal(
    req: &HttpRequest,
    pool: &sqlx::PgPool,
) -> Result<AuthenticatedPrincipal, AuthError> {
    let auth_header = req
        .headers()
        .get(actix_web::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::MissingCredentials)?;

    if let Some(bearer_token) = auth_header.strip_prefix("Bearer ") {
        let claims = match verify_jwt_async(bearer_token.trim()).await {
            Ok(c) => c,
            Err(e) => {
                IAM_AUTHN_TOTAL
                    .with_label_values(&["oidc_bearer", "unknown", "failure"])
                    .inc();
                warn!("OIDC JWT verification failed: {}", e);
                return Err(AuthError::InvalidCredentials(e.to_string()));
            }
        };

        let row = sqlx::query(
            "SELECT id, username, email, active, department, cost_center, roles, qpu_entitled, max_batch_shots, webhook_url \
             FROM ( \
                 (SELECT 1 AS prio, id, username, email, active, department, cost_center, roles, qpu_entitled, max_batch_shots, webhook_url FROM accounts WHERE username = $1 LIMIT 1) \
                 UNION ALL \
                 (SELECT 2 AS prio, id, username, email, active, department, cost_center, roles, qpu_entitled, max_batch_shots, webhook_url FROM accounts WHERE email = $1 LIMIT 1) \
                 UNION ALL \
                 (SELECT 3 AS prio, id, username, email, active, department, cost_center, roles, qpu_entitled, max_batch_shots, webhook_url FROM accounts WHERE external_id = $1 LIMIT 1) \
             ) AS matched \
             ORDER BY prio ASC LIMIT 1",
        )
        .bind(&claims.sub)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        if let Some(r) = row {
            let active: bool = r.try_get("active").unwrap_or(true);
            let username: String = r.try_get("username").unwrap_or_else(|_| claims.sub.clone());
            if !active {
                IAM_AUTHN_TOTAL
                    .with_label_values(&["oidc_bearer", &claims.iss, "revoked_leaver"])
                    .inc();
                IAM_AUTHZ_DECISIONS
                    .with_label_values(&["scim_lifecycle", "deny", "account_deprovisioned"])
                    .inc();
                warn!(
                    "Blocked OIDC token for SCIM-deprovisioned Leaver account '{}'",
                    username
                );
                return Err(AuthError::DeprovisionedAccount(format!(
                    "Account '{}' has been deprovisioned via Okta SCIM Leaver workflow",
                    username
                )));
            }

            let db_roles: String = r.try_get("roles").unwrap_or_default();
            let mut roles: Vec<String> = db_roles
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            for g in &claims.groups {
                if !roles
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(g))
                {
                    roles.push(g.clone());
                }
            }

            let db_qpu: bool = r.try_get("qpu_entitled").unwrap_or(false);
            let qpu_entitled = claims.qpu_entitled.unwrap_or(db_qpu);

            let db_max_batch: i32 = r.try_get("max_batch_shots").unwrap_or(100);
            let max_batch_shots = claims
                .max_batch_shots
                .unwrap_or(db_max_batch.max(1) as usize);

            let department = claims
                .department
                .clone()
                .or_else(|| r.try_get::<String, _>("department").ok())
                .unwrap_or_else(|| "Unassigned".to_string());

            let cost_center = claims
                .cost_center
                .clone()
                .or_else(|| r.try_get::<String, _>("cost_center").ok())
                .unwrap_or_default();

            IAM_AUTHN_TOTAL
                .with_label_values(&["oidc_bearer", &claims.iss, "success"])
                .inc();

            return Ok(AuthenticatedPrincipal {
                account_id: r.try_get("id").unwrap_or(0),
                username,
                email: claims
                    .email
                    .or_else(|| r.try_get::<Option<String>, _>("email").ok().flatten())
                    .unwrap_or_else(|| "unknown@jordanlenchitz.com".to_string()),
                auth_method: "oidc_bearer".to_string(),
                issuer: claims.iss,
                roles,
                scopes: claims.scp,
                amr: claims.amr,
                department,
                cost_center,
                org_id: claims.org_id,
                qpu_entitled,
                max_batch_shots,
                webhook_url: r
                    .try_get::<Option<String>, _>("webhook_url")
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            });
        }

        // Federated OIDC principal without a pre-existing DB row (JIT federated evaluation)
        IAM_AUTHN_TOTAL
            .with_label_values(&["oidc_bearer", &claims.iss, "success"])
            .inc();

        let is_exec = claims
            .groups
            .iter()
            .any(|g| g.eq_ignore_ascii_case("Quantum-Executives"));
        let default_batch = if is_exec { 1000 } else { 50 };

        return Ok(AuthenticatedPrincipal {
            account_id: 1,
            username: claims.sub.clone(),
            email: claims
                .email
                .unwrap_or_else(|| format!("{}@federated.example.com", claims.sub)),
            auth_method: "oidc_bearer".to_string(),
            issuer: claims.iss,
            roles: claims.groups,
            scopes: claims.scp,
            amr: claims.amr,
            department: claims.department.unwrap_or_else(|| "Federated".to_string()),
            cost_center: claims.cost_center.unwrap_or_default(),
            org_id: claims.org_id,
            qpu_entitled: claims.qpu_entitled.unwrap_or(is_exec),
            max_batch_shots: claims.max_batch_shots.unwrap_or(default_batch),
            webhook_url: String::new(),
        });
    }

    if let Some(basic_b64) = auth_header.strip_prefix("Basic ") {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(basic_b64.trim())
            .map_err(|_| {
                AuthError::InvalidCredentials("Invalid Basic Auth base64 encoding".to_string())
            })?;
        let cred_str = String::from_utf8(decoded).map_err(|_| {
            AuthError::InvalidCredentials("Invalid Basic Auth UTF-8 string".to_string())
        })?;
        let (username, password) = cred_str.split_once(':').unwrap_or((cred_str.as_str(), ""));

        let row = sqlx::query(
            "SELECT id, password_hash, webhook_url, email, active, department, cost_center, roles, qpu_entitled, max_batch_shots, idp_issuer \
             FROM accounts WHERE username = $1",
        )
        .bind(username)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            IAM_AUTHN_TOTAL
                .with_label_values(&["basic_breakglass", "local-breakglass", "failure"])
                .inc();
            AuthError::InvalidCredentials("Unknown enterprise account".to_string())
        })?;

        let password_hash: String = row.try_get("password_hash").unwrap_or_default();
        if !sha257sum_digest(password).verify_hex(&password_hash) {
            IAM_AUTHN_TOTAL
                .with_label_values(&["basic_breakglass", "local-breakglass", "failure"])
                .inc();
            return Err(AuthError::InvalidCredentials(
                "Incorrect enterprise credentials".to_string(),
            ));
        }

        let active: bool = row.try_get("active").unwrap_or(true);
        if !active {
            IAM_AUTHN_TOTAL
                .with_label_values(&["basic_breakglass", "local-breakglass", "revoked_leaver"])
                .inc();
            IAM_AUTHZ_DECISIONS
                .with_label_values(&["scim_lifecycle", "deny", "account_deprovisioned"])
                .inc();
            return Err(AuthError::DeprovisionedAccount(format!(
                "Account '{}' has been deprovisioned via SCIM Leaver workflow",
                username
            )));
        }

        let roles_raw: String = row
            .try_get("roles")
            .unwrap_or_else(|_| "Quantum-Executives".to_string());
        let roles: Vec<String> = roles_raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        IAM_AUTHN_TOTAL
            .with_label_values(&["basic_breakglass", "local-breakglass", "success"])
            .inc();

        return Ok(AuthenticatedPrincipal {
            account_id: row.try_get("id").unwrap_or(1),
            username: username.to_string(),
            email: row
                .try_get::<Option<String>, _>("email")
                .ok()
                .flatten()
                .unwrap_or_else(|| format!("{}@jordanlenchitz.com", username)),
            auth_method: "basic-breakglass".to_string(),
            issuer: row
                .try_get::<String, _>("idp_issuer")
                .unwrap_or_else(|_| "local-breakglass".to_string()),
            roles,
            scopes: vec![
                "flip:execute".to_string(),
                "flip:batch".to_string(),
                "qpu:hardware".to_string(),
            ],
            amr: vec!["pwd".to_string(), "mfa".to_string()],
            department: row
                .try_get::<String, _>("department")
                .unwrap_or_else(|_| "Executive".to_string()),
            cost_center: row
                .try_get::<String, _>("cost_center")
                .unwrap_or_else(|_| "CC-1001-EXEC".to_string()),
            org_id: None,
            qpu_entitled: row.try_get("qpu_entitled").unwrap_or(true),
            max_batch_shots: row.try_get::<i32, _>("max_batch_shots").unwrap_or(1000) as usize,
            webhook_url: row
                .try_get::<Option<String>, _>("webhook_url")
                .ok()
                .flatten()
                .unwrap_or_default(),
        });
    }

    Err(AuthError::InvalidCredentials(
        "Unsupported Authorization scheme; expected 'Bearer <JWT>' or 'Basic <credentials>'"
            .to_string(),
    ))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CabContext {
    pub high_stakes_decision: bool,
    pub enforce_tail_risk: bool,
    pub consecutive_tails: usize,
    pub cab_ticket_id: Option<String>,
    pub cab_countersigner: Option<String>,
}

pub async fn count_consecutive_tails(pool: &sqlx::PgPool, account_id: i32) -> usize {
    let rows =
        sqlx::query("SELECT result FROM ledger WHERE account_id = $1 ORDER BY id DESC LIMIT 10")
            .bind(account_id)
            .fetch_all(pool)
            .await
            .unwrap_or_default();

    let mut streak = 0usize;
    for r in rows {
        let outcome: String = r.try_get("result").unwrap_or_default();
        if outcome.eq_ignore_ascii_case("TAILS") {
            streak += 1;
        } else {
            break;
        }
    }
    streak
}

pub async fn extract_cab_context(
    req: &HttpRequest,
    pool: &sqlx::PgPool,
    account_id: i32,
) -> CabContext {
    let high_stakes_decision = req
        .headers()
        .get("X-High-Stakes-Decision")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);

    let enforce_tail_risk = req
        .headers()
        .get("X-Enforce-Tail-Risk")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);

    let cab_ticket_id = req
        .headers()
        .get("X-CAB-Ticket")
        .or_else(|| req.headers().get("X-CAB-Ticket-ID"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let cab_countersigner = req
        .headers()
        .get("X-CAB-Countersigner")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let consecutive_tails = if enforce_tail_risk || high_stakes_decision {
        count_consecutive_tails(pool, account_id).await
    } else {
        0
    };

    CabContext {
        high_stakes_decision,
        enforce_tail_risk,
        consecutive_tails,
        cab_ticket_id,
        cab_countersigner,
    }
}

/// Evaluates Hybrid RBAC + ABAC policy for single and batch quantum flips.
pub fn evaluate_flip_policy(
    principal: &AuthenticatedPrincipal,
    requested_shots: usize,
    require_hardware_qpu: bool,
) -> PolicyEvaluation {
    evaluate_flip_policy_with_cab(
        principal,
        requested_shots,
        require_hardware_qpu,
        &CabContext::default(),
    )
}

/// Evaluates Hybrid RBAC + ABAC + Change Advisory Board (CAB) Two-Person Integrity policy,
/// returning a strongly typed [`PolicyDecision`] sum type.
pub fn decide_flip_policy(
    principal: &AuthenticatedPrincipal,
    requested_shots: usize,
    require_hardware_qpu: bool,
    cab: &CabContext,
) -> PolicyDecision {
    // 1. RBAC Role Check
    let has_exec_role = principal.has_role("Quantum-Executives");
    let has_analyst_role = principal.has_role("Quantum-Analysts");
    let has_b2b_role = principal.has_role("CIAM-B2B-Partner");

    if !has_exec_role && !has_analyst_role && !has_b2b_role {
        IAM_AUTHZ_DECISIONS
            .with_label_values(&["rbac", "deny", "missing_flip_role"])
            .inc();
        return PolicyDecision::Deny {
            policy_tier: "Denied (RBAC)",
            reason: format!(
                "RBAC Policy Deny: Principal '{}' (roles={:?}) lacks an entitled operational role (Quantum-Executives, Quantum-Analysts, or CIAM-B2B-Partner)",
                principal.username, principal.roles
            ),
            effective_max_batch: 0,
        };
    }

    // 1b. Change Advisory Board (CAB) Two-Person Integrity & Consecutive TAILS Freeze Check
    let tail_risk_triggered = cab.enforce_tail_risk && cab.consecutive_tails >= 3;
    if cab.high_stakes_decision || tail_risk_triggered {
        let Some(ticket) = cab.cab_ticket_id.as_deref() else {
            let reason = if tail_risk_triggered {
                "unhedged_tail_risk_freeze"
            } else {
                "missing_cab_change_ticket"
            };
            IAM_AUTHZ_DECISIONS
                .with_label_values(&["cab", "deny", reason])
                .inc();
            let detail = if tail_risk_triggered {
                format!(
                    "ABAC Tail-Risk Freeze: Principal '{}' has recorded {} consecutive TAILS. Further wave-function collapse is suspended pending VP / Change Advisory Board sign-off (provide X-CAB-Ticket and a distinct X-CAB-Countersigner).",
                    principal.username, cab.consecutive_tails
                )
            } else {
                format!(
                    "CAB Policy Deny: High-stakes 50/50 decision by '{}' requires an approved Change Advisory Board ticket (X-CAB-Ticket) and second-person countersignature (X-CAB-Countersigner).",
                    principal.username
                )
            };
            return PolicyDecision::Deny {
                policy_tier: if tail_risk_triggered {
                    "Suspended (Unhedged Tail-Risk Freeze)"
                } else {
                    "Denied (CAB Change Freeze)"
                },
                reason: detail,
                effective_max_batch: principal.max_batch_shots,
            };
        };

        let Some(countersigner) = cab.cab_countersigner.as_deref() else {
            IAM_AUTHZ_DECISIONS
                .with_label_values(&["cab", "deny", "missing_cab_countersigner"])
                .inc();
            return PolicyDecision::Deny {
                policy_tier: "Denied (CAB Two-Person Integrity)",
                reason: format!(
                    "CAB Policy Deny: Ticket '{}' presented by '{}' lacks a second-person countersignature header (X-CAB-Countersigner).",
                    ticket, principal.username
                ),
                effective_max_batch: principal.max_batch_shots,
            };
        };

        if countersigner.eq_ignore_ascii_case(&principal.username)
            || countersigner.eq_ignore_ascii_case(&principal.email)
        {
            IAM_AUTHZ_DECISIONS
                .with_label_values(&["cab", "deny", "two_person_integrity_violation"])
                .inc();
            return PolicyDecision::Deny {
                policy_tier: "Denied (Two-Person Integrity Violation)",
                reason: format!(
                    "CAB Two-Person Integrity Violation: Principal '{}' attempted to countersign their own Change Advisory Board ticket '{}'. Self-certification of quantum coin flips is prohibited under SOX §404.",
                    principal.username, ticket
                ),
                effective_max_batch: principal.max_batch_shots,
            };
        }
    }

    // 2. ABAC Batch Shot Limit Check
    if requested_shots > principal.max_batch_shots {
        IAM_AUTHZ_DECISIONS
            .with_label_values(&["abac", "deny", "batch_quota_exceeded"])
            .inc();
        return PolicyDecision::Deny {
            policy_tier: "Denied (ABAC Quota)",
            reason: format!(
                "ABAC Policy Deny: Requested {} shots exceeds principal '{}' max_batch_shots entitlement ({})",
                requested_shots, principal.username, principal.max_batch_shots
            ),
            effective_max_batch: principal.max_batch_shots,
        };
    }

    // 3. ABAC Hardware QPU ($12.42) Entitlement + Cost Center + Adaptive MFA Evaluation
    let has_valid_cost_center = !principal.cost_center.trim().is_empty()
        && principal.cost_center != "UNASSIGNED"
        && principal.cost_center != "NONE";
    let mfa_satisfied = if requested_shots > 1 {
        principal.has_mfa()
    } else {
        true
    };

    let allow_hardware_qpu = principal.qpu_entitled
        && has_valid_cost_center
        && mfa_satisfied
        && (has_exec_role || has_analyst_role || (has_b2b_role && principal.org_id.is_some()));

    if require_hardware_qpu && !allow_hardware_qpu {
        let deny_reason = if !principal.qpu_entitled {
            "missing_qpu_entitlement"
        } else if !has_valid_cost_center {
            "missing_cost_center_attribute"
        } else if !mfa_satisfied {
            "adaptive_mfa_step_up_required"
        } else {
            "b2b_org_id_missing"
        };

        IAM_AUTHZ_DECISIONS
            .with_label_values(&["abac", "deny", deny_reason])
            .inc();

        return PolicyDecision::Deny {
            policy_tier: "Denied (ABAC Hardware QPU Gate)",
            reason: format!(
                "ABAC Hardware QPU Gate Deny ({}): qpu_entitled={}, cost_center='{}', mfa_verified={}",
                deny_reason,
                principal.qpu_entitled,
                principal.cost_center,
                principal.has_mfa()
            ),
            effective_max_batch: principal.max_batch_shots,
        };
    }

    let tier = if allow_hardware_qpu {
        IAM_AUTHZ_DECISIONS
            .with_label_values(&["hybrid_rbac_abac", "allow", "hardware_qpu_authorized"])
            .inc();
        ExecutionTier::HardwareQpu {
            cost_center: principal.cost_center.clone(),
        }
    } else {
        IAM_AUTHZ_DECISIONS
            .with_label_values(&["hybrid_rbac_abac", "allow", "simulator_tier_only"])
            .inc();
        ExecutionTier::SimulatorOnly
    };

    PolicyDecision::Allow {
        tier,
        effective_max_batch: principal.max_batch_shots,
    }
}

/// Evaluates Hybrid RBAC + ABAC + Change Advisory Board (CAB) Two-Person Integrity policy.
pub fn evaluate_flip_policy_with_cab(
    principal: &AuthenticatedPrincipal,
    requested_shots: usize,
    require_hardware_qpu: bool,
    cab: &CabContext,
) -> PolicyEvaluation {
    decide_flip_policy(principal, requested_shots, require_hardware_qpu, cab).into()
}

pub async fn record_iam_audit_event(
    pool: &sqlx::PgPool,
    account_id: Option<i32>,
    actor: &str,
    event_type: &str,
    lifecycle_stage: &str,
    details: &str,
) {
    let _ = crate::ledger::append_audit_event(
        pool,
        account_id,
        actor,
        event_type,
        lifecycle_stage,
        details,
    )
    .await;
}

#[derive(Debug, Deserialize)]
pub struct TokenIssueRequest {
    /// Preset persona ('executive', 'analyst', 'b2b_partner', 'scim_admin', 'governance_admin') or custom subject
    #[serde(default)]
    pub persona: Option<String>,
    /// Asymmetric signing algorithm ('EdDSA' (default) or 'RS256')
    #[serde(default)]
    pub alg: Option<String>,
    #[serde(default)]
    pub sub: Option<String>,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub groups: Option<Vec<String>>,
    #[serde(default)]
    pub cost_center: Option<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub qpu_entitled: Option<bool>,
    #[serde(default)]
    pub max_batch_shots: Option<usize>,
    #[serde(default)]
    pub amr: Option<Vec<String>>,
}

#[post("/oauth2/token")]
#[instrument(skip(req))]
pub async fn issue_demo_oidc_token(req: web::Json<TokenIssueRequest>) -> impl Responder {
    let alg = match req.alg.as_deref() {
        Some(raw) => match raw.parse::<SigningAlg>() {
            Ok(a) => a,
            Err(err) => {
                return HttpResponse::BadRequest().json(serde_json::json!({
                    "detail": err.to_string()
                }));
            }
        },
        None => SigningAlg::EdDsa,
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let exp = now + 3600;

    let persona = req
        .persona
        .as_deref()
        .unwrap_or("executive")
        .to_ascii_lowercase();

    struct PersonaDefaults {
        sub: &'static str,
        iss: &'static str,
        groups: &'static [&'static str],
        scp: &'static [&'static str],
        amr: &'static [&'static str],
        dept: &'static str,
        cc: &'static str,
        org: Option<&'static str>,
        qpu: bool,
        batch: usize,
    }

    let defaults = match persona.as_str() {
        "analyst" => PersonaDefaults {
            sub: "analyst.actuarial",
            iss: DEFAULT_OKTA_ISSUER,
            groups: &["Quantum-Analysts"],
            scp: &["flip:execute", "flip:batch"],
            amr: &["pwd"],
            dept: "Actuarial Science",
            cc: "",
            org: None,
            qpu: false,
            batch: 50,
        },
        "b2b_partner" => PersonaDefaults {
            sub: "partner.reinsurance",
            iss: DEFAULT_AUTH0_ISSUER,
            groups: &["CIAM-B2B-Partner"],
            scp: &["flip:execute", "flip:batch"],
            amr: &["pwd", "mfa"],
            dept: "External Reinsurance Partner",
            cc: "CC-8800-B2B",
            org: Some("org_jordanlenchitz_reinsure_01"),
            qpu: true,
            batch: 250,
        },
        "scim_admin" => PersonaDefaults {
            sub: "okta.lifecycle.worker",
            iss: DEFAULT_OKTA_ISSUER,
            groups: &["SCIM-Provisioner", "IAM-Governance-Admins"],
            scp: &["scim:manage", "governance:review"],
            amr: &["hwk", "mfa"],
            dept: "Identity & Access Management",
            cc: "CC-4010-IAM",
            org: None,
            qpu: false,
            batch: 10,
        },
        _ => PersonaDefaults {
            sub: "ceo",
            iss: DEFAULT_OKTA_ISSUER,
            groups: &["Quantum-Executives", "IAM-Governance-Admins"],
            scp: &[
                "flip:execute",
                "flip:batch",
                "qpu:hardware",
                "governance:review",
            ],
            amr: &["pwd", "mfa", "hwk"],
            dept: "Executive Leadership",
            cc: "CC-1001-EXEC",
            org: None,
            qpu: true,
            batch: 1000,
        },
    };

    let sub = req.sub.clone().unwrap_or_else(|| defaults.sub.to_string());
    let iss = req
        .issuer
        .clone()
        .unwrap_or_else(|| defaults.iss.to_string());
    let groups = req
        .groups
        .clone()
        .unwrap_or_else(|| defaults.groups.iter().map(|s| (*s).to_string()).collect());
    let cost_center = req.cost_center.clone().or_else(|| {
        if defaults.cc.is_empty() {
            None
        } else {
            Some(defaults.cc.to_string())
        }
    });

    let claims = OidcClaims {
        sub: sub.clone(),
        iss,
        aud: DEFAULT_AUDIENCE.to_string(),
        exp,
        iat: now,
        email: Some(format!("{}@jordanlenchitz.com", sub)),
        groups,
        scp: defaults.scp.iter().map(|s| (*s).to_string()).collect(),
        amr: req
            .amr
            .clone()
            .unwrap_or_else(|| defaults.amr.iter().map(|s| (*s).to_string()).collect()),
        department: Some(
            req.department
                .clone()
                .unwrap_or_else(|| defaults.dept.to_string()),
        ),
        cost_center,
        org_id: req
            .org_id
            .clone()
            .or_else(|| defaults.org.map(|s| s.to_string())),
        qpu_entitled: Some(req.qpu_entitled.unwrap_or(defaults.qpu)),
        max_batch_shots: Some(req.max_batch_shots.unwrap_or(defaults.batch)),
    };

    let token = mint_jwt_with_alg(&claims, alg);
    let kid = KeyRing::global().kid_for(alg);
    info!(
        "Issued asymmetric {} OIDC Bearer token for sub='{}', issuer='{}', persona='{}', kid='{}'",
        alg.as_str(),
        claims.sub,
        claims.iss,
        persona,
        kid
    );

    HttpResponse::Ok().json(serde_json::json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": 3600,
        "alg": alg.as_str(),
        "kid": kid,
        "issuer": claims.iss,
        "claims": claims
    }))
}

#[get("/.well-known/openid-configuration")]
pub async fn openid_configuration() -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({
        "issuer": DEFAULT_OKTA_ISSUER,
        "supported_issuers": [
            DEFAULT_OKTA_ISSUER,
            DEFAULT_AUTH0_ISSUER,
            DEFAULT_LOCAL_ISSUER
        ],
        "token_endpoint": "/oauth2/token",
        "jwks_uri": "/.well-known/jwks.json",
        "receipt_verification_endpoint": "/verify-receipt",
        "ledger_verification_endpoint": "/ledger/verify",
        "response_types_supported": ["token", "id_token"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA", "RS256"],
        "scopes_supported": [
            "openid",
            "profile",
            "email",
            "flip:execute",
            "flip:batch",
            "qpu:hardware",
            "scim:manage",
            "governance:review"
        ],
        "claims_supported": [
            "sub",
            "iss",
            "aud",
            "exp",
            "iat",
            "email",
            "groups",
            "scp",
            "amr",
            "department",
            "cost_center",
            "org_id",
            "qpu_entitled",
            "max_batch_shots"
        ]
    }))
}

#[get("/.well-known/jwks.json")]
pub async fn jwks_endpoint() -> impl Responder {
    HttpResponse::Ok().json(KeyRing::global().jwks_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{App, test as actix_test};

    fn make_principal() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            account_id: 1,
            username: "ceo".to_string(),
            email: "ceo@jordanlenchitz.com".to_string(),
            roles: vec!["Quantum-Executives".to_string()],
            scopes: vec!["flip:execute".to_string()],
            amr: vec!["pwd".to_string(), "mfa".to_string()],
            department: "Executive".to_string(),
            cost_center: "CC-1001-EXEC".to_string(),
            org_id: None,
            qpu_entitled: true,
            max_batch_shots: 100,
            auth_method: "oidc_jwt".to_string(),
            issuer: DEFAULT_OKTA_ISSUER.to_string(),
            webhook_url: String::new(),
        }
    }

    fn make_valid_claims() -> OidcClaims {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        OidcClaims {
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
            max_batch_shots: Some(100),
        }
    }

    #[test]
    fn test_jwt_and_auth_error_display_and_responses() {
        let jwt_errs = [
            JwtError::from(KeyError::MalformedJws("bad")),
            JwtError::InvalidClaims("missing sub".to_string()),
            JwtError::Expired,
            JwtError::UntrustedIssuer("https://evil.example".to_string()),
            JwtError::InvalidAudience {
                found: "wrong".to_string(),
                expected: DEFAULT_AUDIENCE,
            },
            JwtError::InvalidTyp("weird+jwt".to_string()),
            JwtError::RemoteJwksFetch("timeout".to_string()),
        ];
        assert!(jwt_errs[0].source().is_some());
        for err in &jwt_errs[1..] {
            assert!(err.source().is_none());
        }
        for err in &jwt_errs {
            assert!(!err.to_string().is_empty());
        }

        let auth_missing = AuthError::MissingCredentials;
        assert_eq!(auth_missing.status_code(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            auth_missing.error_response().status(),
            StatusCode::UNAUTHORIZED
        );

        let auth_invalid = AuthError::InvalidCredentials("bad token".to_string());
        assert_eq!(auth_invalid.status_code(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            auth_invalid.error_response().status(),
            StatusCode::UNAUTHORIZED
        );

        let auth_revoked = AuthError::DeprovisionedAccount("leaver".to_string());
        assert_eq!(auth_revoked.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(
            auth_revoked.error_response().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(auth_revoked.to_string(), "leaver");
    }

    #[test]
    fn test_decide_flip_policy_all_branches() {
        // Missing RBAC role
        let mut no_role = make_principal();
        no_role.roles = vec!["Guest".to_string()];
        let eval = evaluate_flip_policy(&no_role, 1, false);
        assert!(!eval.allowed);
        assert!(!eval.allow_hardware_qpu);

        // CAB high-stakes missing ticket
        let exec = make_principal();
        let cab_no_ticket = CabContext {
            high_stakes_decision: true,
            ..CabContext::default()
        };
        assert!(matches!(
            decide_flip_policy(&exec, 1, false, &cab_no_ticket),
            PolicyDecision::Deny {
                policy_tier: "Denied (CAB Change Freeze)",
                ..
            }
        ));

        // Tail-risk freeze missing ticket
        let cab_tail_risk = CabContext {
            enforce_tail_risk: true,
            consecutive_tails: 3,
            ..CabContext::default()
        };
        assert!(matches!(
            decide_flip_policy(&exec, 1, false, &cab_tail_risk),
            PolicyDecision::Deny {
                policy_tier: "Suspended (Unhedged Tail-Risk Freeze)",
                ..
            }
        ));

        // CAB missing countersigner
        let cab_no_cs = CabContext {
            high_stakes_decision: true,
            cab_ticket_id: Some("CHG-1".to_string()),
            ..CabContext::default()
        };
        assert!(matches!(
            decide_flip_policy(&exec, 1, false, &cab_no_cs),
            PolicyDecision::Deny {
                policy_tier: "Denied (CAB Two-Person Integrity)",
                ..
            }
        ));

        // CAB self-countersign (username & email)
        for self_cs in ["ceo", "CEO@jordanlenchitz.com"] {
            let cab_self = CabContext {
                high_stakes_decision: true,
                cab_ticket_id: Some("CHG-1".to_string()),
                cab_countersigner: Some(self_cs.to_string()),
                ..CabContext::default()
            };
            assert!(matches!(
                decide_flip_policy(&exec, 1, false, &cab_self),
                PolicyDecision::Deny {
                    policy_tier: "Denied (Two-Person Integrity Violation)",
                    ..
                }
            ));
        }

        // Batch quota exceeded
        assert!(matches!(
            decide_flip_policy(&exec, 500, false, &CabContext::default()),
            PolicyDecision::Deny {
                policy_tier: "Denied (ABAC Quota)",
                ..
            }
        ));

        // Hardware QPU gate denials: missing entitlement, cost center, MFA, b2b org_id
        let mut no_qpu = make_principal();
        no_qpu.qpu_entitled = false;
        assert!(matches!(
            decide_flip_policy(&no_qpu, 1, true, &CabContext::default()),
            PolicyDecision::Deny {
                policy_tier: "Denied (ABAC Hardware QPU Gate)",
                ..
            }
        ));
        // Without require_hardware_qpu it falls back to SimulatorOnly
        let sim_eval = evaluate_flip_policy(&no_qpu, 1, false);
        assert!(sim_eval.allowed);
        assert!(!sim_eval.allow_hardware_qpu);

        let mut no_cc = make_principal();
        no_cc.cost_center = "UNASSIGNED".to_string();
        assert!(matches!(
            decide_flip_policy(&no_cc, 1, true, &CabContext::default()),
            PolicyDecision::Deny { .. }
        ));

        let mut no_mfa = make_principal();
        no_mfa.amr = vec!["pwd".to_string()];
        assert!(matches!(
            decide_flip_policy(&no_mfa, 5, true, &CabContext::default()),
            PolicyDecision::Deny { .. }
        ));

        let mut b2b_no_org = make_principal();
        b2b_no_org.roles = vec!["CIAM-B2B-Partner".to_string()];
        b2b_no_org.org_id = None;
        assert!(matches!(
            decide_flip_policy(&b2b_no_org, 1, true, &CabContext::default()),
            PolicyDecision::Deny { .. }
        ));

        // Allowed HardwareQpu
        let ok_eval = evaluate_flip_policy(&exec, 1, true);
        assert!(ok_eval.allowed);
        assert!(ok_eval.allow_hardware_qpu);
        assert!(ok_eval.policy_tier.contains("CC-1001-EXEC"));
    }

    #[test]
    fn test_jwt_claims_and_header_validation_errors() {
        assert!(matches!(
            validate_oidc_claims(b"not-json"),
            Err(JwtError::InvalidClaims(_))
        ));

        let mut expired = make_valid_claims();
        expired.exp = 1;
        assert!(matches!(
            validate_oidc_claims(&serde_json::to_vec(&expired).unwrap()),
            Err(JwtError::Expired)
        ));

        let mut bad_iss = make_valid_claims();
        bad_iss.iss = "https://untrusted.example".to_string();
        assert!(matches!(
            validate_oidc_claims(&serde_json::to_vec(&bad_iss).unwrap()),
            Err(JwtError::UntrustedIssuer(_))
        ));

        let mut bad_aud = make_valid_claims();
        bad_aud.aud = "api://other".to_string();
        assert!(matches!(
            validate_oidc_claims(&serde_json::to_vec(&bad_aud).unwrap()),
            Err(JwtError::InvalidAudience { .. })
        ));

        let valid_bytes = serde_json::to_vec(&make_valid_claims()).unwrap();
        let receipt_hdr = crate::keys::JwsHeader {
            alg: "EdDSA".to_string(),
            typ: Some(JWT_TYP_FLIP_RECEIPT.to_string()),
            kid: None,
        };
        assert!(matches!(
            validate_jwt_header_and_claims(&receipt_hdr, &valid_bytes),
            Err(JwtError::InvalidTyp(_))
        ));

        let at_hdr = crate::keys::JwsHeader {
            alg: "EdDSA".to_string(),
            typ: Some("at+jwt".to_string()),
            kid: None,
        };
        assert!(validate_jwt_header_and_claims(&at_hdr, &valid_bytes).is_ok());

        let tok = mint_jwt(&make_valid_claims());
        assert!(verify_jwt(&tok).is_ok());
        assert!(verify_jwt_with_jwks(&tok, KeyRing::global().jwks_ref()).is_ok());
    }

    #[actix_web::test]
    async fn test_oidc_token_personas_discovery_and_jwks_endpoints() {
        let app = actix_test::init_service(
            App::new()
                .service(issue_demo_oidc_token)
                .service(openid_configuration)
                .service(jwks_endpoint),
        )
        .await;

        for persona in ["executive", "analyst", "b2b_partner", "scim_admin"] {
            let req = actix_test::TestRequest::post()
                .uri("/oauth2/token")
                .set_json(serde_json::json!({ "persona": persona }))
                .to_request();
            let resp = actix_test::call_service(&app, req).await;
            assert_eq!(resp.status(), StatusCode::OK);
        }

        // Invalid alg returns 400
        let bad_alg_req = actix_test::TestRequest::post()
            .uri("/oauth2/token")
            .set_json(serde_json::json!({ "persona": "executive", "alg": "HS256" }))
            .to_request();
        let bad_alg_resp = actix_test::call_service(&app, bad_alg_req).await;
        assert_eq!(bad_alg_resp.status(), StatusCode::BAD_REQUEST);

        let disc_resp = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/.well-known/openid-configuration")
                .to_request(),
        )
        .await;
        assert_eq!(disc_resp.status(), StatusCode::OK);

        let jwks_resp = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/.well-known/jwks.json")
                .to_request(),
        )
        .await;
        assert_eq!(jwks_resp.status(), StatusCode::OK);

        // verify_jwt_async returns error for invalid token when remote JWKS URI is unset
        assert!(verify_jwt_async("not.a.jwt").await.is_err());
    }

    proptest::proptest! {
        #[test]
        fn prop_verify_jwt_never_panics(token in ".*") {
            let _ = verify_jwt(&token);
        }
    }
}
