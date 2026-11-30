use tauri_plugin_sql::{Migration, MigrationKind};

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
        .plugin(
            tauri_plugin_sql::Builder::default()
                .add_migrations("sqlite:nata.db", migrations())
                .build(),
        )
        .run(tauri::generate_context!())
        .expect("error while running the Tauri application");
}
