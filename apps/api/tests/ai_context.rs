mod common;

use axum::{http::StatusCode, Router};
use chrono::{NaiveDate, Utc};
use common::{add_member, call, login, signup, tenant_of, test_app, CaptureOtp};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

async fn material(app: &Router, token: &str, name: &str) -> Uuid {
    let kg = common::unit_id(app, token, "kg").await;

    let (status, body) = call(
        app,
        "POST",
        "/materials",
        Some(json!({ "name": name, "base_unit_id": kg })),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    body["id"].as_str().expect("id").parse().expect("uuid")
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

async fn stock(app: &Router, token: &str, material_id: Uuid, qty: &str, cost: &str) {
    let (status, body) = call(
        app,
        "POST",
        "/stock/batches",
        Some(json!({
            "material_id": material_id,
            "qty_received": qty,
            "unit_cost": cost,
        })),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

async fn sell(app: &Router, token: &str, product_id: Uuid, qty: &str) {
    let (status, body) = call(
        app,
        "POST",
        "/sales",
        Some(json!({ "items": [{ "product_id": product_id, "qty": qty }] })),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Gives a product an active recipe, which is what puts it on the suggestion
/// list.
async fn recipe(pool: &PgPool, tenant_id: Uuid, product_id: Uuid) {
    let recipe_id: Uuid = sqlx::query_scalar(
        "insert into recipes (tenant_id, product_id, version, yield_qty)
         values ($1, $2, 1, 1)
         returning id",
    )
    .bind(tenant_id)
    .bind(product_id)
    .fetch_one(pool)
    .await
    .expect("recipe");

    sqlx::query("update products set current_recipe_id = $2 where id = $1")
        .bind(product_id)
        .bind(recipe_id)
        .execute(pool)
        .await
        .expect("current recipe");
}

/// Writes a finished run straight into the ledger: the order, its batch, the
/// production movement, and the read-only stock cache.
async fn produced(
    pool: &PgPool,
    tenant_id: Uuid,
    product_id: Uuid,
    qty: &str,
    unit_cost: &str,
    produced_on: NaiveDate,
) -> Uuid {
    let recipe_id: Uuid = sqlx::query_scalar(
        "select current_recipe_id from products where id = $1 and tenant_id = $2",
    )
    .bind(product_id)
    .bind(tenant_id)
    .fetch_one(pool)
    .await
    .expect("recipe");

    let qty = qty.parse::<Decimal>().expect("qty");
    let unit_cost = unit_cost.parse::<Decimal>().expect("cost");

    let order_id: Uuid = sqlx::query_scalar(
        "insert into production_orders
             (tenant_id, product_id, recipe_id, planned_qty, actual_qty, produced_on, unit_cost)
         values ($1, $2, $3, $4, $4, $5, $6)
         returning id",
    )
    .bind(tenant_id)
    .bind(product_id)
    .bind(recipe_id)
    .bind(qty)
    .bind(produced_on)
    .bind(unit_cost)
    .fetch_one(pool)
    .await
    .expect("production order");

    let batch_id: Uuid = sqlx::query_scalar(
        "insert into product_batches
             (tenant_id, product_id, production_order_id, produced_on,
              qty_received, qty_remaining, unit_cost)
         values ($1, $2, $3, $4, $5, $5, $6)
         returning id",
    )
    .bind(tenant_id)
    .bind(product_id)
    .bind(order_id)
    .bind(produced_on)
    .bind(qty)
    .bind(unit_cost)
    .fetch_one(pool)
    .await
    .expect("batch");

    sqlx::query(
        "insert into stock_movements
             (tenant_id, product_batch_id, type, qty, unit_cost)
         values ($1, $2, 'production', $3, $4)",
    )
    .bind(tenant_id)
    .bind(batch_id)
    .bind(qty)
    .bind(unit_cost)
    .execute(pool)
    .await
    .expect("movement");

    sqlx::query("update products set stock_qty = stock_qty + $2 where id = $1")
        .bind(product_id)
        .bind(qty)
        .execute(pool)
        .await
        .expect("stock cache");

    order_id
}

async fn context(app: &Router, token: &str, topic: &str) -> (StatusCode, Value) {
    call(
        app,
        "GET",
        &format!("/ai/context/{topic}"),
        None,
        Some(token),
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn owner_reads_every_topic(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool, otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");

    for topic in ["production", "materials", "sales", "purchasing"] {
        let (status, body) = context(&app, token, topic).await;
        assert_eq!(status, StatusCode::OK, "{topic}: {body}");
        assert_eq!(body["topic"], topic);
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn cashier_reads_sales_and_is_refused_the_rest(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;

    add_member(&pool, tenant_id, "cashier@example.test", "Kasir", "cashier").await;
    let session = login(&app, &otp, "cashier@example.test").await;
    assert_eq!(session["requires_tenant_selection"], false);
    let cashier = session["access_token"].as_str().expect("token");

    let (status, body) = context(&app, cashier, "sales").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for topic in ["production", "materials", "purchasing"] {
        let (status, body) = context(&app, cashier, topic).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{topic}: {body}");
        assert_eq!(body["error"]["code"], "permission_denied");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_bundle_is_scoped_to_the_caller_tenant(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool, otp.clone());

    let owner_a = signup(&app, &otp, "a@example.test").await;
    let token_a = owner_a["access_token"].as_str().expect("token");
    material(&app, token_a, "Tepung Rahasia").await;

    let owner_b = signup(&app, &otp, "b@example.test").await;
    let token_b = owner_b["access_token"].as_str().expect("token");

    let (status, body) = context(&app, token_b, "materials").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["materials"].as_array().expect("materials").is_empty(),
        "tenant B sees tenant A's stock: {body}"
    );
    assert!(
        body.to_string().find("Rahasia").is_none(),
        "tenant A's material name leaked: {body}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unknown_topic_is_not_found(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool, otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");

    let (status, body) = context(&app, token, "inventory").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "unknown_topic");
}

#[sqlx::test(migrations = "../../migrations")]
async fn sales_context_quotes_the_report(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;

    let bread = product(&app, token, "Roti", "5000").await;
    recipe(&pool, tenant_id, bread).await;
    produced(
        &pool,
        tenant_id,
        bread,
        "10",
        "2000",
        Utc::now().date_naive(),
    )
    .await;
    sell(&app, token, bread, "4").await;

    let (status, report) = call(&app, "GET", "/reports", None, Some(token)).await;
    assert_eq!(status, StatusCode::OK, "{report}");

    let (status, context) = context(&app, token, "sales").await;
    assert_eq!(status, StatusCode::OK, "{context}");

    // The bundle is the report's own per-product margin, not a second query.
    assert_eq!(context["products"], report["products"]);
    assert_eq!(context["range"], report["range"]);
    assert_eq!(context["window_days"], report["window_days"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn production_context_quotes_the_suggestions(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;

    // A one-day window makes the suggestion a number worth checking rather
    // than a rounding artifact of a thirty-day average.
    sqlx::query("update tenants set usage_window_days = 1 where id = $1")
        .bind(tenant_id)
        .execute(&pool)
        .await
        .expect("window");

    let bread = product(&app, token, "Roti", "5000").await;
    recipe(&pool, tenant_id, bread).await;
    produced(
        &pool,
        tenant_id,
        bread,
        "10",
        "2000",
        Utc::now().date_naive(),
    )
    .await;
    sell(&app, token, bread, "9").await;

    let (status, suggestions) =
        call(&app, "GET", "/production/suggestions", None, Some(token)).await;
    assert_eq!(status, StatusCode::OK, "{suggestions}");

    let (status, context) = context(&app, token, "production").await;
    assert_eq!(status, StatusCode::OK, "{context}");

    assert_eq!(context["suggestions"], suggestions["products"]);
    assert_eq!(context["days_ahead"], suggestions["days_ahead"]);
    assert_eq!(context["window_days"], suggestions["window_days"]);

    // Nine sold in a one-day window leaves one on the shelf, so the run is
    // topped up to the day's rate.
    assert_eq!(context["suggestions"][0]["recommended_qty"], "8.000");

    // The recent run is the evidence behind the cost the answer quotes.
    let runs = context["recent_runs"].as_array().expect("recent runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["unit_cost"], "2000.0000");
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchasing_context_quotes_the_recommendations(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");

    let flour = material(&app, token, "Tepung").await;
    sqlx::query("update materials set min_stock = 10 where id = $1")
        .bind(flour)
        .execute(&pool)
        .await
        .expect("min stock");

    // A receipt below the target keeps the material on the list and gives the
    // bundle a price history to choose a supplier from.
    stock(&app, token, flour, "4", "10000").await;

    let (status, list) = call(
        &app,
        "GET",
        "/purchasing/recommendations",
        None,
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");

    let (status, context) = context(&app, token, "purchasing").await;
    assert_eq!(status, StatusCode::OK, "{context}");

    assert_eq!(context["recommendations"], list["items"]);
    assert_eq!(context["recommendations"][0]["recommended_qty"], "6.000");

    let history = &context["price_history"][0];
    assert_eq!(history["material_id"], flour.to_string());
    assert_eq!(history["suppliers"][0]["last_price"], "10000.0000");
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_bundle_is_bounded(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;
    let kg = common::unit_id(&app, token, "kg").await;

    sqlx::query(
        "insert into materials (tenant_id, name, base_unit_id)
         select $1, 'M' || g::text, $2 from generate_series(1, 105) as g",
    )
    .bind(tenant_id)
    .bind(kg)
    .execute(&pool)
    .await
    .expect("materials");

    let first: Uuid =
        sqlx::query_scalar("select id from materials where tenant_id = $1 order by name limit 1")
            .bind(tenant_id)
            .fetch_one(&pool)
            .await
            .expect("first material");

    sqlx::query(
        "insert into material_batches
             (tenant_id, material_id, received_at, qty_received, qty_remaining, unit_cost)
         select $1, $2, current_date, 1, 1, 100 from generate_series(1, 25) as g",
    )
    .bind(tenant_id)
    .bind(first)
    .execute(&pool)
    .await
    .expect("batches");

    let (status, body) = context(&app, token, "materials").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["materials"].as_array().expect("materials").len(), 100);
    assert_eq!(
        body["materials"][0]["batches"]
            .as_array()
            .expect("batches")
            .len(),
        20
    );
}
