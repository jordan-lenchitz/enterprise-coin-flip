use actix_web::{HttpRequest, HttpResponse, Responder, get, post, web};
use actix_web_httpauth::extractors::basic::BasicAuth;
use prometheus::{
    Encoder, IntCounter, IntCounterVec, TextEncoder, register_int_counter, register_int_counter_vec,
};
use serde::Serialize;
use sqlx::Row;
use std::env;
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;
use tracing::{error, info, instrument, warn};

use crate::crypto::sha257sum_digest;
use crate::iam::{self, AuthError, PolicyDecision};
use crate::keys::{KeyRing, SigningAlg};
use crate::ledger;
use crate::quantum_simulator::{self, CoinOutcome};
use crate::receipts::{self, FlipReceipt};

const ENV_SIMULATOR: &str = "Pure-Rust Fallback State Vector Simulator";
const ENV_IONQ_QPU: &str = "IonQ Forte Physical QPU ($25.79 Flat Fee)";
const ENV_TIMEOUT_FALLBACK: &str = "Timeout/Fallback Simulator";
const IONQ_JOBS_URL: &str = "https://api.ionq.co/v0.4/jobs";
const IONQ_QPU_BACKEND: &str = "qpu.forte-1";
const IONQ_QPU_FLAT_FEE_USD: f64 = 25.79;

pub static FLIP_REQUESTS: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!("flip_requests_total", "Total number of coin flip requests").unwrap()
});
pub static FLIP_SUCCESSES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "flip_successes_total",
        "Total number of successful coin flips",
        &["environment"]
    )
    .unwrap()
});
pub static SIMULATOR_RUNS: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "simulator_runs_total",
        "Total number of local simulator runs"
    )
    .unwrap()
});

#[derive(Debug, Clone, Default)]
pub struct AppConfig {
    pub ionq_api_key: Option<String>,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let ionq_api_key = env::var("IONQ_API_KEY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        Self { ionq_api_key }
    }

    pub fn simulator_only() -> Self {
        Self { ionq_api_key: None }
    }

    pub fn has_ionq_key(&self) -> bool {
        self.ionq_api_key.as_deref().is_some_and(|k| !k.is_empty())
    }
}

fn resolve_ionq_key(config: Option<&web::Data<AppConfig>>) -> Option<String> {
    match config {
        Some(cfg) => cfg.ionq_api_key.clone(),
        None => AppConfig::from_env().ionq_api_key,
    }
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub async fn run_quantum_flip() -> (u8, String) {
    let key = AppConfig::from_env().ionq_api_key;
    let (bit, env) = run_quantum_flip_inner(true, key.as_deref()).await;
    (bit, env.to_string())
}

pub async fn run_quantum_flip_with_config(
    allow_hardware_qpu: bool,
    config: &AppConfig,
) -> (u8, String) {
    let (bit, env) =
        run_quantum_flip_inner(allow_hardware_qpu, config.ionq_api_key.as_deref()).await;
    (bit, env.to_string())
}

pub async fn run_quantum_flip_with_policy(allow_hardware_qpu: bool) -> (u8, String) {
    let key = AppConfig::from_env().ionq_api_key;
    let (bit, env) = run_quantum_flip_inner(allow_hardware_qpu, key.as_deref()).await;
    (bit, env.to_string())
}

fn build_ionq_v04_job_payload(name: &str, shots: usize) -> serde_json::Value {
    serde_json::json!({
        "type": "ionq.circuit.v1",
        "name": name,
        "shots": shots,
        "backend": IONQ_QPU_BACKEND,
        "settings": {
            "error_mitigation": {
                "debiasing": false
            }
        },
        "input": {
            "qubits": 1,
            "gateset": "qis",
            "circuit": [
                {"gate": "h", "target": 0}
            ]
        }
    })
}

async fn execute_ionq_v04_job(
    ionq_key: &str,
    jobs_url: &str,
    name: &str,
    shots: usize,
    poll_interval: Duration,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let client = http_client();
    let auth_header = format!("apiKey {}", ionq_key);
    let payload = build_ionq_v04_job_payload(name, shots);

    let resp = match client
        .post(jobs_url)
        .header("Authorization", &auth_header)
        .json(&payload)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            error!("IonQ v0.4 job creation returned HTTP {}", r.status());
            return None;
        }
        Err(e) => {
            error!("Failed to create IonQ job via HTTP: {}", e);
            return None;
        }
    };

    let json = match resp.json::<serde_json::Value>().await {
        Ok(j) => j,
        Err(e) => {
            error!("Failed to decode IonQ job creation response: {}", e);
            return None;
        }
    };

    let Some(id) = json["id"].as_str() else {
        error!("Invalid job creation response: {:?}", json);
        return None;
    };

    info!(
        "Job created on {}! ID: {}. Physical atoms are now being manipulated...",
        IONQ_QPU_BACKEND, id
    );
    let poll_url = format!("{}/{}", jobs_url, id);

    for _ in 0..60 {
        tokio::time::sleep(poll_interval).await;

        if let Ok(poll_resp) = client
            .get(&poll_url)
            .header("Authorization", &auth_header)
            .send()
            .await
            && poll_resp.status().is_success()
            && let Ok(poll_json) = poll_resp.json::<serde_json::Value>().await
            && let Some(status) = poll_json["status"].as_str()
        {
            if status == "completed" {
                let probs_url = format!("{}/{}/results/probabilities", jobs_url, id);
                match client
                    .get(&probs_url)
                    .header("Authorization", &auth_header)
                    .send()
                    .await
                {
                    Ok(probs_resp) if probs_resp.status().is_success() => {
                        match probs_resp.json::<serde_json::Value>().await {
                            Ok(serde_json::Value::Object(probs))
                                if probs.contains_key("0") || probs.contains_key("1") =>
                            {
                                return Some(probs);
                            }
                            Ok(other) => {
                                error!(
                                    "Invalid IonQ v0.4 probabilities payload for job {}: {:?}",
                                    id, other
                                );
                            }
                            Err(e) => {
                                error!(
                                    "Failed to parse IonQ v0.4 probabilities for job {}: {}",
                                    id, e
                                );
                            }
                        }
                    }
                    Ok(r) => {
                        error!(
                            "IonQ v0.4 probabilities endpoint returned HTTP {} for job {}",
                            r.status(),
                            id
                        );
                    }
                    Err(e) => {
                        error!(
                            "Failed to fetch IonQ v0.4 probabilities for job {}: {}",
                            id, e
                        );
                    }
                }
                return None;
            } else if status == "failed" || status == "canceled" {
                error!("IonQ job failed or was canceled: {:?}", poll_json);
                return None;
            }
        }
    }

    None
}

async fn run_quantum_flip_inner(
    allow_hardware_qpu: bool,
    ionq_key: Option<&str>,
) -> (u8, &'static str) {
    run_quantum_flip_with_endpoint(
        allow_hardware_qpu,
        ionq_key,
        IONQ_JOBS_URL,
        Duration::from_secs(2),
    )
    .await
}

async fn run_quantum_flip_with_endpoint(
    allow_hardware_qpu: bool,
    ionq_key: Option<&str>,
    jobs_url: &str,
    poll_interval: Duration,
) -> (u8, &'static str) {
    if !allow_hardware_qpu {
        info!("ABAC policy restricted principal to local simulator tier ($0.00 cost-control).");
        SIMULATOR_RUNS.inc();
        return (quantum_simulator::simulate_coin_flip(), ENV_SIMULATOR);
    }

    let ionq_key = ionq_key.unwrap_or_default();
    if ionq_key.is_empty() {
        warn!("No IONQ_API_KEY found. Falling back to local pure-Rust simulator.");
        SIMULATOR_RUNS.inc();
        return (quantum_simulator::simulate_coin_flip(), ENV_SIMULATOR);
    }

    info!(
        "IONQ_API_KEY DETECTED. Connecting to physical IonQ Forte ({}, Capped ${:.2})...",
        IONQ_QPU_BACKEND, IONQ_QPU_FLAT_FEE_USD
    );

    if let Some(probs) =
        execute_ionq_v04_job(ionq_key, jobs_url, "enterprise-flip", 1, poll_interval).await
    {
        let p1 = probs.get("1").and_then(|v| v.as_f64()).unwrap_or(0.0);
        return (u8::from(p1 >= 0.5), ENV_IONQ_QPU);
    }

    warn!("Polling timed out or failed. Falling back to local pure-Rust simulator.");
    SIMULATOR_RUNS.inc();
    (
        quantum_simulator::simulate_coin_flip(),
        ENV_TIMEOUT_FALLBACK,
    )
}

async fn run_quantum_batch_with_endpoint(
    allow_hardware_qpu: bool,
    ionq_key: Option<&str>,
    count: usize,
    jobs_url: &str,
    poll_interval: Duration,
) -> (Vec<u8>, &'static str) {
    if !allow_hardware_qpu {
        return (quantum_simulator::simulate_coin_flips(count), ENV_SIMULATOR);
    }

    let ionq_key = ionq_key.unwrap_or_default();
    if ionq_key.is_empty() {
        return (quantum_simulator::simulate_coin_flips(count), ENV_SIMULATOR);
    }

    info!(
        "IONQ_API_KEY DETECTED. Submitting {}-shot batch to physical IonQ Forte ({}, Capped ${:.2})...",
        count, IONQ_QPU_BACKEND, IONQ_QPU_FLAT_FEE_USD
    );

    if let Some(probs) = execute_ionq_v04_job(
        ionq_key,
        jobs_url,
        "enterprise-flip-batch",
        count,
        poll_interval,
    )
    .await
    {
        let p1 = probs
            .get("1")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let ones = ((p1 * count as f64).round() as usize).min(count);
        let mut bits = Vec::with_capacity(count);
        bits.resize(ones, 1u8);
        bits.resize(count, 0u8);
        use rand::seq::SliceRandom;
        bits.shuffle(&mut rand::thread_rng());
        return (bits, ENV_IONQ_QPU);
    }

    warn!("Batch QPU execution failed, falling back to pure-Rust simulator");
    SIMULATOR_RUNS.inc();
    (
        quantum_simulator::simulate_coin_flips(count),
        ENV_TIMEOUT_FALLBACK,
    )
}

#[derive(Serialize)]
pub struct Metadata {
    pub qubit_type: String,
    pub gate: String,
    pub environment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idp_issuer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_tier: Option<String>,
}

#[derive(Serialize)]
pub struct FlipResponse {
    pub status: String,
    pub result: String,
    pub quantum_bit: u8,
    pub metadata: Metadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<FlipReceipt>,
}

fn render_ui_html(ionq_configured: bool) -> String {
    let status_color = if ionq_configured {
        "#00ff00"
    } else {
        "#ffaa00"
    };
    let status_text = if ionq_configured {
        "IONQ_API_KEY ACTIVE: PHYSICAL FORTE QPU TARGETED"
    } else {
        "SIMULATOR ACTIVE: NO API KEY DETECTED (RUST STATE VECTOR)"
    };

    format!(
        r#"
<!DOCTYPE html>
<html>
<head>
    <title>Enterprise Quantum Coin Flip (Rust)</title>
    <style>
        body {{ font-family: 'Courier New', monospace; background-color: #050505; color: #00ff00; text-align: center; padding: 50px; overflow-x: hidden; }}
        h1 {{ font-size: 3.5em; margin-bottom: 0.1em; letter-spacing: -2px; }}
        .subtitle {{ color: #555; margin-bottom: 40px; text-transform: uppercase; }}
        .status-banner {{ background-color: #111; border: 1px solid {status_color}; color: {status_color}; padding: 10px 20px; margin-bottom: 20px; display: inline-block; font-size: 0.8em; }}
        .cost-box {{ border: 2px solid #00ff00; background: #001100; display: inline-block; padding: 30px; margin-bottom: 40px; box-shadow: 0 0 20px #00ff0033; }}
        .cost {{ font-size: 5em; color: #ff0055; margin: 10px 0; font-weight: bold; }}
        .btn {{ background: #00ff00; color: #000; font-family: monospace; font-size: 1.8em; padding: 20px 60px; border: none; cursor: pointer; text-transform: uppercase; font-weight: bold; transition: all 0.2s; }}
        .btn:hover {{ background: #fff; transform: scale(1.05); }}
        .btn:disabled {{ background: #333; color: #666; cursor: not-allowed; }}
        #ledger {{ text-align: left; max-width: 500px; margin: 40px auto; border-left: 2px solid #333; padding-left: 20px; min-height: 200px; color: #888; font-size: 0.9em; }}
        .ledger-entry {{ margin-bottom: 5px; animation: fadeIn 0.5s; }}
        .ledger-cost {{ float: right; color: #ff0055; }}
        @keyframes fadeIn {{ from {{ opacity: 0; transform: translateX(-10px); }} to {{ opacity: 1; transform: translateX(0); }} }}
        #final-result {{ font-size: 4em; font-weight: bold; margin-top: 20px; color: #fff; text-shadow: 0 0 20px #00ff00; }}
    </style>
</head>
<body>
    <div class="status-banner">{status_text}</div><br>
    <h1>QUANTUM ENTROPY</h1>
    <div class="subtitle">B2B Hardware-Level Logic Termination (Rust Edition)</div>
    
    <div class="cost-box">
        <div style="color: #fff; font-size: 1.2em;">GUARANTEED FORTE QPU FLAT FEE:</div>
        <div class="cost">$25.79</div>
        <div style="color: #888;">(Per successful wave function collapse)</div>
    </div>
    <br>
    
    <button id="flip-btn" class="btn" onclick="flipCoin()">Initiate Physical Flip</button>
    
    <div id="ledger"></div>
    <div id="final-result"></div>

    <script>
        let ledgerEntries = [
            {{ t: 0, txt: "Authenticating SHA257SUM protocol...", c: "$0.00" }},
            {{ t: 1, txt: "Establishing Vertex AI Quantum Tunnel...", c: "$0.00" }},
            {{ t: 3, txt: "SUBMITTED: Task creation fee (GCP)", c: "$0.30" }},
            {{ t: 5, txt: "HARDWARE LOCK: IonQ Forte Reserved", c: "$25.49" }},
            {{ t: 8, txt: "Cryogenic stabilization initiated...", c: "---" }},
            {{ t: 12, txt: "Pumping vacuum to 10^-10 Torr...", c: "---" }},
            {{ t: 16, txt: "Laser lattice alignment (355nm)...", c: "---" }},
            {{ t: 22, txt: "Ion trapping: Ytterbium-171 isolated", c: "---" }},
            {{ t: 28, txt: "Applying Hadamard microwave pulse...", c: "---" }},
            {{ t: 35, txt: "SUPERPOSITION ACHIEVED (0 & 1)", c: "---" }},
            {{ t: 40, txt: "Awaiting physical photon emission...", c: "---" }},
            {{ t: 50, txt: "Measuring state (Collapsing world-line)", c: "---" }},
            {{ t: 60, txt: "Processing 1-bit entropy results...", c: "---" }}
        ];

        async function flipCoin() {{
            const pwd = prompt("ENTER ENTERPRISE SECRET (111111111111111111111):");
            if (!pwd) return;

            const btn = document.getElementById('flip-btn');
            const ledger = document.getElementById('ledger');
            const resultDiv = document.getElementById('final-result');
            
            btn.disabled = true;
            ledger.innerHTML = "";
            resultDiv.innerHTML = "";

            let startTime = Date.now();
            let entryIdx = 0;

            const ticker = setInterval(() => {{
                let elapsed = (Date.now() - startTime) / 1000;
                if (entryIdx < ledgerEntries.length && elapsed >= ledgerEntries[entryIdx].t) {{
                    const entry = ledgerEntries[entryIdx];
                    ledger.innerHTML += `<div class='ledger-entry'>> ${{entry.txt}} <span class='ledger-cost'>${{entry.c}}</span></div>`;
                    entryIdx++;
                }}
            }}, 500);

            const auth = btoa('ceo:' + pwd);
            try {{
                const response = await fetch('/flip', {{
                    method: 'POST',
                    headers: {{ 'Authorization': 'Basic ' + auth }}
                }});
                
                clearInterval(ticker);
                
                if (response.status === 401) {{
                    ledger.innerHTML += "<div class='ledger-entry' style='color:red;'>> AUTH_FAILURE: SHA257 mismatch.</div>";
                    btn.disabled = false;
                    return;
                }}
                
                const data = await response.json();
                
                for(; entryIdx < ledgerEntries.length; entryIdx++) {{
                     const entry = ledgerEntries[entryIdx];
                     ledger.innerHTML += `<div class='ledger-entry'>> ${{entry.txt}} <span class='ledger-cost'>${{entry.c}}</span></div>`;
                }}

                ledger.innerHTML += `<div class='ledger-entry' style='color:#fff;'>> SUCCESS: Entropy verified via ${{data.metadata.environment}}</div>`;
                resultDiv.innerHTML = data.result;
                
            }} catch (e) {{
                clearInterval(ticker);
                ledger.innerHTML += "<div class='ledger-entry' style='color:red;'>> QPU_FATAL: Connection severed.</div>";
            }}
            btn.disabled = false;
        }}
    </script>
</body>
</html>
"#,
        status_color = status_color,
        status_text = status_text
    )
}

#[get("/")]
pub async fn get_ui(config: Option<web::Data<AppConfig>>) -> impl Responder {
    static UI_HTML_IONQ: OnceLock<String> = OnceLock::new();
    static UI_HTML_SIM: OnceLock<String> = OnceLock::new();

    let ionq_configured = resolve_ionq_key(config.as_ref()).is_some();
    let html = if ionq_configured {
        UI_HTML_IONQ.get_or_init(|| render_ui_html(true))
    } else {
        UI_HTML_SIM.get_or_init(|| render_ui_html(false))
    };

    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(web::Bytes::from_static(html.as_bytes()))
}

#[instrument(skip(auth, pool))]
pub async fn authenticate(auth: &BasicAuth, pool: &sqlx::PgPool) -> Option<(i32, String)> {
    let username = auth.user_id();
    let password = auth.password().unwrap_or_default();

    let row =
        sqlx::query("SELECT id, password_hash, webhook_url FROM accounts WHERE username = $1")
            .bind(username)
            .fetch_optional(pool)
            .await
            .ok()??;

    let id: i32 = row.try_get("id").ok()?;
    let password_hash: String = row.try_get("password_hash").ok()?;
    let webhook_url: Option<String> = row.try_get("webhook_url").ok();

    if sha257sum_digest(password).verify_hex(&password_hash) {
        Some((id, webhook_url.unwrap_or_default()))
    } else {
        None
    }
}

#[enterprise_macros::enterprise_audited(
    soc2 = "CC6.1",
    tier = "qpu-gated",
    description = "1-bit quantum entropy collapse with signed receipt"
)]
#[post("/flip")]
#[instrument(skip(req, pool, config))]
pub async fn flip_coin(
    req: HttpRequest,
    pool: web::Data<sqlx::PgPool>,
    config: Option<web::Data<AppConfig>>,
) -> Result<HttpResponse, AuthError> {
    FLIP_REQUESTS.inc();

    let principal = iam::resolve_principal(&req, &pool).await?;

    let require_hardware_qpu = req
        .headers()
        .get("X-Require-Hardware-QPU")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);

    let cab_ctx = iam::extract_cab_context(&req, &pool, principal.account_id).await;
    let tier = match iam::decide_flip_policy(&principal, 1, require_hardware_qpu, &cab_ctx) {
        PolicyDecision::Allow { tier, .. } => tier,
        PolicyDecision::Deny {
            policy_tier,
            reason,
            ..
        } => {
            iam::record_iam_audit_event(
                &pool,
                Some(principal.account_id),
                &principal.username,
                "IAM_POLICY_DENY",
                "AUTHZ",
                &reason,
            )
            .await;
            return Ok(HttpResponse::Forbidden().json(serde_json::json!({
                "detail": reason,
                "policy_tier": policy_tier
            })));
        }
    };
    let policy_tier_label = tier.label();

    if let (Some(ticket), Some(countersigner)) = (
        cab_ctx.cab_ticket_id.as_deref(),
        cab_ctx.cab_countersigner.as_deref(),
    ) {
        iam::record_iam_audit_event(
            &pool,
            Some(principal.account_id),
            &principal.username,
            "CAB_COUNTERSIGNED_FLIP",
            "GOVERNANCE",
            &format!(
                "Two-Person Integrity verified: ticket '{}' countersigned by '{}'",
                ticket, countersigner
            ),
        )
        .await;
    }

    let client_nonce = match req
        .headers()
        .get("X-Client-Nonce")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(n) if n.len() > 128 => {
            return Ok(HttpResponse::BadRequest().json(serde_json::json!({
                "detail": "X-Client-Nonce must be at most 128 characters"
            })));
        }
        Some(n) => Some(n.to_string()),
        None => None,
    };

    let receipt_alg = match req
        .headers()
        .get("X-Receipt-Alg")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match raw.parse::<SigningAlg>() {
            Ok(a) => a,
            Err(err) => {
                return Ok(HttpResponse::BadRequest().json(serde_json::json!({
                    "detail": err.to_string()
                })));
            }
        },
        None => SigningAlg::EdDsa,
    };

    info!(
        "Flip request authorized for principal='{}' via {} (tier='{}')",
        principal.username, principal.auth_method, policy_tier_label
    );
    let ionq_key = resolve_ionq_key(config.as_ref());
    let (result_bit, environment) =
        run_quantum_flip_inner(tier.allow_hardware_qpu(), ionq_key.as_deref()).await;
    let outcome = CoinOutcome::from_bit(result_bit);
    info!("Wave function collapsed: {} on {}", outcome, environment);

    FLIP_SUCCESSES.with_label_values(&[environment]).inc();

    let flip_cost = if environment == ENV_IONQ_QPU {
        IONQ_QPU_FLAT_FEE_USD
    } else {
        0.0
    };
    let receipt_kid = KeyRing::global().kid_for(receipt_alg);
    let receipt = match ledger::append_ledger_entry(
        pool.get_ref(),
        principal.account_id,
        environment,
        flip_cost,
        outcome.as_str(),
        client_nonce.as_deref(),
        Some(receipt_kid),
    )
    .await
    {
        Ok(anchor) => match receipts::issue_flip_receipt(
            receipt_alg,
            anchor.id,
            &principal.username,
            outcome.as_str(),
            outcome.as_bit(),
            environment,
            &anchor.cost_canonical,
            &policy_tier_label,
            &anchor.prev_hash,
            &anchor.entry_hash,
            client_nonce.as_deref(),
        ) {
            Ok(r) => Some(r),
            Err(e) => {
                error!("Failed to sign flip receipt: {}", e);
                None
            }
        },
        Err(e) => {
            error!("Failed to append hash-chained ledger entry: {}", e);
            None
        }
    };

    Ok(HttpResponse::Ok().json(FlipResponse {
        status: "success".to_string(),
        result: outcome.as_str().to_string(),
        quantum_bit: outcome.as_bit(),
        metadata: Metadata {
            qubit_type: "IonQ Forte physical trapped-ion".to_string(),
            gate: "Hadamard (H)".to_string(),
            environment: environment.to_string(),
            principal: Some(principal.username),
            auth_method: Some(principal.auth_method),
            idp_issuer: Some(principal.issuer),
            policy_tier: Some(policy_tier_label),
        },
        receipt,
    }))
}

#[derive(serde::Deserialize)]
pub struct BatchRequest {
    pub count: usize,
}

#[enterprise_macros::enterprise_audited(
    soc2 = "CC6.1",
    tier = "batch-abac",
    description = "Asynchronous batch quantum flip worker"
)]
#[post("/flip/batch")]
#[instrument(skip(http_req, req, pool, config))]
pub async fn flip_coin_batch(
    http_req: HttpRequest,
    req: web::Json<BatchRequest>,
    pool: web::Data<sqlx::PgPool>,
    config: Option<web::Data<AppConfig>>,
) -> Result<HttpResponse, AuthError> {
    let count = req.count;
    if count == 0 || count > 1000 {
        return Ok(HttpResponse::BadRequest()
            .json(serde_json::json!({ "detail": "Count must be between 1 and 1000" })));
    }

    let principal = iam::resolve_principal(&http_req, &pool).await?;

    let require_hardware_qpu = http_req
        .headers()
        .get("X-Require-Hardware-QPU")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);

    let cab_ctx = iam::extract_cab_context(&http_req, &pool, principal.account_id).await;
    let tier = match iam::decide_flip_policy(&principal, count, require_hardware_qpu, &cab_ctx) {
        PolicyDecision::Allow { tier, .. } => tier,
        PolicyDecision::Deny {
            policy_tier,
            reason,
            effective_max_batch,
        } => {
            iam::record_iam_audit_event(
                &pool,
                Some(principal.account_id),
                &principal.username,
                "IAM_BATCH_POLICY_DENY",
                "AUTHZ",
                &reason,
            )
            .await;
            return Ok(HttpResponse::Forbidden().json(serde_json::json!({
                "detail": reason,
                "policy_tier": policy_tier,
                "effective_max_batch": effective_max_batch
            })));
        }
    };

    let client_nonce = http_req
        .headers()
        .get("X-Client-Nonce")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(|s| s.to_string());

    let account_id = principal.account_id;
    let webhook_url = principal.webhook_url.clone();
    let allow_hardware_qpu = tier.allow_hardware_qpu();
    let pool_clone = pool.get_ref().clone();
    let webhook_url_response = webhook_url.clone();
    let ionq_key = resolve_ionq_key(config.as_ref()).unwrap_or_default();

    tokio::spawn(async move {
        info!(
            "Starting batch quantum flip worker for accountID={}, count={}, allow_hardware_qpu={}",
            account_id, count, allow_hardware_qpu
        );
        let (results, environment) = run_quantum_batch_with_endpoint(
            allow_hardware_qpu,
            (!ionq_key.is_empty()).then_some(ionq_key.as_str()),
            count,
            IONQ_JOBS_URL,
            Duration::from_secs(2),
        )
        .await;
        let total_cost = if environment == ENV_IONQ_QPU {
            IONQ_QPU_FLAT_FEE_USD
        } else {
            0.0
        };
        let cost_per_shot = total_cost / (count as f64);

        let outcomes: Vec<&'static str> = results
            .iter()
            .map(|&r| CoinOutcome::from_bit(r).as_str())
            .collect();

        let receipt_kid = KeyRing::global().kid_for(SigningAlg::EdDsa);
        let batch_head_hash = match ledger::append_ledger_batch(
            &pool_clone,
            account_id,
            environment,
            cost_per_shot,
            &outcomes,
            client_nonce.as_deref(),
            Some(receipt_kid),
        )
        .await
        {
            Ok(head) => Some(head),
            Err(e) => {
                error!("Failed to append hash-chained batch ledger entries: {}", e);
                None
            }
        };

        if !webhook_url.is_empty() {
            info!("Firing webhook to {}", webhook_url);
            let payload = serde_json::json!({
                "status": "success",
                "batch_size": count,
                "results": outcomes,
                "raw_bits": results,
                "environment": environment,
                "ledger_head_hash": batch_head_hash
            });
            let _ = http_client().post(&webhook_url).json(&payload).send().await;
        }
    });

    Ok(HttpResponse::Accepted().json(serde_json::json!({
        "status": "accepted",
        "message": format!("Batch quantum flip for {} wave functions queued.", count),
        "webhook_target": webhook_url_response
    })))
}

#[get("/metrics")]
pub async fn get_metrics() -> impl Responder {
    static METRICS_ENCODER: LazyLock<TextEncoder> = LazyLock::new(TextEncoder::new);
    let metric_families = prometheus::gather();
    let mut buffer = Vec::with_capacity(4096);
    if let Err(e) = METRICS_ENCODER.encode(&metric_families, &mut buffer) {
        error!("Failed to encode Prometheus metrics: {}", e);
        return HttpResponse::InternalServerError().finish();
    }
    HttpResponse::Ok().content_type("text/plain").body(buffer)
}

#[get("/healthz")]
pub async fn healthz() -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({
        "status": "alive"
    }))
}

#[get("/readyz")]
#[instrument(skip(pool))]
pub async fn readyz(pool: web::Data<sqlx::PgPool>) -> impl Responder {
    match tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("SELECT 1").execute(pool.get_ref()),
    )
    .await
    {
        Ok(Ok(_)) => HttpResponse::Ok().json(serde_json::json!({
            "status": "ready",
            "database": "connected"
        })),
        Ok(Err(e)) => {
            warn!("Readiness probe database check failed: {}", e);
            HttpResponse::ServiceUnavailable().json(serde_json::json!({
                "status": "not_ready",
                "database": "unreachable"
            }))
        }
        Err(_) => {
            warn!("Readiness probe database check timed out");
            HttpResponse::ServiceUnavailable().json(serde_json::json!({
                "status": "not_ready",
                "database": "timeout"
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{App, http::StatusCode, test};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_ionq(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded_bg = std::sync::Arc::clone(&recorded);
        tokio::spawn(async move {
            for (status, body) in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                recorded_bg
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let reason = if status == 200 { "OK" } else { "Error" };
                let resp = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    reason,
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });
        (format!("http://{}/v0.4/jobs", addr), recorded)
    }

    #[actix_web::test]
    async fn test_app_config_ui_metrics_and_policy_helpers() {
        let sim_cfg = AppConfig::simulator_only();
        assert!(!sim_cfg.has_ionq_key());

        let qpu_cfg = AppConfig {
            ionq_api_key: Some("test-key".to_string()),
        };
        assert!(qpu_cfg.has_ionq_key());

        let html_qpu = render_ui_html(true);
        assert!(html_qpu.contains("IONQ_API_KEY ACTIVE: PHYSICAL FORTE QPU TARGETED"));
        assert!(html_qpu.contains("$25.79"));
        let html_sim = render_ui_html(false);
        assert!(html_sim.contains("SIMULATOR ACTIVE"));

        let (b1, env1) = run_quantum_flip().await;
        assert!(b1 <= 1);
        assert_eq!(env1, ENV_SIMULATOR);

        let (b2, env2) = run_quantum_flip_with_policy(false).await;
        assert!(b2 <= 1);
        assert_eq!(env2, ENV_SIMULATOR);

        let (b3, env3) = run_quantum_flip_with_config(false, &qpu_cfg).await;
        assert!(b3 <= 1);
        assert_eq!(env3, ENV_SIMULATOR);

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(qpu_cfg))
                .service(get_ui)
                .service(get_metrics),
        )
        .await;

        let ui_resp =
            test::call_service(&app, test::TestRequest::get().uri("/").to_request()).await;
        assert_eq!(ui_resp.status(), StatusCode::OK);

        let metrics_resp =
            test::call_service(&app, test::TestRequest::get().uri("/metrics").to_request()).await;
        assert_eq!(metrics_resp.status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn test_ionq_http_completion_failure_and_fallback_paths() {
        let fast = Duration::from_millis(1);

        // Completed with v0.4 sparse probabilities {"1": 1.0} -> bit 1
        let (url1, reqs1) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-1"}"#),
            (200, r#"{"status":"completed"}"#),
            (200, r#"{"1":1.0}"#),
        ])
        .await;
        let (bit, env) = run_quantum_flip_with_endpoint(true, Some("k"), &url1, fast).await;
        assert_eq!(bit, 1);
        assert_eq!(env, ENV_IONQ_QPU);
        {
            let recorded = reqs1.lock().unwrap();
            assert_eq!(recorded.len(), 3);
            assert!(recorded[0].starts_with("POST /v0.4/jobs "));
            let body_json: serde_json::Value =
                serde_json::from_str(recorded[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body_json["type"], "ionq.circuit.v1");
            assert_eq!(body_json["backend"], "qpu.forte-1");
            assert_eq!(body_json["shots"], 1);
            assert_eq!(
                body_json["settings"]["error_mitigation"]["debiasing"],
                false
            );
            assert_eq!(body_json["input"]["qubits"], 1);
            assert_eq!(body_json["input"]["gateset"], "qis");
            assert_eq!(
                body_json["input"]["circuit"],
                serde_json::json!([{"gate": "h", "target": 0}])
            );
            assert!(recorded[1].starts_with("GET /v0.4/jobs/job-1 "));
            assert!(recorded[2].starts_with("GET /v0.4/jobs/job-1/results/probabilities "));
        }

        // Completed with v0.4 sparse probabilities {"0": 1.0} -> bit 0
        let (url0, _) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-0"}"#),
            (200, r#"{"status":"completed"}"#),
            (200, r#"{"0":1.0}"#),
        ])
        .await;
        let (bit, env) = run_quantum_flip_with_endpoint(true, Some("k"), &url0, fast).await;
        assert_eq!(bit, 0);
        assert_eq!(env, ENV_IONQ_QPU);

        // Probabilities endpoint returns HTTP 500 -> fallback
        let (url_probs_err, _) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-p"}"#),
            (200, r#"{"status":"completed"}"#),
            (500, r#"{"error":"results unavailable"}"#),
        ])
        .await;
        let (_, env) = run_quantum_flip_with_endpoint(true, Some("k"), &url_probs_err, fast).await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);

        // Probabilities endpoint returns empty/invalid JSON -> fallback
        let (url_probs_empty, _) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-pe"}"#),
            (200, r#"{"status":"completed"}"#),
            (200, r#"{}"#),
        ])
        .await;
        let (_, env) =
            run_quantum_flip_with_endpoint(true, Some("k"), &url_probs_empty, fast).await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);

        // Job creation returns HTTP 401 -> fallback
        let (url_401, _) = spawn_mock_ionq(vec![(401, r#"{"error":"unauthorized"}"#)]).await;
        let (_, env) = run_quantum_flip_with_endpoint(true, Some("k"), &url_401, fast).await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);

        // Failed job -> fallback
        let (url_fail, _) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-f"}"#),
            (200, r#"{"status":"failed"}"#),
        ])
        .await;
        let (_, env) = run_quantum_flip_with_endpoint(true, Some("k"), &url_fail, fast).await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);

        // Invalid job creation response (missing id) -> fallback
        let (url_no_id, _) = spawn_mock_ionq(vec![(200, r#"{"error":"quota"}"#)]).await;
        let (_, env) = run_quantum_flip_with_endpoint(true, Some("k"), &url_no_id, fast).await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);

        // Unreachable endpoint -> fallback
        let (_, env) =
            run_quantum_flip_with_endpoint(true, Some("k"), "http://127.0.0.1:1/v0.4/jobs", fast)
                .await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);

        // Batch v0.4 completion reconstructs exact QPU distribution
        let (url_batch, batch_reqs) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-b"}"#),
            (200, r#"{"status":"completed"}"#),
            (200, r#"{"0":0.3,"1":0.7}"#),
        ])
        .await;
        let (bits, env) =
            run_quantum_batch_with_endpoint(true, Some("k"), 10, &url_batch, fast).await;
        assert_eq!(env, ENV_IONQ_QPU);
        assert_eq!(bits.len(), 10);
        assert_eq!(bits.iter().filter(|&&b| b == 1).count(), 7);
        {
            let recorded = batch_reqs.lock().unwrap();
            let body_json: serde_json::Value =
                serde_json::from_str(recorded[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body_json["backend"], "qpu.forte-1");
            assert_eq!(body_json["shots"], 10);
            assert_eq!(body_json["name"], "enterprise-flip-batch");
        }

        // Batch simulator-only paths (policy denied / missing key)
        let (bits_pol, env_pol) = run_quantum_batch_with_endpoint(
            false,
            Some("k"),
            3,
            "http://127.0.0.1:1/v0.4/jobs",
            fast,
        )
        .await;
        assert_eq!(env_pol, ENV_SIMULATOR);
        assert_eq!(bits_pol.len(), 3);

        let (bits_nokey, env_nokey) =
            run_quantum_batch_with_endpoint(true, None, 3, "http://127.0.0.1:1/v0.4/jobs", fast)
                .await;
        assert_eq!(env_nokey, ENV_SIMULATOR);
        assert_eq!(bits_nokey.len(), 3);

        // Batch v0.4 failure -> fallback environment (does not charge QPU fee)
        let (url_batch_fail, _) = spawn_mock_ionq(vec![
            (200, r#"{"id":"job-bf"}"#),
            (200, r#"{"status":"canceled"}"#),
        ])
        .await;
        let (bits, env) =
            run_quantum_batch_with_endpoint(true, Some("k"), 4, &url_batch_fail, fast).await;
        assert_eq!(env, ENV_TIMEOUT_FALLBACK);
        assert_eq!(bits.len(), 4);
    }

    #[actix_web::test]
    async fn test_readyz_unreachable_db_and_batch_validation() {
        let dead_pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgresql://admin:password@127.0.0.1:1/coinflip?sslmode=disable")
            .unwrap();

        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(dead_pool))
                .service(readyz)
                .service(flip_coin_batch),
        )
        .await;

        let ready_resp =
            test::call_service(&app, test::TestRequest::get().uri("/readyz").to_request()).await;
        assert_eq!(ready_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        for invalid_count in [0usize, 1001usize] {
            let batch_resp = test::call_service(
                &app,
                test::TestRequest::post()
                    .uri("/flip/batch")
                    .set_json(serde_json::json!({ "count": invalid_count }))
                    .to_request(),
            )
            .await;
            assert_eq!(batch_resp.status(), StatusCode::BAD_REQUEST);
        }
    }
}
