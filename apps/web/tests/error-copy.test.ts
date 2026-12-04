import { ApiError } from "@nata/api-client";
import { describe, expect, test } from "bun:test";

import { batchError } from "../app/batches/error-copy";
import { stockError } from "../app/stock/error-copy";
import { teamError } from "../app/team/error-copy";
import { en } from "../lib/i18n/en";
import { id } from "../lib/i18n/id";

const expired = new ApiError(403, "subscription_expired", "subscription expired", {
  access: "read_only",
});

describe("read-only copy", () => {
  test("every mapper names the expired subscription, not a generic failure", () => {
    for (const mapper of [stockError, batchError, teamError]) {
      const message = mapper(id, expired);

      expect(message).toBe(id.errors.subscriptionExpired);
      expect(message).not.toBe(id.stock.errors.generic);
      expect(message.toLowerCase()).toContain("langganan");
    }
  });

  test("both locales carry the sentence", () => {
    expect(id.errors.subscriptionExpired.length).toBeGreaterThan(0);
    expect(en.errors.subscriptionExpired).toContain("subscription");
  });

  test("an unmapped code still falls back to the screen's own copy", () => {
    const cause = new ApiError(409, "insufficient_batch_quantity", "conflict");

    expect(batchError(id, cause)).toBe(id.batches.errors.insufficient);
    expect(stockError(id, new ApiError(500, "internal_error", "boom"))).toBe(
      id.stock.errors.generic,
    );
  });

  test("a transport failure is not reported as a lapsed subscription", () => {
    expect(stockError(id, new TypeError("network down"))).toBe(
      id.stock.errors.generic,
    );
  });
});
