mod common;

use axum::{http::StatusCode, Router};
use common::{add_member, call, login, signup, tenant_of, user_of, CaptureOtp};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

async fn settings(app: &Router, token: &str) -> (StatusCode, Value) {
    call(app, "GET", "/ai/settings", None, Some(token)).await
}

async fn save(app: &Router, token: &str, body: Value) -> (StatusCode, Value) {
    call(app, "PUT", "/ai/settings", Some(body), Some(token)).await
}

async fn enable(app: &Router, token: &str) -> (StatusCode, Value) {
    save(app, token, json!({ "enabled": true })).await
}

/// The whole response, so a test can assert the exact shape the client sees.
fn keys(body: &Value) -> Vec<String> {
    body.as_object().expect("object").keys().cloned().collect()
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_owner_saves_and_reads_ai_settings(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool, otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");

    let (status, body) = settings(&app, token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], Value::Null);
    assert_eq!(body["base_url"], Value::Null);
    assert_eq!(body["model"], Value::Null);
    assert_eq!(body["enabled"], false);

    let (status, body) = save(
        &app,
        token,
        json!({
            "provider": "OpenRouter",
            "base_url": "https://openrouter.ai/api/v1",
            "model": "openai/gpt-4o-mini",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "OpenRouter");
    assert_eq!(body["base_url"], "https://openrouter.ai/api/v1");
    assert_eq!(body["model"], "openai/gpt-4o-mini");
    assert_eq!(body["enabled"], false);

    let (status, body) = settings(&app, token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "OpenRouter");
}

#[sqlx::test(migrations = "../../migrations")]
async fn only_a_manager_can_change_ai_settings(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;

    add_member(&pool, tenant_id, "cashier@example.test", "Kasir", "cashier").await;
    let session = login(&app, &otp, "cashier@example.test").await;
    let cashier = session["access_token"].as_str().expect("token");

    // A member may read where the assistant would call.
    let (status, body) = settings(&app, cashier).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = save(&app, cashier, json!({ "provider": "OpenAI" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "permission_denied");
}

#[sqlx::test(migrations = "../../migrations")]
async fn enabling_requires_a_complete_configuration(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool, otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let owner_id = user_of(&app, token).await;

    let (status, body) = enable(&app, token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "ai_incomplete");

    let (status, body) = save(
        &app,
        token,
        json!({
            "provider": "OpenAI",
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o-mini",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = enable(&app, token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    assert!(body["enabled_at"].as_str().is_some());
    assert_eq!(
        body["enabled_by"].as_str(),
        Some(owner_id.to_string().as_str())
    );
    assert_eq!(body["enabled_by_name"], "Test Owner");
}

#[sqlx::test(migrations = "../../migrations")]
async fn enabling_and_disabling_record_consent(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;
    let owner_id = user_of(&app, token).await;

    let (status, body) = save(
        &app,
        token,
        json!({
            "provider": "OpenAI",
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o-mini",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (_, enabled) = enable(&app, token).await;
    assert_eq!(enabled["enabled"], true);
    let first_enabled_at = enabled["enabled_at"].clone();

    let (status, disabled) = save(&app, token, json!({ "enabled": false })).await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["enabled_at"], Value::Null);
    assert_eq!(disabled["enabled_by"], Value::Null);

    let rows: Vec<(String, Option<Uuid>, Value)> = sqlx::query_as(
        "select action, actor_user_id, metadata
         from audit_logs where tenant_id = $1 order by created_at",
    )
    .bind(tenant_id)
    .fetch_all(&pool)
    .await
    .expect("audit rows");

    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "ai.enabled");
    assert_eq!(rows[0].1, Some(owner_id));
    assert_eq!(rows[0].2["provider"], "OpenAI");
    assert_eq!(rows[0].2["model"], "gpt-4o-mini");
    assert_eq!(rows[1].0, "ai.disabled");
    assert_eq!(rows[1].1, Some(owner_id));

    // Enabling again records a second consent rather than quietly reusing the
    // first, so the audit trail shows every time a person turned it on.
    let (_, enabled_again) = enable(&app, token).await;
    assert_eq!(enabled_again["enabled"], true);
    assert_ne!(enabled_again["enabled_at"], first_enabled_at);

    let count: (i64,) = sqlx::query_as(
        "select count(*) from audit_logs where tenant_id = $1 and action = 'ai.enabled'",
    )
    .bind(tenant_id)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(count.0, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_response_has_no_key_field(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool.clone(), otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");
    let tenant_id = tenant_of(&app, token).await;

    // A client that mistakenly sends a key must not get one back, and the key
    // must not be stored. The settings type has no such field, so it is dropped.
    let (status, body) = save(
        &app,
        token,
        json!({
            "provider": "OpenAI",
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o-mini",
            "api_key": "sk-must-never-be-stored",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let mut names = keys(&body);
    names.sort();
    assert_eq!(
        names,
        vec![
            "base_url".to_string(),
            "enabled".to_string(),
            "enabled_at".to_string(),
            "enabled_by".to_string(),
            "enabled_by_name".to_string(),
            "model".to_string(),
            "provider".to_string(),
        ]
    );
    assert!(
        body.to_string().find("sk-must-never-be-stored").is_none(),
        "the key came back: {body}"
    );

    // The schema has no column to hold a key, so there is nowhere for one to
    // land even if a future handler forgot to drop it.
    let key_columns: (i64,) = sqlx::query_as(
        "select count(*) from information_schema.columns
         where table_name = 'tenants'
           and column_name in ('api_key', 'ai_api_key', 'ai_key', 'key')",
    )
    .fetch_one(&pool)
    .await
    .expect("column check");
    assert_eq!(key_columns.0, 0);

    // The real fields were saved; only the stranger was ignored.
    let stored: (Option<String>, Option<String>, Option<String>) =
        sqlx::query_as("select ai_provider, ai_base_url, ai_model from tenants where id = $1")
            .bind(tenant_id)
            .fetch_one(&pool)
            .await
            .expect("settings");
    assert_eq!(stored.0.as_deref(), Some("OpenAI"));
    assert_eq!(stored.1.as_deref(), Some("https://api.openai.com/v1"));
    assert_eq!(stored.2.as_deref(), Some("gpt-4o-mini"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn ai_settings_are_scoped_to_the_caller_tenant(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool, otp.clone());

    let owner_a = signup(&app, &otp, "a@example.test").await;
    let token_a = owner_a["access_token"].as_str().expect("token");
    let (status, _) = save(
        &app,
        token_a,
        json!({
            "provider": "OpenAI",
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o-mini",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let owner_b = signup(&app, &otp, "b@example.test").await;
    let token_b = owner_b["access_token"].as_str().expect("token");

    let (status, body) = settings(&app, token_b).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], Value::Null);
    assert_eq!(body["enabled"], false);
    assert!(
        body.to_string().find("openai").is_none(),
        "tenant A's provider leaked: {body}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_bad_endpoint_is_refused(pool: PgPool) {
    let otp = CaptureOtp::default();
    let app = common::test_app(pool, otp.clone());
    let owner = signup(&app, &otp, "owner@example.test").await;
    let token = owner["access_token"].as_str().expect("token");

    for bad in ["not a url", "ftp://example.test/v1", ""] {
        let (status, body) = save(&app, token, json!({ "base_url": bad })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert_eq!(body["error"]["code"], "invalid_base_url");
    }

    let (status, body) = save(&app, token, json!({ "provider": "" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_provider");

    let (status, body) = save(&app, token, json!({ "model": "   " })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_model");
}
