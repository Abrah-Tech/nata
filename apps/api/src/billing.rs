//! Billing: a manual transfer, and the subscription it buys.
//!
//! D4 decided manual verification with a gateway-ready shape. The tenant owner
//! records a transfer; the operator checks it against the bank and verifies it
//! with `bin/billing`. Verification calls `activate`, the only function that
//! writes a subscription, so a gateway webhook later reuses it unchanged.
//!
//! Nothing here decides access. That is derived from dates in
//! `nata_domain::billing`, so a late verification or a support extension
//! cannot leave a stale status behind.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get},
    Json, Router,
};
use chrono::{DateTime, Duration, Months, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use nata_domain::billing::{access, ends_at, Access};
use nata_domain::plan::Plan;
use serde_json::{json, Value};

use crate::auth::guard::{CanManageBilling, Require};
use crate::gateway::midtrans::{is_closed, is_settled, signature_matches, Notification};
use crate::gateway::InvoiceRequest;
use crate::{error::ApiError, AppState};

/// Matches `payments.amount`.
const MONEY_SCALE: u32 = 2;

/// A payment buys between one and twelve months.
const MIN_MONTHS: i32 = 1;
const MAX_MONTHS: i32 = 12;

/// How many payments the billing screen shows.
const HISTORY: i64 = 20;

/// Validated by the API so adding one is a code change, not a migration.
const METHODS: [&str; 4] = ["transfer", "qris", "cash", "lainnya"];

#[derive(Debug, Serialize)]
pub struct BillingView {
    pub plan: String,
    pub access: Access,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub paid_until: Option<DateTime<Utc>>,
    /// When access runs out, grace included. Null when no date is set.
    pub ends_at: Option<DateTime<Utc>>,
    /// Negative once the entitlement has passed. Null when `ends_at` is null.
    pub days_left: Option<i64>,
    /// Monthly price of the current plan. Null on the trial.
    pub price_per_month: Option<i64>,
    /// Every plan the tenant can buy, so the screen never hardcodes a price.
    pub plans: Vec<PlanOption>,
    pub payments: Vec<PaymentView>,
}

#[derive(Debug, Serialize)]
pub struct PlanOption {
    pub id: String,
    pub price: i64,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PaymentView {
    pub id: Uuid,
    pub amount: Decimal,
    pub method: String,
    /// `manual`, or the gateway that owns the invoice.
    pub gateway: String,
    pub reference: Option<String>,
    pub plan: String,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub status: String,
    pub note: Option<String>,
    pub verified_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct NewPayment {
    pub plan: String,
    /// Defaults to the plan price times `months`.
    pub amount: Option<Decimal>,
    pub method: String,
    pub reference: Option<String>,
    pub note: Option<String>,
    pub months: Option<i32>,
}

/// The owner's view: status, what it costs, and the payments so far.
pub async fn get_billing(
    State(state): State<AppState>,
    guard: Require<CanManageBilling>,
) -> Result<Json<BillingView>, ApiError> {
    let auth = guard.auth;
    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    let (plan, trial_ends_at, paid_until): (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
        sqlx::query_as("select plan, trial_ends_at, paid_until from tenants where id = $1")
            .bind(auth.tenant_id)
            .fetch_one(&mut *tx)
            .await?;

    let payments: Vec<PaymentView> = sqlx::query_as(
        "select id, amount, method, gateway, reference, plan, period_start, period_end,
                status, note, verified_at, created_at
         from payments
         where tenant_id = $1
         order by created_at desc
         limit $2",
    )
    .bind(auth.tenant_id)
    .bind(HISTORY)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    let plan = Plan::parse(&plan)
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("unknown plan {plan}")))?;
    let now = Utc::now();
    let ends_at = ends_at(trial_ends_at, paid_until);

    Ok(Json(BillingView {
        plan: plan.as_str().to_string(),
        access: access(trial_ends_at, paid_until, now),
        trial_ends_at,
        paid_until,
        ends_at,
        days_left: ends_at.map(|end| (end - now).num_days()),
        price_per_month: plan.monthly_price(),
        plans: Plan::paid()
            .iter()
            .map(|plan| PlanOption {
                id: plan.as_str().to_string(),
                price: plan.monthly_price().unwrap_or_default(),
            })
            .collect(),
        payments,
    }))
}

/// Records a transfer the operator still has to check.
///
/// The period starts today, or the day after the current paid period when the
/// tenant pays early, so a renewal never overlaps and never leaves a gap.
pub async fn create_payment(
    State(state): State<AppState>,
    guard: Require<CanManageBilling>,
    Json(body): Json<NewPayment>,
) -> Result<(StatusCode, Json<PaymentView>), ApiError> {
    let auth = guard.auth;

    let plan = Plan::parse(&body.plan)
        .filter(|plan| plan.monthly_price().is_some())
        .ok_or(ApiError::BadRequest("invalid_plan"))?;

    let months = body.months.unwrap_or(1);
    if !(MIN_MONTHS..=MAX_MONTHS).contains(&months) {
        return Err(ApiError::BadRequest("invalid_months"));
    }

    if !METHODS.contains(&body.method.as_str()) {
        return Err(ApiError::BadRequest("invalid_method"));
    }

    let price = plan
        .monthly_price()
        .ok_or(ApiError::BadRequest("invalid_plan"))?;

    let mut amount = match body.amount {
        Some(amount) => amount,
        None => Decimal::from(price) * Decimal::from(months),
    };

    if amount <= Decimal::ZERO {
        return Err(ApiError::BadRequest("invalid_amount"));
    }

    amount.rescale(MONEY_SCALE);

    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    let paid_until: Option<DateTime<Utc>> =
        sqlx::query_scalar("select paid_until from tenants where id = $1")
            .bind(auth.tenant_id)
            .fetch_one(&mut *tx)
            .await?;

    let today = Utc::now().date_naive();
    let start = paid_until
        .map(|until| until.date_naive())
        .filter(|until| *until > today)
        .unwrap_or(today);

    let end = start
        .checked_add_months(Months::new(months as u32))
        .ok_or(ApiError::BadRequest("invalid_months"))?;

    let payment: PaymentView = sqlx::query_as(
        "insert into payments
            (tenant_id, amount, method, reference, plan, period_start, period_end, note, created_by)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         returning id, amount, method, gateway, reference, plan, period_start, period_end,
                   status, note, verified_at, created_at",
    )
    .bind(auth.tenant_id)
    .bind(amount)
    .bind(&body.method)
    .bind(&body.reference)
    .bind(plan.as_str())
    .bind(start)
    .bind(end)
    .bind(&body.note)
    .bind(auth.user_id)
    .fetch_one(&mut *tx)
    .await?;

    nata_db::audit::record(
        &mut tx,
        auth.tenant_id,
        Some(auth.user_id),
        "billing.payment_created",
        "payment",
        Some(payment.id),
        Some(json!({
            "amount": payment.amount.to_string(),
            "method": payment.method,
            "plan": payment.plan,
            "period_start": payment.period_start,
            "period_end": payment.period_end,
        })),
    )
    .await?;

    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(payment)))
}

/// Withdraws a payment the tenant recorded by mistake. Verified rows stay.
pub async fn delete_payment(
    State(state): State<AppState>,
    guard: Require<CanManageBilling>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let auth = guard.auth;
    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    // Read before deleting: once the row is gone, the audit entry is the only
    // place the amount and the plan survive.
    let payment: Option<(Decimal, String)> = sqlx::query_as(
        "select amount, plan from payments
         where id = $1 and tenant_id = $2 and status = 'pending'
         for update",
    )
    .bind(id)
    .bind(auth.tenant_id)
    .fetch_optional(&mut *tx)
    .await?;

    let (amount, plan) = payment.ok_or(ApiError::NotFound("payment_not_found"))?;

    sqlx::query("delete from payments where id = $1 and tenant_id = $2")
        .bind(id)
        .bind(auth.tenant_id)
        .execute(&mut *tx)
        .await?;

    nata_db::audit::record(
        &mut tx,
        auth.tenant_id,
        Some(auth.user_id),
        "billing.payment_deleted",
        "payment",
        Some(id),
        Some(json!({ "amount": amount.to_string(), "plan": plan })),
    )
    .await?;

    tx.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}

/// The one function that writes a subscription.
///
/// Called by the operator CLI today and by a gateway webhook later. The end
/// date only ever moves forward, so verifying an older payment after a newer
/// one cannot shorten access.
pub async fn activate(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    plan: Plan,
    period_end: NaiveDate,
) -> Result<(), ApiError> {
    // A payment covers its last day, so access runs to the next midnight.
    let until = (period_end + Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .ok_or(ApiError::BadRequest("invalid_period"))?
        .and_utc();

    sqlx::query(
        "update tenants
         set plan = $2,
             paid_until = greatest(coalesce(paid_until, $3), $3),
             updated_at = now()
         where id = $1",
    )
    .bind(tenant_id)
    .bind(plan.as_str())
    .bind(until)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// What the operator needs to print after a verification.
pub struct VerifiedPayment {
    pub tenant: String,
    pub plan: String,
    pub paid_until: Option<DateTime<Utc>>,
}

/// Verifies a pending payment and extends the subscription it buys.
///
/// Called by `bin/billing` today and by a gateway webhook later. The lookup is
/// deliberately outside a tenant scope, because the operator has no tenant;
/// the write then runs inside one. Verification is audited with a null actor:
/// the operator is not a member, so the label is kept in the metadata.
pub async fn verify_payment(
    pool: &PgPool,
    id: Uuid,
    by: &str,
) -> Result<VerifiedPayment, ApiError> {
    let row: Option<(Uuid, String, NaiveDate, String)> =
        sqlx::query_as("select tenant_id, plan, period_end, status from payments where id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;

    let (tenant_id, plan, period_end, status) =
        row.ok_or(ApiError::NotFound("payment_not_found"))?;

    if status != "pending" {
        return Err(ApiError::Conflict("payment_not_pending"));
    }

    let plan = Plan::parse(&plan)
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("unknown plan {plan}")))?;

    let mut tx = nata_db::begin_scoped(pool, Some(tenant_id), None).await?;

    activate(&mut tx, tenant_id, plan, period_end).await?;

    // Guarded on pending so two operators cannot both activate it.
    let verified = sqlx::query(
        "update payments
         set status = 'verified', verified_at = now(), verified_by = $2
         where id = $1 and status = 'pending'",
    )
    .bind(id)
    .bind(by)
    .execute(&mut *tx)
    .await?
    .rows_affected();

    if verified == 0 {
        return Err(ApiError::Conflict("payment_already_verified"));
    }

    nata_db::audit::record(
        &mut tx,
        tenant_id,
        None,
        "billing.payment_verified",
        "payment",
        Some(id),
        Some(json!({ "by": by, "plan": plan.as_str(), "period_end": period_end })),
    )
    .await?;

    let (tenant, paid_until): (String, Option<DateTime<Utc>>) =
        sqlx::query_as("select name, paid_until from tenants where id = $1")
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await?;

    tx.commit().await?;

    Ok(VerifiedPayment {
        tenant,
        plan: plan.as_str().to_string(),
        paid_until,
    })
}

/// What the owner picks to open a gateway invoice instead of recording a
/// transfer.
#[derive(Debug, Deserialize)]
pub struct CheckoutRequest {
    pub plan: String,
    pub months: Option<i32>,
}

#[derive(Debug, Serialize)]
pub struct CheckoutView {
    pub payment_id: Uuid,
    /// Which provider owns the invoice, so the client can explain itself.
    pub gateway: String,
    /// Where the payer goes. The hosted page is the gateway's, not ours.
    pub redirect_url: String,
}

/// Validates a plan and a length, and prices them.
fn priced(plan_id: &str, months: Option<i32>) -> Result<(Plan, i32, Decimal), ApiError> {
    let plan = Plan::parse(plan_id)
        .filter(|plan| plan.monthly_price().is_some())
        .ok_or(ApiError::BadRequest("invalid_plan"))?;

    let months = months.unwrap_or(1);
    if !(MIN_MONTHS..=MAX_MONTHS).contains(&months) {
        return Err(ApiError::BadRequest("invalid_months"));
    }

    let price = plan
        .monthly_price()
        .ok_or(ApiError::BadRequest("invalid_plan"))?;

    let mut amount = Decimal::from(price) * Decimal::from(months);
    amount.rescale(MONEY_SCALE);

    Ok((plan, months, amount))
}

/// The period a payment buys: today, or the day after the current paid period
/// when the tenant pays early, so a renewal never overlaps and never gaps.
fn period(
    paid_until: Option<DateTime<Utc>>,
    months: i32,
) -> Result<(NaiveDate, NaiveDate), ApiError> {
    let today = Utc::now().date_naive();
    let start = paid_until
        .map(|until| until.date_naive())
        .filter(|until| *until > today)
        .unwrap_or(today);

    let end = start
        .checked_add_months(Months::new(months as u32))
        .ok_or(ApiError::BadRequest("invalid_months"))?;

    Ok((start, end))
}

/// Opens a gateway invoice for a plan and sends the payer to it.
///
/// The payment row is written before the gateway is called, and keeps the
/// payment uuid as its invoice id. That ordering is deliberate: if the gateway
/// call fails after the invoice was created, the notification can still find
/// the row and settle it. A retry uses the same uuid, so it returns the invoice
/// that already exists rather than opening a second one.
pub async fn create_checkout(
    State(state): State<AppState>,
    guard: Require<CanManageBilling>,
    Json(body): Json<CheckoutRequest>,
) -> Result<(StatusCode, Json<CheckoutView>), ApiError> {
    let auth = guard.auth;
    let (plan, months, amount) = priced(&body.plan, body.months)?;

    let db = state.db()?;
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    let (tenant, paid_until): (String, Option<DateTime<Utc>>) =
        sqlx::query_as("select name, paid_until from tenants where id = $1")
            .bind(auth.tenant_id)
            .fetch_one(&mut *tx)
            .await?;

    let (start, end) = period(paid_until, months)?;

    let payment_id = Uuid::new_v4();

    sqlx::query(
        "insert into payments
            (id, tenant_id, amount, method, gateway, gateway_reference, plan,
             period_start, period_end, created_by)
         values ($1, $2, $3, 'gateway', 'midtrans', $4, $5, $6, $7, $8)",
    )
    .bind(payment_id)
    .bind(auth.tenant_id)
    .bind(amount)
    .bind(payment_id)
    .bind(plan.as_str())
    .bind(start)
    .bind(end)
    .bind(auth.user_id)
    .execute(&mut *tx)
    .await?;

    nata_db::audit::record(
        &mut tx,
        auth.tenant_id,
        Some(auth.user_id),
        "billing.checkout_created",
        "payment",
        Some(payment_id),
        Some(json!({
            "amount": amount.to_string(),
            "plan": plan.as_str(),
            "months": months,
            "gateway": "midtrans",
        })),
    )
    .await?;

    tx.commit().await?;

    let gateway = state.gateways.primary().ok_or_else(|| {
        tracing::warn!("checkout refused: no payment gateway is configured");
        ApiError::Dependency("gateway_not_configured")
    })?;

    let invoice = gateway
        .invoice(InvoiceRequest {
            payment_id,
            amount,
            plan: plan.as_str(),
            months,
            tenant: &tenant,
            email: auth.email.as_deref(),
            return_url: format!("{}/settings", state.app_url),
        })
        .await
        .map_err(|error| {
            tracing::warn!(
                %error,
                retryable = error.retryable,
                "the gateway refused the invoice"
            );
            ApiError::Dependency("gateway_unavailable")
        })?;

    // The gateway's own transaction id goes where a manual row keeps a bank
    // reference: it is what a support conversation needs, and it is not the
    // invoice id, which stays our uuid.
    let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

    sqlx::query("update payments set reference = $2 where id = $1")
        .bind(payment_id)
        .bind(&invoice.transaction_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(CheckoutView {
            payment_id,
            gateway: gateway.id().to_string(),
            redirect_url: invoice.redirect_url,
        }),
    ))
}

/// A gateway's decision about an invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// Money is available: the subscription is extended.
    Settled,
    /// The invoice will never be paid.
    Rejected,
    /// Still open. Nothing to write, and the notification is acknowledged so
    /// the gateway stops retrying it.
    Pending,
}

/// Midtrans posts the outcome of an invoice here.
///
/// This route has no session: the gateway is not one of our users. The
/// `signature_key` check is the whole of its authentication, so a notification
/// that does not verify is refused rather than ignored.
pub async fn midtrans_webhook(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let notification =
        Notification::parse(&body).ok_or(ApiError::BadRequest("invalid_notification"))?;

    let server_key = state
        .gateways
        .midtrans_server_key()
        .ok_or_else(|| ApiError::Dependency("gateway_not_configured"))?;

    if !signature_matches(
        server_key,
        &notification.order_id,
        &notification.status_code,
        &notification.gross_amount,
        &notification.signature_key,
    ) {
        tracing::warn!(
            order_id = %notification.order_id,
            "a notification with a bad signature was refused"
        );
        return Err(ApiError::Unauthorized("invalid_signature"));
    }

    let decision = if is_settled(
        &notification.transaction_status,
        notification.fraud_status.as_deref(),
    ) {
        Decision::Settled
    } else if is_closed(&notification.transaction_status) {
        Decision::Rejected
    } else {
        Decision::Pending
    };

    apply_notification(state.db()?, &notification.order_id, decision).await?;

    Ok(StatusCode::OK)
}

/// Applies a gateway's decision to the invoice it names.
///
/// Idempotent twice over: `billing_gateway_payment` only returns a pending row,
/// and the update is guarded on `status = 'pending'`, so a replayed
/// notification cannot double-credit. `activate` also only ever moves
/// `paid_until` forward, so two settled invoices for the same period buy one
/// period.
async fn apply_notification(
    pool: &PgPool,
    order_id: &str,
    decision: Decision,
) -> Result<(), ApiError> {
    if decision == Decision::Pending {
        return Ok(());
    }

    // Unscoped, so it goes through the security-definer lookup: the tenant is
    // not known yet, and the row policies filter on `app_tenant_id()`.
    let row: Option<(Uuid, Uuid, String, NaiveDate)> = sqlx::query_as(
        "select payment_id, tenant_id, plan, period_end
         from billing_gateway_payment('midtrans', $1)",
    )
    .bind(order_id)
    .fetch_optional(pool)
    .await?;

    let Some((payment_id, tenant_id, plan, period_end)) = row else {
        // Unknown invoice, or already decided. Both are answered the same way.
        return Ok(());
    };

    let plan = Plan::parse(&plan)
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("unknown plan {plan}")))?;

    let mut tx = nata_db::begin_scoped(pool, Some(tenant_id), None).await?;

    // Lock the row inside the scope, so two notifications arriving together
    // cannot both extend the subscription.
    let status: Option<String> =
        sqlx::query_scalar("select status from payments where id = $1 for update")
            .bind(payment_id)
            .fetch_optional(&mut *tx)
            .await?;

    if status.as_deref() != Some("pending") {
        return Ok(());
    }

    if decision == Decision::Settled {
        activate(&mut tx, tenant_id, plan, period_end).await?;
    }

    let (next, verified_at, verified_by) = match decision {
        Decision::Settled => ("verified", Some(Utc::now()), Some("midtrans")),
        Decision::Rejected => ("rejected", None, None),
        Decision::Pending => unreachable!("returned above"),
    };

    let updated = sqlx::query(
        "update payments
         set status = $2, verified_at = $3, verified_by = $4
         where id = $1 and status = 'pending'",
    )
    .bind(payment_id)
    .bind(next)
    .bind(verified_at)
    .bind(verified_by)
    .execute(&mut *tx)
    .await?
    .rows_affected();

    if updated == 0 {
        return Ok(());
    }

    nata_db::audit::record(
        &mut tx,
        tenant_id,
        None,
        match decision {
            Decision::Settled => "billing.payment_settled",
            Decision::Rejected => "billing.payment_rejected",
            Decision::Pending => unreachable!("returned above"),
        },
        "payment",
        Some(payment_id),
        Some(json!({ "gateway": "midtrans", "order_id": order_id })),
    )
    .await?;

    tx.commit().await?;

    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/billing", get(get_billing))
        .route("/billing/payments", axum::routing::post(create_payment))
        .route("/billing/payments/{id}", delete(delete_payment))
        .route("/billing/checkout", axum::routing::post(create_checkout))
        // No session guard: the gateway calls it, and the signature is the
        // authentication. It sits under `/billing/` so the read-only lock keeps
        // letting a tenant pay its way back.
        .route(
            "/billing/webhooks/midtrans",
            axum::routing::post(midtrans_webhook),
        )
}
