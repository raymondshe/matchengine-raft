// Options account margin/health display helpers.
//
// The ledger's overview only carries a risk record when the user has an open
// position (its `user_overview` risk summary is keyed off the first open
// contract). A funded account with no positions still has a meaningful
// cash-based margin view: free margin equals available cash and there is no
// maintenance requirement, so health is infinite. When the risk record is
// missing we derive that view instead of showing bare dashes.

import type { OptionAccount, OptionAccountRisk } from "./options";
import { numberValue, ratio, usd } from "./optionFormat";

export type MarginHealthTone = "" | "buy" | "warn" | "sell";

export interface OptionMarginDisplay {
  freeMargin: string;
  freeMarginExact: string | null;
  health: string;
  healthTone: MarginHealthTone;
  note: string;
  derived: boolean;
  hasRiskRecord: boolean;
}

function healthTone(health: number): MarginHealthTone {
  if (!(health > 0)) return "";
  if (health < 1.1) return "sell";
  if (health < 1.3) return "warn";
  return "buy";
}

export function optionMarginDisplay(
  risk: OptionAccountRisk | null,
  account: OptionAccount | null,
  openPositions: number,
): OptionMarginDisplay {
  if (risk) {
    const maintenance = numberValue(risk.maintenance_margin);
    const health = numberValue(risk.health);
    const noMaintenance = !(maintenance > 0);
    const epochNote =
      risk.risk_epoch > 0
        ? ` · risk epoch ${risk.risk_epoch}`
        : " · risk checkpoint pending";
    return {
      freeMargin: usd(risk.free_margin),
      freeMarginExact: risk.free_margin,
      health: noMaintenance ? "∞" : ratio(risk.health),
      healthTone: noMaintenance ? "" : healthTone(health),
      note: noMaintenance
        ? `No margin-mode shorts · health ∞${epochNote}`
        : `Account health ${ratio(risk.health)}${epochNote}`,
      derived: false,
      hasRiskRecord: true,
    };
  }
  if (account && openPositions === 0) {
    const available = numberValue(account.available);
    return {
      freeMargin: Number.isFinite(available) ? usd(account.available) : "—",
      freeMarginExact: account.available,
      health: "∞",
      healthTone: "",
      note: "No open positions · available cash is free margin (no maintenance requirement)",
      derived: true,
      hasRiskRecord: false,
    };
  }
  return {
    freeMargin: "—",
    freeMarginExact: null,
    health: "—",
    healthTone: "",
    note:
      openPositions > 0
        ? "Margin record pending — refresh after the next risk checkpoint."
        : "No options margin record yet.",
    derived: false,
    hasRiskRecord: false,
  };
}
