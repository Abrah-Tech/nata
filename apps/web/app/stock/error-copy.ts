import { ApiError } from "@nata/api-client";

import { apiErrorCopy } from "@/lib/api-error";
import type { Dictionary } from "@/lib/i18n";

/** Maps an API error code to copy the user can act on. */
export function stockError(t: Dictionary, cause: unknown): string {
  if (!(cause instanceof ApiError)) {
    return apiErrorCopy(t, cause, t.stock.errors.generic);
  }

  switch (cause.code) {
    case "invalid_quantity":
      return t.stock.errors.invalidQuantity;
    case "invalid_cost":
      return t.stock.errors.invalidCost;
    case "invalid_supplier":
      return t.stock.errors.invalidSupplier;
    case "material_not_found":
      return t.stock.errors.materialNotFound;
    case "name_required":
      return t.stock.errors.nameRequired;
    case "material_exists":
      return t.stock.errors.materialExists;
    case "invalid_min_stock":
      return t.stock.errors.invalidMinStock;
    case "invalid_shelf_life":
      return t.stock.errors.invalidShelfLife;
    case "plan_limit_reached":
      return t.stock.errors.planLimit;
    case "empty_count_sheet":
      return t.stock.errors.emptyCountSheet;
    case "invalid_count":
      return t.stock.errors.invalidCount;
    case "batch_not_found":
      return t.stock.errors.batchNotFound;
    case "quantity_exceeds_received":
      return t.stock.errors.quantityExceedsReceived;
    default:
      return apiErrorCopy(t, cause, t.stock.errors.generic);
  }
}
