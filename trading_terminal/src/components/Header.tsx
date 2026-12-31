import { useEffect, useRef, useState } from "react";
import { useMarketFeed } from "../hooks/useMarketFeed";
import { useNotifications } from "../hooks/useNotifications";
import {
  notificationAccountForView,
  notificationAccountLabel,
  type NotificationScope,
} from "../lib/notifications";
import { formatContractDate, formatLocalDateTime } from "../lib/time";
import { midDecimalStrings, subtractDecimalStrings } from "../lib/decimal";
import { listedOptionTarget } from "../lib/optionLifecycle";
import { feedSymbolForTarget, orderDeliverySymbols } from "../lib/catalog";
import {
  marketHoursLabel,
  marketStatusLabel,
  marketStatusTone,
} from "../lib/marketHours";
import { displayForInfo, displayForTarget, formatSymbolPrice, mergeDisplay } from "../lib/symbolFormat";
import { parseUserIdInput, sanitizeUserIdInput } from "../lib/userIdInput";
import type { DeskTarget } from "../lib/types";

export type TerminalView = "spot" | "perp" | "delivery" | "options" | "wallet" | "grid";

export function Header({
  targets,
  view,
  onView,
  userId,
  onUserId,
  debug,
  onToggleDebug,
  onHelp,
}: {
  targets: DeskTarget[];
  view: TerminalView;
  onView: (view: TerminalView) => void;
  userId: number;
  onUserId: (id: number) => void;
  debug: boolean;
  onToggleDebug: () => void;
  onHelp: () => void;
}) {
  const { symbols, symbol, setSymbol, status, connDetail, bbo, frameCount, statusFrame, trades, book } =
    useMarketFeed();
  const {
    notificationsFor,
    unreadFor,
    soundEnabled,
    toggleSound,
    markAllRead,
    clear,
  } = useNotifications();
  const [notificationsOpen, setNotificationsOpen] = useState(false);
  const [userDraft, setUserDraft] = useState(() => String(userId));
  const notificationBellRef = useRef<HTMLButtonElement | null>(null);
  const notificationPanelRef = useRef<HTMLElement | null>(null);
  const notificationWasOpen = useRef(false);

  // Keep the header field in sync with external changes (storage events from
  // another tab) without overwriting an in-progress edit on each keystroke.
  useEffect(() => {
    setUserDraft(String(userId));
  }, [userId]);
  const notificationAccount = notificationAccountForView(view);
  const notificationScope: NotificationScope = {
    userId,
    account: notificationAccount,
  };
  const notifications = notificationsFor(notificationScope);
  const unread = unreadFor(notificationScope);

  // Opening the notification popover moves focus into its controls; closing
  // (Escape, the Close button or the bell toggle) returns focus to the bell.
  useEffect(() => {
    if (notificationsOpen) {
      notificationWasOpen.current = true;
      const frame = requestAnimationFrame(() => {
        const panel = notificationPanelRef.current;
        const focusTarget =
          panel?.querySelector<HTMLElement>("button") ?? panel;
        focusTarget?.focus({ preventScroll: true });
      });
      return () => cancelAnimationFrame(frame);
    }
    if (notificationWasOpen.current) {
      notificationWasOpen.current = false;
      notificationBellRef.current?.focus({ preventScroll: true });
    }
  }, [notificationsOpen]);

  useEffect(() => {
    if (!notificationsOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setNotificationsOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [notificationsOpen]);

  const info = symbols.find((entry) => entry.symbol === symbol);
  const targetById = new Map<string, DeskTarget>();
  for (const target of targets) {
    targetById.set(target.id, target);
    const feedSymbol = feedSymbolForTarget(target);
    if (feedSymbol) targetById.set(feedSymbol, target);
  }
  const display = mergeDisplay(
    displayForInfo(info),
    displayForTarget(targetById.get(symbol ?? "")),
  );
  // Only symbols with a matching desk target are tradeable. The feed also
  // carries synthetic option streams (`!index`, `!optionSymbol`) and the
  // underlying (`qqq`) that have no BFF target; including them made the spot
  // page poll `/api/v1/*` and klines with `target=!index` (400).
  const spotSymbols = symbols.filter((entry) => {
    const target = targetById.get(entry.symbol);
    return (
      target !== undefined &&
      target.product !== "perpetual" &&
      target.product !== "options" &&
      target.product !== "delivery"
    );
  });
  const perpSymbols = symbols.filter(
    (entry) => targetById.get(entry.symbol)?.product === "perpetual",
  );
  const deliverySymbols = orderDeliverySymbols(symbols, (entry) =>
    targetById.get(entry),
  );
  const optionsTargets = targets.filter((target) => target.product === "options");
  const listedOptions = optionsTargets.filter((target) =>
    listedOptionTarget(target, Date.now()),
  );
  const optionsUnderlying = optionsTargets[0]?.options_underlying?.trim() || "OPTIONS";
  // Readiness comes from the live public `/md/ws` stream: the status frame
  // when the service advertises it, otherwise an established socket that has
  // delivered its first snapshot/frame. No REST `/ready` poll is used.
  const symbolReady =
    statusFrame?.ready ??
    (status === "connected" && Boolean(symbol) && book.lastUpdateId !== null);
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
  const isGrid = view === "grid";
  const isPerp = view === "perp";
  const isDelivery = view === "delivery";
  const tradeView = view === "spot" || view === "perp" || view === "delivery";
  const tradeSymbols = isPerp
    ? perpSymbols
    : isDelivery
      ? deliverySymbols
      : spotSymbols;
  const activeTarget = targetById.get(symbol ?? "") ?? null;
  const selectValue = tradeSymbols.some((entry) => entry.symbol === symbol)
    ? symbol ?? ""
    : tradeSymbols[0]?.symbol ?? "";
  const deliveryMeta = (() => {
    if (!isDelivery) return "";
    const alias =
      activeTarget?.delivery_display_alias?.trim() || info?.displayAlias || "";
    const expiry =
      activeTarget?.delivery_expiry_ts ?? info?.expiryDate ?? null;
    const bits = [
      alias || "delivery",
      expiry ? `exp ${formatLocalDateTime(expiry)}` : null,
    ].filter(Boolean);
    return bits.join(" · ");
  })();
  const selectView = (next: TerminalView) => {
    if (next === "spot" && !spotSymbols.some((entry) => entry.symbol === symbol)) {
      if (spotSymbols[0]) setSymbol(spotSymbols[0].symbol);
    } else if (next === "perp" && !perpSymbols.some((entry) => entry.symbol === symbol)) {
      if (perpSymbols[0]) setSymbol(perpSymbols[0].symbol);
    } else if (
      next === "delivery" &&
      !deliverySymbols.some((entry) => entry.symbol === symbol)
    ) {
      if (deliverySymbols[0]) setSymbol(deliverySymbols[0].symbol);
    }
    onView(next);
  };
  const commitUserDraft = () => {
    const next = parseUserIdInput(userDraft, userId);
    setUserDraft(String(next));
    if (next !== userId) onUserId(next);
  };

  return (
    <header className={`terminal-header${tradeView ? " trade-header" : ""}`}>
      <div className="brand">
        <span className="brand-mark">match</span>
        <span className="brand-rest">terminal</span>
        <span
          className={`badge ${
            isWallet || isGrid
              ? "wallet"
              : isOptions
                ? "options"
                : isDelivery
                  ? "delivery"
                  : isPerp
                    ? "perp"
                    : ""
          }`}
        >
          {isWallet
            ? "WALLET"
            : isOptions
              ? "OPTIONS"
              : isGrid
                ? "GRID"
                : isDelivery
                  ? "DELIVERY"
                  : isPerp
                    ? "PERP"
                    : "SPOT"}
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
          className={isDelivery ? "active" : ""}
          disabled={deliverySymbols.length === 0}
          onClick={() => selectView("delivery")}
        >
          Delivery
        </button>
        <button
          type="button"
          className={isGrid ? "active" : ""}
          disabled={spotSymbols.length === 0}
          onClick={() => onView("grid")}
        >
          Grids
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
              {tradeSymbols.map((entry) => {
                if (!isDelivery) {
                  return (
                    <option key={entry.symbol} value={entry.symbol}>
                      {entry.base_asset}/{entry.quote_asset}
                      {isPerp ? " · PERP" : ""}
                    </option>
                  );
                }
                const target = targetById.get(entry.symbol);
                const expiry = target?.delivery_expiry_ts ?? entry.expiryDate ?? null;
                const alias = target?.delivery_display_alias?.trim() || entry.displayAlias?.trim();
                const pair = `${entry.base_asset}/${entry.quote_asset}`;
                const label = expiry
                  ? `${alias || pair} · ${formatContractDate(expiry)}`
                  : `${alias || pair} · DELIVERY`;
                return (
                  <option
                    key={entry.symbol}
                    value={entry.symbol}
                    title={expiry ? `Delivery date (UTC): ${formatContractDate(expiry)}` : undefined}
                  >
                    {label}
                  </option>
                );
              })}
            </select>
            <div className="pair-meta muted">
              {debug
                ? info
                  ? `id ${info.symbol_id}${isPerp ? " · isolated" : isDelivery ? " · inverse" : ""}`
                  : ""
                : isPerp
                  ? "isolated"
                  : isDelivery
                    ? deliveryMeta
                    : ""}
            </div>
          </div>
          <div className="price-block">
            <span className={`last-price ${lastTrade ? priceTone : ""}`}>
              {lastTrade ? formatSymbolPrice(lastTrade, display) : mid ? formatSymbolPrice(mid, display) : "—"}
            </span>
            <span className="price-caption muted">
              {lastTrade
                ? `last ${lastSide === "BUY" ? "buy" : lastSide === "SELL" ? "sell" : "trade"} · ${quoteOf(info)}`
                : "no trade yet"}
            </span>
            <span className="mobile-bbo mono" aria-label="Best bid and ask">
              <span className="buy">
                Bid {bbo.bid !== null ? formatSymbolPrice(bbo.bid, display) : "—"}
              </span>
              <span className="sell">
                Ask {bbo.ask !== null ? formatSymbolPrice(bbo.ask, display) : "—"}
              </span>
              {spread !== null ? <span>Spread {formatSymbolPrice(spread, display)}</span> : null}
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
              <span className="stat-value">
                {book.lastUpdateId ?? statusFrame?.bookSequence ?? "—"}
              </span>
            </div>
          </div>
        </>
      ) : isGrid ? (
        <div className="wallet-header-context">
          <strong>Spot Grid</strong>
          <span className="muted small">existing spot targets · ledger-side MVP</span>
        </div>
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
          <span className="muted small">spot · perpetual · delivery · options</span>
        </div>
      )}
      <div className="header-chips">
        <label
          className="header-user"
          title="Trading user id — press Enter or leave the field to switch"
        >
          <span>user</span>
          <input
            type="text"
            inputMode="numeric"
            pattern="[0-9]*"
            autoComplete="off"
            spellCheck={false}
            maxLength={20}
            aria-label="Trading user id"
            value={userDraft}
            onFocus={(event) => event.currentTarget.select()}
            onChange={(event) => {
              const raw = event.target.value;
              const next = sanitizeUserIdInput(raw);
              if (next !== raw) event.currentTarget.value = next;
              setUserDraft(next);
            }}
            onBlur={commitUserDraft}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                event.currentTarget.blur();
              } else if (event.key === "Escape") {
                event.preventDefault();
                setUserDraft(String(userId));
              }
            }}
          />
        </label>
        {!isWallet && !isOptions && !isGrid ? (
          <>
            {activeTarget?.marketHours ? (
              <span
                className={`chip ${marketStatusTone(activeTarget.marketHours)}`}
                title={`${marketStatusLabel(activeTarget.marketHours)} · ${marketHoursLabel(activeTarget.marketHours)}`}
              >
                <span className={`dot ${marketStatusTone(activeTarget.marketHours)}`} />
                {marketStatusLabel(activeTarget.marketHours).toLowerCase()}
              </span>
            ) : null}
            <span className={`chip ${connTone}`}>
              <span className={`dot ${connTone}`} />
              {connLabel}
            </span>
            <span className={`chip ${symbolReady ? "good" : "warn"}`}>
              <span className={`dot ${symbolReady ? "good" : "warn"}`} />
              feed {symbolReady ? "ready" : "waiting"}
            </span>
            {debug ? (
              <>
                <span className="chip neutral">{frameCount.toLocaleString()} frames</span>
                {connDetail ? <span className="chip warn" title={connDetail}>detail</span> : null}
              </>
            ) : null}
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
        <button
          type="button"
          className="chip-button"
          onClick={onHelp}
          aria-label="Keyboard shortcuts"
          title="Keyboard shortcuts (?)"
        >
          ?
        </button>
        <button
          ref={notificationBellRef}
          type="button"
          className={`chip-button notification-bell ${unread > 0 ? "has-unread" : ""}`}
          onClick={() => {
            if (!notificationsOpen) markAllRead(notificationScope);
            setNotificationsOpen((open) => !open);
          }}
          aria-expanded={notificationsOpen}
          aria-haspopup="dialog"
          aria-controls="notification-panel"
          aria-label={`Notifications for user ${userId} (${notificationAccountLabel(notificationAccount)})${unread > 0 ? `, ${unread} unread` : ""}`}
          title={`User ${userId} · ${notificationAccountLabel(notificationAccount)} notifications`}
        >
          Notifications{unread > 0 ? ` (${unread})` : ""}
        </button>
        <button
          type="button"
          className="chip-button"
          onClick={onToggleDebug}
          aria-pressed={debug}
          title="Show operational telemetry"
        >
          {debug ? "Hide debug" : "Debug"}
        </button>
        {notificationsOpen ? (
          <section
            ref={notificationPanelRef}
            id="notification-panel"
            className="notification-panel panel"
            role="dialog"
            aria-label={`${notificationAccountLabel(notificationAccount)} notifications for user ${userId}`}
            tabIndex={-1}
            data-notification-user={userId}
            data-notification-account={notificationAccount}
          >
            <div className="panel-head">
              <h2>
                Notifications{" "}
                <span className="muted small">
                  user {userId} · {notificationAccountLabel(notificationAccount)}
                </span>
              </h2>
              <div className="notification-tools">
                <button type="button" className="ghost" onClick={toggleSound}>
                  Sound {soundEnabled ? "on" : "off"}
                </button>
                <button
                  type="button"
                  className="ghost"
                  onClick={() => clear(notificationScope)}
                  title={`Clear ${notificationAccountLabel(notificationAccount)} notifications for user ${userId}`}
                >
                  Clear
                </button>
                <button
                  type="button"
                  className="ghost"
                  onClick={() => setNotificationsOpen(false)}
                  aria-label="Close notifications"
                >
                  Close
                </button>
              </div>
            </div>
            <div className="notification-list">
              {notifications.length === 0 ? (
                <div className="empty small">
                  No {notificationAccountLabel(notificationAccount).toLowerCase()} notifications
                  for user {userId} yet.
                </div>
              ) : (
                notifications.map((item) => (
                  <div key={item.id} className={`notification-row ${item.tone ?? "neutral"}`}>
                    <div className="notification-row-head">
                      <strong>{item.title}</strong>
                      <span
                        className="badge neutral notification-account"
                        title={`Account: ${notificationAccountLabel(item.account)} · user ${item.userId}`}
                      >
                        {notificationAccountLabel(item.account)}
                      </span>
                    </div>
                    <span>{item.message}</span>
                    <span className="muted small">
                      user {item.userId} · {formatLocalDateTime(item.ts)}
                    </span>
                  </div>
                ))
              )}
            </div>
          </section>
        ) : null}
      </div>
    </header>
  );
}

function quoteOf(info: { quote_asset: string } | undefined): string {
  return info ? `in ${info.quote_asset}` : "";
}
