use actix_web::{HttpResponse, Responder, get};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct AuditedEndpoint {
    pub fn_name: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub soc2_control: &'static str,
    pub policy_tier: &'static str,
    pub description: &'static str,
}

inventory::collect!(AuditedEndpoint);

#[derive(Debug, Serialize)]
pub struct ComplianceMatrixResponse {
    pub service: &'static str,
    pub rust_edition: &'static str,
    pub memory_safety: &'static str,
    pub crypto_backend: &'static str,
    pub total_audited_endpoints: usize,
    pub endpoints: Vec<AuditedEndpoint>,
}

/// Returns the compile-time inventory of all `#[enterprise_audited]` endpoints.
///
/// ```
/// use enterprise_coin_flip::audit::collect_audited_endpoints;
///
/// let endpoints = collect_audited_endpoints();
/// assert!(endpoints.len() >= 5);
/// assert!(endpoints.iter().any(|e| e.path == "/flip" && e.method == "POST"));
/// ```
pub fn collect_audited_endpoints() -> Vec<AuditedEndpoint> {
    let mut endpoints: Vec<AuditedEndpoint> = inventory::iter::<AuditedEndpoint>()
        .copied()
        .collect();
    endpoints.sort_by(|a, b| a.path.cmp(b.path).then_with(|| a.method.cmp(b.method)));
    endpoints
}

#[get("/meta/compliance-matrix")]
pub async fn compliance_matrix_endpoint() -> impl Responder {
    let endpoints = collect_audited_endpoints();
    let total_audited_endpoints = endpoints.len();
    HttpResponse::Ok()
        .insert_header(("X-Memory-Safety", "forbid(unsafe_code)"))
        .json(ComplianceMatrixResponse {
            service: env!("CARGO_PKG_NAME"),
            rust_edition: "2024",
            memory_safety: "#![forbid(unsafe_code)]",
            crypto_backend: "pure-rust (ed25519-dalek + rsa + rustls)",
            total_audited_endpoints,
            endpoints,
        })
}
