import { useMarketFeed } from "../hooks/useMarketFeed";
import { midDecimalStrings, subtractDecimalStrings } from "../lib/decimal";
import { listedOptionTarget } from "../lib/optionLifecycle";
import { displayForInfo, displayForTarget, formatSymbolPrice, mergeDisplay } from "../lib/symbolFormat";
import type { DeskTarget } from "../lib/types";

export type TerminalView = "spot" | "perp" | "options" | "wallet";

export function Header({
  targets,
  view,
  onView,
  userId,
  onUserId,
}: {
  targets: DeskTarget[];
  view: TerminalView;
  onView: (view: TerminalView) => void;
  userId: number;
  onUserId: (id: number) => void;
}) {
  const { symbols, symbol, setSymbol, status, connDetail, bbo, ready, frameCount, statusFrame, trades } =
    useMarketFeed();

  const info = symbols.find((entry) => entry.symbol === symbol);
  const targetById = new Map(targets.map((target) => [target.id, target]));
  const display = mergeDisplay(
    displayForInfo(info),
    displayForTarget(targetById.get(symbol ?? "")),
  );
  // Only symbols with a matching desk target are tradeable. The feed also
  // carries synthetic option streams (`!index`, `!optionSymbol`) and the
  // underlying (`qqq`) that have no BFF target; including them made the spot
  // page poll `/demo/api/*` and klines with `target=!index` (400).
  const spotSymbols = symbols.filter((entry) => {
    const target = targetById.get(entry.symbol);
    return target !== undefined && target.product !== "perpetual" && target.product !== "options";
  });
  const perpSymbols = symbols.filter(
    (entry) => targetById.get(entry.symbol)?.product === "perpetual",
  );
  const optionsTargets = targets.filter((target) => target.product === "options");
  const listedOptions = optionsTargets.filter((target) =>
    listedOptionTarget(target, Date.now()),
  );
  const optionsUnderlying = optionsTargets[0]?.options_underlying?.trim() || "OPTIONS";
  const symbolReady = ready?.symbols?.[symbol ?? ""]?.ready ?? ready?.ready ?? false;
  const spread =
    bbo.bid !== null && bbo.ask !== null ? subtractDecimalStrings(bbo.ask, bbo.bid) : null;
  const mid =
    bbo.bid !== null && bbo.ask !== null ? midDecimalStrings(bbo.ask, bbo.bid) : null;

  // Last trade and book sequence come from the market-data feed (trade tape
  // and STATUS frames), never from the order-system REST poll.
  const lastTrade = trades[0]?.price ?? null;
  const lastSide = trades[0]?.side;
  const priceTone = lastSide === "SELL" ? "sell" : "buy";

  const connLabel = status === "connected" ? "live" : status === "connecting" ? "connecting" : status;
  const connTone = status === "connected" ? "good" : status === "connecting" ? "warn" : "bad";
  const isWallet = view === "wallet";
  const isOptions = view === "options";
  const isPerp = view === "perp";
  const tradeView = view === "spot" || view === "perp";
  const tradeSymbols = isPerp ? perpSymbols : spotSymbols;
  const selectValue = tradeSymbols.some((entry) => entry.symbol === symbol)
    ? symbol ?? ""
    : tradeSymbols[0]?.symbol ?? "";
  const selectView = (next: TerminalView) => {
    if (next === "spot" && !spotSymbols.some((entry) => entry.symbol === symbol)) {
      if (spotSymbols[0]) setSymbol(spotSymbols[0].symbol);
    } else if (next === "perp" && !perpSymbols.some((entry) => entry.symbol === symbol)) {
      if (perpSymbols[0]) setSymbol(perpSymbols[0].symbol);
    }
    onView(next);
  };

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
          className={view === "spot" ? "active" : ""}
          disabled={spotSymbols.length === 0}
          onClick={() => selectView("spot")}
        >
          Spots
        </button>
        <button
          type="button"
          className={view === "perp" ? "active" : ""}
          disabled={perpSymbols.length === 0}
          onClick={() => selectView("perp")}
        >
          Perpetuals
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
      {tradeView ? (
        <>
          <div className="pair-block">
            <select
              className="pair-select"
              value={selectValue}
              onChange={(event) => setSymbol(event.target.value)}
              aria-label="Market"
            >
              {tradeSymbols.map((entry) => (
                <option key={entry.symbol} value={entry.symbol}>
                  {entry.base_asset}/{entry.quote_asset}
                  {isPerp ? " · PERP" : ""}
                </option>
              ))}
            </select>
            <div className="pair-meta muted">
              {info ? `id ${info.symbol_id}${isPerp ? " · isolated" : ""}` : ""}
            </div>
          </div>
          <div className="price-block">
            <span className={`last-price ${lastTrade ? priceTone : ""}`}>
              {lastTrade ? formatSymbolPrice(lastTrade, display) : mid ? formatSymbolPrice(mid, display) : "—"}
            </span>
            <span className="price-caption muted">
              {lastTrade ? `last trade · ${quoteOf(info)}` : "no trade yet"}
            </span>
          </div>
          <div className="stat-block">
            <div className="stat">
              <span className="stat-label">Bid</span>
              <span className="stat-value buy">{bbo.bid !== null ? formatSymbolPrice(bbo.bid, display) : "—"}</span>
            </div>
            <div className="stat">
              <span className="stat-label">Ask</span>
              <span className="stat-value sell">{bbo.ask !== null ? formatSymbolPrice(bbo.ask, display) : "—"}</span>
            </div>
            <div className="stat">
              <span className="stat-label">Spread</span>
              <span className="stat-value">{spread === null ? "—" : formatSymbolPrice(spread, display)}</span>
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
            chain-first · {listedOptions.length} contract target{listedOptions.length === 1 ? "" : "s"}
          </span>
        </div>
      ) : (
        <div className="wallet-header-context">
          <strong>Collateral wallet</strong>
          <span className="muted small">spot · perpetual · options</span>
        </div>
      )}
      <div className="header-chips">
        <label className="header-user" title="Trading user id">
          <span>user</span>
          <input
            type="number"
            min={0}
            value={Number.isNaN(userId) ? 0 : userId}
            onChange={(event) =>
              onUserId(Math.max(0, Math.floor(Number(event.target.value) || 0)))
            }
          />
        </label>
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
              order entry
            </span>
          </>
        ) : (
          <span className="chip neutral">demo account</span>
        )}
      </div>
    </header>
  );
}

function quoteOf(info: { quote_asset: string } | undefined): string {
  return info ? `in ${info.quote_asset}` : "";
}
