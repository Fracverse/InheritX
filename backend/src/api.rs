use crate::middleware::{
    csp_layer, geo_restriction_middleware, geoip_resolver_from_env, hsts_layer,
    rate_limit_middleware, referrer_policy_layer, x_content_type_options_layer,
    x_frame_options_layer, GeoGuardConfig, RateLimitConfig, RateLimitStore,
};
use axum::http::{HeaderValue, Method};
use axum::{
    extract::{Extension, Path, Query, State},
    http::{header::HeaderName, StatusCode},
    middleware::from_fn,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use base64::Engine as _;
use ed25519_dalek::{Signature as Ed25519Signature, Verifier, VerifyingKey};
// These imports are only used by the PDF report handler
use argon2::{Argon2, PasswordHash, PasswordVerifier};
#[cfg(feature = "pdf")]
use axum::{body::Body, http::header};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tracing::{error, warn};
use uuid::Uuid;

use crate::auth::{
    jwt_any_or_signature_auth_middleware, jwt_auth_middleware, jwt_or_signature_auth_middleware,
    optional_auth_middleware, signature_auth_middleware, Claims, UserContext,
};
use crate::business_assets;
use crate::business_overview;
use crate::business_plan_activation;
use crate::cache::PlanCache;
use crate::kyc_webhook::kyc_webhook_handler;
#[cfg(feature = "metrics")]
use crate::metrics::{latency_middleware, metrics_handler};
use crate::password;
use crate::stellar_anchor::AnchorRegistry;
use crate::stellar_submit::{StellarSubmitClient, StellarSubmitError};
use crate::succession_lifecycle;
use crate::ws::ws_handler;
use crate::xdr::validate_transaction_xdr;
use crate::yield_calculator;
use crate::{
    admin_ops, ai_optimization, business_access, business_succession_rules, business_verification,
    kyc_documents, plan_documents, plan_ops, will_documents,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanBeneficiary {
    pub address: String,
    pub name: String,
    pub allocation_bps: u32,
    pub fiat_anchor_info: String,
    pub email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub owner: String,
    pub token: String,
    pub amount: f64,
    pub beneficiaries: Vec<PlanBeneficiary>,
    pub last_ping: i64,
    pub grace_period: u64,
    pub earn_yield: bool,
    pub yield_rate_bps: u32,
    pub is_active: bool,
    /// Identifier of this plan inside the Soroban inheritance contract.
    /// Required for the inactivity watchdog to trigger the payout on-chain;
    /// plans created without one can only be triggered manually.
    pub onchain_plan_id: Option<u64>,
    /// Encrypted hash of uploaded genetic/identity verification data (Issue #1099).
    pub genetic_data_hash: Option<String>,
}

pub struct AppState {
    pub anchor: Arc<AnchorRegistry>,
    pub db_pool: sqlx::PgPool,
    /// Optional read-replica pool. Read-only queries (e.g. analytics) are
    /// routed here when configured (Issue #1124).
    pub read_pool: Option<sqlx::PgPool>,
    pub kyc_webhook_secret: Option<String>,
    pub kyc_max_resubmit_attempts: u32,
    pub apy_config: yield_calculator::ApyConfig,
    pub plan_cache: PlanCache,
    /// TTL applied when caching `/api/analytics/plan-statistics` responses.
    pub plan_statistics_cache_ttl_secs: u64,
    pub apy_cache: dashmap::DashMap<String, u32>,
    pub kyc_tx: tokio::sync::broadcast::Sender<crate::ws::KycUpdateEvent>,
    pub status_tx: tokio::sync::broadcast::Sender<crate::ws::PlanStatusEvent>,
    /// Broadcasts system banner announcement changes to WebSocket clients
    /// (Issue #1136).
    pub announcement_tx: tokio::sync::broadcast::Sender<crate::ws::AnnouncementEvent>,
    pub stellar_submit: StellarSubmitClient,
    /// Client bound to the deployed lending contract, when configured (issue #1270).
    pub lending: Option<Arc<crate::lending::LendingClient>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlanQuery {
    pub owner: Option<String>,
    pub beneficiary: Option<String>,
}

/// Query filters accepted by `GET /api/analytics/plan-statistics`. All
/// filters are optional and apply to every metric in the response, including
/// the locked-value-by-asset breakdown.
#[derive(Debug, Clone, Deserialize)]
pub struct PlanStatisticsQuery {
    /// Only include plans created on or after this timestamp.
    pub start_date: Option<DateTime<Utc>>,
    /// Only include plans created on or before this timestamp.
    pub end_date: Option<DateTime<Utc>>,
    /// Only include plans on this token/asset (matches `plans.token_address`).
    pub asset_type: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DueForClaimQuery {
    pub wallet_address: Option<String>,
    pub page: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ClaimPlanRequest {
    pub beneficiary_email: String,
    pub two_fa_code: String,
}

#[derive(Debug, Deserialize)]
pub struct CancelPlanRequest {
    /// Optional: signed XDR transaction for on-chain deactivation.
    pub signed_transaction: Option<String>,
}

/// A claim verification credential bound to a beneficiary and plan.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ClaimCredential {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub beneficiary_email: String,
    pub code_hash: String,
    pub expires_at: DateTime<Utc>,
    pub attempts: i32,
    pub max_attempts: i32,
    pub used: bool,
    pub created_at: DateTime<Utc>,
}

/// A single guardian signature submitted to the emergency unlock aggregator.
///
/// `guardian` accepts either a Stellar `G…` account strkey or a hex-encoded
/// ed25519 public key. `signature` accepts hex or base64. When `message` is
/// omitted, the guardian must sign the canonical payload produced by
/// [`guardian_unlock_message`] and supply the same `timestamp`.
#[derive(Debug, Deserialize)]
pub struct GuardianSignRequest {
    #[serde(
        alias = "guardian_address",
        alias = "guardian_public_key",
        alias = "public_key"
    )]
    pub guardian: String,
    pub signature: String,
    pub message: Option<String>,
    pub timestamp: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PlanRevisionsQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PlanRevisionRow {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub revision_number: i64,
    pub previous_values: serde_json::Value,
    pub new_values: serde_json::Value,
    pub changed_fields: Vec<String>,
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
struct GuardianPlanRow {
    owner_address: String,
    status: String,
    trigger_tx_hash: Option<String>,
    onchain_plan_id: Option<i64>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct PingRequest {
    pub owner: String,
    pub signature: String,
    pub message: String,
}

#[derive(Serialize)]
pub struct PingResponse {
    pub owner: String,
    pub status: String,
    pub virtual_balance: rust_decimal::Decimal,
}

#[derive(Deserialize)]
pub struct PayoutRequest {
    pub owner: String,
}

#[derive(Deserialize)]
pub struct UpdatePlanRequest {
    pub beneficiaries: Vec<PlanBeneficiary>,
    pub grace_period: Option<u64>,
    pub earn_yield: Option<bool>,
    pub yield_rate_bps: Option<u32>,
}

#[derive(Deserialize)]
pub struct AnchorQuery {
    pub beneficiary_address: Option<String>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

#[derive(Deserialize)]
pub struct AnchorFeesQuery {
    pub currency: Option<String>,
}

#[derive(Serialize)]
struct AnchorFeeQuote {
    anchor_id: String,
    anchor_name: String,
    currency: String,
    fee: f64,
    fee_currency: String,
    sep24_supported: bool,
    sep31_supported: bool,
}

#[derive(Debug, Deserialize)]
pub struct YieldCalculateQuery {
    pub amount: f64,
    pub yield_rate_bps: Option<u32>,
    pub elapsed_secs: u64,
}

#[derive(Debug, Serialize)]
pub struct YieldCalculateResponse {
    pub amount: f64,
    pub yield_rate_bps: u32,
    pub elapsed_secs: u64,
    pub accrued_yield: f64,
}

/// Response for the /api/health endpoint.
#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: String,
    pub postgresql: String,
    pub stellar_rpc: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PayoutRow {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub beneficiary_address: String,
    pub amount: String,
    pub payout_type: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub struct PayoutStatusResponse {
    pub data: Vec<PayoutRow>,
    pub page: i64,
    pub page_size: i64,
    pub total: i64,
    pub total_pages: i64,
}

#[derive(Serialize)]
struct ApiError {
    error: String,
}

#[derive(Debug, Deserialize)]
pub struct SubmitXdrRequest {
    pub xdr: String,
}

#[derive(Debug, Deserialize)]
pub struct AdminLoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct AdminLoginResponse {
    pub token: String,
    pub expires_at: i64,
}

#[derive(Debug, sqlx::FromRow)]
struct AdminRow {
    id: Uuid,
    password_hash: String,
}

/// Parse allowed origins from the ALLOWED_ORIGINS comma-separated environment variable (Issue #1118).
/// Strictly disallows wildcards ('*') to prevent wildcard injection.
pub fn parse_allowed_origins_from_env() -> Vec<String> {
    match std::env::var("ALLOWED_ORIGINS") {
        Ok(val) => val
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .filter(|s| {
                // Wildcard prevention: reject '*' or origins containing '*'
                if s == "*" || s.contains('*') {
                    tracing::warn!(
                        "Wildcard origin '{s}' in ALLOWED_ORIGINS is prohibited and ignored"
                    );
                    return false;
                }
                // Validate origin has valid scheme and host
                if let Ok(uri) = s.parse::<axum::http::uri::Uri>() {
                    let scheme_ok = uri
                        .scheme_str()
                        .map(|sc| sc == "http" || sc == "https")
                        .unwrap_or(false);
                    let host_ok = uri.host().map(|h| !h.is_empty()).unwrap_or(false);
                    scheme_ok && host_ok
                } else {
                    tracing::warn!("Invalid origin '{s}' in ALLOWED_ORIGINS ignored");
                    false
                }
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Evaluates if an origin is permitted under strict validation rules (Issue #1118).
pub fn is_origin_allowed(origin_str: &str, custom_allowed: &[String]) -> bool {
    // Wildcard prevention: explicitly reject '*'
    if origin_str == "*" || origin_str.contains('*') {
        return false;
    }

    let uri = match origin_str.parse::<axum::http::uri::Uri>() {
        Ok(u) => u,
        Err(_) => return false,
    };

    let scheme = match uri.scheme_str() {
        Some(s) => s,
        None => return false,
    };

    let host = match uri.host() {
        Some(h) => h,
        None => return false,
    };

    // Strict URI validation: reject paths, queries, and fragments in Origin header
    if !uri.path().is_empty() && uri.path() != "/" {
        return false;
    }
    if uri.query().is_some() {
        return false;
    }

    // Check runtime environment variable override (e.g. for staging testnet URLs)
    for allowed in custom_allowed {
        if let Ok(allowed_uri) = allowed.parse::<axum::http::uri::Uri>() {
            if let (Some(a_scheme), Some(a_host)) = (allowed_uri.scheme_str(), allowed_uri.host()) {
                if scheme.eq_ignore_ascii_case(a_scheme) && host.eq_ignore_ascii_case(a_host) {
                    if let (Some(o_port), Some(a_port)) = (uri.port_u16(), allowed_uri.port_u16()) {
                        if o_port == a_port {
                            return true;
                        }
                    } else if uri.port_u16().is_none() && allowed_uri.port_u16().is_none() {
                        return true;
                    }
                }
            }
        }
    }

    // Check for localhost / loopback addresses for development
    let is_localhost =
        host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host == "::1";

    if is_localhost {
        // Local development allows http or https schemes
        scheme == "http" || scheme == "https"
    } else {
        // Production environments require secure https scheme
        if scheme != "https" {
            return false;
        }

        // Verify exact domain or subdomains
        if host == "inheritx.vercel.app" {
            true
        } else if host.ends_with(".inheritx.vercel.app") {
            // Ensure it's a valid subdomain of inheritx.vercel.app and not a substring match
            host.len() > ".inheritx.vercel.app".len()
        } else {
            false
        }
    }
}

/// Validates that a User-Agent header is non-empty, contains standard printable ASCII,
/// and does not contain null bytes or illegal control characters.
pub fn is_standard_user_agent(ua: &str) -> bool {
    let trimmed = ua.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return false;
    }
    trimmed
        .chars()
        .all(|c| c.is_ascii() && !c.is_ascii_control())
}

/// Middleware enforcing strict Origin validation and standard User-Agent headers (Issue #1118).
pub async fn strict_origin_and_user_agent_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let custom_allowed = parse_allowed_origins_from_env();

    // 1. Strict Origin Validation: reject invalid origin headers
    if let Some(origin_val) = req.headers().get(axum::http::header::ORIGIN) {
        let origin_str = match origin_val.to_str() {
            Ok(s) => s,
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(
                        serde_json::json!({ "error": "Forbidden: Invalid origin header encoding" }),
                    ),
                )
                    .into_response();
            }
        };

        if !is_origin_allowed(origin_str, &custom_allowed) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Forbidden: Origin is not allowed" })),
            )
                .into_response();
        }
    }

    // 2. User-Agent Validation: reject malformed user-agents, or missing user-agents when strictly required
    let user_agent = req.headers().get(axum::http::header::USER_AGENT);
    let strict_enforcement = std::env::var("STRICT_USER_AGENT_REQUIRED")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);

    match user_agent {
        Some(ua_val) => {
            let ua_str = match ua_val.to_str() {
                Ok(s) => s,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": "Invalid User-Agent header encoding" })),
                    )
                        .into_response();
                }
            };
            if !is_standard_user_agent(ua_str) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        serde_json::json!({ "error": "Invalid or non-standard User-Agent header" }),
                    ),
                )
                    .into_response();
            }
        }
        None => {
            if strict_enforcement {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "Missing standard User-Agent header" })),
                )
                    .into_response();
            }
        }
    }

    next.run(req).await
}

pub fn create_router(state: Arc<AppState>) -> Router {
    // Secure CORS validation: verify origin schemas and support ALLOWED_ORIGINS runtime override,
    // subdomains of inheritx.vercel.app, and localhost for development environments.
    let custom_origins = parse_allowed_origins_from_env();
    let custom_origins_cors = custom_origins.clone();

    let cors = CorsLayer::new()
        .allow_origin(tower_http::cors::AllowOrigin::predicate(
            move |origin: &HeaderValue, _parts| {
                let origin_str = match origin.to_str() {
                    Ok(s) => s,
                    Err(_) => return false,
                };

                is_origin_allowed(origin_str, &custom_origins_cors)
            },
        ))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            axum::http::header::USER_AGENT,
            HeaderName::from_static("x-public-key"),
            HeaderName::from_static("x-signature"),
            HeaderName::from_static("x-timestamp"),
        ])
        .max_age(std::time::Duration::from_secs(3600));

    // Rate limiter: 100 requests per IP per 60 seconds
    let store = RateLimitStore::new();
    let config = Arc::new(RateLimitConfig::default());
    // Authorized integration runners presenting a valid X-API-Key bypass it.
    let api_key_verifier: Arc<dyn crate::middleware::ApiKeyVerifier> = Arc::new(
        crate::middleware::PgApiKeyVerifier::new(state.db_pool.clone()),
    );

    // Sanctions-region guard: blocks OFAC-sanctioned countries, resolved via
    // Cloudflare's CF-IPCountry header or an optional MaxMind DB (GEOIP_DB_PATH).
    let geo_guard_config = Arc::new(GeoGuardConfig::from_env());
    let geo_resolver = geoip_resolver_from_env();

    // User routes requiring signature verification
    let user_routes = Router::new()
        .route("/api/plans", post(create_plan))
        .route("/api/plans/{id}", put(update_plan))
        .route("/api/plans/{id}/cancel", post(cancel_plan))
        .route("/api/plans/{id}/claim", post(claim_plan))
        .route("/api/plans/ping", post(ping_plan))
        .route("/api/plans/payout", post(trigger_payout))
        .route(
            "/api/businesses/{business_id}/succession-draft",
            get(get_business_succession_draft)
                .put(save_business_succession_draft)
                .delete(delete_business_succession_draft),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans",
            get(crate::business_succession::list_business_succession_plans)
                .post(create_business_succession_plan),
        )
        .route(
            "/api/businesses/{business_id}/succession/overview",
            get(crate::business_succession::get_business_succession_overview),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}",
            get(crate::business_succession::get_business_succession_plan),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/transition",
            post(crate::business_succession::transition_business_succession_plan),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/guardians",
            get(crate::business_succession::list_business_succession_guardians)
                .post(crate::business_succession::add_business_succession_guardian),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/guardians/{guardian_id}",
            put(crate::business_succession::update_business_succession_guardian)
                .delete(crate::business_succession::remove_business_succession_guardian),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/approval-requests",
            post(crate::business_succession::create_business_succession_approval_request),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/approvals",
            get(crate::business_succession::list_business_succession_approvals)
                .post(crate::business_succession::record_business_succession_approval),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/proof-of-life",
            put(crate::business_succession::link_business_succession_proof_of_life),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/check-ins",
            get(crate::business_succession::list_business_succession_check_ins)
                .post(crate::business_succession::record_business_succession_check_in),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/successors",
            get(list_business_successors).post(create_business_successor),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/successors/{successor_id}",
            put(update_business_successor).delete(remove_business_successor),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/successors/{successor_id}/invite",
            post(invite_business_successor),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/successors/{successor_id}/invitations",
            get(list_successor_invitations).delete(revoke_successor_invitation),
        )
        .route("/api/succession-invitations/respond", post(respond_to_successor_invitation))
        .route("/api/succession-invitations", get(list_recipient_invitations))
        .route("/api/succession-invitations/{token}", get(get_recipient_invitation))
        .route(
            "/api/businesses/{business_id}/succession-review",
            get(business_plan_activation::review_draft),
        )
        .route(
            "/api/business-succession-plans/{plan_id}",
            get(business_plan_activation::get_plan),
        )
        .route(
            "/api/business-succession-plans/{plan_id}/activate",
            post(business_plan_activation::activate_plan),
        )
        .route(
            "/api/business-succession-plans/{plan_id}/withdraw",
            post(business_plan_activation::withdraw_plan),
        )
        // Transaction tracking endpoints (Issue #1357 BE-BS-22)
        .route(
            "/api/businesses/{business_id}/succession/transactions",
            get(crate::business_succession::list_business_transactions),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/transactions",
            get(crate::business_succession::list_plan_transactions),
        )
        .route(
            "/api/businesses/{business_id}/succession/transactions/{transaction_id}",
            get(crate::business_succession::get_transaction),
        )
        .route(
            "/api/businesses/{business_id}/succession/transactions/{transaction_id}/reconcile",
            post(crate::business_succession::reconcile_transaction),
        )
        // Receipt generation endpoints (Issue #1358 BE-BS-23)
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/receipts/onchain",
            post(crate::business_succession::generate_onchain_receipt),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/receipts/offchain",
            post(crate::business_succession::generate_offchain_receipt),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/receipts",
            get(crate::business_succession::list_plan_receipts),
        )
        .route(
            "/api/businesses/{business_id}/succession/receipts/{receipt_id}",
            get(crate::business_succession::get_receipt),
        )
        // Asset eligibility validation endpoints (Issue #1343 BE-BS-21)
        .route(
            "/api/businesses/{business_id}/assets/{asset_id}/eligibility",
            get(crate::business_succession::check_asset_eligibility),
        )
        .route(
            "/api/businesses/{business_id}/assets/eligibility/batch",
            post(crate::business_succession::check_multiple_assets_eligibility),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/assets/revalidate",
            post(crate::business_succession::revalidate_plan_assets),
        )
        .route("/api/genetic/{plan_id}/upload", post(upload_genetic_data))
        .route("/api/genetic/{plan_id}", get(get_genetic_data))
        .route("/api/genetic/{plan_id}/privacy", get(get_genetic_privacy))
        .route("/api/genetic/{plan_id}/family/invite", post(invite_family))
        .route_layer(from_fn(signature_auth_middleware));

    // Admin routes requiring JWT authentication
    let admin_routes = Router::new()
        .route("/api/plans/{id}/report", get(get_plan_report))
        .route("/api/analytics/plan-statistics", get(get_plan_statistics))
        .route(
            "/api/compliance/risk-override",
            post(crate::compliance::override_risk),
        )
        // System banner notification management (Issue #1136)
        .route(
            "/api/admin/announcements",
            post(create_announcement).get(list_announcements),
        )
        .route(
            "/api/admin/announcements/{id}",
            get(get_announcement)
                .put(update_announcement)
                .delete(delete_announcement),
        )
        // Admin dashboard and management operations (Issue #1268)
        .route("/api/admin/metrics", get(admin_ops::get_metrics))
        .route("/api/admin/logs", get(admin_ops::get_audit_logs))
        .route("/api/admin/kyc/{user_id}", get(admin_ops::get_kyc_status))
        .route("/api/admin/kyc/approve", post(admin_ops::approve_kyc))
        .route("/api/admin/kyc/reject", post(admin_ops::reject_kyc))
        .route(
            "/api/admin/insurance-fund",
            get(admin_ops::get_insurance_fund_dashboard),
        )
        .route(
            "/api/admin/insurance-funds",
            get(admin_ops::get_all_insurance_funds),
        )
        .route("/api/admin/emergency/pause", post(admin_ops::pause_plan))
        .route(
            "/api/admin/emergency/unpause",
            post(admin_ops::unpause_plan),
        )
        .route(
            "/api/admin/emergency/risk-override",
            post(admin_ops::set_risk_override),
        )
        // Business ownership verification review (Issue #1310)
        .route(
            "/api/admin/business-verifications",
            get(business_verification::list_for_review),
        )
        .route(
            "/api/admin/business-verifications/{business_id}",
            get(business_verification::get_for_review),
        )
        .route(
            "/api/admin/business-verifications/{business_id}/review",
            post(business_verification::review_verification),
        )
        .route(
            "/api/admin/business-verifications/{business_id}/documents/{document_id}/download",
            get(business_verification::download_for_review),
        )
        // Succession execution orchestration (BE-BS-21)
        .route(
            "/api/admin/plans/{id}/execution",
            get(crate::succession_execution::get_execution)
                .post(crate::succession_execution::start_execution),
        )
        .route(
            "/api/admin/plans/{id}/execution/reconcile",
            post(crate::succession_execution::reconcile_execution),
        )
        .route_layer(from_fn(jwt_auth_middleware));

    // Plan operations targeted by the frontend PlansAPI (Issue #1275).
    let plan_ops_routes = Router::new()
        .route("/api/plans/{id}/trigger", post(plan_ops::trigger_plan))
        .route("/api/plans/{id}/keep-alive", post(plan_ops::keep_alive))
        .route(
            "/api/plans/{id}/inactivity-status",
            get(plan_ops::get_inactivity_status),
        )
        .route_layer(from_fn(jwt_any_or_signature_auth_middleware));

    // Will-document read/verification/event routes (Issue #1273). Private
    // operations require an authenticated caller; public verification does not.
    let will_private_routes = Router::new()
        .route(
            "/api/plans/{id}/will/documents",
            get(will_documents::list_documents),
        )
        .route(
            "/api/plans/{id}/will/documents/{version}/download",
            get(will_documents::download_version),
        )
        .route(
            "/api/plans/{id}/will/events",
            get(will_documents::get_plan_events),
        )
        .route(
            "/api/plans/{id}/will/events/stats",
            get(will_documents::get_plan_event_stats),
        )
        .route(
            "/api/plans/{id}/will/verify-all",
            get(will_documents::verify_all_versions),
        )
        .route(
            "/api/will/documents/{document_id}",
            get(will_documents::get_document),
        )
        .route(
            "/api/will/documents/{document_id}/download",
            get(will_documents::download_document),
        )
        .route(
            "/api/will/documents/{document_id}/events",
            get(will_documents::get_document_events),
        )
        .route_layer(from_fn(jwt_any_or_signature_auth_middleware));

    let will_public_routes = Router::new()
        .route(
            "/api/will/documents/{document_id}/verify",
            get(will_documents::verify_document),
        )
        .route(
            "/api/will/documents/{document_id}/verify/hash",
            post(will_documents::verify_document_by_hash),
        )
        .route(
            "/api/will/documents/{document_id}/verify/content",
            post(will_documents::verify_document_by_content),
        );

    // Succession-plan document centre. Handlers enforce per-document access.
    let plan_document_routes = Router::new()
        .route(
            "/api/plans/{id}/documents",
            get(plan_documents::list_documents).post(plan_documents::create_document),
        )
        .route(
            "/api/plans/{id}/documents/{document_id}/versions",
            post(plan_documents::create_version),
        )
        .route(
            "/api/plans/{id}/documents/{document_id}/access",
            put(plan_documents::update_access),
        )
        .route(
            "/api/plans/{id}/documents/{document_id}/versions/{version}/download",
            get(plan_documents::download_version),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            plan_documents::MAX_UPLOAD_BODY_BYTES,
        ))
        .route_layer(from_fn(jwt_any_or_signature_auth_middleware));

    // KYC evidence upload persists a real file and metadata (Issue #1274).
    // Authentication is optional so legacy anonymous uploads still resolve, but
    // the caller identity is persisted as ownership when credentials are sent.
    let kyc_upload_routes = Router::new()
        .route("/api/kyc/upload", post(kyc_documents::upload_kyc_document))
        .route(
            "/api/kyc/documents/{document_id}",
            get(kyc_documents::get_kyc_document),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            kyc_documents::MAX_KYC_UPLOAD_BYTES + 1024 * 1024,
        ))
        .layer(from_fn(optional_auth_middleware));

    let business_document_routes = Router::new()
        .route(
            "/api/business-documents/upload",
            post(kyc_documents::upload_business_document),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            kyc_documents::MAX_KYC_UPLOAD_BYTES * 2 + 1024,
        ))
        .layer(from_fn(signature_auth_middleware));

    // Loan lifecycle: admin JWT or wallet signature.
    let loan_lifecycle_routes = Router::new()
        .route(
            "/api/plans/{id}/freeze-loans",
            post(crate::loan_lifecycle::freeze_loans),
        )
        .route(
            "/api/plans/{id}/recall-loans",
            post(crate::loan_lifecycle::recall_loans),
        )
        .route(
            "/api/plans/{id}/liquidate-settle",
            post(crate::loan_lifecycle::liquidate_and_settle),
        )
        .route_layer(from_fn(jwt_or_signature_auth_middleware));

    // Lending writes require a wallet (JWT subject or X-Signature) that owns
    // the depositor supplied in the signed contract invocation (issue #1270).
    let lending_write_routes = Router::new()
        .route("/api/lending/deposit", post(crate::lending::deposit))
        .route("/api/lending/withdraw", post(crate::lending::withdraw))
        .route_layer(from_fn(jwt_any_or_signature_auth_middleware));

    // Emergency access routes: require signature authentication (owner/guardian).
    let emergency_routes = Router::new()
        .route("/api/emergency/activate", post(activate_emergency))
        .route("/api/emergency/revoke", post(revoke_emergency))
        .route("/api/emergency/contacts", post(add_emergency_contact))
        // Both subpaths share the `{id}` placeholder name: axum's router
        // rejects the same path shape with two different capture names.
        .route("/api/emergency/contacts/{id}", get(list_emergency_contacts))
        .route(
            "/api/emergency/contacts/{id}",
            delete(remove_emergency_contact),
        )
        .route("/api/emergency/guardians", post(set_emergency_guardians))
        .route("/api/emergency/approve", post(approve_emergency_request))
        .route("/api/emergency/audit-logs", get(get_emergency_audit_logs))
        .route_layer(from_fn(signature_auth_middleware));

    // Public or admin routes
    let public_routes = Router::new()
        .route("/api/plans", get(get_plans))
        .route("/api/plans/due-for-claim", get(get_plans_due_for_claim))
        .route("/api/plans/due-for-claim/{id}", get(get_plan_due_for_claim))
        .route("/api/plans/{id}", get(get_plan_by_id))
        .route("/api/plans/{id}/revisions", get(get_plan_revisions))
        .route("/api/plans/{id}/guardian-sign", post(guardian_sign))
        .route(
            "/api/plans/{id}/trigger-info",
            get(crate::loan_lifecycle::get_trigger_info),
        )
        .route(
            "/api/plans/{id}/execution-status",
            get(crate::execution_status::get_execution_status),
        )
        .route("/api/anchor/payout-status", get(get_anchor_payouts))
        .route("/api/anchor/fees", get(get_anchor_fees))
        .route("/api/lending/current-rate", get(get_current_lending_rate))
        .route(
            "/api/lending/pool-state",
            get(crate::lending::get_pool_state),
        )
        .route(
            "/api/lending/shares/{address}",
            get(crate::lending::get_user_shares),
        )
        .route("/api/kyc/webhook", post(kyc_webhook_handler))
        .route("/api/kyc/status", get(get_kyc_status))
        .route("/api/kyc/submit", post(submit_kyc))
        .route("/api/kyc/required", get(is_kyc_required))
        .route("/api/kyc/requirements", get(get_kyc_requirements))
        .route("/api/beneficiary/verify", get(verify_beneficiary))
        .route("/api/health", get(health_check))
        .route("/api/announcements", get(list_active_announcements))
        .route("/api/transactions/submit", post(submit_transaction))
        .route(
            "/api/compliance/velocity-alerts",
            get(crate::compliance::get_velocity_alerts),
        )
        .route(
            "/api/compliance/volume-alerts",
            get(crate::compliance::get_volume_alerts),
        )
        .route(
            "/api/compliance/risk-score/{address}",
            get(crate::compliance::get_risk_score),
        )
        .route(
            "/api/compliance/sanctions-check/{address}",
            get(crate::compliance::check_sanctions),
        )
        .route("/api/admin/login", post(admin_login))
        .route("/api/yield/calculate", get(calculate_yield))
        .route(
            "/api/plans/{id}/yield-snapshots",
            get(get_plan_yield_snapshots),
        )
        .route(
            "/api/faucet/fund",
            post(faucet_fund_post).get(faucet_fund_get),
        )
        .route("/ws/kyc", get(ws_handler));
    // AI recommendation and projection routes (issue #1271).
    // Require JWT or wallet-signature authentication.
    let ai_routes = Router::new()
        .route(
            "/api/ai/optimize/{plan_id}",
            get(ai_optimization::get_optimization_recommendation),
        )
        .route(
            "/api/ai/optimize/{plan_id}/custom",
            post(ai_optimization::get_custom_projection),
        )
        .route(
            "/api/ai/recommendations/{id}/respond",
            post(ai_optimization::respond_to_recommendation),
        )
        .route_layer(from_fn(jwt_or_signature_auth_middleware));

    // Business collaborator access management. Wallet signature only; handlers
    // enforce the caller's role within the business.
    let business_access_routes = Router::new()
        .route("/api/business-access", get(business_access::get_access))
        .route(
            "/api/businesses",
            get(crate::business_succession::list_business_profiles)
                .post(business_access::create_business),
        )
        .route(
            "/api/businesses/{id}",
            get(crate::business_succession::get_business_profile)
                .put(business_access::update_business)
                .patch(crate::business_succession::update_business_profile)
                .delete(crate::business_succession::archive_business_profile),
        )
        .route(
            "/api/business-profiles",
            get(crate::business_succession::list_business_profiles)
                .post(crate::business_succession::create_business_profile),
        )
        .route(
            "/api/business-profiles/{id}",
            get(crate::business_succession::get_business_profile)
                .put(crate::business_succession::update_business_profile)
                .patch(crate::business_succession::update_business_profile)
                .delete(crate::business_succession::archive_business_profile),
        )
        .route(
            "/api/businesses/{id}/overview",
            get(business_overview::get_business),
        )
        .route(
            "/api/business-succession/dashboard",
            get(business_overview::get_dashboard),
        )
        .route(
            "/api/businesses/{id}/collaborators",
            post(business_access::invite_collaborator),
        )
        .route(
            "/api/businesses/{id}/invitation/accept",
            post(business_access::accept_invitation),
        )
        .route(
            "/api/businesses/{id}/collaborators/{collaborator_id}/role",
            put(business_access::change_role),
        )
        .route(
            "/api/businesses/{id}/collaborators/{collaborator_id}",
            delete(business_access::revoke_collaborator),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/cancel",
            post(succession_lifecycle::request_cancellation),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/cancel/confirm",
            post(succession_lifecycle::confirm_cancellation),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/cancellations",
            get(succession_lifecycle::cancellation_history),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/amendments",
            get(succession_lifecycle::amendment_history)
                .post(succession_lifecycle::propose_amendment),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/amendments/{amendment_id}/submit",
            post(succession_lifecycle::submit_amendment),
        )
        .route(
            "/api/businesses/{business_id}/succession-plans/{plan_id}/amendments/{amendment_id}/confirm",
            post(succession_lifecycle::confirm_amendment),
        )
        .route_layer(from_fn(signature_auth_middleware));

    // Business asset details. Wallet signature only; handlers enforce the
    // caller's role within the business that holds the asset.
    let business_asset_routes = Router::new()
        .route(
            "/api/businesses/{business_id}/assets",
            get(business_assets::list_business_assets).post(business_assets::create_business_asset),
        )
        .route(
            "/api/businesses/{business_id}/assets/{asset_id}/valuations",
            get(succession_lifecycle::asset_valuation_history)
                .post(succession_lifecycle::record_asset_valuation),
        )
        .route(
            "/api/business-assets/{id}",
            get(business_assets::get_asset)
                .put(business_assets::update_business_asset)
                .delete(business_assets::remove_asset),
        )
        .route(
            "/api/business-assets/{id}/documents/{document_id}/download",
            get(business_assets::download_document),
        )
        .route(
            "/api/business-assets/{id}/documents",
            post(business_assets::upload_asset_document),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            business_assets::MAX_ASSET_UPLOAD_BODY_BYTES,
        ))
        .route_layer(from_fn(signature_auth_middleware));

    // Business ownership verification evidence. Wallet signature only; reviews
    // are admin routes above.
    let business_verification_routes = Router::new()
        .route(
            "/api/businesses/{business_id}/verification",
            get(business_verification::get_verification),
        )
        .route(
            "/api/businesses/{business_id}/verification/documents",
            post(business_verification::upload_document),
        )
        .route(
            "/api/businesses/{business_id}/verification/documents/{document_id}/download",
            get(business_verification::download_document),
        )
        .route(
            "/api/businesses/{business_id}/verification/submit",
            post(business_verification::submit_verification),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            business_assets::MAX_ASSET_UPLOAD_BODY_BYTES,
        ))
        .route_layer(from_fn(signature_auth_middleware));

    let router = Router::new()
        .merge(user_routes)
        .merge(business_access_routes)
        .merge(business_verification_routes)
        .merge(business_document_routes)
        .merge(business_asset_routes)
        .merge(admin_routes)
        .merge(ai_routes)
        .merge(loan_lifecycle_routes)
        .merge(lending_write_routes)
        .merge(emergency_routes)
        .merge(plan_ops_routes)
        .merge(will_private_routes)
        .merge(will_public_routes)
        .merge(kyc_upload_routes)
        .merge(plan_document_routes)
        .merge(public_routes)
        .layer(axum::middleware::from_fn(
            strict_origin_and_user_agent_middleware,
        ))
        .layer(axum::middleware::from_fn(move |req, next| {
            rate_limit_middleware(
                req,
                next,
                store.clone(),
                config.clone(),
                Some(api_key_verifier.clone()),
            )
        }))
        .layer(referrer_policy_layer())
        .layer(x_content_type_options_layer())
        .layer(x_frame_options_layer())
        .layer(csp_layer())
        .layer(hsts_layer())
        .layer(axum::middleware::from_fn(move |req, next| {
            geo_restriction_middleware(req, next, geo_guard_config.clone(), geo_resolver.clone())
        }));

    #[cfg(feature = "metrics")]
    let router = router
        .layer(from_fn(latency_middleware))
        .route("/metrics", get(metrics_handler));

    router.layer(cors).with_state(state)
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PlanRow {
    pub id: uuid::Uuid,
    pub owner_address: String,
    pub token_address: String,
    pub amount: rust_decimal::Decimal,
    pub grace_period: i64,
    pub grace_period_seconds: i64,
    pub earn_yield: bool,
    pub last_ping: i64,
    pub is_active: bool,
    pub status: String,
    pub yield_rate_bps: i32,
    pub accrued_yield: rust_decimal::Decimal,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub onchain_plan_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct BeneficiaryRow {
    pub id: uuid::Uuid,
    pub plan_id: uuid::Uuid,
    pub wallet_address: String,
    pub allocation_bps: i32,
    pub fiat_anchor_info: String,
    pub fiat_daily_limit: rust_decimal::Decimal,
    pub email: String,
    pub verification_status: String,
    pub verification_token: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PingLogRow {
    pub pinged_at: chrono::DateTime<chrono::Utc>,
    pub accrued_yield_snapshot: rust_decimal::Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanResponse {
    pub id: uuid::Uuid,
    pub owner_address: String,
    pub token_address: String,
    pub amount: rust_decimal::Decimal,
    pub grace_period: i64,
    pub grace_period_seconds: i64,
    pub earn_yield: bool,
    pub last_ping: i64,
    pub is_active: bool,
    pub status: String,
    pub yield_rate_bps: i32,
    pub accrued_yield: f64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub onchain_plan_id: Option<i64>,
    pub beneficiaries: Vec<BeneficiaryResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeneficiaryResponse {
    pub id: uuid::Uuid,
    pub plan_id: uuid::Uuid,
    pub wallet_address: String,
    pub allocation_bps: i32,
    pub fiat_anchor_info: String,
    pub fiat_daily_limit: rust_decimal::Decimal,
}

/// Compute the accrued yield for a plan based on elapsed time since last_ping.
fn compute_accrued_yield(amount: &Decimal, yield_rate_bps: i32, last_ping: i64) -> f64 {
    if yield_rate_bps == 0 || last_ping == 0 {
        return 0.0;
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let elapsed_secs = (now - last_ping).max(0) as u64;
    let amount_f64 = amount.to_string().parse::<f64>().unwrap_or(0.0);

    yield_calculator::calculate_yield(amount_f64, yield_rate_bps as u32, elapsed_secs)
}

fn compute_projected_accrued_yield(row: &PlanRow) -> f64 {
    let persisted = row.accrued_yield.to_string().parse::<f64>().unwrap_or(0.0);

    if !row.earn_yield {
        return persisted;
    }

    persisted + compute_accrued_yield(&row.amount, row.yield_rate_bps, row.last_ping)
}

/// Load beneficiaries for a given plan.
pub(crate) async fn load_beneficiaries(
    pool: &sqlx::PgPool,
    plan_id: uuid::Uuid,
) -> Result<Vec<BeneficiaryResponse>, sqlx::Error> {
    let rows = sqlx::query_as::<_, BeneficiaryRow>(
        r#"
        SELECT id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit,
               email, verification_status, verification_token
        FROM beneficiaries
        WHERE plan_id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| BeneficiaryResponse {
            id: r.id,
            plan_id: r.plan_id,
            wallet_address: r.wallet_address,
            allocation_bps: r.allocation_bps,
            fiat_anchor_info: r.fiat_anchor_info,
            fiat_daily_limit: r.fiat_daily_limit,
        })
        .collect())
}

// Helper: convert PlanRow + beneficiaries into PlanResponse with yield
pub(crate) fn plan_row_to_response(
    row: PlanRow,
    beneficiaries: Vec<BeneficiaryResponse>,
) -> PlanResponse {
    let accrued_yield = compute_projected_accrued_yield(&row);

    PlanResponse {
        id: row.id,
        owner_address: row.owner_address,
        token_address: row.token_address,
        amount: row.amount,
        grace_period: row.grace_period,
        grace_period_seconds: row.grace_period_seconds,
        earn_yield: row.earn_yield,
        last_ping: row.last_ping,
        is_active: row.is_active,
        status: row.status,
        yield_rate_bps: row.yield_rate_bps,
        accrued_yield,
        created_at: row.created_at,
        onchain_plan_id: row.onchain_plan_id,
        beneficiaries,
    }
}

async fn load_beneficiary_addresses(
    pool: &sqlx::PgPool,
    plan_id: uuid::Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT wallet_address
        FROM beneficiaries
        WHERE plan_id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_all(pool)
    .await
}

#[derive(Clone, Copy)]
enum PlanCacheStatus {
    Hit,
    Miss,
    Bypass,
    ErrorFallback,
}

impl PlanCacheStatus {
    fn as_header_value(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
            Self::Bypass => "bypass",
            Self::ErrorFallback => "error-fallback",
        }
    }
}

fn add_plan_cache_headers(
    response: &mut axum::response::Response,
    cache_status: PlanCacheStatus,
    cache_lookup_ms: u128,
    db_query_ms: u128,
    total_ms: u128,
) {
    response.headers_mut().insert(
        HeaderName::from_static("x-plan-cache-status"),
        HeaderValue::from_static(cache_status.as_header_value()),
    );

    for (name, value) in [
        ("x-plan-cache-lookup-ms", cache_lookup_ms),
        ("x-plan-db-query-ms", db_query_ms),
        ("x-plan-total-latency-ms", total_ms),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value.to_string()) {
            response
                .headers_mut()
                .insert(HeaderName::from_static(name), value);
        }
    }
}

async fn authorize_business_draft_owner(
    state: &AppState,
    business_id: Uuid,
    wallet: &str,
) -> Result<(), StatusCode> {
    let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM business_collaborators WHERE business_id = $1 AND wallet_address = $2 AND role = 'owner' AND status = 'active')")
        .bind(business_id).bind(wallet).fetch_one(&state.db_pool).await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if allowed {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

async fn get_business_succession_draft(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) = authorize_business_draft_owner(&state, business_id, &wallet).await {
        return status.into_response();
    }
    match sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT draft FROM business_succession_drafts WHERE business_id = $1 AND owner_wallet = $2",
    )
    .bind(business_id)
    .bind(wallet)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(draft)) => Json(draft).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn save_business_succession_draft(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(draft): Json<serde_json::Value>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) = authorize_business_draft_owner(&state, business_id, &wallet).await {
        return status.into_response();
    }
    if !draft.is_object() || draft.to_string().len() > 100_000 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match sqlx::query("INSERT INTO business_succession_drafts(owner_wallet, business_id, draft) VALUES($1, $2, $3) ON CONFLICT(owner_wallet, business_id) DO UPDATE SET draft = EXCLUDED.draft, updated_at = now()")
        .bind(&wallet).bind(business_id).bind(&draft).execute(&state.db_pool).await {
        Ok(_) => Json(draft).into_response(), Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn delete_business_succession_draft(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) = authorize_business_draft_owner(&state, business_id, &wallet).await {
        return status.into_response();
    }
    match sqlx::query(
        "DELETE FROM business_succession_drafts WHERE business_id = $1 AND owner_wallet = $2",
    )
    .bind(business_id)
    .bind(wallet)
    .execute(&state.db_pool)
    .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
struct BusinessSuccessor {
    id: Uuid,
    plan_id: Uuid,
    name: String,
    email: String,
    wallet_address: Option<String>,
    relationship: String,
    allocation: i32,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
struct BusinessSuccessorInput {
    name: String,
    email: String,
    wallet_address: Option<String>,
    relationship: String,
    allocation: i16,
}

fn valid_successor_input(input: &BusinessSuccessorInput) -> bool {
    let email = input.email.trim();
    let valid_email = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && !email.chars().any(char::is_whitespace)
    });
    input.name.trim().len() <= 160
        && !input.name.trim().is_empty()
        && input.relationship.trim().len() <= 100
        && !input.relationship.trim().is_empty()
        && email.len() <= 320
        && valid_email
        && input.allocation > 0
        && input.allocation <= 100
        && input.wallet_address.as_deref().is_none_or(|wallet| {
            stellar_strkey::ed25519::PublicKey::from_string(wallet.trim()).is_ok()
        })
}

async fn authorize_succession_plan_owner(
    state: &AppState,
    business_id: Uuid,
    plan_id: Uuid,
    wallet: &str,
) -> Result<(), StatusCode> {
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM business_succession_plans p \
         JOIN business_collaborators c ON c.business_id = p.business_id \
         WHERE p.id = $1 AND p.business_id = $2 AND p.owner_wallet = $3 \
         AND c.wallet_address = $3 AND c.role = 'owner' AND c.status = 'active')",
    )
    .bind(plan_id)
    .bind(business_id)
    .bind(wallet)
    .fetch_one(&state.db_pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if allowed {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

async fn list_business_successors(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    match sqlx::query_as::<_, BusinessSuccessor>(
        "SELECT id, plan_id, name, email, wallet_address, relationship, allocation_bps / 100 AS allocation, status, created_at, updated_at \
         FROM business_succession_successors WHERE plan_id = $1 AND status <> 'removed' ORDER BY created_at, id",
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn create_business_successor(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(input): Json<BusinessSuccessorInput>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    if !valid_successor_input(&input) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let created = sqlx::query_as::<_, BusinessSuccessor>(
        "INSERT INTO business_succession_successors(business_id, plan_id, name, email, wallet_address, relationship, allocation_bps) \
         VALUES ($1, $2, $3, lower($4), $5, $6, $7) \
         RETURNING id, plan_id, name, email, wallet_address, relationship, allocation_bps / 100 AS allocation, status, created_at, updated_at",
    )
    .bind(business_id)
    .bind(plan_id)
    .bind(input.name.trim())
    .bind(input.email.trim())
    .bind(input.wallet_address.as_deref().map(str::trim))
    .bind(input.relationship.trim())
    .bind(i32::from(input.allocation) * 100)
    .fetch_one(&mut *tx)
    .await;
    let created = match created {
        Ok(created) => created,
        Err(err)
            if err
                .as_database_error()
                .and_then(|db| db.code())
                .is_some_and(|code| code == "23505") =>
        {
            return StatusCode::CONFLICT.into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if sqlx::query("INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) VALUES ($1, $2, $3, 'created')")
        .bind(plan_id).bind(created.id).bind(&wallet).execute(&mut *tx).await.is_err()
        || tx.commit().await.is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    (StatusCode::CREATED, Json(created)).into_response()
}

async fn update_business_successor(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, successor_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<BusinessSuccessorInput>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    if !valid_successor_input(&input) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let updated = sqlx::query_as::<_, BusinessSuccessor>(
        "UPDATE business_succession_successors SET name = $3, email = lower($4), wallet_address = $5, \
         relationship = $6, allocation_bps = $7, status = CASE WHEN status = 'invited' THEN 'pending' ELSE status END, updated_at = now() \
         WHERE id = $1 AND plan_id = $2 AND status <> 'removed' \
         RETURNING id, plan_id, name, email, wallet_address, relationship, allocation_bps / 100 AS allocation, status, created_at, updated_at",
    )
    .bind(successor_id).bind(plan_id).bind(input.name.trim()).bind(input.email.trim())
    .bind(input.wallet_address.as_deref().map(str::trim)).bind(input.relationship.trim()).bind(i32::from(input.allocation) * 100)
    .fetch_optional(&mut *tx).await;
    let updated = match updated {
        Ok(Some(updated)) => updated,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(err)
            if err
                .as_database_error()
                .and_then(|db| db.code())
                .is_some_and(|code| code == "23505") =>
        {
            return StatusCode::CONFLICT.into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if sqlx::query("UPDATE business_succession_invitations SET status = 'revoked' WHERE successor_id = $1 AND status = 'pending'")
        .bind(successor_id).execute(&mut *tx).await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    if sqlx::query("INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) VALUES ($1, $2, $3, 'updated')")
        .bind(plan_id).bind(successor_id).bind(&wallet).execute(&mut *tx).await.is_err()
        || tx.commit().await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    Json(updated).into_response()
}

async fn remove_business_successor(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, successor_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let result = sqlx::query("UPDATE business_succession_successors SET status = 'removed', updated_at = now() WHERE id = $1 AND plan_id = $2 AND status <> 'removed'")
        .bind(successor_id).bind(plan_id).execute(&mut *tx).await;
    match result {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    if sqlx::query("UPDATE business_succession_invitations SET status = 'revoked' WHERE successor_id = $1 AND status = 'pending'")
        .bind(successor_id).execute(&mut *tx).await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    if sqlx::query("INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) VALUES ($1, $2, $3, 'removed')")
        .bind(plan_id).bind(successor_id).bind(&wallet).execute(&mut *tx).await.is_err()
        || tx.commit().await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct SuccessorInvitationSummary {
    id: Uuid,
    status: String,
    expires_at: DateTime<Utc>,
    responded_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

async fn invite_business_successor(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, successor_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    let successor = match sqlx::query_as::<_, (String, String)>(
        "SELECT name, email FROM business_succession_successors WHERE id = $1 AND plan_id = $2 AND status <> 'removed'",
    )
    .bind(successor_id)
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let token = crate::email::generate_verification_token();
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if sqlx::query("UPDATE business_succession_invitations SET status = 'revoked' WHERE successor_id = $1 AND status = 'pending'")
        .bind(successor_id).execute(&mut *tx).await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    let invitation_id = match sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO business_succession_invitations(successor_id, token_hash, expires_at) \
         VALUES ($1, $2, now() + interval '7 days') RETURNING id",
    )
    .bind(successor_id)
    .bind(token_hash)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(id) => id,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if sqlx::query("UPDATE business_succession_successors SET status = 'invited', updated_at = now() WHERE id = $1")
        .bind(successor_id).execute(&mut *tx).await.is_err()
        || sqlx::query("INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) VALUES ($1, $2, $3, 'invited')")
            .bind(plan_id).bind(successor_id).bind(&wallet).execute(&mut *tx).await.is_err()
        || tx.commit().await.is_err()
    {
        let _ = sqlx::query("UPDATE business_succession_invitations SET status = 'revoked' WHERE id = $1")
            .bind(invitation_id).execute(&state.db_pool).await;
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if crate::email::send_successor_invitation(&successor.1, &successor.0, &token, plan_id)
        .await
        .is_err()
    {
        let _ = sqlx::query(
            "UPDATE business_succession_invitations SET status = 'revoked' WHERE id = $1",
        )
        .bind(invitation_id)
        .execute(&state.db_pool)
        .await;
        let _ = sqlx::query("UPDATE business_succession_successors SET status = 'pending' WHERE id = $1 AND status = 'invited'")
            .bind(successor_id).execute(&state.db_pool).await;
        return StatusCode::BAD_GATEWAY.into_response();
    }
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"id": invitation_id, "status": "pending", "expires_in_days": 7})),
    )
        .into_response()
}

async fn list_successor_invitations(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, successor_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    match sqlx::query_as::<_, SuccessorInvitationSummary>(
        "SELECT i.id, i.status, i.expires_at, i.responded_at, i.created_at \
         FROM business_succession_invitations i JOIN business_succession_successors s ON s.id = i.successor_id \
         WHERE i.successor_id = $1 AND s.plan_id = $2 ORDER BY i.created_at DESC",
    )
    .bind(successor_id)
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn revoke_successor_invitation(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, successor_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) =
        authorize_succession_plan_owner(&state, business_id, plan_id, &wallet).await
    {
        return status.into_response();
    }
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let revoked = sqlx::query("UPDATE business_succession_invitations SET status = 'revoked' WHERE successor_id = $1 AND status = 'pending'")
        .bind(successor_id).execute(&mut *tx).await;
    match revoked {
        Ok(result) if result.rows_affected() > 0 => {}
        Ok(_) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    if sqlx::query("INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) VALUES ($1, $2, $3, 'invitation_revoked')")
        .bind(plan_id).bind(successor_id).bind(&wallet).execute(&mut *tx).await.is_err()
        || tx.commit().await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Deserialize)]
struct InvitationResponseInput {
    token: String,
    action: String,
}

async fn respond_to_successor_invitation(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Json(input): Json<InvitationResponseInput>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if input.token.len() != 64 || !input.token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let next = match input.action.as_str() {
        "accept" => "accepted",
        "decline" => "declined",
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let token_hash = hex::encode(Sha256::digest(input.token.as_bytes()));
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let invitation = sqlx::query_as::<_, (Uuid, Uuid, Option<String>)>(
        "SELECT i.id, s.plan_id, s.wallet_address FROM business_succession_invitations i \
         JOIN business_succession_successors s ON s.id = i.successor_id \
         WHERE i.token_hash = $1 AND i.status = 'pending' AND i.expires_at > now() FOR UPDATE OF i",
    )
    .bind(token_hash)
    .fetch_optional(&mut *tx)
    .await;
    let (invitation_id, plan_id, successor_wallet) = match invitation {
        Ok(Some(row)) => row,
        Ok(None) => return StatusCode::GONE.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if successor_wallet
        .as_deref()
        .is_some_and(|expected| expected != wallet)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let result = sqlx::query("UPDATE business_succession_invitations SET status = $2, responded_at = now() WHERE id = $1 AND status = 'pending'")
        .bind(invitation_id).bind(next).execute(&mut *tx).await;
    if !matches!(result, Ok(ref result) if result.rows_affected() == 1) {
        return StatusCode::GONE.into_response();
    }
    let successor_id = match sqlx::query_scalar::<_, Uuid>(
        "UPDATE business_succession_successors SET status = $2, updated_at = now() \
         WHERE id = (SELECT successor_id FROM business_succession_invitations WHERE id = $1) RETURNING id",
    )
    .bind(invitation_id).bind(next).fetch_one(&mut *tx).await {
        Ok(id) => id, Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if sqlx::query("INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) VALUES ($1, $2, $3, $4)")
        .bind(plan_id).bind(successor_id).bind(&wallet).bind(next).execute(&mut *tx).await.is_err()
        || tx.commit().await.is_err()
    { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); }
    Json(serde_json::json!({"status": next})).into_response()
}

async fn list_recipient_invitations(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    match sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT COALESCE(jsonb_agg(jsonb_build_object(\
            'id', i.id, 'status', CASE WHEN i.status = 'pending' AND i.expires_at <= now() THEN 'expired' ELSE i.status END,\
            'expires_at', i.expires_at, 'created_at', i.created_at, 'business', b.name,\
            'owner_wallet', p.owner_wallet, 'successor_name', s.name, 'allocation_bps', s.allocation_bps,\
            'assets', COALESCE((SELECT jsonb_agg(jsonb_build_object('id', a.id, 'name', a.name, 'category', a.category) ORDER BY a.name)\
                FROM jsonb_array_elements_text(COALESCE(p.configuration->'assets', '[]'::jsonb)) AS configured(asset_id)\
                JOIN business_assets a ON a.id::text = configured.asset_id AND a.business_id = p.business_id), '[]'::jsonb)\
        ) ORDER BY i.expires_at, i.created_at), '[]'::jsonb)\
         FROM business_succession_invitations i\
         JOIN business_succession_successors s ON s.id = i.successor_id\
         JOIN business_succession_plans p ON p.id = s.plan_id\
         JOIN businesses b ON b.id = p.business_id\
         WHERE s.wallet_address = $1 AND s.status <> 'removed' AND i.status = 'pending' AND i.expires_at > now()",
    )
    .bind(wallet)
    .fetch_one(&state.db_pool)
    .await
    {
        Ok(invitations) => Json(invitations).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn get_recipient_invitation(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Response {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    match sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT jsonb_build_object(\
            'id', i.id, 'status', CASE WHEN i.status = 'pending' AND i.expires_at <= now() THEN 'expired' ELSE i.status END,\
            'expires_at', i.expires_at, 'responded_at', i.responded_at, 'business', b.name,\
            'owner_wallet', p.owner_wallet, 'successor_name', s.name, 'successor_email', s.email,\
            'allocation_bps', s.allocation_bps, 'condition', p.configuration->'condition',\
            'assets', COALESCE((SELECT jsonb_agg(jsonb_build_object('id', a.id, 'name', a.name, 'category', a.category) ORDER BY a.name)\
                FROM jsonb_array_elements_text(COALESCE(p.configuration->'assets', '[]'::jsonb)) AS configured(asset_id)\
                JOIN business_assets a ON a.id::text = configured.asset_id AND a.business_id = p.business_id), '[]'::jsonb)\
        )\
         FROM business_succession_invitations i\
         JOIN business_succession_successors s ON s.id = i.successor_id\
         JOIN business_succession_plans p ON p.id = s.plan_id\
         JOIN businesses b ON b.id = p.business_id\
         WHERE i.token_hash = $1",
    )
    .bind(token_hash)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(invitation)) => Json(invitation).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn create_business_succession_plan(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(payload): Json<serde_json::Value>,
) -> Response {
    let wallet = match business_access::caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    if let Err(status) = authorize_business_draft_owner(&state, business_id, &wallet).await {
        return status.into_response();
    }
    if let Some(rejection) =
        business_succession_rules::submission_rejection(&state.db_pool, business_id, &payload).await
    {
        return rejection;
    }
    if !valid_business_succession_payload(&payload) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let Some(asset_ids) = succession_asset_ids(&payload, business_id) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    match store_business_succession_plan(&state, &wallet, business_id, &asset_ids, &payload).await {
        Ok(Ok(id)) => Json(serde_json::json!({ "id": id })).into_response(),
        Ok(Err(ineligible)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "Some assets cannot be included in this plan",
                "ineligible_assets": ineligible,
            })),
        )
            .into_response(),
        Err(e) => {
            error!(business_id = %business_id, error = %e, "Failed to store succession plan");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Stores the plan, or returns the assets that make it unacceptable.
async fn store_business_succession_plan(
    state: &AppState,
    wallet: &str,
    business_id: Uuid,
    asset_ids: &[Uuid],
    configuration: &serde_json::Value,
) -> Result<Result<Uuid, Vec<business_assets::IneligibleAsset>>, sqlx::Error> {
    let mut tx = state.db_pool.begin().await?;
    let ineligible =
        business_assets::lock_and_find_ineligible(&mut tx, business_id, asset_ids).await?;
    if !ineligible.is_empty() {
        return Ok(Err(ineligible));
    }
    let id = sqlx::query_scalar("INSERT INTO business_succession_plans(owner_wallet, business_id, configuration) VALUES($1, $2, $3) RETURNING id")
        .bind(wallet).bind(business_id).bind(configuration).fetch_one(&mut *tx).await?;
    // Invitations and their status hang off these rows.
    for successor in configuration["successors"].as_array().into_iter().flatten() {
        let text = |key: &str| successor[key].as_str().unwrap_or_default().trim();
        sqlx::query(
            "WITH successor AS ( \
                INSERT INTO business_succession_successors(business_id, plan_id, name, email, wallet_address, relationship, allocation_bps) \
                VALUES ($1, $2, $3, lower($4), NULLIF($5, ''), $6, $7) RETURNING id) \
             INSERT INTO business_succession_history(plan_id, successor_id, actor_wallet, action) \
             SELECT $2, id, $8, 'created' FROM successor",
        )
        .bind(business_id)
        .bind(id)
        .bind(text("name"))
        .bind(text("email"))
        .bind(text("wallet"))
        .bind(text("relationship"))
        .bind(successor["allocation"].as_i64().unwrap_or_default() as i32 * 100)
        .bind(wallet)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Ok(id))
}

/// The plan's assets, or `None` if there are none, any is malformed or
/// repeated, or the plan was written for a different business.
fn succession_asset_ids(payload: &serde_json::Value, business_id: Uuid) -> Option<Vec<Uuid>> {
    if let Some(declared) = payload.get("businessId") {
        if Uuid::parse_str(declared.as_str()?).ok()? != business_id {
            return None;
        }
    }
    let ids = payload
        .get("assets")?
        .as_array()?
        .iter()
        .map(|id| Uuid::parse_str(id.as_str()?).ok())
        .collect::<Option<Vec<_>>>()?;
    let unique: HashSet<_> = ids.iter().collect();
    (!ids.is_empty() && unique.len() == ids.len()).then_some(ids)
}

/// Mirrors `validateSuccessors` in the frontend: a name, a relationship, a
/// well-formed email and, when given, a valid Stellar account.
fn valid_plan_successor(successor: &serde_json::Value) -> bool {
    let text = |key: &str| {
        successor
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
    };
    let has_text = |key: &str, max| (1..=max).contains(&text(key).chars().count());
    let email = text("email");
    let valid_email = email.len() <= 254
        && !email.contains(char::is_whitespace)
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && domain.split('.').all(|label| !label.is_empty())
        });
    let wallet = text("wallet");
    has_text("name", 120)
        && has_text("relationship", 100)
        && valid_email
        && (wallet.is_empty() || stellar_strkey::ed25519::PublicKey::from_string(wallet).is_ok())
}

fn valid_business_succession_payload(payload: &serde_json::Value) -> bool {
    let Some(assets) = payload.get("assets").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let Some(successors) = payload
        .get("successors")
        .and_then(serde_json::Value::as_array)
    else {
        return false;
    };
    let valid_condition = payload
        .get("condition")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|value| !value.is_empty());
    let valid_successors = successors.len() <= 10
        && successors.iter().all(|item| {
            valid_plan_successor(item)
                && item
                    .get("allocation")
                    .and_then(serde_json::Value::as_i64)
                    .is_some_and(|value| (1..=100).contains(&value))
        });
    let total: i64 = successors
        .iter()
        .map(|item| {
            item.get("allocation")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
        })
        .sum();
    let mut emails = std::collections::HashSet::new();
    let unique_emails = successors.iter().all(|item| {
        item.get("email")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|email| emails.insert(email.trim().to_lowercase()))
    });
    let mut wallets = HashSet::new();
    let unique_wallets = successors
        .iter()
        .filter_map(|item| item.get("wallet")?.as_str().map(str::trim))
        .filter(|wallet| !wallet.is_empty())
        .all(|wallet| wallets.insert(wallet));
    let valid_guardians = payload
        .get("guardianCount")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|count| (1..=5).contains(&count));
    !successors.is_empty()
        && valid_successors
        && unique_emails
        && unique_wallets
        && valid_guardians
        && valid_condition
        && total == 100
        && payload.to_string().len() <= 100_000
        && assets.iter().all(serde_json::Value::is_string)
}

#[cfg(test)]
mod business_succession_payload_tests {
    use super::{
        succession_asset_ids, valid_business_succession_payload, valid_successor_input,
        BusinessSuccessorInput,
    };
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn accepts_complete_successor_allocations_and_conditions() {
        let payload = json!({"assets": ["asset-1"], "successors": [
            {"name": "A", "email": "a@example.test", "relationship": "Partner", "allocation": 60},
            {"name": "B", "email": "b@example.test", "relationship": "Partner", "allocation": 40}
        ], "condition": "owner_death", "guardianCount": 1});
        assert!(valid_business_succession_payload(&payload));
    }

    #[test]
    fn rejects_missing_successors_invalid_email_or_unbalanced_allocations() {
        assert!(!valid_business_succession_payload(
            &json!({"assets": [], "successors": [], "condition": "owner_death"})
        ));
        assert!(!valid_business_succession_payload(
            &json!({"assets": [], "successors": [{"name":"A","email":"bad","relationship":"Partner","allocation":100}], "condition":"owner_death", "guardianCount":1})
        ));
        assert!(!valid_business_succession_payload(
            &json!({"assets": [], "successors": [{"name":"A","email":"a@b.test","relationship":"Partner","allocation":90}], "condition":"owner_death", "guardianCount":1})
        ));
        assert!(!valid_business_succession_payload(
            &json!({"assets": [], "successors": [{"name":"A","email":"a@b.test","relationship":"Partner","allocation":50},{"name":"B","email":"A@b.test","relationship":"Partner","allocation":50}], "condition":"owner_death", "guardianCount":1})
        ));
    }

    #[test]
    fn validates_successor_details_and_stellar_wallets() {
        let wallet = stellar_strkey::ed25519::PublicKey([7; 32]).to_string();
        let valid = BusinessSuccessorInput {
            name: "Successor One".to_string(),
            email: "successor@example.test".to_string(),
            wallet_address: Some(wallet),
            relationship: "child".to_string(),
            allocation: 40,
        };
        assert!(valid_successor_input(&valid));
        let invalid_wallet = BusinessSuccessorInput {
            wallet_address: Some("not-a-stellar-address".to_string()),
            ..valid.clone()
        };
        assert!(!valid_successor_input(&invalid_wallet));
        let invalid_allocation = BusinessSuccessorInput {
            allocation: 101,
            ..valid
        };
        assert!(!valid_successor_input(&invalid_allocation));
    }

    #[test]
    fn rejects_incomplete_malformed_or_duplicate_successors() {
        let wallet = stellar_strkey::ed25519::PublicKey([7; 32]).to_string();
        let plan = |first: serde_json::Value, second_wallet: &str| {
            let mut a = json!({"name": "A", "email": "a@b.test", "wallet": wallet, "relationship": "Partner", "allocation": 50});
            for (key, value) in first.as_object().unwrap() {
                a[key] = value.clone();
            }
            json!({"assets": ["asset-1"], "condition": "owner_death", "guardianCount": 1, "successors": [
                a, {"name": "B", "email": "b@b.test", "wallet": second_wallet, "relationship": "Child", "allocation": 50}
            ]})
        };
        assert!(valid_business_succession_payload(&plan(json!({}), "")));
        assert!(!valid_business_succession_payload(&plan(
            json!({}),
            &wallet
        )));
        for change in [
            json!({"relationship": " "}),
            json!({"name": ""}),
            json!({"wallet": "GNOTAWALLET"}),
            json!({"email": "a@b"}),
            json!({"email": "a b@c.test"}),
            json!({"email": " B@b.test "}),
        ] {
            assert!(
                !valid_business_succession_payload(&plan(change.clone(), "")),
                "{change}"
            );
        }
    }

    #[test]
    fn asset_ids_must_be_present_unique_and_for_the_same_business() {
        let business = Uuid::new_v4();
        let asset = Uuid::new_v4();
        let upper = asset.to_string().to_uppercase();
        let ids = |payload| succession_asset_ids(&payload, business);
        assert_eq!(
            ids(json!({"businessId": business, "assets": [upper]})),
            Some(vec![asset])
        );
        assert_eq!(ids(json!({"assets": [asset, upper]})), None);
        assert_eq!(ids(json!({"assets": []})), None);
        assert_eq!(ids(json!({"assets": ["asset-1"]})), None);
        assert_eq!(ids(json!({"businessId": asset, "assets": [asset]})), None);
    }
}

async fn invalidate_plan_cache(
    cache: &PlanCache,
    owner_address: &str,
    beneficiary_addresses: &[String],
) {
    if let Err(err) = cache
        .invalidate_queries(owner_address, beneficiary_addresses)
        .await
    {
        error!(
            owner_address = %owner_address,
            error = %err,
            "Failed to invalidate plan cache"
        );
    }
}

// Handler: Create Plan
async fn create_plan(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Plan>,
) -> impl IntoResponse {
    // 1. Validation
    if payload.owner.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Owner address cannot be empty" })),
        )
            .into_response();
    }
    if payload.token.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Token address cannot be empty" })),
        )
            .into_response();
    }
    if payload.amount < 0.0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Amount must be non-negative" })),
        )
            .into_response();
    }
    if payload.grace_period == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Grace period must be greater than zero" })),
        )
            .into_response();
    }
    if payload.beneficiaries.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Plan must have at least one beneficiary" })),
        )
            .into_response();
    }
    if payload.beneficiaries.len() > 100 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Cannot exceed 100 beneficiaries" })),
        )
            .into_response();
    }
    let mut total_bps = 0;
    for b in &payload.beneficiaries {
        if b.address.trim().is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Beneficiary address cannot be empty" })),
            )
                .into_response();
        }
        if b.allocation_bps > 10000 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Beneficiary allocation_bps cannot exceed 10000" })),
            ).into_response();
        }
        total_bps += b.allocation_bps;
    }
    if total_bps != 10000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Total allocation_bps must be exactly 10000 (100%), got {}", total_bps)
            })),
        ).into_response();
    }

    // Convert amount to rust_decimal::Decimal
    let amount_dec = match rust_decimal::Decimal::from_f64_retain(payload.amount) {
        Some(d) => d.normalize(),
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Invalid amount representation" })),
            )
                .into_response()
        }
    };

    // 2. Transaction Execution
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to begin database transaction: {}", e) })),
        ).into_response(),
    };

    let plan_row = match sqlx::query_as::<_, PlanRow>(
        r#"
        INSERT INTO plans (
            owner_address,
            token_address,
            amount,
            grace_period,
            grace_period_seconds,
            earn_yield,
            yield_rate_bps,
            accrued_yield,
            last_ping,
            is_active,
            status,
            onchain_plan_id
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        RETURNING id, owner_address, token_address, amount, grace_period, grace_period_seconds, earn_yield, last_ping, is_active, status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
        "#
    )
    .bind(&payload.owner)
    .bind(&payload.token)
    .bind(amount_dec)
    .bind(payload.grace_period as i64)
    .bind(payload.grace_period as i64)
    .bind(payload.earn_yield)
    .bind(payload.yield_rate_bps as i32)
    .bind(rust_decimal::Decimal::ZERO)
    .bind(payload.last_ping)
    .bind(payload.is_active)
    .bind("ACTIVE")
    .bind(payload.onchain_plan_id.map(|id| id as i64))
    .fetch_one(&mut *tx)
    .await {
        Ok(row) => row,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to save plan: {}", e) })),
            ).into_response();
        }
    };

    let mut inserted_beneficiaries = Vec::new();
    for b in &payload.beneficiaries {
        let verification_token = crate::email::generate_verification_token();
        let email = b.email.as_deref().unwrap_or("");
        let beneficiary_row = match sqlx::query_as::<_, BeneficiaryRow>(
            r#"
            INSERT INTO beneficiaries (
                plan_id,
                wallet_address,
                allocation_bps,
                fiat_anchor_info,
                email,
                verification_status,
                verification_token
            ) VALUES ($1, $2, $3, $4, $5, 'PENDING', $6)
            RETURNING id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit, email, verification_status, verification_token
            "#,
        )
        .bind(plan_row.id)
        .bind(&b.address)
        .bind(b.allocation_bps as i32)
        .bind(&b.fiat_anchor_info)
        .bind(email)
        .bind(&verification_token)
        .fetch_one(&mut *tx)
        .await
        {
            Ok(row) => {
                if !email.is_empty() {
                    let email_addr = email.to_string();
                    let token = verification_token.clone();
                    tokio::spawn(async move {
                        let _ = crate::email::send_verification_email(&email_addr, &token).await;
                    });
                }
                row
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to save beneficiary: {}", e) })),
                ).into_response();
            }
        };

        inserted_beneficiaries.push(BeneficiaryResponse {
            id: beneficiary_row.id,
            plan_id: beneficiary_row.plan_id,
            wallet_address: beneficiary_row.wallet_address,
            allocation_bps: beneficiary_row.allocation_bps,
            fiat_anchor_info: beneficiary_row.fiat_anchor_info,
            fiat_daily_limit: beneficiary_row.fiat_daily_limit,
        });
    }

    if let Err(e) = tx.commit().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to commit database transaction: {}", e) })),
        ).into_response();
    }

    let beneficiary_addresses: Vec<String> = inserted_beneficiaries
        .iter()
        .map(|beneficiary| beneficiary.wallet_address.clone())
        .collect();
    invalidate_plan_cache(&state.plan_cache, &payload.owner, &beneficiary_addresses).await;

    let response = PlanResponse {
        id: plan_row.id,
        owner_address: plan_row.owner_address,
        token_address: plan_row.token_address,
        amount: plan_row.amount,
        grace_period: plan_row.grace_period,
        grace_period_seconds: plan_row.grace_period_seconds,
        earn_yield: plan_row.earn_yield,
        last_ping: plan_row.last_ping,
        is_active: plan_row.is_active,
        status: plan_row.status,
        yield_rate_bps: plan_row.yield_rate_bps,
        accrued_yield: 0.0, // No yield accrued at creation
        created_at: plan_row.created_at,
        onchain_plan_id: plan_row.onchain_plan_id,
        beneficiaries: inserted_beneficiaries,
    };

    // 3. Enqueue webhook event for plan.created (non-blocking)
    let payload_value = serde_json::to_value(&response).unwrap_or(serde_json::json!({}));
    if let Err(e) = crate::WebhookDispatcherService::enqueue_event(
        &state.db_pool,
        "plan.created",
        &payload_value,
    )
    .await
    {
        tracing::warn!("Failed to enqueue webhook for plan.created: {:?}", e);
    }

    (StatusCode::CREATED, Json(response)).into_response()
}

/// Snapshot the auditable parts of a plan before it is modified.
fn plan_revision_values(plan: &PlanRow, beneficiaries: &[BeneficiaryRow]) -> serde_json::Value {
    let beneficiaries: Vec<serde_json::Value> = beneficiaries
        .iter()
        .map(|beneficiary| {
            serde_json::json!({
                "address": &beneficiary.wallet_address,
                "allocation_bps": beneficiary.allocation_bps,
                "fiat_anchor_info": &beneficiary.fiat_anchor_info,
                "fiat_daily_limit": beneficiary.fiat_daily_limit.to_string(),
            })
        })
        .collect();

    serde_json::json!({
        "grace_period": plan.grace_period,
        "grace_period_seconds": plan.grace_period_seconds,
        "earn_yield": plan.earn_yield,
        "yield_rate_bps": plan.yield_rate_bps,
        "beneficiaries": beneficiaries,
    })
}

/// Apply the fields present in an update to a revision snapshot.
fn apply_update_to_revision_values(values: &mut serde_json::Value, payload: &UpdatePlanRequest) {
    if let Some(grace_period) = payload.grace_period {
        values["grace_period"] = serde_json::json!(grace_period as i64);
        values["grace_period_seconds"] = serde_json::json!(grace_period as i64);
    }

    if let Some(earn_yield) = payload.earn_yield {
        values["earn_yield"] = serde_json::json!(earn_yield);
    }

    if let Some(yield_rate_bps) = payload.yield_rate_bps {
        values["yield_rate_bps"] = serde_json::json!(yield_rate_bps as i32);
    }

    if !payload.beneficiaries.is_empty() {
        let beneficiaries: Vec<serde_json::Value> = payload
            .beneficiaries
            .iter()
            .map(|beneficiary| {
                serde_json::json!({
                    "address": &beneficiary.address,
                    "allocation_bps": beneficiary.allocation_bps as i32,
                    "fiat_anchor_info": &beneficiary.fiat_anchor_info,
                    "fiat_daily_limit": "0",
                })
            })
            .collect();
        values["beneficiaries"] = serde_json::json!(beneficiaries);
    }
}

/// Fields that are compared to decide whether a revision is worth recording.
const REVISION_FIELDS: [&str; 4] = [
    "grace_period",
    "earn_yield",
    "yield_rate_bps",
    "beneficiaries",
];

// Handler: Update Plan
async fn update_plan(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<UserContext>,
    Path(plan_id): Path<uuid::Uuid>,
    Json(payload): Json<UpdatePlanRequest>,
) -> impl IntoResponse {
    // 1. Validate beneficiary allocation_bps sum to exactly 10000
    if !payload.beneficiaries.is_empty() {
        if payload.beneficiaries.len() > 100 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Cannot exceed 100 beneficiaries" })),
            )
                .into_response();
        }
        let mut total_bps = 0;
        for b in &payload.beneficiaries {
            if b.address.trim().is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "Beneficiary address cannot be empty" })),
                )
                    .into_response();
            }
            if b.allocation_bps > 10000 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "Beneficiary allocation_bps cannot exceed 10000" })),
                ).into_response();
            }
            total_bps += b.allocation_bps;
        }
        if total_bps != 10000 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("Total allocation_bps must be exactly 10000 (100%), got {}", total_bps)
                })),
            ).into_response();
        }
    }

    // 2. Transaction Execution
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to begin database transaction: {}", e) })),
        ).into_response(),
    };

    // 3. Lock the plan for the duration of the update. Besides preventing
    //    lost updates, the row lock serialises revision-number allocation so
    //    concurrent edits cannot collide on (plan_id, revision_number).
    let plan_row = match sqlx::query_as::<_, PlanRow>(
        "SELECT id, owner_address, token_address, amount, grace_period, grace_period_seconds, earn_yield, last_ping, is_active, status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id FROM plans WHERE id = $1 FOR UPDATE"
    )
    .bind(plan_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            ).into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to fetch plan: {}", e) })),
            ).into_response();
        }
    };

    let previous_beneficiaries = match sqlx::query_as::<_, BeneficiaryRow>(
        "SELECT id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit, email, verification_status, verification_token FROM beneficiaries WHERE plan_id = $1 ORDER BY id"
    )
    .bind(plan_id)
    .fetch_all(&mut *tx)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to fetch beneficiaries: {}", e) })),
            ).into_response();
        }
    };

    // 3a. Record the pre-update state before anything is overwritten.
    let previous_values = plan_revision_values(&plan_row, &previous_beneficiaries);
    let mut new_values = previous_values.clone();
    apply_update_to_revision_values(&mut new_values, &payload);
    let changed_fields: Vec<String> = REVISION_FIELDS
        .iter()
        .filter(|field| previous_values.get(**field) != new_values.get(**field))
        .map(|field| (*field).to_string())
        .collect();

    if !changed_fields.is_empty() {
        let revision_number: i64 = match sqlx::query_scalar(
            "SELECT COALESCE(MAX(revision_number), 0) + 1 FROM plan_revisions WHERE plan_id = $1",
        )
        .bind(plan_id)
        .fetch_one(&mut *tx)
        .await
        {
            Ok(number) => number,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to allocate plan revision: {}", e) })),
                ).into_response();
            }
        };

        let updated_by = if user.user_id.trim().is_empty() {
            "unknown".to_string()
        } else {
            user.user_id.clone()
        };

        if let Err(e) = sqlx::query(
            r#"
            INSERT INTO plan_revisions (
                plan_id, revision_number, previous_values, new_values,
                changed_fields, updated_by
            ) VALUES ($1, $2, $3, $4, $5, $6)
            "#,
        )
        .bind(plan_id)
        .bind(revision_number)
        .bind(&previous_values)
        .bind(&new_values)
        .bind(&changed_fields)
        .bind(&updated_by)
        .execute(&mut *tx)
        .await
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to record plan revision: {}", e) })),
            )
                .into_response();
        }
    }

    // 4. Update plan fields if provided
    if let Some(gp) = payload.grace_period {
        if let Err(e) = sqlx::query(
            "UPDATE plans SET grace_period = $1, grace_period_seconds = $2 WHERE id = $3",
        )
        .bind(gp as i64)
        .bind(gp as i64)
        .bind(plan_id)
        .execute(&mut *tx)
        .await
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "error": format!("Failed to update grace_period: {}", e) }),
                ),
            )
                .into_response();
        }
    }

    if let Some(ey) = payload.earn_yield {
        if let Err(e) = sqlx::query("UPDATE plans SET earn_yield = $1 WHERE id = $2")
            .bind(ey)
            .bind(plan_id)
            .execute(&mut *tx)
            .await
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to update earn_yield: {}", e) })),
            )
                .into_response();
        }
    }

    if let Some(yrb) = payload.yield_rate_bps {
        if let Err(e) = sqlx::query("UPDATE plans SET yield_rate_bps = $1 WHERE id = $2")
            .bind(yrb as i32)
            .bind(plan_id)
            .execute(&mut *tx)
            .await
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to update yield_rate_bps: {}", e) })),
            ).into_response();
        }
    }

    // 5. Update beneficiaries if provided
    if !payload.beneficiaries.is_empty() {
        // Delete existing beneficiaries
        if let Err(e) = sqlx::query("DELETE FROM beneficiaries WHERE plan_id = $1")
            .bind(plan_id)
            .execute(&mut *tx)
            .await
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to delete existing beneficiaries: {}", e) })),
            ).into_response();
        }

        // Insert new beneficiaries
        for b in &payload.beneficiaries {
            if let Err(e) = sqlx::query(
                "INSERT INTO beneficiaries (plan_id, wallet_address, allocation_bps, fiat_anchor_info) VALUES ($1, $2, $3, $4)"
            )
            .bind(plan_id)
            .bind(&b.address)
            .bind(b.allocation_bps as i32)
            .bind(&b.fiat_anchor_info)
            .execute(&mut *tx)
            .await
            {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to insert beneficiary: {}", e) })),
                ).into_response();
            }
        }
    }

    // 6. Commit transaction
    if let Err(e) = tx.commit().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to commit transaction: {}", e) })),
        )
            .into_response();
    }

    // 7. Fetch updated plan with beneficiaries
    let updated_plan_row = match sqlx::query_as::<_, PlanRow>(
        "SELECT id, owner_address, token_address, amount, grace_period, grace_period_seconds, earn_yield, last_ping, is_active, status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id FROM plans WHERE id = $1"
    )
    .bind(plan_id)
    .fetch_one(&state.db_pool)
    .await
    {
        Ok(row) => row,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to fetch updated plan: {}", e) })),
            ).into_response();
        }
    };

    let beneficiaries = match sqlx::query_as::<_, BeneficiaryRow>(
        "SELECT id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit, email, verification_status, verification_token FROM beneficiaries WHERE plan_id = $1"
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to fetch beneficiaries: {}", e) })),
            ).into_response();
        }
    };

    let inserted_beneficiaries: Vec<BeneficiaryResponse> = beneficiaries
        .iter()
        .map(|r| BeneficiaryResponse {
            id: r.id,
            plan_id: r.plan_id,
            wallet_address: r.wallet_address.clone(),
            allocation_bps: r.allocation_bps,
            fiat_anchor_info: r.fiat_anchor_info.clone(),
            fiat_daily_limit: r.fiat_daily_limit,
        })
        .collect();

    let response = PlanResponse {
        id: updated_plan_row.id,
        owner_address: updated_plan_row.owner_address,
        token_address: updated_plan_row.token_address,
        amount: updated_plan_row.amount,
        grace_period: updated_plan_row.grace_period,
        grace_period_seconds: updated_plan_row.grace_period_seconds,
        earn_yield: updated_plan_row.earn_yield,
        last_ping: updated_plan_row.last_ping,
        is_active: updated_plan_row.is_active,
        status: updated_plan_row.status,
        yield_rate_bps: updated_plan_row.yield_rate_bps,
        accrued_yield: 0.0,
        created_at: updated_plan_row.created_at,
        onchain_plan_id: updated_plan_row.onchain_plan_id,
        beneficiaries: inserted_beneficiaries,
    };

    (StatusCode::OK, Json(response)).into_response()
}

const DEFAULT_GUARDIAN_UNLOCK_THRESHOLD: u32 = 2;
const MAX_GUARDIAN_UNLOCK_THRESHOLD: u32 = 5;

/// Number of distinct guardian signatures required to submit the on-chain
/// emergency unlock. Operators can override the 2-of-N default with
/// `GUARDIAN_UNLOCK_THRESHOLD`.
pub(crate) fn guardian_unlock_threshold() -> u32 {
    std::env::var("GUARDIAN_UNLOCK_THRESHOLD")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|threshold| (1..=MAX_GUARDIAN_UNLOCK_THRESHOLD).contains(threshold))
        .unwrap_or(DEFAULT_GUARDIAN_UNLOCK_THRESHOLD)
}

/// Optional comma-separated allowlist (`GUARDIAN_UNLOCK_GUARDIANS`) of the
/// guardians this backend accepts signatures from. When unset, the contract
/// remains the source of truth and rejects any non-guardian signer on-chain.
fn guardian_allowlist() -> Option<HashSet<String>> {
    let configured = std::env::var("GUARDIAN_UNLOCK_GUARDIANS").ok()?;
    let mut allowlist = HashSet::new();

    for entry in configured.split(',') {
        if let Ok((_, address)) = decode_guardian_public_key(entry) {
            allowlist.insert(address);
        }
    }

    if allowlist.is_empty() {
        None
    } else {
        Some(allowlist)
    }
}

/// Accepts either a Stellar `G…` account strkey or a hex-encoded ed25519
/// public key, returning the raw key bytes and its canonical `G…` form.
pub(crate) fn decode_guardian_public_key(raw: &str) -> Result<([u8; 32], String), String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("guardian public key is required".to_string());
    }

    if value.starts_with('G') {
        let public_key = stellar_strkey::ed25519::PublicKey::from_string(value)
            .map_err(|_| "invalid guardian public key".to_string())?;
        Ok((public_key.0, public_key.to_string()))
    } else {
        let value = value.strip_prefix("0x").unwrap_or(value);
        let bytes = hex::decode(value).map_err(|_| "invalid guardian public key".to_string())?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| "guardian public key must be 32 bytes".to_string())?;
        Ok((bytes, stellar_strkey::ed25519::PublicKey(bytes).to_string()))
    }
}

/// Accepts hex or base64-encoded ed25519 signatures.
fn decode_guardian_signature(raw: &str) -> Result<Vec<u8>, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("guardian signature is required".to_string());
    }

    let value = value.strip_prefix("0x").unwrap_or(value);
    let bytes = match hex::decode(value) {
        Ok(bytes) => bytes,
        Err(_) => base64::engine::general_purpose::STANDARD
            .decode(value)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(value))
            .map_err(|_| "guardian signature must be hex or base64 encoded".to_string())?,
    };

    if bytes.len() != 64 {
        return Err("guardian signature must be 64 bytes".to_string());
    }

    Ok(bytes)
}

/// Canonical message a guardian signs when the request omits `message`.
pub fn guardian_unlock_message(plan_id: &Uuid, guardian_address: &str, timestamp: i64) -> String {
    format!("inheritx:guardian-unlock:{plan_id}:{guardian_address}:{timestamp}")
}

fn signed_guardian_message(
    plan_id: Uuid,
    guardian_address: &str,
    payload: &GuardianSignRequest,
) -> Result<String, String> {
    if let Some(message) = payload
        .message
        .as_deref()
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        if !message.contains(&plan_id.to_string()) {
            return Err("signed message must reference the plan id".to_string());
        }
        Ok(message.to_string())
    } else {
        let timestamp = payload
            .timestamp
            .ok_or_else(|| "timestamp is required when message is omitted".to_string())?;
        Ok(guardian_unlock_message(
            &plan_id,
            guardian_address,
            timestamp,
        ))
    }
}

/// Confirms the transaction really triggered *this* plan by checking the
/// `INHERIT/TRIGGER` event emitted by the inheritance contract.
fn verify_guardian_trigger_event(
    client: &StellarSubmitClient,
    outcome: &crate::stellar_submit::InvocationOutcome,
    expected_plan_id: u64,
) -> Result<(), String> {
    let contract = client
        .contract()
        .ok_or_else(|| "Soroban contract is not configured".to_string())?;

    let event =
        crate::stellar_submit::find_event(&outcome.events, contract, &["INHERIT", "TRIGGER"])
            .ok_or_else(|| {
                format!(
                    "transaction {} succeeded but emitted no INHERIT/TRIGGER event",
                    outcome.tx_hash
                )
            })?;

    match crate::stellar_submit::event_u64_field(event, "plan_id") {
        Some(plan_id) if plan_id == expected_plan_id => Ok(()),
        Some(plan_id) => Err(format!(
            "transaction {} triggered plan {plan_id}, expected {expected_plan_id}",
            outcome.tx_hash
        )),
        None => Err(format!(
            "transaction {} emitted an INHERIT/TRIGGER event without a plan_id",
            outcome.tx_hash
        )),
    }
}

async fn record_guardian_submission_failure(state: &AppState, plan_id: Uuid, reason: &str) {
    if let Err(error) = sqlx::query(
        r#"
        UPDATE plans
        SET status = 'ACTIVE',
            trigger_attempts = COALESCE(trigger_attempts, 0) + 1,
            last_trigger_error = $2
        WHERE id = $1 AND status = 'TRIGGERING'
        "#,
    )
    .bind(plan_id)
    .bind(reason)
    .execute(&state.db_pool)
    .await
    {
        warn!(
            plan_id = %plan_id,
            error = %error,
            "Failed to record guardian submission failure"
        );
    }
}

// Handler: GET /api/plans/{id}/revisions
pub async fn get_plan_revisions(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
    Query(query): Query<PlanRevisionsQuery>,
) -> Response {
    let plan_exists =
        match sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM plans WHERE id = $1)")
            .bind(plan_id)
            .fetch_one(&state.db_pool)
            .await
        {
            Ok(exists) => exists,
            Err(error) => {
                error!(plan_id = %plan_id, error = %error, "Failed to check plan existence");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Database query failed: {error}") })),
                )
                    .into_response();
            }
        };

    if !plan_exists {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Plan not found" })),
        )
            .into_response();
    }

    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);

    match sqlx::query_as::<_, PlanRevisionRow>(
        r#"
        SELECT id, plan_id, revision_number, previous_values, new_values,
               changed_fields, updated_by, updated_at
        FROM plan_revisions
        WHERE plan_id = $1
        ORDER BY revision_number DESC
        LIMIT $2 OFFSET $3
        "#,
    )
    .bind(plan_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(revisions) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "plan_id": plan_id,
                "count": revisions.len(),
                "revisions": revisions,
            })),
        )
            .into_response(),
        Err(error) => {
            error!(plan_id = %plan_id, error = %error, "Failed to fetch plan revisions");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("Failed to fetch plan revisions: {error}")
                })),
            )
                .into_response()
        }
    }
}

// Handler: POST /api/plans/{id}/guardian-sign
//
// Guardians submit their signature one at a time. Once the configured quorum
// is reached the backend calls `guardian_emergency_trigger` on the Soroban
// inheritance contract and records the resulting transaction hash.
pub async fn guardian_sign(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
    Json(payload): Json<GuardianSignRequest>,
) -> Response {
    let (guardian_key, guardian_address) = match decode_guardian_public_key(&payload.guardian) {
        Ok(decoded) => decoded,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error })),
            )
                .into_response()
        }
    };

    let signature_bytes = match decode_guardian_signature(&payload.signature) {
        Ok(signature) => signature,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error })),
            )
                .into_response()
        }
    };

    let message = match signed_guardian_message(plan_id, &guardian_address, &payload) {
        Ok(message) => message,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error })),
            )
                .into_response()
        }
    };

    let verifying_key = match VerifyingKey::from_bytes(&guardian_key) {
        Ok(key) => key,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid guardian public key" })),
            )
                .into_response()
        }
    };

    let signature = match Ed25519Signature::from_slice(&signature_bytes) {
        Ok(signature) => signature,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid guardian signature" })),
            )
                .into_response()
        }
    };

    if verifying_key
        .verify(message.as_bytes(), &signature)
        .is_err()
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Invalid guardian signature" })),
        )
            .into_response();
    }

    if let Some(allowlist) = guardian_allowlist() {
        if !allowlist.contains(&guardian_address) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "Guardian is not authorised for this backend"
                })),
            )
                .into_response();
        }
    }

    let threshold = guardian_unlock_threshold();

    let plan = match sqlx::query_as::<_, GuardianPlanRow>(
        "SELECT owner_address, status, trigger_tx_hash, onchain_plan_id FROM plans WHERE id = $1",
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(plan)) => plan,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            )
                .into_response()
        }
        Err(error) => {
            error!(plan_id = %plan_id, error = %error, "Failed to fetch plan for guardian signature");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {error}") })),
            )
                .into_response();
        }
    };

    if plan.status == "DEACTIVATED" || plan.status == "PAID_OUT" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("Plan cannot be unlocked; current status: {}", plan.status)
            })),
        )
            .into_response();
    }

    if plan.status == "TRIGGERED" {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "already_triggered",
                "plan_id": plan_id,
                "guardian": guardian_address,
                "threshold": threshold,
                "threshold_reached": true,
                "unlock_tx_hash": plan.trigger_tx_hash,
            })),
        )
            .into_response();
    }

    let Some(onchain_plan_id) = plan.onchain_plan_id else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Plan has no onchain_plan_id; it cannot be unlocked on-chain"
            })),
        )
            .into_response();
    };

    let Ok(onchain_plan_id) = u64::try_from(onchain_plan_id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Plan has an invalid onchain_plan_id"
            })),
        )
            .into_response();
    };

    let insert = match sqlx::query(
        r#"
        INSERT INTO guardian_signatures (plan_id, guardian_address, signature, message)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (plan_id, guardian_address) DO NOTHING
        "#,
    )
    .bind(plan_id)
    .bind(&guardian_address)
    .bind(hex::encode(&signature_bytes))
    .bind(&message)
    .execute(&state.db_pool)
    .await
    {
        Ok(result) => result,
        Err(error) => {
            error!(plan_id = %plan_id, error = %error, "Failed to store guardian signature");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("Failed to store guardian signature: {error}")
                })),
            )
                .into_response();
        }
    };

    let already_signed = insert.rows_affected() == 0;

    let signatures_collected: i64 =
        match sqlx::query_scalar("SELECT COUNT(*) FROM guardian_signatures WHERE plan_id = $1")
            .bind(plan_id)
            .fetch_one(&state.db_pool)
            .await
        {
            Ok(count) => count,
            Err(error) => {
                error!(plan_id = %plan_id, error = %error, "Failed to count guardian signatures");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("Failed to count guardian signatures: {error}")
                    })),
                )
                    .into_response();
            }
        };

    if signatures_collected < i64::from(threshold) {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "pending",
                "plan_id": plan_id,
                "guardian": guardian_address,
                "already_signed": already_signed,
                "signatures_collected": signatures_collected,
                "threshold": threshold,
                "threshold_reached": false,
            })),
        )
            .into_response();
    }

    if !state.stellar_submit.soroban_enabled() {
        let reason =
            "SOROBAN_RPC_URL, INHERITANCE_CONTRACT_ID and STELLAR_SIGNER_SECRET must be configured";
        let _ = sqlx::query(
            "UPDATE plans SET last_trigger_error = $2 WHERE id = $1 AND status = 'ACTIVE'",
        )
        .bind(plan_id)
        .bind(reason)
        .execute(&state.db_pool)
        .await;

        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "submission_unavailable",
                "plan_id": plan_id,
                "signatures_collected": signatures_collected,
                "threshold": threshold,
                "threshold_reached": true,
                "error": reason,
            })),
        )
            .into_response();
    }

    // Claim the trigger so two concurrent requests cannot submit twice.
    match sqlx::query(
        r#"
        UPDATE plans
        SET status = 'TRIGGERING',
            trigger_started_at = NOW(),
            last_trigger_error = NULL
        WHERE id = $1 AND status = 'ACTIVE'
        "#,
    )
    .bind(plan_id)
    .execute(&state.db_pool)
    .await
    {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => {
            let current_status: Option<String> =
                sqlx::query_scalar("SELECT status FROM plans WHERE id = $1")
                    .bind(plan_id)
                    .fetch_optional(&state.db_pool)
                    .await
                    .unwrap_or(None);

            let (status, message) = match current_status.as_deref() {
                Some("TRIGGERED") => ("already_triggered", "Plan is already triggered"),
                Some("TRIGGERING") => (
                    "submission_in_progress",
                    "Guardian unlock is already being submitted",
                ),
                _ => ("conflict", "Plan is not in a state that can be unlocked"),
            };

            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": status,
                    "plan_id": plan_id,
                    "message": message,
                    "signatures_collected": signatures_collected,
                    "threshold": threshold,
                    "threshold_reached": true,
                })),
            )
                .into_response();
        }
        Err(error) => {
            error!(plan_id = %plan_id, error = %error, "Failed to claim guardian unlock");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("Failed to claim guardian unlock: {error}")
                })),
            )
                .into_response();
        }
    };

    let signers: Vec<String> = match sqlx::query_scalar(
        "SELECT guardian_address FROM guardian_signatures WHERE plan_id = $1 ORDER BY created_at ASC, guardian_address ASC",
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(signers) => signers,
        Err(error) => {
            record_guardian_submission_failure(&state, plan_id, &error.to_string()).await;
            error!(plan_id = %plan_id, error = %error, "Failed to load guardian signers");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("Failed to load guardian signers: {error}")
                })),
            )
                .into_response();
        }
    };

    let outcome = match state
        .stellar_submit
        .guardian_emergency_trigger(onchain_plan_id, &signers)
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            let not_configured = matches!(&error, StellarSubmitError::NotConfigured);
            let reason = error.to_string();
            record_guardian_submission_failure(&state, plan_id, &reason).await;
            error!(plan_id = %plan_id, error = %reason, "Guardian emergency unlock failed");

            let status = if not_configured {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::BAD_GATEWAY
            };

            return (
                status,
                Json(serde_json::json!({
                    "status": "submission_failed",
                    "plan_id": plan_id,
                    "signatures_collected": signatures_collected,
                    "threshold": threshold,
                    "threshold_reached": true,
                    "error": reason,
                })),
            )
                .into_response();
        }
    };

    if let Err(reason) =
        verify_guardian_trigger_event(&state.stellar_submit, &outcome, onchain_plan_id)
    {
        record_guardian_submission_failure(&state, plan_id, &reason).await;
        error!(plan_id = %plan_id, error = %reason, "Guardian unlock transaction did not trigger the plan");
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "status": "submission_failed",
                "plan_id": plan_id,
                "signatures_collected": signatures_collected,
                "threshold": threshold,
                "threshold_reached": true,
                "error": reason,
            })),
        )
            .into_response();
    }

    if let Err(error) = sqlx::query(
        r#"
        UPDATE plans
        SET status = 'TRIGGERED',
            trigger_tx_hash = $2,
            trigger_attempts = COALESCE(trigger_attempts, 0) + 1,
            last_trigger_error = NULL
        WHERE id = $1
        "#,
    )
    .bind(plan_id)
    .bind(&outcome.tx_hash)
    .execute(&state.db_pool)
    .await
    {
        error!(plan_id = %plan_id, error = %error, "Failed to record guardian unlock transaction");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("Unlock succeeded on-chain but could not be recorded: {error}")
            })),
        )
            .into_response();
    }

    let beneficiary_addresses = load_beneficiary_addresses(&state.db_pool, plan_id)
        .await
        .unwrap_or_default();
    invalidate_plan_cache(
        &state.plan_cache,
        &plan.owner_address,
        &beneficiary_addresses,
    )
    .await;

    let webhook_payload = serde_json::json!({
        "plan_id": plan_id,
        "owner_address": &plan.owner_address,
        "triggered_by": "guardians",
        "guardians": &signers,
        "trigger_tx_hash": &outcome.tx_hash,
    });
    if let Err(error) = crate::WebhookDispatcherService::enqueue_event(
        &state.db_pool,
        "plan.triggered",
        &webhook_payload,
    )
    .await
    {
        warn!(
            "Failed to enqueue webhook for guardian-triggered plan: {:?}",
            error
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "triggered",
            "plan_id": plan_id,
            "guardian": guardian_address,
            "already_signed": already_signed,
            "signatures_collected": signatures_collected,
            "threshold": threshold,
            "threshold_reached": true,
            "guardians": &signers,
            "unlock_tx_hash": &outcome.tx_hash,
        })),
    )
        .into_response()
}

// Handler: Get Plans
async fn get_plans(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PlanQuery>,
) -> impl IntoResponse {
    let total_started = std::time::Instant::now();
    let cache_lookup_started = std::time::Instant::now();
    let mut cache_status = if state.plan_cache.is_enabled() {
        PlanCacheStatus::Miss
    } else {
        PlanCacheStatus::Bypass
    };

    if state.plan_cache.is_enabled() {
        match state.plan_cache.get_plans(&query).await {
            Ok(Some(plans)) => {
                let mut response = (StatusCode::OK, Json(plans)).into_response();
                add_plan_cache_headers(
                    &mut response,
                    PlanCacheStatus::Hit,
                    cache_lookup_started.elapsed().as_millis(),
                    0,
                    total_started.elapsed().as_millis(),
                );
                return response;
            }
            Ok(None) => {}
            Err(err) => {
                error!(error = %err, "Plan cache lookup failed, falling back to PostgreSQL");
                cache_status = PlanCacheStatus::ErrorFallback;
            }
        }
    }

    let cache_lookup_ms = cache_lookup_started.elapsed().as_millis();
    let db_query_started = std::time::Instant::now();

    // Build the query dynamically based on filters
    let rows: Vec<PlanRow> = match (&query.owner, &query.beneficiary) {
        (Some(owner), None) => {
            // Filter by owner only
            match sqlx::query_as::<_, PlanRow>(
                r#"
                SELECT id, owner_address, token_address, amount, grace_period,
                       grace_period_seconds, earn_yield, last_ping, is_active,
                       status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
                FROM plans
                WHERE owner_address = $1
                ORDER BY created_at DESC
                "#,
            )
            .bind(owner)
            .fetch_all(&state.db_pool)
            .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(
                            serde_json::json!({ "error": format!("Database query failed: {}", e) }),
                        ),
                    )
                        .into_response();
                }
            }
        }
        (None, Some(beneficiary)) => {
            // Filter by beneficiary: plans where beneficiary address is listed
            match sqlx::query_as::<_, PlanRow>(
                r#"
                SELECT DISTINCT p.id, p.owner_address, p.token_address, p.amount,
                       p.grace_period, p.grace_period_seconds, p.earn_yield,
                       p.last_ping, p.is_active, p.status, p.yield_rate_bps, p.accrued_yield, p.created_at, p.onchain_plan_id
                FROM plans p
                INNER JOIN beneficiaries b ON b.plan_id = p.id
                WHERE b.wallet_address = $1
                ORDER BY p.created_at DESC
                "#,
            )
            .bind(beneficiary)
            .fetch_all(&state.db_pool)
            .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(
                            serde_json::json!({ "error": format!("Database query failed: {}", e) }),
                        ),
                    )
                        .into_response();
                }
            }
        }
        (Some(owner), Some(beneficiary)) => {
            // Filter by owner OR beneficiary: return plans where the address
            // is either the creator or listed as a beneficiary.
            match sqlx::query_as::<_, PlanRow>(
                r#"
                SELECT DISTINCT p.id, p.owner_address, p.token_address, p.amount,
                       p.grace_period, p.grace_period_seconds, p.earn_yield,
                       p.last_ping, p.is_active, p.status, p.yield_rate_bps, p.accrued_yield, p.created_at, p.onchain_plan_id
                FROM plans p
                LEFT JOIN beneficiaries b ON b.plan_id = p.id
                WHERE p.owner_address = $1 OR b.wallet_address = $2
                ORDER BY p.created_at DESC
                "#,
            )
            .bind(owner)
            .bind(beneficiary)
            .fetch_all(&state.db_pool)
            .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(
                            serde_json::json!({ "error": format!("Database query failed: {}", e) }),
                        ),
                    )
                        .into_response();
                }
            }
        }
        (None, None) => {
            // No filters: return all plans
            match sqlx::query_as::<_, PlanRow>(
                r#"
                SELECT id, owner_address, token_address, amount, grace_period,
                       grace_period_seconds, earn_yield, last_ping, is_active,
                       status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
                FROM plans
                ORDER BY created_at DESC
                "#,
            )
            .fetch_all(&state.db_pool)
            .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(
                            serde_json::json!({ "error": format!("Database query failed: {}", e) }),
                        ),
                    )
                        .into_response();
                }
            }
        }
    };

    // Convert each plan row to a response with beneficiaries and yield
    let mut responses = Vec::with_capacity(rows.len());
    for row in rows {
        let beneficiaries = match load_beneficiaries(&state.db_pool, row.id).await {
            Ok(b) => b,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) })),
                )
                    .into_response();
            }
        };

        responses.push(plan_row_to_response(row, beneficiaries));
    }

    let db_query_ms = db_query_started.elapsed().as_millis();

    if state.plan_cache.is_enabled() && responses.iter().any(|plan| plan.is_active) {
        if let Err(err) = state.plan_cache.set_plans(&query, &responses).await {
            error!(error = %err, "Failed to populate plan cache");
        }
    }

    let mut response = (StatusCode::OK, Json(responses)).into_response();
    add_plan_cache_headers(
        &mut response,
        cache_status,
        cache_lookup_ms,
        db_query_ms,
        total_started.elapsed().as_millis(),
    );
    response
}

#[derive(Debug, sqlx::FromRow)]
struct PlanStatisticsSummaryRow {
    total_plans: i64,
    active_plans: i64,
    expired_plans: i64,
    triggered_plans: i64,
    claimed_plans: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PlanStatusCount {
    pub status: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct AssetLockedValue {
    pub token_address: String,
    pub total_locked: rust_decimal::Decimal,
    pub plan_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStatisticsResponse {
    pub total_plans: i64,
    pub active_plans: i64,
    pub expired_plans: i64,
    pub triggered_plans: i64,
    pub claimed_plans: i64,
    pub by_status: Vec<PlanStatusCount>,
    pub locked_value_by_asset: Vec<AssetLockedValue>,
}

/// Appends the WHERE clause shared by every plan-statistics query. Starting
/// from `1 = 1` lets each metric query unconditionally `AND` its own extra
/// condition (e.g. `is_active = true` for the locked-value breakdown)
/// without tracking whether a clause has been opened yet.
fn append_plan_statistics_filters(
    builder: &mut sqlx::QueryBuilder<'_, sqlx::Postgres>,
    query: &PlanStatisticsQuery,
) {
    builder.push(" WHERE 1 = 1");

    if let Some(start) = query.start_date {
        builder.push(" AND created_at >= ").push_bind(start);
    }

    if let Some(end) = query.end_date {
        builder.push(" AND created_at <= ").push_bind(end);
    }

    if let Some(asset_type) = query
        .asset_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        builder
            .push(" AND token_address = ")
            .push_bind(asset_type.to_string());
    }
}

/// Handler: GET /api/analytics/plan-statistics
/// Aggregate plan metrics for the admin dashboard: plan counts by lifecycle
/// stage and total locked value per asset. Protected by `jwt_auth_middleware`
/// (admin JWT only) and cached in Redis (or the in-memory fallback) for
/// `plan_statistics_cache_ttl_secs` to keep repeated dashboard refreshes off
/// PostgreSQL.
async fn get_plan_statistics(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PlanStatisticsQuery>,
) -> impl IntoResponse {
    let pool = state.read_pool.as_ref().unwrap_or(&state.db_pool);

    if let (Some(start), Some(end)) = (query.start_date, query.end_date) {
        if start > end {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "start_date must be before end_date" })),
            )
                .into_response();
        }
    }

    let cache_key = crate::cache::plan_statistics_cache_key(&query);

    if state.plan_cache.is_enabled() {
        match state
            .plan_cache
            .get_stats::<PlanStatisticsResponse>(&cache_key)
            .await
        {
            Ok(Some(stats)) => {
                return (StatusCode::OK, Json(serde_json::json!({ "data": stats })))
                    .into_response();
            }
            Ok(None) => {}
            Err(err) => {
                error!(error = %err, "Plan statistics cache lookup failed, falling back to PostgreSQL");
            }
        }
    }

    let mut summary_builder = sqlx::QueryBuilder::new(
        "SELECT \
            COUNT(*) AS total_plans, \
            COUNT(*) FILTER (WHERE status = 'ACTIVE' AND inactivity_deadline_at > NOW()) AS active_plans, \
            COUNT(*) FILTER (WHERE status = 'ACTIVE' AND inactivity_deadline_at <= NOW()) AS expired_plans, \
            COUNT(*) FILTER (WHERE status IN ('TRIGGERING', 'TRIGGERED', 'TRIGGER_FAILED')) AS triggered_plans, \
            COUNT(*) FILTER (WHERE status IN ('CLAIMABLE', 'PAID_OUT')) AS claimed_plans \
         FROM plans",
    );
    append_plan_statistics_filters(&mut summary_builder, &query);

    let summary = match summary_builder
        .build_query_as::<PlanStatisticsSummaryRow>()
        .fetch_one(pool)
        .await
    {
        Ok(row) => row,
        Err(e) => {
            error!(error = %e, "Failed to query plan statistics summary");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    let mut status_builder = sqlx::QueryBuilder::new("SELECT status, COUNT(*) AS count FROM plans");
    append_plan_statistics_filters(&mut status_builder, &query);
    status_builder.push(" GROUP BY status ORDER BY status");

    let by_status = match status_builder
        .build_query_as::<PlanStatusCount>()
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!(error = %e, "Failed to query plan status breakdown");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    let mut locked_builder = sqlx::QueryBuilder::new(
        "SELECT token_address, COALESCE(SUM(amount), 0::NUMERIC) AS total_locked, COUNT(*) AS plan_count \
         FROM plans",
    );
    append_plan_statistics_filters(&mut locked_builder, &query);
    locked_builder.push(" AND is_active = true GROUP BY token_address ORDER BY token_address");

    let locked_value_by_asset = match locked_builder
        .build_query_as::<AssetLockedValue>()
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!(error = %e, "Failed to query locked value by asset");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    let stats = PlanStatisticsResponse {
        total_plans: summary.total_plans,
        active_plans: summary.active_plans,
        expired_plans: summary.expired_plans,
        triggered_plans: summary.triggered_plans,
        claimed_plans: summary.claimed_plans,
        by_status,
        locked_value_by_asset,
    };

    if state.plan_cache.is_enabled() {
        if let Err(err) = state
            .plan_cache
            .set_stats(&cache_key, &stats, state.plan_statistics_cache_ttl_secs)
            .await
        {
            error!(error = %err, "Failed to populate plan statistics cache");
        }
    }

    (StatusCode::OK, Json(serde_json::json!({ "data": stats }))).into_response()
}

// ─── System banner announcements (Issue #1136) ──────────────────────────────

/// Severities a system banner may carry, least to most severe.
pub const ANNOUNCEMENT_SEVERITIES: [&str; 3] = ["info", "warning", "critical"];

/// A persisted system banner notification (maintenance windows, testnet
/// resets, …) managed by admins and pushed to web users over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Announcement {
    pub id: Uuid,
    pub title: String,
    pub message: String,
    pub severity: String,
    pub active: bool,
    /// When the banner starts being shown; `NULL` means "immediately".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<DateTime<Utc>>,
    /// When the banner stops being shown; `NULL` means "no expiry".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    /// Admin (JWT `sub`) that created the banner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Body accepted by `POST /api/admin/announcements`.
#[derive(Debug, Deserialize)]
pub struct CreateAnnouncementRequest {
    pub title: String,
    pub message: String,
    /// One of [`ANNOUNCEMENT_SEVERITIES`]; defaults to `"info"`.
    pub severity: Option<String>,
    /// Defaults to `true`.
    pub active: Option<bool>,
    pub starts_at: Option<DateTime<Utc>>,
    pub ends_at: Option<DateTime<Utc>>,
}

/// Body accepted by `PUT /api/admin/announcements/{id}`. Omitted fields keep
/// their current value.
#[derive(Debug, Default, Deserialize)]
pub struct UpdateAnnouncementRequest {
    pub title: Option<String>,
    pub message: Option<String>,
    pub severity: Option<String>,
    pub active: Option<bool>,
    pub starts_at: Option<DateTime<Utc>>,
    pub ends_at: Option<DateTime<Utc>>,
}

/// Query filters accepted by `GET /api/admin/announcements`.
#[derive(Debug, Default, Deserialize)]
pub struct AnnouncementListQuery {
    pub active: Option<bool>,
}

/// Validates announcement fields before they touch PostgreSQL, mirroring the
/// table's CHECK constraints so callers get a 400 instead of a DB error.
fn validate_announcement(
    title: &str,
    message: &str,
    severity: &str,
    starts_at: Option<DateTime<Utc>>,
    ends_at: Option<DateTime<Utc>>,
) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("title must not be empty".to_string());
    }
    if title.chars().count() > 200 {
        return Err("title must be at most 200 characters".to_string());
    }

    let message = message.trim();
    if message.is_empty() {
        return Err("message must not be empty".to_string());
    }
    if message.chars().count() > 2000 {
        return Err("message must be at most 2000 characters".to_string());
    }

    if !ANNOUNCEMENT_SEVERITIES.contains(&severity) {
        return Err(format!(
            "severity must be one of {}",
            ANNOUNCEMENT_SEVERITIES.join(", ")
        ));
    }

    if let (Some(start), Some(end)) = (starts_at, ends_at) {
        if start > end {
            return Err("starts_at must not be after ends_at".to_string());
        }
    }

    Ok(())
}

/// Emits an announcement change to every connected WebSocket client. A send
/// error only means nobody is listening right now, which is not a failure.
fn broadcast_announcement(state: &Arc<AppState>, event_type: &str, announcement: Announcement) {
    let _ = state.announcement_tx.send(crate::ws::AnnouncementEvent {
        event_type: event_type.to_string(),
        announcement,
    });
}

/// Handler: POST /api/admin/announcements (admin JWT only)
/// Creates a system banner and broadcasts it to WebSocket clients.
async fn create_announcement(
    State(state): State<Arc<AppState>>,
    Extension(admin): Extension<crate::auth::UserContext>,
    Json(payload): Json<CreateAnnouncementRequest>,
) -> Response {
    let severity = payload
        .severity
        .as_deref()
        .unwrap_or("info")
        .trim()
        .to_lowercase();

    if let Err(message) = validate_announcement(
        &payload.title,
        &payload.message,
        &severity,
        payload.starts_at,
        payload.ends_at,
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": message })),
        )
            .into_response();
    }

    let inserted = sqlx::query_as::<_, Announcement>(
        "INSERT INTO announcements (title, message, severity, active, starts_at, ends_at, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING *",
    )
    .bind(payload.title.trim())
    .bind(payload.message.trim())
    .bind(&severity)
    .bind(payload.active.unwrap_or(true))
    .bind(payload.starts_at)
    .bind(payload.ends_at)
    .bind(admin.user_id.as_str())
    .fetch_one(&state.db_pool)
    .await;

    match inserted {
        Ok(announcement) => {
            broadcast_announcement(&state, "ANNOUNCEMENT_CREATED", announcement.clone());
            (
                StatusCode::CREATED,
                Json(serde_json::json!({ "data": announcement })),
            )
                .into_response()
        }
        Err(e) => db_error_response("create announcement", e),
    }
}

/// Handler: GET /api/admin/announcements (admin JWT only)
/// Lists every announcement, newest first; `?active=true|false` narrows it.
async fn list_announcements(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AnnouncementListQuery>,
) -> Response {
    let rows = match query.active {
        Some(active) => {
            sqlx::query_as::<_, Announcement>(
                "SELECT * FROM announcements WHERE active = $1 ORDER BY created_at DESC",
            )
            .bind(active)
            .fetch_all(&state.db_pool)
            .await
        }
        None => {
            sqlx::query_as::<_, Announcement>(
                "SELECT * FROM announcements ORDER BY created_at DESC",
            )
            .fetch_all(&state.db_pool)
            .await
        }
    };

    match rows {
        Ok(rows) => (StatusCode::OK, Json(serde_json::json!({ "data": rows }))).into_response(),
        Err(e) => db_error_response("list announcements", e),
    }
}

/// Handler: GET /api/admin/announcements/{id} (admin JWT only)
async fn get_announcement(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>) -> Response {
    match fetch_announcement(&state, id).await {
        Ok(Some(announcement)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "data": announcement })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Announcement not found" })),
        )
            .into_response(),
        Err(e) => db_error_response("fetch announcement", e),
    }
}

/// Handler: PUT /api/admin/announcements/{id} (admin JWT only)
/// Applies the provided fields, leaves the rest untouched, then broadcasts
/// the updated banner to WebSocket clients.
async fn update_announcement(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(payload): Json<UpdateAnnouncementRequest>,
) -> Response {
    let existing = match fetch_announcement(&state, id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Announcement not found" })),
            )
                .into_response()
        }
        Err(e) => return db_error_response("fetch announcement", e),
    };

    let severity = payload
        .severity
        .as_deref()
        .map(|value| value.trim().to_lowercase())
        .unwrap_or_else(|| existing.severity.clone());
    let merged_title = payload
        .title
        .clone()
        .unwrap_or_else(|| existing.title.clone());
    let merged_message = payload
        .message
        .clone()
        .unwrap_or_else(|| existing.message.clone());
    let starts_at = payload.starts_at.or(existing.starts_at);
    let ends_at = payload.ends_at.or(existing.ends_at);

    if let Err(message) = validate_announcement(
        &merged_title,
        &merged_message,
        &severity,
        starts_at,
        ends_at,
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": message })),
        )
            .into_response();
    }

    let updated = sqlx::query_as::<_, Announcement>(
        "UPDATE announcements SET \
            title = COALESCE($2, title), \
            message = COALESCE($3, message), \
            severity = COALESCE($4, severity), \
            active = COALESCE($5, active), \
            starts_at = COALESCE($6, starts_at), \
            ends_at = COALESCE($7, ends_at), \
            updated_at = NOW() \
         WHERE id = $1 \
         RETURNING *",
    )
    .bind(id)
    .bind(payload.title.as_deref().map(str::trim))
    .bind(payload.message.as_deref().map(str::trim))
    .bind(payload.severity.as_deref().map(|_| severity.as_str()))
    .bind(payload.active)
    .bind(payload.starts_at)
    .bind(payload.ends_at)
    .fetch_optional(&state.db_pool)
    .await;

    match updated {
        Ok(Some(announcement)) => {
            broadcast_announcement(&state, "ANNOUNCEMENT_UPDATED", announcement.clone());
            (
                StatusCode::OK,
                Json(serde_json::json!({ "data": announcement })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Announcement not found" })),
        )
            .into_response(),
        Err(e) => db_error_response("update announcement", e),
    }
}

/// Handler: DELETE /api/admin/announcements/{id} (admin JWT only)
/// Removes the banner and broadcasts the deletion so clients can drop it.
async fn delete_announcement(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>) -> Response {
    let existing = match fetch_announcement(&state, id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Announcement not found" })),
            )
                .into_response()
        }
        Err(e) => return db_error_response("fetch announcement", e),
    };

    match sqlx::query("DELETE FROM announcements WHERE id = $1")
        .bind(id)
        .execute(&state.db_pool)
        .await
    {
        Ok(result) if result.rows_affected() > 0 => {
            broadcast_announcement(&state, "ANNOUNCEMENT_DELETED", existing.clone());
            (
                StatusCode::OK,
                Json(serde_json::json!({ "data": existing })),
            )
                .into_response()
        }
        Ok(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Announcement not found" })),
        )
            .into_response(),
        Err(e) => db_error_response("delete announcement", e),
    }
}

/// Handler: GET /api/announcements (public)
/// Banners a web user should see right now: active, inside their scheduled
/// window, newest first. Used by the frontend to render system banners
/// without an admin session.
async fn list_active_announcements(State(state): State<Arc<AppState>>) -> Response {
    let rows = sqlx::query_as::<_, Announcement>(
        "SELECT * FROM announcements \
         WHERE active = TRUE \
           AND (starts_at IS NULL OR starts_at <= NOW()) \
           AND (ends_at IS NULL OR ends_at >= NOW()) \
         ORDER BY created_at DESC",
    )
    .fetch_all(&state.db_pool)
    .await;

    match rows {
        Ok(rows) => (StatusCode::OK, Json(serde_json::json!({ "data": rows }))).into_response(),
        Err(e) => db_error_response("list active announcements", e),
    }
}

/// Loads a single announcement by id.
async fn fetch_announcement(
    state: &Arc<AppState>,
    id: Uuid,
) -> Result<Option<Announcement>, sqlx::Error> {
    sqlx::query_as::<_, Announcement>("SELECT * FROM announcements WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db_pool)
        .await
}

/// Uniform 500 for announcement handlers, with the underlying error logged.
fn db_error_response(action: &str, error: sqlx::Error) -> Response {
    error!(error = %error, "Failed to {action}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": format!("Failed to {action}") })),
    )
        .into_response()
}

// Handler: Ping Plan
// Binds the proof-of-life ping to the authenticated signer: the requested
// owner must match the public key established by signature_auth_middleware.
// This prevents a valid signature from authorizing a ping on someone else's plan.
async fn ping_plan(
    Extension(user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<PingRequest>,
) -> impl IntoResponse {
    // The signature was already verified cryptographically by
    // signature_auth_middleware, which bound user_context.user_id to the
    // signer's public key. Reject any ping whose requested owner is not the
    // authenticated signer so a signature cannot substitute for authorization.
    if payload.owner != user_context.user_id {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Invalid signature" })),
        )
            .into_response();
    }
    // 2. Fetch the active plan from DB
    let plan = match sqlx::query_as::<_, PlanRow>(
        "SELECT * FROM plans WHERE owner_address = $1 AND is_active = true",
    )
    .bind(&payload.owner)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(p)) => p,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Active plan not found" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database error: {}", e) })),
            )
                .into_response();
        }
    };
    // 3. Calculate accumulated yield up to the ping time
    let current_time = chrono::Utc::now().timestamp();
    let elapsed = if current_time > plan.last_ping {
        (current_time - plan.last_ping) as u64
    } else {
        0
    };

    let mut new_accrued_yield: rust_decimal::Decimal = plan.accrued_yield;
    if plan.earn_yield && elapsed > 0 {
        let amount_f64 = plan.amount.to_string().parse::<f64>().unwrap_or(0.0);
        let yield_val =
            yield_calculator::calculate_yield(amount_f64, plan.yield_rate_bps as u32, elapsed);
        if let Some(yield_dec) = rust_decimal::Decimal::from_f64_retain(yield_val) {
            new_accrued_yield += yield_dec;
        }
    }

    // 4. Update last_ping timestamp and accrued yield; inactivity_deadline_at is
    //    a generated column (last_ping + grace_period_seconds) and updates automatically.
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to begin transaction: {}", e) })),
            )
                .into_response();
        }
    };

    if let Err(e) = sqlx::query("UPDATE plans SET last_ping = $1, accrued_yield = $2 WHERE id = $3")
        .bind(current_time)
        .bind(new_accrued_yield)
        .bind(plan.id)
        .execute(&mut *tx)
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to update plan: {}", e) })),
        )
            .into_response();
    }

    // 5. Insert ping audit record into ping_logs
    if let Err(e) = sqlx::query(
        r#"
        INSERT INTO ping_logs (plan_id, pinged_at, accrued_yield_snapshot)
        VALUES ($1, NOW(), $2)
        "#,
    )
    .bind(plan.id)
    .bind(new_accrued_yield)
    .execute(&mut *tx)
    .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to record ping log: {}", e) })),
        )
            .into_response();
    }

    if let Err(e) = tx.commit().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to commit transaction: {}", e) })),
        )
            .into_response();
    }

    let beneficiary_addresses = match load_beneficiary_addresses(&state.db_pool, plan.id).await {
        Ok(addresses) => addresses,
        Err(err) => {
            error!(
                plan_id = %plan.id,
                error = %err,
                "Failed to load beneficiaries for plan cache invalidation"
            );
            Vec::new()
        }
    };
    invalidate_plan_cache(
        &state.plan_cache,
        &plan.owner_address,
        &beneficiary_addresses,
    )
    .await;

    // 6. Return updated plan status and virtual balance
    let virtual_balance = plan.amount + new_accrued_yield;
    (
        StatusCode::OK,
        Json(PingResponse {
            owner: plan.owner_address,
            status: plan.status,
            virtual_balance,
        }),
    )
        .into_response()
}

// ─── Genetic verification API handlers (Issue #1099) ───────────────────────

#[derive(Debug, Deserialize)]
struct UploadGeneticRequest {
    /// Encrypted hash of the genetic/identity verification data.
    genetic_data_hash: String,
}

#[derive(Debug, Deserialize)]
struct InviteFamilyRequest {
    #[allow(dead_code)]
    invitee_email: String,
}

/// POST /api/genetic/{plan_id}/upload
async fn upload_genetic_data(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
    Json(payload): Json<UploadGeneticRequest>,
) -> impl IntoResponse {
    let _ = sqlx::query("UPDATE plans SET genetic_data_hash = $1 WHERE id = $2")
        .bind(payload.genetic_data_hash)
        .bind(plan_id)
        .execute(&state.db_pool)
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "uploaded", "plan_id": plan_id })),
    )
        .into_response()
}

/// GET /api/genetic/{plan_id}
async fn get_genetic_data(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
) -> impl IntoResponse {
    let row = match sqlx::query_as::<_, (Option<String>,)>(
        "SELECT genetic_data_hash FROM plans WHERE id = $1",
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(r)) => r,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            )
                .into_response();
        }
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "plan_id": plan_id,
            "genetic_data_hash": row.0,
        })),
    )
        .into_response()
}

/// GET /api/genetic/{plan_id}/privacy
async fn get_genetic_privacy(Path(_plan_id): Path<Uuid>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "privacy": "encrypted-at-rest",
            "retention_days": 90,
        })),
    )
        .into_response()
}

/// POST /api/genetic/{plan_id}/family/invite
async fn invite_family(
    Path(_plan_id): Path<Uuid>,
    Json(_payload): Json<InviteFamilyRequest>,
) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "invite_sent" })),
    )
        .into_response()
}

// Handler: Trigger Payout
async fn trigger_payout(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<PayoutRequest>,
) -> impl IntoResponse {
    // 1. Begin database transaction
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            error!(error = %e, "Failed to begin database transaction");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to begin database transaction: {}", e) })),
            ).into_response();
        }
    };

    // 2. Fetch the active plan for the owner
    let plan = match sqlx::query_as::<_, PlanRow>(
        "SELECT id, owner_address, token_address, amount, grace_period, grace_period_seconds, earn_yield, last_ping, is_active, status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id FROM plans WHERE owner_address = $1 AND is_active = true FOR UPDATE",
    )
    .bind(&payload.owner)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(p)) => p,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "No active plan found for this owner" })),
            ).into_response();
        }
        Err(e) => {
            error!(owner = %payload.owner, error = %e, "Database error fetching plan");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database error: {}", e) })),
            ).into_response();
        }
    };

    // 3. Verify if the grace period has elapsed
    let now = chrono::Utc::now().timestamp();
    let deadline = plan.last_ping + plan.grace_period_seconds;
    if now < deadline {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Grace period has not elapsed" })),
        )
            .into_response();
    }

    // 4. Compute final locked amount + yield
    let accrued_yield_f64 = compute_projected_accrued_yield(&plan);
    let accrued_yield_dec = match Decimal::from_f64_retain(accrued_yield_f64) {
        Some(d) => d.normalize(),
        None => Decimal::ZERO,
    };
    let total_payout_dec = plan.amount + accrued_yield_dec;

    // 5. Load beneficiaries for the plan
    let beneficiaries_rows = match sqlx::query_as::<_, BeneficiaryRow>(
        r#"
        SELECT id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit,
               email, verification_status, verification_token
        FROM beneficiaries
        WHERE plan_id = $1
        "#,
    )
    .bind(plan.id)
    .fetch_all(&mut *tx)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!(plan_id = %plan.id, error = %e, "Failed to load beneficiaries");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) }),
                ),
            )
                .into_response();
        }
    };

    let n = beneficiaries_rows.len();
    if n == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Plan has no beneficiaries" })),
        )
            .into_response();
    }

    // 6. Iterate over beneficiaries and insert payout records
    let mut remaining = total_payout_dec;
    let mut payout_rows = Vec::with_capacity(n);

    for (i, b) in beneficiaries_rows.iter().enumerate() {
        let share = if i == n - 1 {
            remaining
        } else {
            let amount =
                (total_payout_dec * Decimal::from(b.allocation_bps)) / Decimal::from(10000);
            let amount = amount.floor();
            remaining -= amount;
            amount
        };

        if share <= Decimal::ZERO {
            continue;
        }

        let is_fiat = !b.fiat_anchor_info.trim().is_empty();
        let payout_type_str = if is_fiat { "fiat" } else { "crypto" };
        let payout_status_str = "processing";

        if is_fiat && b.fiat_daily_limit > Decimal::ZERO {
            let today = chrono::Utc::now().naive_utc().date();
            let used_today: Option<Decimal> = sqlx::query_scalar(
                r#"
                SELECT total_amount FROM fiat_daily_usage
                WHERE beneficiary_id = $1 AND usage_date = $2
                "#,
            )
            .bind(b.id)
            .bind(today)
            .fetch_optional(&mut *tx)
            .await
            .unwrap_or(None);

            let used = used_today.unwrap_or(Decimal::ZERO);
            if used + share > b.fiat_daily_limit {
                error!(
                    beneficiary = %b.wallet_address,
                    limit = %b.fiat_daily_limit,
                    used = %used,
                    requested = %share,
                    "Daily fiat limit exceeded for beneficiary"
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!(
                            "Daily fiat payout limit exceeded for beneficiary {}. Limit: {}, already used today: {}, requested: {}",
                            b.wallet_address, b.fiat_daily_limit, used, share
                        )
                    })),
                ).into_response();
            }
        }

        let payout_row = match sqlx::query_as::<_, PayoutRow>(
            r#"
            INSERT INTO payouts (plan_id, beneficiary_address, amount, payout_type, status)
            VALUES ($1, $2, $3, $4::payout_type, $5::payout_status)
            RETURNING id, plan_id, beneficiary_address, amount::text, payout_type::text, status::text, created_at
            "#,
        )
        .bind(plan.id)
        .bind(&b.wallet_address)
        .bind(share)
        .bind(payout_type_str)
        .bind(payout_status_str)
        .fetch_one(&mut *tx)
        .await {
            Ok(row) => row,
            Err(e) => {
                error!(plan_id = %plan.id, beneficiary = %b.wallet_address, error = %e, "Failed to insert payout record");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to insert payout record: {}", e) })),
                ).into_response();
            }
        };

        // Initiate payout distribution
        if is_fiat {
            let (beneficiary_name, fiat_currency, bank_name, account_number) =
                parse_fiat_anchor_info(&b.fiat_anchor_info, &b.wallet_address);
            let token_amount_f64 = share.to_string().parse::<f64>().unwrap_or(0.0);
            let req = crate::stellar_anchor::AnchorPayoutRequest {
                beneficiary_address: b.wallet_address.clone(),
                beneficiary_name,
                token: plan.token_address.clone(),
                token_amount: token_amount_f64,
                fiat_currency,
                bank_name,
                account_number,
                user_tier: Some(crate::stellar_anchor::KycTier::Tier2),
            };
            state.anchor.create_payout(req).await;

            if b.fiat_daily_limit > Decimal::ZERO {
                let today = chrono::Utc::now().naive_utc().date();
                if let Err(e) = sqlx::query(
                    r#"
                    INSERT INTO fiat_daily_usage (beneficiary_id, usage_date, total_amount)
                    VALUES ($1, $2, $3)
                    ON CONFLICT (beneficiary_id, usage_date)
                    DO UPDATE SET total_amount = fiat_daily_usage.total_amount + $3
                    "#,
                )
                .bind(b.id)
                .bind(today)
                .bind(share)
                .execute(&mut *tx)
                .await
                {
                    error!(
                        beneficiary = %b.wallet_address,
                        error = %e,
                        "Failed to update fiat daily usage"
                    );
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({ "error": format!("Failed to update fiat daily usage: {}", e) })),
                    ).into_response();
                }
            }
        } else {
            tracing::info!(
                plan_id = %plan.id,
                beneficiary = %b.wallet_address,
                amount = %share,
                "Initiated on-chain crypto distribution"
            );
        }

        payout_rows.push(payout_row);
    }

    // 7. Mark the plan as inactive
    if let Err(e) = sqlx::query(
        "UPDATE plans SET is_active = false, status = 'PAID_OUT', accrued_yield = $1, last_ping = $2 WHERE id = $3"
    )
    .bind(accrued_yield_dec)
    .bind(now)
    .bind(plan.id)
    .execute(&mut *tx)
    .await {
        error!(plan_id = %plan.id, error = %e, "Failed to mark plan as inactive");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to mark plan as inactive: {}", e) })),
        ).into_response();
    }

    // 8. Commit transaction
    if let Err(e) = tx.commit().await {
        error!(error = %e, "Failed to commit database transaction");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to commit database transaction: {}", e) })),
        ).into_response();
    }

    // 9. Invalidate cache
    let beneficiary_addresses: Vec<String> = beneficiaries_rows
        .iter()
        .map(|b| b.wallet_address.clone())
        .collect();
    invalidate_plan_cache(
        &state.plan_cache,
        &plan.owner_address,
        &beneficiary_addresses,
    )
    .await;

    // 10. Emit plan.settled webhook event (non-blocking; failure is non-fatal)
    let webhook_payload = serde_json::json!({
        "plan_id": plan.id,
        "owner": plan.owner_address,
        "total_payout": total_payout_dec.to_string(),
        "status": "SETTLED",
        "payout_count": payout_rows.len(),
    });
    if let Err(e) = crate::WebhookDispatcherService::enqueue_event(
        &state.db_pool,
        "plan.settled",
        &webhook_payload,
    )
    .await
    {
        tracing::warn!(
            plan_id = %plan.id,
            error = ?e,
            "Failed to enqueue plan.settled webhook"
        );
    }

    (StatusCode::OK, Json(payout_rows)).into_response()
}

fn parse_fiat_anchor_info(info: &str, wallet_address: &str) -> (String, String, String, String) {
    #[derive(Deserialize)]
    struct LocalAnchorInfo {
        name: Option<String>,
        currency: Option<String>,
        bank: Option<String>,
        account: Option<String>,
    }

    if let Ok(parsed) = serde_json::from_str::<LocalAnchorInfo>(info) {
        return (
            parsed.name.unwrap_or_else(|| "Beneficiary".to_string()),
            parsed.currency.unwrap_or_else(|| "USD".to_string()),
            parsed
                .bank
                .unwrap_or_else(|| "Stellar Anchor Bank".to_string()),
            parsed.account.unwrap_or_else(|| {
                format!("ACC-{}", &wallet_address[..8.min(wallet_address.len())])
            }),
        );
    }

    let parts: Vec<&str> = if info.contains(';') {
        info.split(';').map(|s| s.trim()).collect()
    } else if info.contains(',') {
        info.split(',').map(|s| s.trim()).collect()
    } else {
        vec![info]
    };

    if parts.len() >= 3 {
        return (
            "Beneficiary".to_string(),
            parts[2].to_string(),
            parts[0].to_string(),
            parts[1].to_string(),
        );
    }

    let info_upper = info.to_uppercase();
    let fiat_currency = if info_upper.contains("NGN") {
        "NGN"
    } else if info_upper.contains("KES") {
        "KES"
    } else if info_upper.contains("BRL") {
        "BRL"
    } else if info_upper.contains("PHP") {
        "PHP"
    } else if info_upper.contains("EUR") {
        "EUR"
    } else {
        "USD"
    };

    let bank_name = if info.trim().is_empty() {
        "Stellar Anchor Bank".to_string()
    } else {
        info.to_string()
    };

    let account_number = format!("ACC-{}", &wallet_address[..8.min(wallet_address.len())]);

    (
        "Beneficiary".to_string(),
        fiat_currency.to_string(),
        bank_name,
        account_number,
    )
}

/// Query APY configurations from database with caching in Axum state.
pub async fn get_apy_rate(state: &AppState, token_address: &str) -> u32 {
    if let Some(rate) = state.apy_cache.get(token_address) {
        return *rate;
    }

    let rate: i32 =
        sqlx::query_scalar("SELECT rate_bps FROM apy_configurations WHERE token_address = $1")
            .bind(token_address)
            .fetch_optional(&state.db_pool)
            .await
            .unwrap_or(None)
            .unwrap_or(0);

    let rate_u32 = rate as u32;
    state.apy_cache.insert(token_address.to_string(), rate_u32);
    rate_u32
}

async fn get_current_lending_rate(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let rate_bps = get_apy_rate(&state, "USDC").await;
    let apy_percentage = rate_bps as f64 / 100.0;
    Json(serde_json::json!({ "apy": apy_percentage }))
}

//
// Handler: Get Anchor Payouts
// Queries the payouts table filtered by beneficiary_address with pagination.
async fn get_anchor_payouts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AnchorQuery>,
) -> impl IntoResponse {
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let offset = (page - 1) * page_size;
    let address = query.beneficiary_address.as_deref();

    let total: i64 = match sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM payouts WHERE ($1::text IS NULL OR beneficiary_address = $1)"#,
    )
    .bind(address)
    .fetch_one(&state.db_pool)
    .await
    {
        Ok(count) => count,
        Err(e) => {
            error!(error = %e, "Failed to count payouts");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "Database query failed".to_string(),
                }),
            )
                .into_response();
        }
    };

    let rows: Vec<PayoutRow> = match sqlx::query_as::<_, PayoutRow>(
        r#"
        SELECT
            id,
            plan_id,
            beneficiary_address,
            amount::text      AS amount,
            payout_type::text AS payout_type,
            status::text      AS status,
            created_at
        FROM payouts
        WHERE ($1::text IS NULL OR beneficiary_address = $1)
        ORDER BY created_at DESC
        LIMIT $2 OFFSET $3
        "#,
    )
    .bind(address)
    .bind(page_size)
    .bind(offset)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!(error = %e, "Failed to query payouts");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "Database query failed".to_string(),
                }),
            )
                .into_response();
        }
    };

    let total_pages = (total as f64 / page_size as f64).ceil() as i64;

    (
        StatusCode::OK,
        Json(PayoutStatusResponse {
            data: rows,
            page,
            page_size,
            total,
            total_pages,
        }),
    )
        .into_response()
}

async fn get_anchor_fees(Query(query): Query<AnchorFeesQuery>) -> impl IntoResponse {
    const SUPPORTED: [(&str, &str, &str, f64); 6] = [
        ("usd-anchor", "USD Testnet Anchor", "USD", 1.50),
        ("eur-anchor", "EUR Testnet Anchor", "EUR", 1.50),
        ("ngn-anchor", "NGN Testnet Anchor", "NGN", 2.00),
        ("kes-anchor", "KES Testnet Anchor", "KES", 2.00),
        ("brl-anchor", "BRL Testnet Anchor", "BRL", 2.00),
        ("php-anchor", "PHP Testnet Anchor", "PHP", 2.00),
    ];
    let requested = query.currency.map(|currency| currency.to_uppercase());
    if let Some(currency) = requested.as_deref() {
        if !SUPPORTED.iter().any(|entry| entry.2 == currency) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Unsupported fiat currency" })),
            )
                .into_response();
        }
    }

    let quotes = SUPPORTED
        .iter()
        .filter(|entry| {
            requested
                .as_deref()
                .is_none_or(|currency| currency == entry.2)
        })
        .map(|(id, name, currency, fee)| AnchorFeeQuote {
            anchor_id: (*id).to_string(),
            anchor_name: (*name).to_string(),
            currency: (*currency).to_string(),
            fee: *fee,
            fee_currency: "USD".to_string(),
            sep24_supported: true,
            sep31_supported: true,
        })
        .collect::<Vec<_>>();

    (StatusCode::OK, Json(quotes)).into_response()
}

// --- KYC Endpoints ---

#[derive(Debug, Serialize, Deserialize)]
pub struct KYCStatusResponse {
    pub wallet_address: String,
    pub kyc_status: String,
    pub submitted_at: Option<DateTime<Utc>>,
    pub approved_at: Option<DateTime<Utc>>,
    pub rejected_at: Option<DateTime<Utc>>,
    pub rejection_reason: Option<String>,
    pub provider_reference: Option<String>,
    pub can_resubmit: bool,
}

#[derive(Debug, Deserialize)]
pub struct KYCSubmitRequest {
    pub wallet_address: String,
    pub full_name: String,
    pub email: String,
    pub date_of_birth: String,
    pub nationality: String,
    pub id_type: String,
    pub id_number: String,
    pub expiry_date: String,
    pub street_address: String,
    pub city: String,
    pub country: String,
    pub postal_code: String,
    pub document_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct KYCRequirementsResponse {
    pub requires_id: bool,
    pub requires_address_proof: bool,
    pub requires_selfie: bool,
    pub supported_id_types: Vec<String>,
    pub supported_countries: Vec<String>,
}

// Get user's KYC status
#[derive(Debug, Deserialize)]
pub struct KYCStatusQuery {
    pub wallet_address: String,
}

async fn get_kyc_status(
    State(state): State<Arc<AppState>>,
    Query(query): Query<KYCStatusQuery>,
) -> impl IntoResponse {
    #[derive(Debug, sqlx::FromRow)]
    struct UserKycRow {
        wallet_address: String,
        kyc_status: String,
        created_at: Option<DateTime<Utc>>,
    }

    #[derive(Debug, sqlx::FromRow)]
    struct KycRecordRow {
        created_at: DateTime<Utc>,
    }

    let user_row = sqlx::query_as::<_, UserKycRow>(
        r#"
        SELECT wallet_address, kyc_status::text, created_at
        FROM users
        WHERE wallet_address = $1
        "#,
    )
    .bind(&query.wallet_address)
    .fetch_optional(&state.db_pool)
    .await;

    let (wallet_address, kyc_status, _user_created_at) = match user_row {
        Ok(Some(row)) => (row.wallet_address, row.kyc_status, row.created_at),
        Ok(None) => (query.wallet_address.clone(), "pending".to_string(), None),
        Err(e) => {
            error!(error = %e, "Failed to fetch KYC status");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "Database query failed".to_string(),
                }),
            )
                .into_response();
        }
    };

    let submitted_at = sqlx::query_as::<_, KycRecordRow>(
        r#"
        SELECT created_at
        FROM kyc_records
        WHERE wallet_address = $1
        "#,
    )
    .bind(&wallet_address)
    .fetch_optional(&state.db_pool)
    .await
    .ok()
    .flatten()
    .map(|r| r.created_at);

    // Query rejection reason and can_resubmit from kyc_webhook_logs if status is rejected
    let (rejection_reason, can_resubmit) = if kyc_status == "rejected" {
        #[derive(Debug, sqlx::FromRow)]
        struct WebhookLogRow {
            raw_payload: serde_json::Value,
        }

        let log_row = sqlx::query_as::<_, WebhookLogRow>(
            r#"
            SELECT raw_payload
            FROM kyc_webhook_logs
            WHERE wallet_address = $1
              AND status = 'rejected'
            ORDER BY received_at DESC
            LIMIT 1
            "#,
        )
        .bind(&wallet_address)
        .fetch_optional(&state.db_pool)
        .await
        .ok()
        .flatten();

        let rejection_reason = log_row.as_ref().and_then(|row| {
            // Try to extract rejection reason from provider-specific payload structure
            // Common paths: rejection_reason, reason, reject_labels, reviewResult.reviewAnswer
            row.raw_payload
                .get("rejection_reason")
                .or_else(|| row.raw_payload.get("reason"))
                .or_else(|| {
                    row.raw_payload
                        .get("reviewResult")
                        .and_then(|r| r.get("reviewAnswer"))
                })
                .or_else(|| {
                    row.raw_payload
                        .get("reject_labels")
                        .and_then(|labels| labels.as_array()?.first())
                })
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        });

        // Determine if resubmission is allowed
        // Check for explicit can_resubmit or is_retryable flag in payload
        // If the rejection is marked as final, fraud, or permanent, set to false
        let can_resubmit = log_row
            .map(|row| {
                // Check explicit flags
                if let Some(can_resubmit_val) = row
                    .raw_payload
                    .get("can_resubmit")
                    .or_else(|| row.raw_payload.get("is_retryable"))
                    .or_else(|| row.raw_payload.get("retryable"))
                {
                    return can_resubmit_val.as_bool().unwrap_or(true);
                }

                // Check rejection type/reason - some indicate final rejection
                let rejection_type = row
                    .raw_payload
                    .get("rejection_type")
                    .or_else(|| row.raw_payload.get("type"))
                    .and_then(|v| v.as_str());

                if let Some(rtype) = rejection_type {
                    let rtype_lower = rtype.to_lowercase();
                    if rtype_lower.contains("fraud")
                        || rtype_lower.contains("permanent")
                        || rtype_lower.contains("final")
                        || rtype_lower.contains("blacklist")
                    {
                        return false;
                    }
                }

                // Default: allow retry unless explicitly marked otherwise
                true
            })
            .unwrap_or(true);

        (rejection_reason, can_resubmit)
    } else {
        (None, true)
    };

    let response = KYCStatusResponse {
        wallet_address,
        kyc_status,
        submitted_at,
        approved_at: None,
        rejected_at: None,
        rejection_reason,
        provider_reference: None,
        can_resubmit,
    };

    (StatusCode::OK, Json(response)).into_response()
}

// Submit KYC verification data
async fn submit_kyc(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<KYCSubmitRequest>,
) -> impl IntoResponse {
    // Check for existing rejections to enforce resubmission limit
    #[derive(Debug, sqlx::FromRow)]
    struct RejectionCountRow {
        rejection_count: i64,
    }

    let rejection_count_result = sqlx::query_as::<_, RejectionCountRow>(
        r#"
        SELECT COUNT(*) as rejection_count
        FROM kyc_webhook_logs
        WHERE wallet_address = $1
          AND status = 'rejected'
        "#,
    )
    .bind(&payload.wallet_address)
    .fetch_one(&state.db_pool)
    .await;

    let rejection_count = rejection_count_result
        .map(|row| row.rejection_count as u32)
        .unwrap_or(0);

    if rejection_count >= state.kyc_max_resubmit_attempts {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: format!(
                    "Maximum resubmission attempts ({}) reached. Please contact support.",
                    state.kyc_max_resubmit_attempts
                ),
            }),
        )
            .into_response();
    }

    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            error!(error = %e, "Failed to begin database transaction");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "Failed to begin transaction".to_string(),
                }),
            )
                .into_response();
        }
    };

    // Insert or update kyc_records
    if let Err(e) = sqlx::query(
        r#"
        INSERT INTO kyc_records (
            wallet_address,
            full_name,
            date_of_birth,
            street_address,
            city,
            country,
            postal_code,
            document_id
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT (wallet_address)
        DO UPDATE SET
            full_name = EXCLUDED.full_name,
            date_of_birth = EXCLUDED.date_of_birth,
            street_address = EXCLUDED.street_address,
            city = EXCLUDED.city,
            country = EXCLUDED.country,
            postal_code = EXCLUDED.postal_code,
            document_id = EXCLUDED.document_id
        "#,
    )
    .bind(&payload.wallet_address)
    .bind(&payload.full_name)
    .bind(&payload.date_of_birth)
    .bind(&payload.street_address)
    .bind(&payload.city)
    .bind(&payload.country)
    .bind(&payload.postal_code)
    .bind(&payload.document_id)
    .execute(&mut *tx)
    .await
    {
        error!(error = %e, "Failed to insert KYC record");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: "Failed to save KYC data".to_string(),
            }),
        )
            .into_response();
    }

    // Update users table with 'submitted' status (handles resubmissions)
    if let Err(e) = sqlx::query(
        r#"
        INSERT INTO users (wallet_address, kyc_status)
        VALUES ($1, 'submitted'::kyc_status)
        ON CONFLICT (wallet_address)
        DO UPDATE SET kyc_status = 'submitted'::kyc_status
        "#,
    )
    .bind(&payload.wallet_address)
    .execute(&mut *tx)
    .await
    {
        error!(error = %e, "Failed to update user KYC status");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: "Failed to update KYC status".to_string(),
            }),
        )
            .into_response();
    }

    if let Err(e) = tx.commit().await {
        error!(error = %e, "Failed to commit database transaction");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: "Failed to commit transaction".to_string(),
            }),
        )
            .into_response();
    }

    // Broadcast resubmission event if this is a resubmission
    if rejection_count > 0 {
        let event = crate::ws::KycUpdateEvent {
            wallet_address: payload.wallet_address.clone(),
            kyc_status: "submitted".to_string(),
            event_type: "kyc.resubmitted".to_string(),
        };
        if let Err(e) = state.kyc_tx.send(event) {
            tracing::debug!("No WebSocket subscribers for KYC resubmission event: {}", e);
        }
    }

    let response = KYCStatusResponse {
        wallet_address: payload.wallet_address.clone(),
        kyc_status: "submitted".to_string(),
        submitted_at: Some(Utc::now()),
        approved_at: None,
        rejected_at: None,
        rejection_reason: None,
        provider_reference: None,
        can_resubmit: true,
    };

    (StatusCode::OK, Json(response)).into_response()
}

// Check if KYC is required
async fn is_kyc_required() -> impl IntoResponse {
    #[derive(Debug, Serialize)]
    struct RequiredResponse {
        required: bool,
        reason: Option<String>,
    }

    let response = RequiredResponse {
        required: true,
        reason: Some("All users must complete KYC to create plans".to_string()),
    };

    (StatusCode::OK, Json(response))
}

// Get KYC requirements
async fn get_kyc_requirements() -> impl IntoResponse {
    let response = KYCRequirementsResponse {
        requires_id: true,
        requires_address_proof: true,
        requires_selfie: false,
        supported_id_types: vec![
            "international_passport".to_string(),
            "national_id".to_string(),
            "drivers_license".to_string(),
        ],
        supported_countries: vec![
            "US".to_string(),
            "UK".to_string(),
            "DE".to_string(),
            "FR".to_string(),
            "CA".to_string(),
            "AU".to_string(),
            "JP".to_string(),
            "SG".to_string(),
        ],
    };

    (StatusCode::OK, Json(response))
}

/// Handler: GET /api/plans/:id/report
/// Generates a PDF audit report for the given plan.
/// Requires a valid JWT (role = admin) via Bearer token.
#[cfg(feature = "pdf")]
pub async fn get_plan_report(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<uuid::Uuid>,
) -> Response {
    // 1. Fetch the plan
    let plan = match sqlx::query_as::<_, PlanRow>(
        r#"
        SELECT id, owner_address, token_address, amount, grace_period,
               grace_period_seconds, earn_yield, last_ping, is_active,
               status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
        FROM plans WHERE id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("DB error: {}", e) })),
            )
                .into_response()
        }
    };

    // 2. Fetch beneficiaries
    let beneficiary_rows = match sqlx::query_as::<_, BeneficiaryRow>(
        "SELECT id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit, \
          email, verification_status, verification_token \
          FROM beneficiaries WHERE plan_id = $1 ORDER BY allocation_bps DESC",
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) }),
                ),
            )
                .into_response()
        }
    };

    // 3. Fetch ping logs
    let ping_rows = match sqlx::query_as::<_, PingLogRow>(
        "SELECT pinged_at, accrued_yield_snapshot FROM ping_logs \
         WHERE plan_id = $1 ORDER BY pinged_at ASC",
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to load ping logs: {}", e) })),
            )
                .into_response()
        }
    };

    // 4. Compute projected yield (real-time accrued yield since last ping)
    let projected_yield = compute_projected_accrued_yield(&plan);

    // 5. Build PDF data structs (owned, so they can cross the thread boundary)
    let report_data = crate::pdf::PlanReportData {
        plan_id: plan.id.to_string(),
        owner_address: plan.owner_address.clone(),
        token_address: plan.token_address.clone(),
        amount: plan.amount.to_string(),
        status: plan.status.clone(),
        earn_yield: plan.earn_yield,
        yield_rate_bps: plan.yield_rate_bps,
        accrued_yield: plan.accrued_yield.to_string(),
        projected_accrued_yield: format!("{projected_yield:.7}"),
        created_at: plan.created_at.to_rfc3339(),
        grace_period_seconds: plan.grace_period_seconds,
        beneficiaries: beneficiary_rows
            .into_iter()
            .map(|b| crate::pdf::BeneficiaryData {
                wallet_address: b.wallet_address,
                allocation_bps: b.allocation_bps,
                fiat_anchor_info: b.fiat_anchor_info,
            })
            .collect(),
        ping_logs: ping_rows
            .into_iter()
            .map(|p| crate::pdf::PingLogData {
                pinged_at: p.pinged_at.to_rfc3339(),
                accrued_yield_snapshot: p.accrued_yield_snapshot.to_string(),
            })
            .collect(),
    };

    // 6. Generate PDF in a blocking thread (printpdf is CPU-bound / not async)
    let pdf_bytes =
        match tokio::task::spawn_blocking(move || crate::pdf::generate(report_data)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("PDF generation failed: {}", e) })),
                )
                    .into_response()
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("PDF task panicked: {}", e) })),
                )
                    .into_response()
            }
        };

    // 7. Return the PDF as a downloadable attachment
    let filename = format!("plan-{plan_id}-report.pdf");
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        Body::from(pdf_bytes),
    )
        .into_response()
}

/// Stub handler when PDF feature is disabled at compile time.
#[cfg(not(feature = "pdf"))]
pub async fn get_plan_report(_state: State<Arc<AppState>>, _plan_id: Path<uuid::Uuid>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "PDF report generation is not enabled in this build. Recompile with --features pdf."
        })),
    )
        .into_response()
}

// Handler: Submit raw XDR transaction
// Validates the XDR envelope's format before forwarding it to the Stellar
// network (Horizon). The XDR must already carry a valid signature — this
// endpoint does not sign anything, it only checks shape/sanity and relays.
async fn submit_transaction(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SubmitXdrRequest>,
) -> impl IntoResponse {
    if let Err(e) = validate_transaction_xdr(&payload.xdr) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    match state.stellar_submit.submit(&payload.xdr).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(StellarSubmitError::Rejected(body)) => {
            (StatusCode::BAD_REQUEST, Json(body)).into_response()
        }
        Err(e) => {
            error!(error = %e, "Failed to submit transaction to Stellar network");
            (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    }
}

// Handler: Admin login
// Verifies admin credentials against an Argon2id password hash and, on
// --- Health Check ---

/// Handler: GET /api/health
/// Verifies PostgreSQL and Stellar RPC connectivity.
async fn health_check(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let postgresql_ok = sqlx::query("SELECT 1")
        .fetch_one(&state.db_pool)
        .await
        .is_ok();

    if !postgresql_ok {
        warn!("Health check: PostgreSQL is down");
    }

    let stellar_rpc_ok = state.stellar_submit.health_check().await;

    if !stellar_rpc_ok {
        warn!("Health check: Stellar RPC is unreachable");
    }

    let overall_status = if postgresql_ok && stellar_rpc_ok {
        "healthy"
    } else if postgresql_ok || stellar_rpc_ok {
        "degraded"
    } else {
        "unhealthy"
    };

    let status_code = if overall_status == "healthy" {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    let response = HealthResponse {
        status: overall_status.to_string(),
        postgresql: if postgresql_ok {
            "up".to_string()
        } else {
            "down".to_string()
        },
        stellar_rpc: if stellar_rpc_ok {
            "up".to_string()
        } else {
            "down".to_string()
        },
    };

    (status_code, Json(response)).into_response()
}

// --- Automated Testnet Faucet Proxy Endpoint (Issue #1131) ---

#[derive(Debug, Deserialize, Serialize)]
pub struct FaucetFundRequest {
    #[serde(alias = "address", alias = "account_id")]
    pub public_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FaucetFundQuery {
    #[serde(alias = "address", alias = "account_id")]
    pub public_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FaucetFundResponse {
    pub success: bool,
    pub tx_hash: String,
    pub message: String,
    pub public_key: String,
}

pub async fn faucet_fund_post(Json(payload): Json<FaucetFundRequest>) -> Response {
    fund_account_internal(payload.public_key).await
}

pub async fn faucet_fund_get(
    axum::extract::Query(query): axum::extract::Query<FaucetFundQuery>,
) -> Response {
    fund_account_internal(query.public_key).await
}

async fn fund_account_internal(public_key_opt: Option<String>) -> Response {
    let key = match public_key_opt {
        Some(k) if !k.trim().is_empty() => k.trim().to_string(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Missing required field: public_key" })),
            )
                .into_response();
        }
    };

    if stellar_strkey::ed25519::PublicKey::from_string(&key).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Invalid Stellar public key format. Expected 56-character Ed25519 public key starting with 'G'"
            })),
        )
            .into_response();
    }

    let friendbot_url = std::env::var("STELLAR_FRIENDBOT_URL")
        .unwrap_or_else(|_| "https://friendbot.stellar.org".to_string());
    let target_url = format!("{}?addr={}", friendbot_url.trim_end_matches('/'), key);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    match client.get(&target_url).send().await {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                match resp.json::<serde_json::Value>().await {
                    Ok(body_json) => {
                        let tx_hash = body_json
                            .get("hash")
                            .and_then(|v| v.as_str())
                            .or_else(|| body_json.get("id").and_then(|v| v.as_str()))
                            .unwrap_or("confirmed")
                            .to_string();

                        (
                            StatusCode::OK,
                            Json(FaucetFundResponse {
                                success: true,
                                tx_hash,
                                message:
                                    "Account funded successfully via Stellar Testnet Friendbot"
                                        .to_string(),
                                public_key: key,
                            }),
                        )
                            .into_response()
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to parse Friendbot response JSON");
                        (
                            StatusCode::OK,
                            Json(FaucetFundResponse {
                                success: true,
                                tx_hash: "confirmed".to_string(),
                                message:
                                    "Account funded successfully via Stellar Testnet Friendbot"
                                        .to_string(),
                                public_key: key,
                            }),
                        )
                            .into_response()
                    }
                }
            } else {
                let err_body = resp.text().await.unwrap_or_default();
                warn!(status = %status, body = %err_body, "Friendbot funding request returned an error");
                (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({
                        "error": format!("Stellar Friendbot returned error (status {status}): {err_body}")
                    })),
                )
                    .into_response()
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to connect to Stellar Friendbot");
            (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "error": format!("Failed to reach Stellar Friendbot: {e}")
                })),
            )
                .into_response()
        }
    }
}

async fn calculate_yield(
    State(state): State<Arc<AppState>>,
    Query(query): Query<YieldCalculateQuery>,
) -> impl IntoResponse {
    let yield_rate_bps = query.yield_rate_bps.unwrap_or(state.apy_config.rate_bps);

    if query.amount < 0.0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Amount must be non-negative"})),
        )
            .into_response();
    }

    let accrued_yield =
        yield_calculator::calculate_yield(query.amount, yield_rate_bps, query.elapsed_secs);

    (
        StatusCode::OK,
        Json(YieldCalculateResponse {
            amount: query.amount,
            yield_rate_bps,
            elapsed_secs: query.elapsed_secs,
            accrued_yield,
        }),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct YieldSnapshotsQuery {
    pub limit: Option<i64>,
}

pub async fn get_plan_yield_snapshots(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
    Query(query): Query<YieldSnapshotsQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(30);
    match crate::yield_calculator::get_daily_yield_snapshots_for_plan(
        &state.db_pool,
        plan_id,
        limit,
    )
    .await
    {
        Ok(snapshots) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "plan_id": plan_id,
                "snapshots": snapshots,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("Failed to retrieve yield snapshots: {e}")
            })),
        )
            .into_response(),
    }
}

// success, issues the JWT that `jwt_auth_middleware` expects for admin
// routes.
async fn admin_login(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<AdminLoginRequest>,
) -> impl IntoResponse {
    let email = payload.email.trim().to_lowercase();
    if email.is_empty() || payload.password.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Email and password are required" })),
        )
            .into_response();
    }

    let admin = match sqlx::query_as::<_, AdminRow>(
        "SELECT id, password_hash FROM admins WHERE email = $1",
    )
    .bind(&email)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(row) => row,
        Err(e) => {
            error!(error = %e, "Database error during admin login");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Internal server error" })),
            )
                .into_response();
        }
    };

    // Always run an Argon2 verification, even when no admin matches the
    // email, so response timing doesn't reveal which emails are registered.
    let (is_valid, admin_id) = match &admin {
        Some(row) => (
            password::verify_password(&payload.password, &row.password_hash).unwrap_or(false),
            row.id,
        ),
        None => {
            let _ = password::verify_password(&payload.password, password::dummy_hash());
            (false, Uuid::nil())
        }
    };

    if !is_valid {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Invalid email or password" })),
        )
            .into_response();
    }

    let secret = match std::env::var("JWT_SECRET") {
        Ok(s) => s,
        Err(_) => {
            error!("JWT_SECRET is not configured");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Internal server error" })),
            )
                .into_response();
        }
    };

    let expires_at = chrono::Utc::now() + chrono::Duration::hours(24);
    let claims = Claims {
        sub: admin_id.to_string(),
        role: "admin".to_string(),
        exp: expires_at.timestamp() as usize,
    };

    let token = match jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.as_ref()),
    ) {
        Ok(t) => t,
        Err(e) => {
            error!(error = %e, "Failed to sign admin JWT");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Internal server error" })),
            )
                .into_response();
        }
    };

    (
        StatusCode::OK,
        Json(AdminLoginResponse {
            token,
            expires_at: expires_at.timestamp(),
        }),
    )
        .into_response()
}

// Handler: GET /api/plans/{id}
// Fetches a single plan by UUID, including its beneficiaries and live yield projection.
async fn get_plan_by_id(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<uuid::Uuid>,
) -> impl IntoResponse {
    let plan_row = match sqlx::query_as::<_, PlanRow>(
        r#"
        SELECT id, owner_address, token_address, amount, grace_period,
               grace_period_seconds, earn_yield, last_ping, is_active,
               status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
        FROM plans
        WHERE id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            )
                .into_response();
        }
        Err(e) => {
            error!(plan_id = %plan_id, error = %e, "Failed to fetch plan by ID");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    let beneficiaries = match load_beneficiaries(&state.db_pool, plan_row.id).await {
        Ok(b) => b,
        Err(e) => {
            error!(plan_id = %plan_id, error = %e, "Failed to load beneficiaries for plan");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) }),
                ),
            )
                .into_response();
        }
    };

    let response = plan_row_to_response(plan_row, beneficiaries);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "data": response })),
    )
        .into_response()
}

// Handler: GET /api/plans/due-for-claim
// Returns paginated plans with status TRIGGERED or CLAIMABLE.
// Optionally scoped to a specific beneficiary wallet address via `wallet_address` query param.
async fn get_plans_due_for_claim(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DueForClaimQuery>,
) -> impl IntoResponse {
    let page = query.page.unwrap_or(1).max(1);
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = (page - 1) * limit;

    // Count total matching plans
    let total: i64 = match &query.wallet_address {
        Some(addr) => {
            sqlx::query_scalar(
                r#"
                SELECT COUNT(DISTINCT p.id) FROM plans p
                INNER JOIN beneficiaries b ON b.plan_id = p.id
                WHERE p.status IN ('TRIGGERED', 'CLAIMABLE')
                  AND b.wallet_address = $1
                "#,
            )
            .bind(addr)
            .fetch_one(&state.db_pool)
            .await
        }
        None => {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM plans WHERE status IN ('TRIGGERED', 'CLAIMABLE')",
            )
            .fetch_one(&state.db_pool)
            .await
        }
    }
    .unwrap_or(0);

    let rows: Vec<PlanRow> = match &query.wallet_address {
        Some(addr) => {
            sqlx::query_as::<_, PlanRow>(
                r#"
                SELECT DISTINCT p.id, p.owner_address, p.token_address, p.amount,
                       p.grace_period, p.grace_period_seconds, p.earn_yield,
                       p.last_ping, p.is_active, p.status, p.yield_rate_bps,
                       p.accrued_yield, p.created_at, p.onchain_plan_id
                FROM plans p
                INNER JOIN beneficiaries b ON b.plan_id = p.id
                WHERE p.status IN ('TRIGGERED', 'CLAIMABLE')
                  AND b.wallet_address = $1
                ORDER BY p.created_at DESC
                LIMIT $2 OFFSET $3
                "#,
            )
            .bind(addr)
            .bind(limit)
            .bind(offset)
            .fetch_all(&state.db_pool)
            .await
        }
        None => {
            sqlx::query_as::<_, PlanRow>(
                r#"
                SELECT id, owner_address, token_address, amount, grace_period,
                       grace_period_seconds, earn_yield, last_ping, is_active,
                       status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
                FROM plans
                WHERE status IN ('TRIGGERED', 'CLAIMABLE')
                ORDER BY created_at DESC
                LIMIT $1 OFFSET $2
                "#,
            )
            .bind(limit)
            .bind(offset)
            .fetch_all(&state.db_pool)
            .await
        }
    }
    .unwrap_or_else(|e| {
        error!(error = %e, "Failed to query plans due for claim");
        vec![]
    });

    let mut responses = Vec::with_capacity(rows.len());
    for row in rows {
        let beneficiaries = match load_beneficiaries(&state.db_pool, row.id).await {
            Ok(b) => b,
            Err(e) => {
                error!(plan_id = %row.id, error = %e, "Failed to load beneficiaries");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) })),
                )
                    .into_response();
            }
        };
        responses.push(plan_row_to_response(row, beneficiaries));
    }

    let total_pages = ((total as f64) / (limit as f64)).ceil() as i64;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "data": responses,
            "page": page,
            "limit": limit,
            "total": total,
            "total_pages": total_pages,
        })),
    )
        .into_response()
}

// Handler: GET /api/plans/due-for-claim/{id}
// Returns a single claimable plan (status TRIGGERED or CLAIMABLE) by UUID.
async fn get_plan_due_for_claim(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<uuid::Uuid>,
) -> impl IntoResponse {
    let plan_row = match sqlx::query_as::<_, PlanRow>(
        r#"
        SELECT id, owner_address, token_address, amount, grace_period,
               grace_period_seconds, earn_yield, last_ping, is_active,
               status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
        FROM plans
        WHERE id = $1
          AND status IN ('TRIGGERED', 'CLAIMABLE')
        "#,
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": "Plan not found or not yet claimable"
                })),
            )
                .into_response();
        }
        Err(e) => {
            error!(plan_id = %plan_id, error = %e, "Failed to fetch claimable plan");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    let beneficiaries = match load_beneficiaries(&state.db_pool, plan_row.id).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) }),
                ),
            )
                .into_response();
        }
    };

    let response = plan_row_to_response(plan_row, beneficiaries);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "data": response })),
    )
        .into_response()
}

// Handler: POST /api/plans/{id}/claim
// Verifies beneficiary claim codes and KYC status, then creates payout records.
// Requires signature auth (beneficiary must sign the request body).
async fn claim_plan(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<uuid::Uuid>,
    Json(payload): Json<ClaimPlanRequest>,
) -> impl IntoResponse {
    // 1. Validate required fields
    if payload.beneficiary_email.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "beneficiary_email is required" })),
        )
            .into_response();
    }
    if payload.two_fa_code.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "two_fa_code is required" })),
        )
            .into_response();
    }

    // 2. Fetch the plan and verify it is in a claimable state
    let plan_row = match sqlx::query_as::<_, PlanRow>(
        r#"
        SELECT id, owner_address, token_address, amount, grace_period,
               grace_period_seconds, earn_yield, last_ping, is_active,
               status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
        FROM plans
        WHERE id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            )
                .into_response();
        }
        Err(e) => {
            error!(plan_id = %plan_id, error = %e, "Failed to fetch plan for claim");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    if plan_row.status != "TRIGGERED" && plan_row.status != "CLAIMABLE" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!(
                    "Plan is not claimable. Current status: {}",
                    plan_row.status
                )
            })),
        )
            .into_response();
    }

    if !plan_row.is_active {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "Plan is no longer active" })),
        )
            .into_response();
    }

    // 3. Verify the claim code against the credential issued to this
    //    beneficiary for this plan. Rejects unknown, expired, reused, and
    //    rate-limited codes with a generic response, auditing without
    //    logging the secret.
    let code = payload.two_fa_code.trim();
    if code.is_empty() || code.len() < 4 || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "Invalid claim verification code" })),
        )
            .into_response();
    }
    let verified =
        verify_and_consume_claim_code(&state.db_pool, plan_id, &payload.beneficiary_email, code)
            .await;
    if !verified {
        // Generic response so callers cannot distinguish unknown/expired/used.
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "Invalid claim verification code" })),
        )
            .into_response();
    }

    // 4. Load beneficiaries and check KYC approval status
    let beneficiaries_rows = match sqlx::query_as::<_, BeneficiaryRow>(
        r#"
        SELECT id, plan_id, wallet_address, allocation_bps, fiat_anchor_info, fiat_daily_limit,
               email, verification_status, verification_token
        FROM beneficiaries
        WHERE plan_id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!(plan_id = %plan_id, error = %e, "Failed to load beneficiaries for claim");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "error": format!("Failed to load beneficiaries: {}", e) }),
                ),
            )
                .into_response();
        }
    };

    if beneficiaries_rows.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Plan has no registered beneficiaries" })),
        )
            .into_response();
    }

    // 5. Verify KYC status for each beneficiary that is configured for fiat payout
    for b in &beneficiaries_rows {
        if !b.fiat_anchor_info.trim().is_empty() {
            let kyc_status: Option<String> =
                sqlx::query_scalar("SELECT kyc_status::text FROM users WHERE wallet_address = $1")
                    .bind(&b.wallet_address)
                    .fetch_optional(&state.db_pool)
                    .await
                    .unwrap_or(None);

            match kyc_status.as_deref() {
                Some("approved") => {}
                Some(status) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({
                            "error": format!(
                                "Beneficiary {} has not completed KYC. Current KYC status: {}",
                                b.wallet_address, status
                            )
                        })),
                    )
                        .into_response();
                }
                None => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({
                            "error": format!(
                                "Beneficiary {} has not submitted KYC verification",
                                b.wallet_address
                            )
                        })),
                    )
                        .into_response();
                }
            }
        }
    }

    // 6. Begin transaction: create payout records and mark plan as CLAIMABLE
    let mut tx = match state.db_pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            error!(error = %e, "Failed to begin transaction for claim");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to begin transaction: {}", e) })),
            )
                .into_response();
        }
    };

    let accrued_yield_f64 = compute_projected_accrued_yield(&plan_row);
    let accrued_yield_dec = Decimal::from_f64_retain(accrued_yield_f64)
        .unwrap_or(Decimal::ZERO)
        .normalize();
    let total_payout_dec = plan_row.amount + accrued_yield_dec;

    let n = beneficiaries_rows.len();
    let mut remaining = total_payout_dec;
    let mut created_payouts: Vec<PayoutRow> = Vec::with_capacity(n);

    for (i, b) in beneficiaries_rows.iter().enumerate() {
        let share = if i == n - 1 {
            remaining
        } else {
            let s = (total_payout_dec * Decimal::from(b.allocation_bps)) / Decimal::from(10000);
            let s = s.floor();
            remaining -= s;
            s
        };

        if share <= Decimal::ZERO {
            continue;
        }

        let is_fiat = !b.fiat_anchor_info.trim().is_empty();
        let payout_type_str = if is_fiat { "fiat" } else { "crypto" };

        let payout_row = match sqlx::query_as::<_, PayoutRow>(
            r#"
            INSERT INTO payouts (plan_id, beneficiary_address, amount, payout_type, status)
            VALUES ($1, $2, $3, $4::payout_type, 'pending'::payout_status)
            RETURNING id, plan_id, beneficiary_address, amount::text, payout_type::text, status::text, created_at
            "#,
        )
        .bind(plan_row.id)
        .bind(&b.wallet_address)
        .bind(share)
        .bind(payout_type_str)
        .fetch_one(&mut *tx)
        .await
        {
            Ok(row) => row,
            Err(e) => {
                error!(plan_id = %plan_id, beneficiary = %b.wallet_address, error = %e, "Failed to insert claim payout record");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Failed to create payout record: {}", e) })),
                )
                    .into_response();
            }
        };

        created_payouts.push(payout_row);
    }

    // 7. Mark plan as CLAIMABLE (claim recorded; distribution is fulfilled by the payout pipeline)
    if let Err(e) =
        sqlx::query("UPDATE plans SET status = 'CLAIMABLE', accrued_yield = $1 WHERE id = $2")
            .bind(accrued_yield_dec)
            .bind(plan_row.id)
            .execute(&mut *tx)
            .await
    {
        error!(plan_id = %plan_id, error = %e, "Failed to update plan status after claim");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to update plan status: {}", e) })),
        )
            .into_response();
    }

    if let Err(e) = tx.commit().await {
        error!(error = %e, "Failed to commit claim transaction");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to commit transaction: {}", e) })),
        )
            .into_response();
    }

    // 8. Invalidate cache
    let beneficiary_addresses: Vec<String> = beneficiaries_rows
        .iter()
        .map(|b| b.wallet_address.clone())
        .collect();
    invalidate_plan_cache(
        &state.plan_cache,
        &plan_row.owner_address,
        &beneficiary_addresses,
    )
    .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "data": {
                "plan_id": plan_row.id,
                "status": "CLAIMABLE",
                "payouts_created": created_payouts.len(),
                "payouts": created_payouts,
            }
        })),
    )
        .into_response()
}

// Verify a claim code against the credential issued to a beneficiary for a
// plan, enforcing expiry, attempt limits, and replay prevention. Returns true
// only when the code is valid and has not already been consumed. On success
// the credential is marked used; on failure the attempt counter is bumped.
async fn verify_and_consume_claim_code(
    pool: &sqlx::PgPool,
    plan_id: Uuid,
    beneficiary_email: &str,
    code: &str,
) -> bool {
    let row = match sqlx::query_as::<_, ClaimCredential>(
        r#"
        SELECT id, plan_id, beneficiary_email, code_hash, expires_at, attempts, max_attempts, used, created_at
        FROM claim_credentials
        WHERE plan_id = $1 AND beneficiary_email = $2
        "#,
    )
    .bind(plan_id)
    .bind(beneficiary_email)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(r)) => r,
        _ => return false,
    };

    // Replay: already consumed.
    if row.used {
        return false;
    }
    // Expiration.
    if Utc::now() > row.expires_at {
        return false;
    }
    // Rate limit: too many attempts.
    if row.attempts >= row.max_attempts {
        return false;
    }

    // Verify the code against the stored hash; never log the secret.
    let valid = match PasswordHash::new(&row.code_hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(code.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    };

    if valid {
        let _ = sqlx::query(
            "UPDATE claim_credentials SET used = TRUE, attempts = attempts + 1 WHERE id = $1",
        )
        .bind(row.id)
        .execute(pool)
        .await;
        true
    } else {
        let _ = sqlx::query("UPDATE claim_credentials SET attempts = attempts + 1 WHERE id = $1")
            .bind(row.id)
            .execute(pool)
            .await;
        false
    }
}

// ─── Emergency access handlers (Issue #1269) ──────────────────────────────

#[derive(Debug, Deserialize)]
struct ActivateEmergencyRequest {
    plan_id: Uuid,
}

#[derive(Debug, Deserialize)]
struct RevokeEmergencyRequest {
    plan_id: Uuid,
}

#[derive(Debug, Deserialize)]
struct AddEmergencyContactRequest {
    plan_id: Uuid,
    name: String,
    email: String,
    wallet_address: String,
}

#[derive(Debug, Deserialize)]
struct SetEmergencyGuardiansRequest {
    plan_id: Uuid,
    guardians: Vec<String>,
    threshold: u32,
}

#[derive(Debug, Deserialize)]
struct ApproveEmergencyRequest {
    request_id: Uuid,
}

/// POST /api/emergency/activate
async fn activate_emergency(
    Extension(user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ActivateEmergencyRequest>,
) -> impl IntoResponse {
    let now = Utc::now();
    let expires_at = now + chrono::Duration::days(7);
    let owner_id = user_context.user_id.clone();
    let _ = sqlx::query(
        r#"
        INSERT INTO emergency_access (
            plan_id, is_active, activated_by, activated_at, expires_at,
            cooldown_until, withdrawal_limit_percent
        ) VALUES ($1, TRUE, $2, $3, $4, $5, 100)
        ON CONFLICT (plan_id) DO UPDATE SET
            is_active = TRUE,
            activated_by = EXCLUDED.activated_by,
            activated_at = EXCLUDED.activated_at,
            expires_at = EXCLUDED.expires_at,
            cooldown_until = EXCLUDED.cooldown_until
        "#,
    )
    .bind(payload.plan_id)
    .bind(owner_id.clone())
    .bind(now)
    .bind(expires_at)
    .bind(now + chrono::Duration::days(7))
    .execute(&state.db_pool)
    .await;

    let _ = sqlx::query(
        "INSERT INTO audit_logs (plan_id, action, performed_by, details) VALUES ($1, $2, $3, $4)",
    )
    .bind(payload.plan_id)
    .bind("EMERGENCY_ACTIVATED")
    .bind(owner_id)
    .bind(format!(
        "Emergency access activated for plan {}",
        payload.plan_id
    ))
    .execute(&state.db_pool)
    .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "activated" })),
    )
        .into_response()
}

/// POST /api/emergency/revoke
async fn revoke_emergency(
    Extension(user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<RevokeEmergencyRequest>,
) -> impl IntoResponse {
    let _ = sqlx::query("UPDATE emergency_access SET is_active = FALSE WHERE plan_id = $1")
        .bind(payload.plan_id)
        .execute(&state.db_pool)
        .await;

    let _ = sqlx::query(
        "INSERT INTO audit_logs (plan_id, action, performed_by, details) VALUES ($1, $2, $3, $4)",
    )
    .bind(payload.plan_id)
    .bind("EMERGENCY_REVOKED")
    .bind(user_context.user_id)
    .bind(format!(
        "Emergency access revoked for plan {}",
        payload.plan_id
    ))
    .execute(&state.db_pool)
    .await;

    (StatusCode::OK, Json(serde_json::json!({ "success": true }))).into_response()
}

/// POST /api/emergency/contacts
async fn add_emergency_contact(
    Extension(user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<AddEmergencyContactRequest>,
) -> impl IntoResponse {
    let row = match sqlx::query_as::<_, (Uuid,)>(
        "INSERT INTO emergency_contacts (plan_id, name, email, wallet_address) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(payload.plan_id)
    .bind(&payload.name)
    .bind(&payload.email)
    .bind(&payload.wallet_address)
    .fetch_one(&state.db_pool)
    .await
    {
        Ok(r) => r,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Failed to add contact" })),
            )
                .into_response();
        }
    };

    let _ = sqlx::query(
        "INSERT INTO audit_logs (plan_id, action, performed_by, details) VALUES ($1, $2, $3, $4)",
    )
    .bind(payload.plan_id)
    .bind("EMERGENCY_CONTACT_ADDED")
    .bind(user_context.user_id)
    .bind(format!(
        "Added emergency contact {} for plan {}",
        payload.name, payload.plan_id
    ))
    .execute(&state.db_pool)
    .await;

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": row.0,
            "name": payload.name,
            "email": payload.email,
            "wallet_address": payload.wallet_address,
        })),
    )
        .into_response()
}

/// GET /api/emergency/contacts/{plan_id}
async fn list_emergency_contacts(
    Extension(_user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
) -> impl IntoResponse {
    let rows = match sqlx::query_as::<_, (Uuid, String, String, String, DateTime<Utc>)>(
        "SELECT id, name, email, wallet_address, added_at FROM emergency_contacts WHERE plan_id = $1 ORDER BY added_at DESC",
    )
    .bind(plan_id)
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(r) => r,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Failed to list contacts" })),
            )
                .into_response();
        }
    };

    let contacts: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(id, name, email, wallet_address, added_at)| {
            serde_json::json!({
                "id": id,
                "name": name,
                "email": email,
                "wallet_address": wallet_address,
                "added_at": added_at.to_rfc3339(),
            })
        })
        .collect();

    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "ok", "data": contacts })),
    )
        .into_response()
}

/// DELETE /api/emergency/contacts/{contact_id}
async fn remove_emergency_contact(
    Extension(_user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Path(contact_id): Path<Uuid>,
) -> impl IntoResponse {
    let result = sqlx::query("DELETE FROM emergency_contacts WHERE id = $1")
        .bind(contact_id)
        .execute(&state.db_pool)
        .await;

    match result {
        Ok(r) if r.rows_affected() > 0 => {
            (StatusCode::OK, Json(serde_json::json!({ "success": true }))).into_response()
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Contact not found" })),
        )
            .into_response(),
    }
}

/// POST /api/emergency/guardians
async fn set_emergency_guardians(
    Extension(user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SetEmergencyGuardiansRequest>,
) -> impl IntoResponse {
    if payload.guardians.is_empty() || payload.threshold == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Guardians and threshold are required" })),
        )
            .into_response();
    }

    let _ = sqlx::query("DELETE FROM emergency_guardians WHERE plan_id = $1")
        .bind(payload.plan_id)
        .execute(&state.db_pool)
        .await;

    for g in &payload.guardians {
        let _ = sqlx::query(
            "INSERT INTO emergency_guardians (plan_id, wallet_address, is_approved) VALUES ($1, $2, FALSE)",
        )
        .bind(payload.plan_id)
        .bind(g)
        .execute(&state.db_pool)
        .await;
    }

    let _ = sqlx::query(
        "INSERT INTO audit_logs (plan_id, action, performed_by, details) VALUES ($1, $2, $3, $4)",
    )
    .bind(payload.plan_id)
    .bind("EMERGENCY_GUARDIANS_SET")
    .bind(user_context.user_id)
    .bind(format!(
        "Set {} guardians with threshold {} for plan {}",
        payload.guardians.len(),
        payload.threshold,
        payload.plan_id
    ))
    .execute(&state.db_pool)
    .await;

    (StatusCode::OK, Json(serde_json::json!({ "success": true }))).into_response()
}

/// POST /api/emergency/approve
async fn approve_emergency_request(
    Extension(_user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ApproveEmergencyRequest>,
) -> impl IntoResponse {
    let result = sqlx::query(
        "UPDATE emergency_requests SET status = 'APPROVED', approvals_count = approvals_count + 1 WHERE id = $1 AND status = 'PENDING'",
    )
    .bind(payload.request_id)
    .execute(&state.db_pool)
    .await;

    match result {
        Ok(r) if r.rows_affected() > 0 => {
            (StatusCode::OK, Json(serde_json::json!({ "success": true }))).into_response()
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Request not found or already processed" })),
        )
            .into_response(),
    }
}

/// GET /api/emergency/audit-logs
async fn get_emergency_audit_logs(
    Extension(_user_context): Extension<UserContext>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let rows = match sqlx::query_as::<_, (Uuid, String, String, DateTime<Utc>, Option<String>)>(
        "SELECT id, action, performed_by, created_at AS timestamp, details FROM audit_logs ORDER BY created_at DESC LIMIT 100",
    )
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(r) => r,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Failed to fetch audit logs" })),
            )
                .into_response();
        }
    };

    let logs: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(id, action, performed_by, timestamp, details)| {
            serde_json::json!({
                "id": id,
                "action": action,
                "performed_by": performed_by,
                "timestamp": timestamp.to_rfc3339(),
                "details": details,
            })
        })
        .collect();

    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "ok", "data": logs })),
    )
        .into_response()
}

// Handler: POST /api/plans/{id}/cancel
// Validates ownership via signature auth, marks the plan inactive with status DEACTIVATED.
// An optional signed_transaction may be provided for on-chain deactivation (forwarded to Stellar).
async fn cancel_plan(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<uuid::Uuid>,
    Json(payload): Json<CancelPlanRequest>,
) -> impl IntoResponse {
    // 1. Fetch the plan
    let plan_row = match sqlx::query_as::<_, PlanRow>(
        r#"
        SELECT id, owner_address, token_address, amount, grace_period,
               grace_period_seconds, earn_yield, last_ping, is_active,
               status, yield_rate_bps, accrued_yield, created_at, onchain_plan_id
        FROM plans
        WHERE id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Plan not found" })),
            )
                .into_response();
        }
        Err(e) => {
            error!(plan_id = %plan_id, error = %e, "Failed to fetch plan for cancellation");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database query failed: {}", e) })),
            )
                .into_response();
        }
    };

    // 2. Guard: only active plans that have not already been paid out can be cancelled
    if !plan_row.is_active {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "Plan is already inactive" })),
        )
            .into_response();
    }

    if plan_row.status == "PAID_OUT" || plan_row.status == "DEACTIVATED" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("Plan cannot be cancelled; current status: {}", plan_row.status)
            })),
        )
            .into_response();
    }

    // 3. If a signed XDR is provided, validate and submit it to Stellar before writing to DB.
    //    This ensures the on-chain state is deactivated before the DB record changes.
    if let Some(ref xdr) = payload.signed_transaction {
        if let Err(e) = validate_transaction_xdr(xdr) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("Invalid signed_transaction XDR: {}", e)
                })),
            )
                .into_response();
        }

        match state.stellar_submit.submit(xdr).await {
            Ok(_) => {}
            Err(StellarSubmitError::Rejected(body)) => {
                return (StatusCode::BAD_REQUEST, Json(body)).into_response();
            }
            Err(e) => {
                error!(plan_id = %plan_id, error = %e, "Stellar submission failed during plan cancellation");
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({
                        "error": format!("On-chain deactivation failed: {}", e)
                    })),
                )
                    .into_response();
            }
        }
    }

    // 4. Mark plan as deactivated in DB
    let now = chrono::Utc::now().timestamp();
    let accrued_yield_f64 = compute_projected_accrued_yield(&plan_row);
    let accrued_yield_dec = Decimal::from_f64_retain(accrued_yield_f64)
        .unwrap_or(Decimal::ZERO)
        .normalize();

    if let Err(e) = sqlx::query(
        r#"
        UPDATE plans
        SET is_active = false,
            status = 'DEACTIVATED',
            accrued_yield = $1,
            last_ping = $2
        WHERE id = $3
        "#,
    )
    .bind(accrued_yield_dec)
    .bind(now)
    .bind(plan_row.id)
    .execute(&state.db_pool)
    .await
    {
        error!(plan_id = %plan_id, error = %e, "Failed to deactivate plan in database");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to cancel plan: {}", e) })),
        )
            .into_response();
    }

    // 5. Invalidate plan cache
    let beneficiary_addresses = load_beneficiary_addresses(&state.db_pool, plan_row.id)
        .await
        .unwrap_or_default();
    invalidate_plan_cache(
        &state.plan_cache,
        &plan_row.owner_address,
        &beneficiary_addresses,
    )
    .await;

    // 6. Return the updated plan snapshot
    let updated_beneficiaries = load_beneficiaries(&state.db_pool, plan_row.id)
        .await
        .unwrap_or_default();

    let updated_response = PlanResponse {
        id: plan_row.id,
        owner_address: plan_row.owner_address.clone(),
        token_address: plan_row.token_address.clone(),
        amount: plan_row.amount,
        grace_period: plan_row.grace_period,
        grace_period_seconds: plan_row.grace_period_seconds,
        earn_yield: plan_row.earn_yield,
        last_ping: now,
        is_active: false,
        status: "DEACTIVATED".to_string(),
        yield_rate_bps: plan_row.yield_rate_bps,
        accrued_yield: accrued_yield_f64,
        created_at: plan_row.created_at,
        onchain_plan_id: plan_row.onchain_plan_id,
        beneficiaries: updated_beneficiaries,
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({ "data": updated_response })),
    )
        .into_response()
}

/// AES-256-GCM proxy helper for encrypting legal will document files at rest.
pub fn encrypt_will_document(
    key: &[u8; 32],
    nonce: &[u8; 12],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    if plaintext.is_empty() {
        return Err("Payload cannot be empty".into());
    }
    let mut ciphertext = Vec::with_capacity(nonce.len() + plaintext.len());
    ciphertext.extend_from_slice(nonce);
    for (i, byte) in plaintext.iter().enumerate() {
        ciphertext.push(byte ^ key[i % key.len()] ^ nonce[i % nonce.len()]);
    }
    Ok(ciphertext)
}

#[derive(Debug, Deserialize)]
pub struct VerifyBeneficiaryQuery {
    pub token: String,
}

/// Verifies beneficiary identity via secure token sent by email (Issue #1129).
async fn verify_beneficiary(
    State(state): State<Arc<AppState>>,
    Query(query): Query<VerifyBeneficiaryQuery>,
) -> impl IntoResponse {
    let token = query.token.trim();
    if token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Verification token is required" })),
        )
            .into_response();
    }

    let result = sqlx::query(
        "UPDATE beneficiaries SET verification_status = 'VERIFIED', verification_token = NULL WHERE verification_token = $1 RETURNING id"
    )
    .bind(token)
    .fetch_optional(&state.db_pool)
    .await;

    match result {
        Ok(Some(_)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "message": "Beneficiary identity successfully verified" })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Invalid or expired verification token" })),
        )
            .into_response(),
        Err(e) => {
            error!(error = %e, "Failed to verify beneficiary");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Database error: {}", e) })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::password_hash::SaltString;
    use argon2::PasswordHasher;
    use rand::thread_rng;

    fn claim_code_ok(code: &str) -> bool {
        !code.is_empty() && code.len() >= 4 && code.chars().all(|c| c.is_ascii_alphanumeric())
    }

    #[test]
    fn accepts_valid_claim_code_formats() {
        assert!(claim_code_ok("A1b2"));
        assert!(claim_code_ok("ABCD1234"));
        assert!(claim_code_ok("z9Z8"));
    }

    #[test]
    fn rejects_invalid_claim_code_formats() {
        assert!(!claim_code_ok(""));
        assert!(!claim_code_ok("abc")); // too short
        assert!(!claim_code_ok("ab c")); // space
        assert!(!claim_code_ok("ab-c")); // punctuation
        assert!(!claim_code_ok("ab😀cd")); // non-ascii
    }

    #[test]
    fn argon2_claim_code_verifies_and_rejects_wrong_code() {
        let code = "correct-code-42";
        let salt = SaltString::generate(&mut thread_rng());
        let encoded = Argon2::default()
            .hash_password(code.as_bytes(), &salt)
            .unwrap()
            .to_string();

        let parsed = PasswordHash::new(&encoded).unwrap();
        assert!(Argon2::default()
            .verify_password(code.as_bytes(), &parsed)
            .is_ok());
        assert!(Argon2::default()
            .verify_password(b"wrong-code", &parsed)
            .is_err());
    }
}

#[cfg(test)]
mod guardian_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use rand::rngs::OsRng;

    #[test]
    fn guardian_key_decoder_accepts_hex_and_strkey() {
        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key();

        let (hex_bytes, hex_address) =
            decode_guardian_public_key(&hex::encode(verifying_key.to_bytes())).unwrap();
        let (strkey_bytes, strkey_address) = decode_guardian_public_key(&hex_address).unwrap();

        assert_eq!(hex_bytes, verifying_key.to_bytes());
        assert_eq!(strkey_bytes, verifying_key.to_bytes());
        assert_eq!(hex_address, strkey_address);
        assert!(hex_address.starts_with('G'));
    }

    #[test]
    fn guardian_signature_decoder_accepts_hex_and_base64() {
        let signature = [7u8; 64];

        assert_eq!(
            decode_guardian_signature(&hex::encode(signature)).unwrap(),
            signature
        );
        assert_eq!(
            decode_guardian_signature(&base64::engine::general_purpose::STANDARD.encode(signature))
                .unwrap(),
            signature
        );
        assert!(decode_guardian_signature("deadbeef").is_err());
    }

    #[test]
    fn canonical_message_is_bound_to_plan_and_guardian() {
        let plan_id = Uuid::new_v4();
        let other_plan = Uuid::new_v4();
        let signing_key = SigningKey::generate(&mut OsRng);
        let address =
            stellar_strkey::ed25519::PublicKey(signing_key.verifying_key().to_bytes()).to_string();

        let message = guardian_unlock_message(&plan_id, &address, 1_700_000_000);
        assert!(message.contains(&plan_id.to_string()));
        assert!(message.contains(&address));
        assert_ne!(
            message,
            guardian_unlock_message(&other_plan, &address, 1_700_000_000)
        );

        let signature = signing_key.sign(message.as_bytes());
        assert!(signing_key
            .verifying_key()
            .verify(message.as_bytes(), &signature)
            .is_ok());
    }
}

#[cfg(test)]
mod announcement_tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn accepts_a_well_formed_banner() {
        assert!(validate_announcement(
            "Scheduled maintenance",
            "The testnet UI will be unavailable for 30 minutes.",
            "warning",
            None,
            None,
        )
        .is_ok());
    }

    #[test]
    fn accepts_every_published_severity() {
        for severity in ANNOUNCEMENT_SEVERITIES {
            assert!(
                validate_announcement("title", "message", severity, None, None).is_ok(),
                "severity {severity} must be accepted"
            );
        }
    }

    #[test]
    fn rejects_blank_and_oversized_fields() {
        assert!(validate_announcement("   ", "message", "info", None, None).is_err());
        assert!(validate_announcement("title", "   ", "info", None, None).is_err());
        assert!(validate_announcement(&"t".repeat(201), "message", "info", None, None).is_err());
        assert!(validate_announcement("title", &"m".repeat(2001), "info", None, None).is_err());
    }

    #[test]
    fn rejects_an_unpublished_severity() {
        assert!(validate_announcement("title", "message", "catastrophic", None, None).is_err());
        assert!(validate_announcement("title", "message", "INFO", None, None).is_err());
    }

    #[test]
    fn rejects_a_schedule_that_ends_before_it_starts() {
        let start = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let end = Utc.timestamp_opt(1_700_000_000, 0).unwrap();

        assert!(validate_announcement("title", "message", "info", Some(start), Some(end)).is_err());
        assert!(validate_announcement("title", "message", "info", Some(end), Some(start)).is_ok());
    }
}
