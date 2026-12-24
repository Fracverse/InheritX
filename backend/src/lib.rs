pub mod admin_ops;
pub mod ai_optimization;
pub mod api;
pub mod auth;
pub mod business_access;
pub mod business_assets;
pub mod business_overview;
pub mod business_plan_activation;
pub mod business_succession;
pub mod business_succession_rules;
pub mod business_verification;
pub mod cache;
pub mod compliance;
pub mod config;
pub mod db;
pub mod email;
pub mod execution_status;
pub mod inactivity_watchdog;

pub mod kyc_documents;
pub mod kyc_expiry;
pub mod kyc_webhook;
pub mod lending;
pub mod loan_lifecycle;
#[cfg(feature = "metrics")]
pub mod metrics;
pub mod middleware;
pub mod password;
pub mod plan_documents;
pub mod plan_ops;
pub mod succession_lifecycle;

#[cfg(feature = "pdf")]
pub mod pdf;

pub mod stellar_anchor;
pub mod stellar_submit;
pub mod succession_plans;
pub mod succession_validation;
pub mod telemetry;
pub mod webhooks;
pub mod will_documents;
pub mod ws;
pub mod xdr;
pub mod yield_calculator;

pub use api::{create_router, AppState, PlanResponse};
pub use cache::PlanCache;
pub use config::Config;
pub use db::DbManager;
pub use inactivity_watchdog::{InactivityWatchdogConfig, InactivityWatchdogService};
pub use webhooks::WebhookDispatcherService;
