import { ApiError } from "@nata/api-client";

import type { Dictionary } from "./i18n";

/**
 * Last-resort copy for a failed request.
 *
 * Read-only mode is decided by the server for every write once the plan lapses
 * and carries no screen of its own, so it is checked before the caller's generic
 * sentence. Every mapper funnels through here instead of inventing its own
 * fallback, which is what used to turn `subscription_expired` into "something
 * went wrong".
 */
export function apiErrorCopy(
  t: Dictionary,
  cause: unknown,
  generic: string,
): string {
  if (cause instanceof ApiError && cause.code === "subscription_expired") {
    return t.errors.subscriptionExpired;
  }

  return generic;
}
