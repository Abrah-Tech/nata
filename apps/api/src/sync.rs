//! Offline sync.
//!
//! The Tauri shell records documents locally while offline and replays them
//! after reconnecting: a stock receipt through `/sync/stock-in`, a sale through
//! `/sync/sales`. Each entry carries a client reference, so sending the same
//! queue twice never duplicates a document, and entries are independent: one
//! rejected entry does not roll back the others.
//!
//! Both handlers reuse the write path a typed request takes, so an offline
//! sale obeys the same price snapshot, stock check, and duplicate rule as one
//! sent online. The difference is timing: a queued sale allocates its FEFO
//! batches and snapshots their cost when it syncs, not when it was taken.

use axum::{extract::State, routing::post, Json, Router};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::guard::{CanWriteBatches, CanWriteSales, Require};
use crate::sales::{write_sale, SaleBody};
use crate::stock::batches::{insert_stock_in, StockInBody};
use crate::{error::ApiError, AppState};

/// A queue longer than this is a client bug, not a real offline day.
const MAX_ENTRIES: usize = 200;

#[derive(Debug, serde::Deserialize)]
pub struct SyncBody {
    pub entries: Vec<StockInBody>,
}

#[derive(Debug, Serialize)]
pub struct SyncResult {
    pub client_ref: Option<Uuid>,
    /// `created`, `duplicate`, or `rejected`.
    pub status: &'static str,
    pub batch_id: Option<Uuid>,
    /// The API error code when the entry was rejected.
    pub code: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct SyncResponse {
    pub results: Vec<SyncResult>,
}

pub async fn sync_stock_in(
    State(state): State<AppState>,
    guard: Require<CanWriteBatches>,
    Json(body): Json<SyncBody>,
) -> Result<Json<SyncResponse>, ApiError> {
    if body.entries.len() > MAX_ENTRIES {
        return Err(ApiError::BadRequest("too_many_entries"));
    }

    let auth = guard.auth;
    let db = state.db()?;
    let mut results = Vec::with_capacity(body.entries.len());

    for entry in body.entries {
        let client_ref = entry.client_ref;

        // Without a reference the server cannot tell a retry from a second
        // delivery, so the entry is refused instead of risking a duplicate.
        if client_ref.is_none() {
            results.push(SyncResult {
                client_ref,
                status: "rejected",
                batch_id: None,
                code: Some("client_ref_required"),
            });
            continue;
        }

        let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

        match insert_stock_in(&mut tx, auth.tenant_id, auth.user_id, &entry).await {
            Ok(record) => {
                let status = if record.created {
                    "created"
                } else {
                    "duplicate"
                };
                tx.commit().await?;
                results.push(SyncResult {
                    client_ref,
                    status,
                    batch_id: Some(record.batch.id),
                    code: None,
                });
            }
            Err(error) => {
                tx.rollback().await?;
                results.push(SyncResult {
                    client_ref,
                    status: "rejected",
                    batch_id: None,
                    code: Some(error.code()),
                });
            }
        }
    }

    Ok(Json(SyncResponse { results }))
}

#[derive(Debug, serde::Deserialize)]
pub struct SaleSyncBody {
    pub entries: Vec<SaleBody>,
}

#[derive(Debug, Serialize)]
pub struct SaleSyncResult {
    pub client_ref: Option<Uuid>,
    /// `created`, `duplicate`, or `rejected`.
    pub status: &'static str,
    pub sale_id: Option<Uuid>,
    /// The API error code when the entry was rejected.
    pub code: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct SaleSyncResponse {
    pub results: Vec<SaleSyncResult>,
}

pub async fn sync_sales(
    State(state): State<AppState>,
    guard: Require<CanWriteSales>,
    Json(body): Json<SaleSyncBody>,
) -> Result<Json<SaleSyncResponse>, ApiError> {
    if body.entries.len() > MAX_ENTRIES {
        return Err(ApiError::BadRequest("too_many_entries"));
    }

    let auth = guard.auth;
    let db = state.db()?;
    let mut results = Vec::with_capacity(body.entries.len());

    for entry in body.entries {
        let client_ref = entry.client_ref;

        // Same rule as a stock receipt: without a reference a retry cannot be
        // told apart from a second delivery.
        if client_ref.is_none() {
            results.push(SaleSyncResult {
                client_ref,
                status: "rejected",
                sale_id: None,
                code: Some("client_ref_required"),
            });
            continue;
        }

        let mut tx = nata_db::begin_scoped(db, Some(auth.tenant_id), Some(auth.user_id)).await?;

        match write_sale(&mut tx, auth.tenant_id, auth.user_id, &entry).await {
            Ok((created, sale)) => {
                tx.commit().await?;
                results.push(SaleSyncResult {
                    client_ref,
                    status: if created { "created" } else { "duplicate" },
                    sale_id: Some(sale.id),
                    code: None,
                });
            }
            Err(error) => {
                tx.rollback().await?;
                results.push(SaleSyncResult {
                    client_ref,
                    status: "rejected",
                    sale_id: None,
                    code: Some(error.code()),
                });
            }
        }
    }

    Ok(Json(SaleSyncResponse { results }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/sync/stock-in", post(sync_stock_in))
        .route("/sync/sales", post(sync_sales))
}
