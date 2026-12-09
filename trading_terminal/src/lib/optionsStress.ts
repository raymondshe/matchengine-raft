// Dev-only synthetic chain used by the 500-strike performance proof.
//
// `?optionsStress=500` replaces the live rows in a Vite dev build with this
// deterministic surface. The production bundle strips the call site through
// `import.meta.env.DEV`, so no synthetic contract can reach a deployed cell.

import type { OptionChainRow, OptionGreeks } from "./options";

function greeks(index: number, call: boolean): OptionGreeks {
  const delta = call ? Math.max(0.05, 1 - index / 600) : -Math.max(0.05, 1 - index / 600);
  return {
    delta: delta.toFixed(6),
    gamma: (0.0008 + (index % 17) / 100_000).toFixed(6),
    vega: (0.12 + (index % 13) / 100).toFixed(6),
    theta: (-0.03 - (index % 11) / 1_000).toFixed(6),
    rho: (0.01 + (index % 7) / 1_000).toFixed(6),
  };
}

export function stressChainRows(count: number, underlying = "QQQ", tick = 0): OptionChainRow[] {
  const strikes = Math.max(10, Math.min(1_500, Math.floor(count)));
  const expiryTs = Date.now() + 30 * 86_400_000;
  const rows: OptionChainRow[] = [];
  const center = 500;
  for (let index = 0; index < strikes; index += 1) {
    const strike = center + (index - Math.floor(strikes / 2));
    for (const call of [true, false]) {
      const contract = 900_000 + index * 2 + (call ? 0 : 1);
      const mark = Math.max(
        0.05,
        12 - Math.abs(index - strikes / 2) * 0.02 + ((tick + index) % 5) * 0.01,
      );
      rows.push({
        symbol: `${underlying}-STRESS-${strike}-${call ? "C" : "P"}`,
        option_side: call ? "CALL" : "PUT",
        contract,
        expiryTs,
        right: call ? "Call" : "Put",
        strike: String(strike),
        bid: (mark - 0.05).toFixed(4),
        ask: (mark + 0.05).toFixed(4),
        last: mark.toFixed(4),
        mark: mark.toFixed(4),
        iv: "0.25",
        bidIv: "0.24",
        askIv: "0.26",
        greeks: greeks(index, call),
        openInterest: String(100 + (index % 31)),
        volume: String(index % 9),
        stressImPerContract: "500",
        stressMmPerContract: "300",
        tsMs: Date.now(),
      });
    }
  }
  return rows;
}
