-- AI assistant settings (P5-01).
--
-- The model key never lands here. It stays on the device — the shell's secure
-- storage, or browser local storage on the web build — and is never sent to the
-- API, so no key byte reaches a database or a log. What a tenant shares across
-- its devices is where to call and what to call it, plus who consented to
-- enabling the assistant and when. The consent itself is also an audit_logs row,
-- which is the record an owner can read back.

alter table tenants
    add column ai_provider text,
    add column ai_base_url text,
    add column ai_model text,
    add column ai_enabled boolean not null default false,
    add column ai_enabled_at timestamptz,
    add column ai_enabled_by uuid references users (id) on delete set null;

comment on column tenants.ai_provider is
    'Display name of the OpenAI-compatible provider, e.g. OpenAI or OpenRouter.';
comment on column tenants.ai_base_url is
    'OpenAI-compatible endpoint the client calls. The key is attached on the device, never here.';
comment on column tenants.ai_model is
    'Model id the client sends, e.g. gpt-4o-mini.';
comment on column tenants.ai_enabled is
    'Whether the assistant is enabled. Enabling writes an audit_logs row.';
comment on column tenants.ai_enabled_at is
    'When the assistant was last enabled. Null while it is disabled.';
comment on column tenants.ai_enabled_by is
    'The member who last enabled the assistant. Null while it is disabled.';
