//! Tenant-scoped context bundles for the AI assistant (P5-02).
//!
//! The assistant runs on the customer's own model and keeps its key on the
//! device (D13), so the server never sees a prompt, a key, or a model call. Its
//! only role is to expose a bounded snapshot of the ledger per topic, which the
//! client assembles into the prompt. Every number is one the screens already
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
use chrono::{Duration, NaiveDate, Utc};
use nata_domain::AiTopic;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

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

pub fn routes() -> Router<AppState> {
    Router::new().route("/ai/context/{topic}", get(context))
}
