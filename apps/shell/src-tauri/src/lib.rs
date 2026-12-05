use tauri_plugin_keyring_store::KeyringExt;
use tauri_plugin_sql::{Migration, MigrationKind};

/// The OS credential-store entry that holds the customer's model key.
///
/// The key never leaves the device and is never sent to the API, so this is the
/// only copy. The web build keeps it in local storage instead and says so.
const AI_KEY_ACCOUNT: &str = "nata.ai.api_key";

// These are application commands, not plugin commands, and the webview is the
// app's own local frontend, so they are reachable without a capability entry.
// The keyring calls below are Rust-side plugin state, not IPC, so they need no
// permission either.

#[tauri::command]
fn ai_key_save(app: tauri::AppHandle, key: String) -> Result<(), String> {
    let key = key.trim().to_string();

    if key.is_empty() {
        return Err("empty key".to_string());
    }

    app.keyring()
        .store
        .set_password(AI_KEY_ACCOUNT, &key)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn ai_key_load(app: tauri::AppHandle) -> Result<Option<String>, String> {
    app.keyring()
        .store
        .get_password(AI_KEY_ACCOUNT)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn ai_key_remove(app: tauri::AppHandle) -> Result<(), String> {
    app.keyring()
        .store
        .delete(AI_KEY_ACCOUNT)
        .map_err(|error| error.to_string())
}

/// Local queue for documents recorded while offline.
///
/// The payload is the request body the shell would have sent, and
/// `client_ref` is the idempotency key the server uses to recognise a replay.
/// `kind` says which endpoint replays the entry, so one table and one queue
/// serve both a stock receipt and a sale.
fn migrations() -> Vec<Migration> {
    vec![
        Migration {
            version: 1,
            description: "stock outbox",
            sql: "create table stock_outbox (
                    client_ref text primary key,
                    payload text not null,
                    status text not null default 'pending',
                    code text,
                    attempts integer not null default 0,
                    created_at text not null default (datetime('now'))
                  );",
            kind: MigrationKind::Up,
        },
        // Version 1 is already applied on installed shells, so the table is
        // renamed by copying rather than edited. A receipt still queued on a
        // device that comes back online keeps its client reference.
        Migration {
            version: 2,
            description: "one outbox for every kind",
            sql: "create table outbox (
                    client_ref text primary key,
                    kind text not null,
                    payload text not null,
                    status text not null default 'pending',
                    code text,
                    attempts integer not null default 0,
                    created_at text not null default (datetime('now'))
                  );
                  insert into outbox (client_ref, kind, payload, status, code, attempts, created_at)
                      select client_ref, 'stock_in', payload, status, code, attempts, created_at
                      from stock_outbox;
                  drop table stock_outbox;",
            kind: MigrationKind::Up,
        },
    ]
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_keyring_store::init())
        .plugin(
            tauri_plugin_sql::Builder::default()
                .add_migrations("sqlite:nata.db", migrations())
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            ai_key_save,
            ai_key_load,
            ai_key_remove
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Tauri application");
}
