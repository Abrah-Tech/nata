-- A payment can be settled by a gateway rather than by hand.
--
-- D4 kept billing manual but shaped it so a gateway webhook could reuse
-- `activate()`. This is that step: the row now says which gateway owns the
-- invoice, and carries the gateway's own transaction id.
--
-- `gateway_reference` is the invoice id the gateway knows about — our payment
-- uuid, which is what we send as Midtrans `order_id`. It is unique per
-- gateway, so a replayed webhook or a retried checkout cannot open a second
-- invoice for one payment. Manual rows leave it null, and the partial index
-- keeps them out of the uniqueness rule.

alter table payments
    add column gateway text not null default 'manual'
        check (gateway in ('manual', 'midtrans'));

comment on column payments.gateway is
  'Who owns the invoice. manual means a person recorded it and a person verifies it.';

alter table payments add column gateway_reference text;

comment on column payments.gateway_reference is
  'The gateway invoice id (our payment uuid as order_id). Null for manual rows.';

create unique index payments_gateway_reference_idx
    on payments (gateway, gateway_reference)
    where gateway_reference is not null;

-- The webhook settles by invoice id, without a tenant context: the gateway
-- cannot know our tenant, and the payment row carries it.
create index payments_gateway_lookup_idx
    on payments (gateway, gateway_reference);

-- Resolve an invoice before a tenant is known, so a notification can open the
-- tenant scope it will settle in.
--
-- The payments policies filter on `app_tenant_id()`, which is null until a
-- scope is set, so an unscoped read sees nothing. This is the same seam
-- `auth_find_user_id` uses for the contact lookup. It only discovers the
-- tenant: the settle itself runs inside a scoped transaction, and the update
-- is still guarded on `status = 'pending'`, so a replayed notification cannot
-- double-credit.
create function billing_gateway_payment(p_gateway text, p_reference text)
returns table (payment_id uuid, tenant_id uuid, plan text, period_end date)
language sql
stable
security definer
set search_path = public, pg_temp
as $$
    select p.id, p.tenant_id, p.plan, p.period_end
    from payments p
    where p.gateway = p_gateway
      and p.gateway_reference = p_reference
      and p.status = 'pending'
$$;

revoke all on function billing_gateway_payment(text, text) from public;
