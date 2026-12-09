import { useMarketFeed } from "../hooks/useMarketFeed";
import type { DeskTarget } from "../lib/types";

function trim(value: number): string {
  if (!Number.isFinite(value)) return "—";
  return value.toFixed(6).replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
}

export type TerminalView = "trade" | "options" | "wallet";

export function Header({
  isPerp,
  targets,
  view,
  onView,
}: {
  isPerp: boolean;
  targets: DeskTarget[];
  view: TerminalView;
  onView: (view: TerminalView) => void;
}) {
  const { symbols, symbol, setSymbol, status, connDetail, bbo, ready, frameCount, statusFrame, trades } =
    useMarketFeed();

  const info = symbols.find((entry) => entry.symbol === symbol);
  const targetById = new Map(targets.map((target) => [target.id, target]));
  const productOf = (entry: { symbol: string }) => targetById.get(entry.symbol)?.product ?? "spot";
  const spotSymbols = symbols.filter(
    (entry) => productOf(entry) !== "perpetual" && productOf(entry) !== "options",
  );
  const perpSymbols = symbols.filter((entry) => productOf(entry) === "perpetual");
  const optionsTargets = targets.filter((target) => target.product === "options");
  const optionsUnderlying = optionsTargets[0]?.options_underlying?.trim() || "OPTIONS";
  const symbolReady = ready?.symbols?.[symbol ?? ""]?.ready ?? ready?.ready ?? false;
  const spread = bbo.bid !== null && bbo.ask !== null ? Number(bbo.ask) - Number(bbo.bid) : null;
  const mid = bbo.bid !== null && bbo.ask !== null ? (Number(bbo.ask) + Number(bbo.bid)) / 2 : null;

  // Last trade and book sequence come from the market-data feed (trade tape
  // and STATUS frames), never from the order-system REST poll.
  const lastTrade = trades[0]?.price ?? null;
  const lastSide = trades[0]?.side;
  const priceTone = lastSide === "SELL" ? "sell" : "buy";

  const connLabel = status === "connected" ? "live" : status === "connecting" ? "connecting" : status;
  const connTone = status === "connected" ? "good" : status === "connecting" ? "warn" : "bad";
  const isWallet = view === "wallet";
  const isOptions = view === "options";

  return (
    <header className="terminal-header">
      <div className="brand">
        <span className="brand-mark">match</span>
        <span className="brand-rest">terminal</span>
        <span className={`badge ${isWallet ? "wallet" : isOptions ? "options" : isPerp ? "perp" : ""}`}>
          {isWallet ? "WALLET" : isOptions ? "OPTIONS" : isPerp ? "PERP" : "SPOT"}
        </span>
      </div>
      <div className="terminal-switch page-switch" role="group" aria-label="Terminal page">
        <button
          type="button"
          className={view === "trade" ? "active" : ""}
          onClick={() => onView("trade")}
        >
          Trade
        </button>
        <button
          type="button"
          className={isOptions ? "active" : ""}
          disabled={optionsTargets.length === 0}
          onClick={() => onView("options")}
        >
          Options
        </button>
        <button
          type="button"
          className={isWallet ? "active" : ""}
          onClick={() => onView("wallet")}
        >
          Wallet
        </button>
      </div>
      {!isWallet && !isOptions ? (
        <>
          <div className="terminal-switch" role="group" aria-label="Trading terminal">
            <button
              type="button"
              className={!isPerp ? "active" : ""}
              disabled={spotSymbols.length === 0}
              onClick={() => {
                if (spotSymbols[0]) setSymbol(spotSymbols[0].symbol);
              }}
            >
              Spot
            </button>
            <button
              type="button"
              className={isPerp ? "active" : ""}
              disabled={perpSymbols.length === 0}
              onClick={() => {
                if (perpSymbols[0]) setSymbol(perpSymbols[0].symbol);
              }}
            >
              Perpetual
            </button>
          </div>
          <div className="pair-block">
            <select
              className="pair-select"
              value={symbol ?? ""}
              onChange={(event) => setSymbol(event.target.value)}
              aria-label="Market"
            >
              {spotSymbols.length > 0 ? (
                <optgroup label="Spot">
                  {spotSymbols.map((entry) => (
                    <option key={entry.symbol} value={entry.symbol}>
                      {entry.base_asset}/{entry.quote_asset}
                    </option>
                  ))}
                </optgroup>
              ) : null}
              {perpSymbols.length > 0 ? (
                <optgroup label="Perpetual">
                  {perpSymbols.map((entry) => (
                    <option key={entry.symbol} value={entry.symbol}>
                      {entry.base_asset}/{entry.quote_asset} · PERP
                    </option>
                  ))}
                </optgroup>
              ) : null}
            </select>
            <div className="pair-meta muted">
              {info ? `id ${info.symbol_id}${isPerp ? " · isolated" : ""}` : ""}
            </div>
          </div>
          <div className="price-block">
            <span className={`last-price ${lastTrade ? priceTone : ""}`}>
              {lastTrade ?? (mid ? trim(mid) : "—")}
            </span>
            <span className="price-caption muted">
              {lastTrade ? `last trade · ${quoteOf(info)}` : "no trade yet"}
            </span>
          </div>
          <div className="stat-block">
            <div className="stat">
              <span className="stat-label">Bid</span>
              <span className="stat-value buy">{bbo.bid ?? "—"}</span>
            </div>
            <div className="stat">
              <span className="stat-label">Ask</span>
              <span className="stat-value sell">{bbo.ask ?? "—"}</span>
            </div>
            <div className="stat">
              <span className="stat-label">Spread</span>
              <span className="stat-value">{spread === null ? "—" : trim(spread)}</span>
            </div>
            <div className="stat">
              <span className="stat-label">Book seq</span>
              <span className="stat-value">{statusFrame?.bookSequence ?? "—"}</span>
            </div>
          </div>
        </>
      ) : isOptions ? (
        <div className="wallet-header-context options-header-context">
          <strong>{optionsUnderlying}/USD options</strong>
          <span className="muted small">
            chain-first · {optionsTargets.length} contract target{optionsTargets.length === 1 ? "" : "s"}
          </span>
        </div>
      ) : (
        <div className="wallet-header-context">
          <strong>Collateral wallet</strong>
          <span className="muted small">spot escrow ↔ perpetual ledger</span>
        </div>
      )}
      <div className="header-chips">
        {!isWallet && !isOptions ? (
          <>
            <span className={`chip ${connTone}`}>
              <span className={`dot ${connTone}`} />
              {connLabel}
            </span>
            <span className={`chip ${symbolReady ? "good" : "warn"}`}>
              <span className={`dot ${symbolReady ? "good" : "warn"}`} />
              feed {symbolReady ? "ready" : "waiting"}
            </span>
            <span className="chip neutral">{frameCount.toLocaleString()} frames</span>
            {connDetail ? <span className="chip warn" title={connDetail}>detail</span> : null}
          </>
        ) : isOptions ? (
          <>
            <span className="chip neutral">options chain</span>
            <span className="chip good">
              <span className="dot good" />
              ledger entry
            </span>
          </>
        ) : (
          <span className="chip neutral">demo · ledger-backed</span>
        )}
      </div>
    </header>
  );
}

function quoteOf(info: { quote_asset: string } | undefined): string {
  return info ? `in ${info.quote_asset}` : "";
}
