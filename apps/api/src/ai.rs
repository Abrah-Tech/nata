//! AI assistant settings and tenant-scoped context bundles (P5-01, P5-02).
//!
//! The assistant runs on the customer's own model and keeps its key on the
//! device (D13), so the server never sees a prompt, a key, or a model call. It
//! stores only where the assistant should call — provider, endpoint, model — and
//! whether it is on, plus the consent row that says who switched it. There is no
//! key field in the contract and no key column in the schema, so a key byte
//! cannot reach the API or its logs.
//!
//! Its other role is to expose a bounded snapshot of the ledger per topic, which
//! the client assembles into the prompt. Every number is one the screens already
//! compute: production suggestions, purchasing recommendations, and product
//! margin are the same functions the endpoints call, so the assistant can never
//! quietly disagree with the report.
//!
//! Each topic returns only the fields its prompt uses, and every list is capped
//! so a bundle stays small enough to send to a model. Reads run inside the
//! caller's tenant scope and behind the permission the topic's data already
//! needs, so a bundle cannot widen what a role may see.

use std::collections::HashMap;

use axum::{
    extract::{Path, State},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use nata_domain::AiTopic;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::auth::guard::{CanManageTenant, Require};
use crate::auth::AuthContext;
use crate::{error::ApiError, production, purchasing, reports, AppState};

/// Recent production runs kept in the production bundle.
const RECENT_RUN_LIMIT: i64 = 20;
/// Materials kept in the materials bundle.
const MATERIAL_LIMIT: i64 = 100;
/// Batches kept per material: enough to see the expiry ladder and the receipts
/// behind a cost, not the whole ledger.
const BATCH_LIMIT: i64 = 20;
/// Recommendations kept, each with its supplier price history.
const RECOMMENDATION_LIMIT: usize = 20;
/// Waste rows kept in the materials bundle.
const WASTE_LIMIT: i64 = 10;

/// One bundle, tagged with the topic that produced it so the client can route
/// the answer back to the screen it belongs to.
#[derive(Debug, Serialize)]
#[serde(tag = "topic", rename_all = "snake_case")]
pub enum AiContext {
    Production(ProductionContext),
    Materials(MaterialsContext),
    Sales(SalesContext),
    Purchasing(PurchasingContext),
}

/// What to make next: the same suggestions the production screen shows, plus the
/// recent runs that explain the kitchen's cadence and last known cost.
#[derive(Debug, Serialize)]
pub struct ProductionContext {
    pub days_ahead: i32,
    pub window_days: i32,
    pub suggestions: Vec<production::SuggestionView>,
    pub recent_runs: Vec<ProductionRun>,
}

#[derive(Debug, Serialize)]
pub struct ProductionRun {
    pub id: Uuid,
    pub product_id: Uuid,
    pub product_name: String,
    pub planned_qty: Decimal,
    pub actual_qty: Decimal,
    pub produced_on: NaiveDate,
    /// Null when the run has no cost snapshot, which the answer must say rather
    /// than price at today's rate.
    pub unit_cost: Option<Decimal>,
}

/// Stock health: what is critical, overstocked, or near expiry, the batches that
/// prove it, and what was written off in the window.
#[derive(Debug, Serialize)]
pub struct MaterialsContext {
    pub window_days: i32,
    pub materials: Vec<MaterialContext>,
    pub waste: Vec<reports::WasteRow>,
}

#[derive(Debug, Serialize)]
pub struct MaterialContext {
    pub id: Uuid,
    pub name: String,
    pub unit_code: String,
    pub min_stock: Decimal,
    pub shelf_life_days: Option<i32>,
    /// Latest receipt cost, for orientation only; the batches carry the cost
    /// each quantity actually arrived at.
    pub last_cost: Decimal,
    pub supplier_name: Option<String>,
    pub supplier_lead_time_days: i32,
    /// Sellable stock: expired batches are excluded, so this is what a run or a
    /// sale can still draw on.
    pub on_hand: Decimal,
    /// Quantity sitting in batches past their expiry date. Not sellable, and the
    /// reason a material can look stocked while it is not.
    pub expired_qty: Decimal,
    pub batches: Vec<MaterialBatch>,
}

/// One receipt. `qty_remaining` is what is left of it, `unit_cost` is what it
/// cost, and `expires_at` is what makes it urgent.
#[derive(Debug, Serialize)]
pub struct MaterialBatch {
    pub id: Uuid,
    pub received_at: NaiveDate,
    pub expires_at: Option<NaiveDate>,
    pub qty_remaining: Decimal,
    pub unit_cost: Decimal,
    pub supplier_name: Option<String>,
}

/// What sold and what it earned, over the tenant's window: the same per-product
/// margin `/reports` shows, so "best seller" and "slow mover" are the report's
/// own ranking.
#[derive(Debug, Serialize)]
pub struct SalesContext {
    pub window_days: i32,
    pub range: reports::ReportRange,
    pub products: Vec<reports::ProductMargin>,
}

/// What to buy, from whom, and at what price: the same recommendations the
/// shopping list shows, each with the supplier history needed to choose one.
#[derive(Debug, Serialize)]
pub struct PurchasingContext {
    pub window_days: i32,
    pub recommendations: Vec<purchasing::RecommendationView>,
    pub price_history: Vec<purchasing::PriceHistory>,
}

type RunRow = (
    Uuid,
    Uuid,
    String,
    Decimal,
    Decimal,
    NaiveDate,
    Option<Decimal>,
);

type MaterialRow = (
    Uuid,
    String,
    String,
    Decimal,
    Option<i32>,
    Decimal,
    Option<String>,
    i32,
);

type StockRow = (Uuid, Decimal, Decimal);

type BatchRow = (
    Uuid,
    Uuid,
    NaiveDate,
    Option<NaiveDate>,
    Decimal,
    Decimal,
    Option<String>,
);

/// Serves `GET /ai/context/{topic}`.
pub async fn context(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(raw): Path<String>,
) -> Result<Json<AiContext>, ApiError> {
    let topic = raw
        .parse::<AiTopic>()
        .map_err(|_| ApiError::NotFound("unknown_topic"))?;

    // The permission follows the topic, so it cannot be one guard marker in the
    // signature. The mapping lives in the domain and is applied here, once, in
    // front of every query the topic runs.
    if !auth.role.can(topic.required_permission()) {
        return Err(ApiError::Forbidden("permission_denied"));
    }

    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    let context = match topic {
        AiTopic::Production => {
            AiContext::Production(production_context(&mut tx, auth.tenant_id).await?)
        }
        AiTopic::Materials => {
            AiContext::Materials(materials_context(&mut tx, auth.tenant_id).await?)
        }
        AiTopic::Sales => AiContext::Sales(sales_context(&mut tx, auth.tenant_id).await?),
        AiTopic::Purchasing => {
            AiContext::Purchasing(purchasing_context(&mut tx, auth.tenant_id).await?)
        }
    };

    tx.commit().await?;

    Ok(Json(context))
}

async fn production_context(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<ProductionContext, ApiError> {
    let suggestions = production::suggestions_data(tx, tenant_id, 1).await?;

    let runs: Vec<RunRow> = sqlx::query_as(
        "select o.id, o.product_id, p.name, o.planned_qty, o.actual_qty,
                o.produced_on, o.unit_cost
         from production_orders o
         join products p on p.id = o.product_id
         where o.tenant_id = $1 and o.status = 'done'
         order by o.produced_on desc, o.created_at desc
         limit $2",
    )
    .bind(tenant_id)
    .bind(RECENT_RUN_LIMIT)
    .fetch_all(&mut **tx)
    .await?;

    Ok(ProductionContext {
        days_ahead: suggestions.days_ahead,
        window_days: suggestions.window_days,
        suggestions: suggestions.products,
        recent_runs: runs
            .into_iter()
            .map(
                |(
                    id,
                    product_id,
                    product_name,
                    planned_qty,
                    actual_qty,
                    produced_on,
                    unit_cost,
                )| {
                    ProductionRun {
                        id,
                        product_id,
                        product_name,
                        planned_qty,
                        actual_qty,
                        produced_on,
                        unit_cost,
                    }
                },
            )
            .collect(),
    })
}

async fn materials_context(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<MaterialsContext, ApiError> {
    let (window_days,): (i32,) =
        sqlx::query_as("select usage_window_days from tenants where id = $1")
            .bind(tenant_id)
            .fetch_one(&mut **tx)
            .await?;

    let rows: Vec<MaterialRow> = sqlx::query_as(
        "select m.id, m.name, u.code, m.min_stock, m.shelf_life_days, m.last_cost,
                s.name, coalesce(s.lead_time_days, 0)
         from materials m
         join units u on u.id = m.base_unit_id
         left join suppliers s on s.id = m.default_supplier_id and s.is_active
         where m.tenant_id = $1 and m.is_active
         order by m.name
         limit $2",
    )
    .bind(tenant_id)
    .bind(MATERIAL_LIMIT)
    .fetch_all(&mut **tx)
    .await?;

    // One query for both numbers: a batch past its expiry is counted as expired
    // and left out of `on_hand`, which is what makes the two add up to the
    // tenant's whole remaining stock.
    let stock: HashMap<Uuid, (Decimal, Decimal)> = sqlx::query_as::<_, StockRow>(
        "select b.material_id,
                    coalesce(sum(b.qty_remaining) filter (
                        where b.expires_at is null or b.expires_at >= current_date
                    ), 0)::numeric(18,3),
                    coalesce(sum(b.qty_remaining) filter (
                        where b.expires_at < current_date
                    ), 0)::numeric(18,3)
             from material_batches b
             where b.tenant_id = $1 and b.qty_remaining > 0
             group by b.material_id",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|(material_id, on_hand, expired_qty)| (material_id, (on_hand, expired_qty)))
    .collect();

    // The newest receipts per material, capped. A window function keeps the cap
    // per material instead of cutting the tenant's whole batch list short.
    let batches: Vec<BatchRow> = sqlx::query_as(
        "select material_id, id, received_at, expires_at, qty_remaining, unit_cost, supplier_name
         from (
             select b.material_id, b.id, b.received_at, b.expires_at, b.qty_remaining,
                    b.unit_cost, s.name as supplier_name,
                    row_number() over (
                        partition by b.material_id
                        order by b.received_at desc, b.created_at desc
                    ) as rn
             from material_batches b
             left join suppliers s on s.id = b.supplier_id
             where b.tenant_id = $1 and b.qty_remaining > 0
         ) ranked
         where ranked.rn <= $2
         order by ranked.material_id, ranked.received_at desc",
    )
    .bind(tenant_id)
    .bind(BATCH_LIMIT)
    .fetch_all(&mut **tx)
    .await?;

    let mut by_material: HashMap<Uuid, Vec<MaterialBatch>> = HashMap::new();
    for (material_id, id, received_at, expires_at, qty_remaining, unit_cost, supplier_name) in
        batches
    {
        by_material
            .entry(material_id)
            .or_default()
            .push(MaterialBatch {
                id,
                received_at,
                expires_at,
                qty_remaining,
                unit_cost,
                supplier_name,
            });
    }

    let today = Utc::now().date_naive();
    let from = today - Duration::days(i64::from(window_days - 1));
    let waste = reports::waste_by_material(tx, tenant_id, from, today, WASTE_LIMIT).await?;

    let materials = rows
        .into_iter()
        .map(
            |(
                id,
                name,
                unit_code,
                min_stock,
                shelf_life_days,
                last_cost,
                supplier_name,
                lead_time_days,
            )| {
                let (on_hand, expired_qty) = stock
                    .get(&id)
                    .copied()
                    .unwrap_or((Decimal::ZERO, Decimal::ZERO));

                MaterialContext {
                    id,
                    name,
                    unit_code,
                    min_stock,
                    shelf_life_days,
                    last_cost,
                    supplier_name,
                    supplier_lead_time_days: lead_time_days,
                    on_hand,
                    expired_qty,
                    batches: by_material.remove(&id).unwrap_or_default(),
                }
            },
        )
        .collect();

    Ok(MaterialsContext {
        window_days,
        materials,
        waste,
    })
}

async fn sales_context(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<SalesContext, ApiError> {
    let (window_days,): (i32,) =
        sqlx::query_as("select usage_window_days from tenants where id = $1")
            .bind(tenant_id)
            .fetch_one(&mut **tx)
            .await?;

    // The same default `/reports` uses when no range is given: the tenant's
    // window ending today, so the bundle and the report cover one period.
    let today = Utc::now().date_naive();
    let from = today - Duration::days(i64::from(window_days - 1));
    let range = reports::ReportRange {
        from,
        to: today,
        days: window_days,
    };

    let products = reports::product_margins(tx, tenant_id, from, today).await?;

    Ok(SalesContext {
        window_days,
        range,
        products,
    })
}

async fn purchasing_context(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<PurchasingContext, ApiError> {
    let list = purchasing::recommendation_data(tx, tenant_id).await?;

    // The bundle stays bounded, so only the most urgent recommendations carry a
    // price history. They are already sorted largest order first.
    let mut recommendations = list.items;
    recommendations.truncate(RECOMMENDATION_LIMIT);

    let material_ids: Vec<Uuid> = recommendations
        .iter()
        .map(|recommendation| recommendation.material_id)
        .collect();
    let price_history = purchasing::price_history_for(tx, tenant_id, &material_ids).await?;

    Ok(PurchasingContext {
        window_days: list.window_days,
        recommendations,
        price_history,
    })
}

/// Matches the length check the settings endpoint applies.
const MAX_PROVIDER_LEN: usize = 80;
const MAX_BASE_URL_LEN: usize = 200;
const MAX_MODEL_LEN: usize = 120;

/// Where the assistant calls, and whether it is on.
///
/// There is deliberately no key field: the key lives on the device and is never
/// sent here, so it cannot leak through this response or a log.
#[derive(Debug, Serialize)]
pub struct AiSettingsView {
    /// Display name of the OpenAI-compatible provider.
    pub provider: Option<String>,
    /// Endpoint the client calls. The key is attached on the device.
    pub base_url: Option<String>,
    /// Model id the client sends.
    pub model: Option<String>,
    pub enabled: bool,
    pub enabled_at: Option<DateTime<Utc>>,
    pub enabled_by: Option<Uuid>,
    pub enabled_by_name: Option<String>,
}

/// Every field is optional so one screen can save one value without sending the
/// others back. Omitted fields keep their stored value; a field that is sent
/// must not be empty.
#[derive(Debug, Deserialize)]
pub struct AiSettingsUpdate {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub enabled: Option<bool>,
}

type SettingsRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    Option<DateTime<Utc>>,
    Option<Uuid>,
    Option<String>,
);

/// The same columns without the actor's name, as the update path locks them.
type LockedSettingsRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    Option<DateTime<Utc>>,
    Option<Uuid>,
);

/// Any member may read where the assistant calls: the endpoint and model are
/// not secrets, and the screen has to show them before the key is entered.
pub async fn get_ai_settings(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<AiSettingsView>, ApiError> {
    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    let view = read_settings(&mut tx, auth.tenant_id).await?;

    tx.commit().await?;

    Ok(Json(view))
}

/// Saves the assistant settings. Only an owner or admin may change them, and
/// enabling or disabling writes the consent row in `audit_logs`.
pub async fn update_ai_settings(
    State(state): State<AppState>,
    guard: Require<CanManageTenant>,
    Json(body): Json<AiSettingsUpdate>,
) -> Result<Json<AiSettingsView>, ApiError> {
    let auth = guard.auth;

    let provider = normalize_field(body.provider, MAX_PROVIDER_LEN, "invalid_provider")?;
    let base_url = normalize_base_url(body.base_url)?;
    let model = normalize_field(body.model, MAX_MODEL_LEN, "invalid_model")?;
    let enabled = body.enabled;

    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    // Read the current values first: the audit entry is the only record of who
    // enabled the assistant and what changed.
    let (
        previous_provider,
        previous_base_url,
        previous_model,
        previous_enabled,
        previous_enabled_at,
        previous_enabled_by,
    ): LockedSettingsRow = sqlx::query_as(
        "select ai_provider, ai_base_url, ai_model, ai_enabled,
                ai_enabled_at, ai_enabled_by
         from tenants where id = $1 for update",
    )
    .bind(auth.tenant_id)
    .fetch_one(&mut *tx)
    .await?;

    let next_provider = provider.or(previous_provider.clone());
    let next_base_url = base_url.or(previous_base_url);
    let next_model = model.or(previous_model);
    let next_enabled = enabled.unwrap_or(previous_enabled);

    // An assistant with nowhere to call is not enabled, it is a screen that
    // fails later. Refuse the transition rather than storing a broken setting.
    if next_enabled && (next_provider.is_none() || next_base_url.is_none() || next_model.is_none())
    {
        return Err(ApiError::BadRequest("ai_incomplete"));
    }

    let (enabled_at, enabled_by) = match (previous_enabled, next_enabled) {
        // Enabling records fresh consent; disabling clears it, because the
        // audit log keeps the history and the live setting should not claim an
        // assistant is on when it is off.
        (false, true) => (Some(Utc::now()), Some(auth.user_id)),
        (true, false) => (None, None),
        _ => (previous_enabled_at, previous_enabled_by),
    };

    sqlx::query(
        "update tenants
         set ai_provider = $2,
             ai_base_url = $3,
             ai_model = $4,
             ai_enabled = $5,
             ai_enabled_at = $6,
             ai_enabled_by = $7,
             updated_at = now()
         where id = $1",
    )
    .bind(auth.tenant_id)
    .bind(&next_provider)
    .bind(&next_base_url)
    .bind(&next_model)
    .bind(next_enabled)
    .bind(enabled_at)
    .bind(enabled_by)
    .execute(&mut *tx)
    .await?;

    match (previous_enabled, next_enabled) {
        (false, true) => {
            nata_db::audit::record(
                &mut tx,
                auth.tenant_id,
                Some(auth.user_id),
                "ai.enabled",
                "tenant",
                Some(auth.tenant_id),
                Some(serde_json::json!({
                    "provider": next_provider,
                    "base_url": next_base_url,
                    "model": next_model,
                })),
            )
            .await?;
        }
        (true, false) => {
            nata_db::audit::record(
                &mut tx,
                auth.tenant_id,
                Some(auth.user_id),
                "ai.disabled",
                "tenant",
                Some(auth.tenant_id),
                Some(serde_json::json!({ "provider": previous_provider })),
            )
            .await?;
        }
        _ => {}
    }

    let view = read_settings(&mut tx, auth.tenant_id).await?;

    tx.commit().await?;

    Ok(Json(view))
}

async fn read_settings(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<AiSettingsView, ApiError> {
    let row: SettingsRow = sqlx::query_as(
        "select t.ai_provider, t.ai_base_url, t.ai_model, t.ai_enabled,
                t.ai_enabled_at, t.ai_enabled_by, u.name as enabled_by_name
         from tenants t
         left join users u on u.id = t.ai_enabled_by
         where t.id = $1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await?;

    let (provider, base_url, model, enabled, enabled_at, enabled_by, enabled_by_name) = row;

    Ok(AiSettingsView {
        provider,
        base_url,
        model,
        enabled,
        enabled_at,
        enabled_by,
        enabled_by_name,
    })
}

/// Trims a field and checks its length. `None` means the caller omitted it, so
/// the stored value stands; a field that is sent must not be blank.
fn normalize_field(
    value: Option<String>,
    max: usize,
    code: &'static str,
) -> Result<Option<String>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };

    let trimmed = value.trim();

    if trimmed.is_empty() || trimmed.len() > max {
        return Err(ApiError::BadRequest(code));
    }

    Ok(Some(trimmed.to_string()))
}

/// A base URL has to be an http(s) endpoint with no whitespace. The client
/// validates the same rule, but the server is the one that stores it.
fn normalize_base_url(value: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };

    let trimmed = value.trim();

    if trimmed.is_empty() {
        return Err(ApiError::BadRequest("invalid_base_url"));
    }

    let scheme = trimmed.to_ascii_lowercase();
    let is_http = scheme.starts_with("http://") || scheme.starts_with("https://");
    let has_space = trimmed.chars().any(char::is_whitespace);

    if !is_http || has_space || trimmed.len() > MAX_BASE_URL_LEN {
        return Err(ApiError::BadRequest("invalid_base_url"));
    }

    Ok(Some(trimmed.to_string()))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/ai/context/{topic}", get(context))
        .route("/ai/settings", get(get_ai_settings).put(update_ai_settings))
}
