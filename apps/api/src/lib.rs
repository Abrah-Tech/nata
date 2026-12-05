//! HTTP layer for Nata. This is the only place that owns server behavior.

pub mod ai;
pub mod alerts;
pub mod audit;
pub mod auth;
pub mod billing;
pub mod config;
pub mod dashboard;
pub mod error;
pub mod gateway;
pub mod master;
pub mod notify;
pub mod onboarding;
pub mod production;
pub mod products;
pub mod purchasing;
pub mod recipes;
pub mod reports;
pub mod sales;
pub mod sales_import;
pub mod settings;
pub mod spreadsheet;
pub mod stock;
pub mod subscription;
pub mod sync;

use std::sync::Arc;

use axum::{extract::State, http::HeaderValue, routing::get, Json, Router};
use nata_domain::HealthResponse;
use sqlx::PgPool;
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};
use utoipa::OpenApi;

use auth::otp::OtpSender;
use error::ApiError;

#[derive(Clone)]
pub struct AppState {
    /// Present only when `DATABASE_URL` is set and reachable at boot.
    pub db: Option<PgPool>,
    pub jwt: auth::JwtConfig,
    /// Pepper for OTP codes and invitation tokens, kept apart from the JWT
    /// signing keys so rotating them does not invalidate pending codes.
    pub hash_pepper: String,
    pub otp: Arc<dyn OtpSender>,
    pub otp_ttl_seconds: i64,
    pub jwt_ttl_seconds: i64,
    /// Fixed OTP for local sign-in. Ignored by release builds.
    pub dev_otp_code: Option<String>,
    /// Public origin used for the link at the foot of an alert digest.
    pub app_url: String,
    /// Payment providers. Empty means the manual billing path is the only one.
    pub gateways: gateway::Gateways,
}

impl AppState {
    pub fn db(&self) -> Result<&PgPool, ApiError> {
        self.db.as_ref().ok_or(ApiError::ServiceUnavailable)
    }
}

#[derive(OpenApi)]
#[openapi(paths(health, openapi), components(schemas(HealthResponse)))]
pub struct ApiDoc;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/api-docs/openapi.json", get(openapi))
        .route("/dashboard", get(dashboard::overview))
        .merge(ai::routes())
        .merge(alerts::routes())
        .merge(audit::routes())
        .merge(auth::routes())
        .merge(billing::routes())
        .merge(master::routes())
        .merge(onboarding::routes())
        .merge(production::routes())
        .merge(products::routes())
        .merge(purchasing::routes())
        .merge(reports::routes())
        .merge(subscription::routes())
        .merge(sales::routes())
        .merge(sales_import::routes())
        .merge(recipes::routes())
        .merge(settings::routes())
        .merge(stock::routes())
        .merge(sync::routes())
        .with_state(state)
        .layer(cors())
        .layer(TraceLayer::new_for_http())
}

#[utoipa::path(
    get,
    path = "/healthz",
    responses((status = 200, body = HealthResponse))
)]
async fn health(State(_state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse::ok())
}

#[utoipa::path(get, path = "/api-docs/openapi.json", responses((status = 200)))]
async fn openapi() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

fn cors() -> CorsLayer {
    // Android serves the Tauri WebView from https://tauri.localhost, Windows
    // from http://tauri.localhost, and desktop from tauri://localhost.
    let origins: Vec<HeaderValue> = [
        "http://localhost:3000",
        "http://127.0.0.1:3000",
        "https://nata.arifinoid.web.id",
        "https://tauri.localhost",
        "http://tauri.localhost",
        "tauri://localhost",
    ]
    .iter()
    .filter_map(|origin| origin.parse().ok())
    .collect();

    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods(Any)
        .allow_headers(Any)
}
