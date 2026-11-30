mod common;

use axum::{http::StatusCode, Router};
use chrono::{DateTime, Utc};
use common::{add_member, call, login, signup, stock_in, tenant_of, test_app, CaptureOtp};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

async fn material(app: &Router, token: &str) -> Uuid {
    let kg = common::unit_id(app, token, "kg").await;

    let (status, body) = call(
        app,
        "POST",
        "/materials",
        Some(json!({ "name": "Tepung terigu", "base_unit_id": kg })),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    body["id"].as_str().expect("id").parse().expect("uuid")
}

async fn sync(app: &Router, token: &str, entries: Value) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/sync/stock-in",
        Some(json!({ "entries": entries })),
        Some(token),
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn replaying_a_receipt_does_not_create_a_second_batch(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let material_id = material(&app, token).await;
    let client_ref = Uuid::new_v4();

    let body = json!({
        "material_id": material_id,
        "qty_received": "5",
        "unit_cost": "12000",
        "received_at": "2026-11-10",
        "client_ref": client_ref,
    });

    let (status, first) = stock_in(&app, token, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");

    // The shell retries because it never saw the response.
    let (status, second) = stock_in(&app, token, body).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["id"], first["id"]);

    let (batches,): (i64,) = sqlx::query_as("select count(*) from material_batches")
        .fetch_one(&pool)
        .await
        .expect("count batches");
    assert_eq!(batches, 1);

    let (movements,): (i64,) =
        sqlx::query_as("select count(*) from stock_movements where type = 'purchase'")
            .fetch_one(&pool)
            .await
            .expect("count movements");
    assert_eq!(movements, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_sync_endpoint_reports_every_entry(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let material_id = material(&app, token).await;

    let first_ref = Uuid::new_v4();
    let duplicate_ref = Uuid::new_v4();
    let missing_ref = Uuid::new_v4();

    let entry = |client_ref: Option<Uuid>, material_id: Uuid| {
        let mut value = json!({
            "material_id": material_id,
            "qty_received": "2",
            "unit_cost": "9000",
            "received_at": "2026-11-10",
        });

        if let Some(client_ref) = client_ref {
            value["client_ref"] = json!(client_ref);
        }

        value
    };

    // The first queue drains normally.
    let (status, body) = sync(&app, token, json!([entry(Some(first_ref), material_id)])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["results"][0]["status"], "created");
    assert_eq!(body["results"][0]["client_ref"], first_ref.to_string());

    let (status, body) = sync(
        &app,
        token,
        json!([
            entry(Some(first_ref), material_id),
            entry(Some(duplicate_ref), material_id),
            entry(Some(missing_ref), Uuid::new_v4()),
            entry(None, material_id),
        ]),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["results"].as_array().expect("results");
    assert_eq!(results.len(), 4);

    assert_eq!(results[0]["status"], "duplicate");
    assert_eq!(results[0]["client_ref"], first_ref.to_string());
    assert_eq!(results[1]["status"], "created");
    assert_eq!(results[2]["status"], "rejected");
    assert_eq!(results[2]["code"], "material_not_found");
    assert_eq!(results[3]["status"], "rejected");
    assert_eq!(results[3]["code"], "client_ref_required");

    // One duplicate, one new batch, and the rejected entries wrote nothing.
    let (batches,): (i64,) = sqlx::query_as("select count(*) from material_batches")
        .fetch_one(&pool)
        .await
        .expect("count batches");
    assert_eq!(batches, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_viewer_cannot_sync(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let material_id = material(&app, token).await;

    sqlx::query("update memberships set role = 'viewer'")
        .execute(&pool)
        .await
        .expect("demote owner");

    let (status, body) = sync(
        &app,
        token,
        json!([{
            "client_ref": Uuid::new_v4(),
            "material_id": material_id,
            "qty_received": "1",
            "unit_cost": "1000",
        }]),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "permission_denied");
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_same_reference_from_another_tenant_is_a_new_batch(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());

    let first = signup(&app, &otp, "first@example.test").await;
    let first_token = first["access_token"].as_str().expect("token");
    let first_material = material(&app, first_token).await;

    let second = signup(&app, &otp, "second@example.test").await;
    let second_token = second["access_token"].as_str().expect("token");
    let second_material = material(&app, second_token).await;

    let client_ref = Uuid::new_v4();

    let (status, _) = stock_in(
        &app,
        first_token,
        json!({
            "material_id": first_material,
            "qty_received": "1",
            "unit_cost": "1000",
            "client_ref": client_ref,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Two phones may pick the same UUID; the reference is per tenant.
    let (status, body) = stock_in(
        &app,
        second_token,
        json!({
            "material_id": second_material,
            "qty_received": "1",
            "unit_cost": "1000",
            "client_ref": client_ref,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

async fn product(app: &Router, token: &str, name: &str, sell_price: &str) -> Uuid {
    let (status, body) = call(
        app,
        "POST",
        "/products",
        Some(json!({ "name": name, "sell_price": sell_price })),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    body["id"].as_str().expect("id").parse().expect("uuid")
}

/// Finished goods on hand at a known cost, so the snapshot is observable.
async fn set_stock(pool: &PgPool, product_id: Uuid, qty: &str, unit_cost: &str) {
    let qty = qty.parse::<rust_decimal::Decimal>().expect("qty");
    let unit_cost = unit_cost
        .parse::<rust_decimal::Decimal>()
        .expect("unit_cost");

    sqlx::query(
        "insert into product_batches
             (tenant_id, product_id, produced_on, qty_received, qty_remaining, unit_cost)
         select tenant_id, $1, current_date, $2, $2, $3
         from products where id = $1",
    )
    .bind(product_id)
    .bind(qty)
    .bind(unit_cost)
    .execute(pool)
    .await
    .expect("batch");

    sqlx::query("update products set stock_qty = $2 where id = $1")
        .bind(product_id)
        .bind(qty)
        .execute(pool)
        .await
        .expect("stock");
}

async fn sync_sales(app: &Router, token: &str, entries: Value) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/sync/sales",
        Some(json!({ "entries": entries })),
        Some(token),
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_offline_sale_keeps_its_own_timestamp_and_cost(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let bread = product(&app, token, "Roti sobek", "15000").await;
    set_stock(&pool, bread, "10", "5000").await;

    // The till records the moment the customer paid, which is not the moment
    // the queue drains.
    let sold_at = "2026-11-20T10:00:00Z";
    let body = json!({
        "sold_at": sold_at,
        "channel": "toko",
        "items": [{ "product_id": bread, "qty": "2" }],
        "client_ref": Uuid::new_v4(),
    });

    let (status, synced) = sync_sales(&app, token, json!([body])).await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    assert_eq!(synced["results"][0]["status"], "created");
    let sale_id = synced["results"][0]["sale_id"].as_str().expect("sale id");

    let (timestamp,): (DateTime<Utc>,) = sqlx::query_as("select sold_at from sales where id = $1")
        .bind(Uuid::parse_str(sale_id).expect("sale uuid"))
        .fetch_one(&pool)
        .await
        .expect("sold_at");
    let expected = DateTime::parse_from_rfc3339(sold_at).expect("instant");
    assert_eq!(timestamp, expected.with_timezone(&Utc));

    // The cost is the batch cost, and only the two sold units left the ledger.
    let (unit_cost,): (Option<rust_decimal::Decimal>,) =
        sqlx::query_as("select unit_cost from sale_items where sale_id = $1")
            .bind(Uuid::parse_str(sale_id).expect("sale uuid"))
            .fetch_one(&pool)
            .await
            .expect("unit_cost");
    assert_eq!(unit_cost, Some(rust_decimal::Decimal::from(5000)));

    let (remaining,): (rust_decimal::Decimal,) =
        sqlx::query_as("select stock_qty from products where id = $1")
            .bind(bread)
            .fetch_one(&pool)
            .await
            .expect("stock");
    assert_eq!(remaining, rust_decimal::Decimal::from(8));
}

#[sqlx::test(migrations = "../../migrations")]
async fn replaying_an_offline_sale_does_not_sell_the_same_units_twice(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let bread = product(&app, token, "Roti sobek", "15000").await;
    set_stock(&pool, bread, "10", "5000").await;

    let client_ref = Uuid::new_v4();
    let body = json!({
        "items": [{ "product_id": bread, "qty": "2" }],
        "client_ref": client_ref,
    });

    let (status, first) = sync_sales(&app, token, json!([body])).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["results"][0]["status"], "created");
    let sale_id = first["results"][0]["sale_id"].as_str().expect("sale id");

    // The shell retries because it never saw the response.
    let (status, second) = sync_sales(&app, token, json!([body])).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["results"][0]["status"], "duplicate");
    assert_eq!(second["results"][0]["sale_id"], sale_id);

    let (sales,): (i64,) = sqlx::query_as("select count(*) from sales")
        .fetch_one(&pool)
        .await
        .expect("count sales");
    assert_eq!(sales, 1);

    let (movements,): (i64,) =
        sqlx::query_as("select count(*) from stock_movements where type = 'sale'")
            .fetch_one(&pool)
            .await
            .expect("count movements");
    assert_eq!(movements, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_sales_sync_endpoint_reports_every_entry(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let bread = product(&app, token, "Roti sobek", "15000").await;
    set_stock(&pool, bread, "10", "5000").await;

    let fresh_ref = Uuid::new_v4();
    let duplicate_ref = Uuid::new_v4();

    let entry = |client_ref: Option<Uuid>, product_id: Uuid| {
        let mut value = json!({
            "items": [{ "product_id": product_id, "qty": "1" }],
        });

        if let Some(client_ref) = client_ref {
            value["client_ref"] = json!(client_ref);
        }

        value
    };

    // A typed sale first, so the sync has a duplicate to recognise.
    let (status, sold) = call(
        &app,
        "POST",
        "/sales",
        Some(entry(Some(duplicate_ref), bread)),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{sold}");

    let (status, body) = sync_sales(
        &app,
        token,
        json!([
            entry(Some(fresh_ref), bread),
            entry(Some(duplicate_ref), bread),
            entry(Some(Uuid::new_v4()), Uuid::new_v4()),
            entry(None, bread),
        ]),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["results"].as_array().expect("results");
    assert_eq!(results.len(), 4);

    assert_eq!(results[0]["status"], "created");
    assert_eq!(results[0]["client_ref"], fresh_ref.to_string());
    assert_eq!(results[0]["sale_id"].as_str().map(str::len), Some(36));
    assert_eq!(results[1]["status"], "duplicate");
    assert_eq!(results[1]["client_ref"], duplicate_ref.to_string());
    assert_eq!(results[2]["status"], "rejected");
    assert_eq!(results[2]["code"], "product_not_found");
    assert_eq!(results[3]["status"], "rejected");
    assert_eq!(results[3]["code"], "client_ref_required");

    let (sales,): (i64,) = sqlx::query_as("select count(*) from sales")
        .fetch_one(&pool)
        .await
        .expect("count sales");
    assert_eq!(sales, 2);

    let (remaining,): (rust_decimal::Decimal,) =
        sqlx::query_as("select stock_qty from products where id = $1")
            .bind(bread)
            .fetch_one(&pool)
            .await
            .expect("stock");
    assert_eq!(remaining, rust_decimal::Decimal::from(8));
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_cashier_may_sync_sales_and_a_viewer_may_not(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;

    // The trial caps a tenant at one seat, so a cashier needs room.
    sqlx::query("update tenants set plan = 'business' where id = $1")
        .bind(tenant_id)
        .execute(&pool)
        .await
        .expect("plan");

    let bread = product(&app, token, "Roti sobek", "15000").await;
    set_stock(&pool, bread, "10", "5000").await;

    add_member(&pool, tenant_id, "cashier@example.test", "Kasir", "cashier").await;
    let cashier = login(&app, &otp, "cashier@example.test").await;
    let cashier_token = cashier["access_token"].as_str().expect("token");

    let (status, body) = sync_sales(
        &app,
        cashier_token,
        json!([{
            "items": [{ "product_id": bread, "qty": "1" }],
            "client_ref": Uuid::new_v4(),
        }]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["results"][0]["status"], "created");

    // A viewer holds neither sales read nor sales write, so the queue is not
    // a way around the role.
    sqlx::query("update memberships set role = 'viewer' where user_id = (select id from users where email = 'cashier@example.test')")
        .execute(&pool)
        .await
        .expect("demote");

    let (status, body) = sync_sales(
        &app,
        cashier_token,
        json!([{
            "items": [{ "product_id": bread, "qty": "1" }],
            "client_ref": Uuid::new_v4(),
        }]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "permission_denied");
}
