//! Purchase recommendations.
//!
//! Usage comes from the movement ledger over a fixed window, so every number on
//! the page can be explained: this much was used per day, the supplier takes
//! this long, and the minimum stock keeps a reserve. The arithmetic lives in
//! `nata_core::reorder`; this module only gathers the inputs.

use std::collections::{HashMap, HashSet};

use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use nata_core::reorder::{average_daily_usage, reorder_plan, ReorderInput};

use crate::auth::guard::{CanReadMaterials, Require};
use crate::{error::ApiError, AppState};

#[derive(Debug, Serialize)]
pub struct RecommendationList {
    pub window_days: i32,
    pub items: Vec<RecommendationView>,
}

#[derive(Debug, Serialize)]
pub struct RecommendationView {
    pub material_id: Uuid,
    pub material_name: String,
    pub unit_code: String,
    pub on_hand: Decimal,
    pub min_stock: Decimal,
    pub average_daily_usage: Decimal,
    pub lead_time_days: i32,
    pub supplier_name: Option<String>,
    pub shelf_life_days: Option<i32>,
    pub target_qty: Decimal,
    pub recommended_qty: Decimal,
    pub capped_by_shelf_life: bool,
    /// True when the material had no outbound movement in the window, so the
    /// quantity only closes the gap to `min_stock`.
    pub insufficient_history: bool,
    pub last_cost: Decimal,
    pub estimated_cost: Decimal,
}

type MaterialRow = (
    Uuid,
    String,
    String,
    Decimal,
    Option<i32>,
    Decimal,
    i32,
    Option<String>,
);

pub async fn recommendations(
    State(state): State<AppState>,
    guard: Require<CanReadMaterials>,
) -> Result<Json<RecommendationList>, ApiError> {
    let auth = guard.auth;
    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;
    let list = recommendation_data(&mut tx, auth.tenant_id).await?;
    tx.commit().await?;

    Ok(Json(list))
}

/// The recommendations, shared with the AI purchasing context so the assistant
/// explains the same list the screen shows instead of a second formula.
pub(crate) async fn recommendation_data(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<RecommendationList, ApiError> {
    // The tenant decides how much history counts. Thirty days is the default.
    let (window_days,): (i32,) =
        sqlx::query_as("select usage_window_days from tenants where id = $1")
            .bind(tenant_id)
            .fetch_one(&mut **tx)
            .await?;

    let materials: Vec<MaterialRow> = sqlx::query_as(
        "select m.id, m.name, u.code, m.min_stock, m.shelf_life_days, m.last_cost,
                coalesce(s.lead_time_days, 0), s.name
         from materials m
         join units u on u.id = m.base_unit_id
         left join suppliers s on s.id = m.default_supplier_id and s.is_active
         where m.tenant_id = $1 and m.is_active
         order by m.name",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await?;

    // Expired stock is not usable, so it must not reduce the recommendation:
    // buying more is exactly what an expired batch forces.
    let on_hand: HashMap<Uuid, Decimal> = sqlx::query_as::<_, (Uuid, Decimal)>(
        "select material_id, sum(qty_remaining)
         from material_batches
         where tenant_id = $1 and qty_remaining > 0
           and (expires_at is null or expires_at >= current_date)
         group by material_id",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();

    // Only real outflow counts. Purchases add stock and adjustments are
    // corrections, so neither says anything about consumption.
    let usage: HashMap<Uuid, (Decimal, i64)> = sqlx::query_as::<_, (Uuid, Decimal, i64)>(
        "select b.material_id, sum(-m.qty), count(*)
         from stock_movements m
         join material_batches b on b.id = m.batch_id
         where m.tenant_id = $1
           and m.type in ('production_use', 'waste', 'expired')
           and m.created_at >= now() - make_interval(days => $2)
         group by b.material_id",
    )
    .bind(tenant_id)
    .bind(window_days)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|(material_id, used, movements)| (material_id, (used, movements)))
    .collect();

    let mut items = Vec::new();

    for (id, name, unit_code, min_stock, shelf_life_days, last_cost, lead_time_days, supplier) in
        materials
    {
        let (used, movements) = usage.get(&id).copied().unwrap_or((Decimal::ZERO, 0));
        let stock = on_hand.get(&id).copied().unwrap_or(Decimal::ZERO);

        // Four decimals is enough for a daily average and keeps the number the
        // user sees reproducible: the plan is computed from this exact value.
        let average = average_daily_usage(used, window_days as u32)
            .map_err(|error| ApiError::Internal(anyhow::Error::new(error)))?
            .round_dp(4);

        let plan = reorder_plan(ReorderInput {
            on_hand: stock,
            min_stock,
            average_daily_usage: average,
            lead_time_days,
            shelf_life_days,
        })
        .map_err(|error| ApiError::Internal(anyhow::Error::new(error)))?;

        if plan.recommended_qty <= Decimal::ZERO {
            continue;
        }

        items.push(RecommendationView {
            material_id: id,
            material_name: name,
            unit_code,
            on_hand: stock,
            min_stock,
            average_daily_usage: average,
            lead_time_days,
            supplier_name: supplier,
            shelf_life_days,
            target_qty: plan.target_qty,
            recommended_qty: plan.recommended_qty,
            capped_by_shelf_life: plan.capped_by_shelf_life,
            insufficient_history: movements == 0,
            last_cost,
            estimated_cost: (plan.recommended_qty * last_cost).round_dp(2),
        });
    }

    // Most urgent first: the largest order, then the alphabetical tie-break.
    items.sort_by(|left, right| {
        right
            .recommended_qty
            .cmp(&left.recommended_qty)
            .then_with(|| left.material_name.cmp(&right.material_name))
    });

    Ok(RecommendationList { window_days, items })
}

/// Price history for one ingredient, grouped by the supplier it was bought from.
#[derive(Debug, Deserialize)]
pub struct PriceHistoryQuery {
    pub material_id: Uuid,
}

#[derive(Debug, Serialize)]
pub struct PriceHistory {
    pub material_id: Uuid,
    pub material_name: String,
    pub unit_code: String,
    pub suppliers: Vec<SupplierPriceHistory>,
}

#[derive(Debug, Serialize)]
pub struct SupplierPriceHistory {
    pub supplier_id: Option<Uuid>,
    pub supplier_name: Option<String>,
    /// The most recent receipt, which is what the next purchase is priced from.
    pub last_price: Decimal,
    pub lowest_price: Decimal,
    pub highest_price: Decimal,
    pub total_qty: Decimal,
    pub purchases: Vec<PurchasePrice>,
}

#[derive(Debug, Serialize)]
pub struct PurchasePrice {
    pub id: Uuid,
    pub received_at: chrono::NaiveDate,
    pub qty: Decimal,
    pub unit_cost: Decimal,
    /// `qty * unit_cost`, computed with `Decimal` so the screen never multiplies
    /// two decimals in floating point.
    pub total: Decimal,
}

/// One receipt: `(material_id, batch_id, received_at, qty_received, unit_cost,
/// supplier_id, supplier_name)`.
type BatchPriceRow = (
    Uuid,
    Uuid,
    chrono::NaiveDate,
    Decimal,
    Decimal,
    Option<Uuid>,
    Option<String>,
);

pub async fn price_history(
    State(state): State<AppState>,
    guard: Require<CanReadMaterials>,
    Query(query): Query<PriceHistoryQuery>,
) -> Result<Json<PriceHistory>, ApiError> {
    let auth = guard.auth;
    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    let mut histories = price_history_for(&mut tx, auth.tenant_id, &[query.material_id]).await?;

    tx.commit().await?;

    let history = histories
        .pop()
        .ok_or(ApiError::NotFound("material_not_found"))?;

    Ok(Json(history))
}

/// Price history for several ingredients at once, shared with the AI purchasing
/// context. One entry per material that exists; an unknown id is simply absent,
/// so the caller decides whether that is an error.
pub(crate) async fn price_history_for(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    material_ids: &[Uuid],
) -> Result<Vec<PriceHistory>, ApiError> {
    if material_ids.is_empty() {
        return Ok(Vec::new());
    }

    let materials: Vec<(Uuid, String, String)> = sqlx::query_as(
        "select m.id, m.name, u.code
         from materials m
         join units u on u.id = m.base_unit_id
         where m.tenant_id = $1 and m.id = any($2)
         order by m.name",
    )
    .bind(tenant_id)
    .bind(material_ids)
    .fetch_all(&mut **tx)
    .await?;

    // A batch is the receipt, so its `unit_cost` is the price actually paid.
    // History therefore never needs a separate price table to drift from it.
    let rows: Vec<BatchPriceRow> = sqlx::query_as(
        "select b.material_id, b.id, b.received_at, b.qty_received, b.unit_cost,
                b.supplier_id, s.name
         from material_batches b
         left join suppliers s on s.id = b.supplier_id
         where b.tenant_id = $1 and b.material_id = any($2)
         order by b.material_id, b.received_at desc, b.created_at desc",
    )
    .bind(tenant_id)
    .bind(material_ids)
    .fetch_all(&mut **tx)
    .await?;

    let mut grouped: HashMap<Uuid, Vec<BatchPriceRow>> = HashMap::new();
    for row in rows {
        grouped.entry(row.0).or_default().push(row);
    }

    Ok(materials
        .into_iter()
        .map(|(material_id, material_name, unit_code)| {
            let receipts = grouped.remove(&material_id).unwrap_or_default();
            build_price_history(material_id, material_name, unit_code, receipts)
        })
        .collect())
}

/// Groups one ingredient's receipts by supplier, newest supplier first.
fn build_price_history(
    material_id: Uuid,
    material_name: String,
    unit_code: String,
    rows: Vec<BatchPriceRow>,
) -> PriceHistory {
    // Newest supplier first, which is the order the rows already arrive in.
    let mut order: Vec<Option<Uuid>> = Vec::new();
    let mut names: HashMap<Option<Uuid>, Option<String>> = HashMap::new();
    let mut seen: HashSet<Option<Uuid>> = HashSet::new();
    let mut grouped: HashMap<Option<Uuid>, Vec<PurchasePrice>> = HashMap::new();

    for (_material_id, id, received_at, qty, unit_cost, supplier_id, supplier_name) in rows {
        if seen.insert(supplier_id) {
            order.push(supplier_id);
            names.insert(supplier_id, supplier_name);
        }

        grouped.entry(supplier_id).or_default().push(PurchasePrice {
            id,
            received_at,
            qty,
            unit_cost,
            total: (qty * unit_cost).round_dp(2),
        });
    }

    let suppliers = order
        .into_iter()
        .map(|supplier_id| {
            let purchases = grouped.remove(&supplier_id).unwrap_or_default();
            let last_price = purchases
                .first()
                .map(|purchase| purchase.unit_cost)
                .unwrap_or(Decimal::ZERO);
            let lowest_price = purchases
                .iter()
                .map(|purchase| purchase.unit_cost)
                .min()
                .unwrap_or(last_price);
            let highest_price = purchases
                .iter()
                .map(|purchase| purchase.unit_cost)
                .max()
                .unwrap_or(last_price);
            let total_qty = purchases
                .iter()
                .fold(Decimal::ZERO, |total, purchase| total + purchase.qty);

            SupplierPriceHistory {
                supplier_id,
                supplier_name: names.get(&supplier_id).cloned().flatten(),
                last_price,
                lowest_price,
                highest_price,
                total_qty,
                purchases,
            }
        })
        .collect();

    PriceHistory {
        material_id,
        material_name,
        unit_code,
        suppliers,
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/purchasing/recommendations", get(recommendations))
        .route("/purchasing/price-history", get(price_history))
}
