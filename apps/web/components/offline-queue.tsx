"use client";

import { RotateCcw, X } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { fill, type Dictionary } from "@/lib/i18n";
import type { QueuedEntry } from "@/lib/outbox";

/** How one queued document reads in the list: a name and the numbers under it. */
export type QueueLabel = {
  title: string;
  detail: string;
};

/**
 * The API code behind a rejected entry, in the user's language. The codes come
 * from both write paths, so a queue holding a receipt and a sale reads alike.
 */
export function offlineReason(t: Dictionary, code: string | null): string {
  switch (code) {
    case "material_not_found":
      return t.offline.reasons.materialMissing;
    case "product_not_found":
      return t.offline.reasons.productMissing;
    case "invalid_quantity":
    case "invalid_qty":
      return t.offline.reasons.invalidQuantity;
    case "invalid_cost":
    case "invalid_price":
      return t.offline.reasons.invalidCost;
    case "invalid_supplier":
      return t.offline.reasons.invalidSupplier;
    case "insufficient_stock":
      return t.offline.reasons.insufficientStock;
    case "duplicate_product":
      return t.offline.reasons.duplicateProduct;
    case "invalid_channel":
      return t.offline.reasons.invalidChannel;
    case "note_too_long":
      return t.offline.reasons.noteTooLong;
    case "permission_denied":
      return t.offline.reasons.forbidden;
    default:
      return t.offline.reasons.generic;
  }
}

/**
 * The offline queue shared by the stock and sales screens.
 *
 * Both screens record into the same local table, so the list, the sync button,
 * and the retry and dismiss actions are one component rather than two that
 * drift apart. `label` is the only per-screen part: what each entry is called.
 */
export function OfflineQueue<T extends QueuedEntry>({
  entries,
  label,
  syncing,
  onSync,
  onRetry,
  onDismiss,
  t,
}: {
  entries: T[];
  label: (entry: T) => QueueLabel;
  syncing: boolean;
  onSync: () => void;
  onRetry: (clientRef: string) => void;
  onDismiss: (clientRef: string) => void;
  t: Dictionary;
}) {
  // The list comes and goes, so the count is announced from a region that is
  // always in the tree.
  return (
    <>
      <p role="status" className="sr-only">
        {entries.length > 0
          ? fill(t.offline.title, { count: entries.length })
          : null}
      </p>

      {entries.length > 0 && (
        <section className="flex flex-col gap-3 rounded-xl border border-border bg-card p-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-col gap-0.5">
              <strong className="text-sm font-bold">
                {fill(t.offline.title, { count: entries.length })}
              </strong>
              <span className="text-xs text-muted-foreground">
                {syncing ? t.offline.syncing : t.offline.body}
              </span>
            </div>
            <Button
              variant="secondary"
              size="sm"
              type="button"
              onClick={onSync}
              disabled={syncing || !navigator.onLine}
            >
              {t.offline.sync}
            </Button>
          </div>

          <ul className="flex list-none flex-col gap-1.5 p-0">
            {entries.map((entry) => {
              const row = label(entry);

              return (
                <li
                  className={`flex items-center justify-between gap-2.5 rounded-lg px-2.5 py-2 ${
                    entry.status === "failed"
                      ? "bg-danger-soft"
                      : "bg-surface-alt"
                  }`}
                  key={entry.client_ref}
                >
                  <div className="flex min-w-0 flex-col gap-px">
                    <strong
                      className="truncate text-xs font-bold"
                      title={row.title}
                    >
                      {row.title}
                    </strong>
                    <span className="text-2xs text-ink-3 tabular-nums">
                      {row.detail}
                    </span>
                  </div>

                  {/* gap-4 keeps the two 44px hit areas apart. */}
                  {entry.status === "failed" ? (
                    <div className="flex items-center gap-4">
                      <Badge variant="danger">
                        {offlineReason(t, entry.code)}
                      </Badge>
                      <Button
                        variant="ghost"
                        size="iconSm"
                        type="button"
                        onClick={() => onRetry(entry.client_ref)}
                        aria-label={fill(t.offline.retryNamed, {
                          name: row.title,
                        })}
                      >
                        <RotateCcw size={14} />
                      </Button>
                      <Button
                        variant="ghost"
                        size="iconSm"
                        type="button"
                        onClick={() => onDismiss(entry.client_ref)}
                        aria-label={fill(t.offline.dismissNamed, {
                          name: row.title,
                        })}
                      >
                        <X size={14} />
                      </Button>
                    </div>
                  ) : (
                    <Badge variant="warning">{t.offline.pending}</Badge>
                  )}
                </li>
              );
            })}
          </ul>
        </section>
      )}
    </>
  );
}
