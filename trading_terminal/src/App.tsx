import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Chart } from "./components/Chart";
import { ContractStats } from "./components/ContractStats";
import { DeliveryInfoBar } from "./components/DeliveryInfoBar";
import { Header } from "./components/Header";
import type { TerminalView } from "./components/Header";
import { HotkeyHelp } from "./components/HotkeyHelp";
import { MarketHoursBar } from "./components/MarketHoursBar";
import { OrderBook } from "./components/OrderBook";
import { OrdersPanel } from "./components/OrdersPanel";
import { StarGate, hasStarred, rememberSkipped, rememberStarred } from "./components/StarGate";
import { Ticket } from "./components/Ticket";
import { Trades } from "./components/Trades";
import { WalletPage } from "./components/WalletPage";
import { GridPage } from "./components/grid/GridPage";
import { OptionsPage } from "./components/options/OptionsPage";
import { useDesk } from "./hooks/useDesk";
import { useMarketFeed } from "./hooks/useMarketFeed";
import { useLiveTabControl } from "./hooks/useLiveTab";
import { useMediaQuery } from "./hooks/useMediaQuery";
import { useNotifications } from "./hooks/useNotifications";
import { watchForNewBuild } from "./lib/build";
import { humanizeDeskError } from "./lib/deskErrors";
import { notificationAccountForView } from "./lib/notifications";
import {
  parseStoredUserId,
  readStoredUserId,
  readStoredView,
  TERMINAL_USER_KEY,
  writeStoredUserId,
  writeStoredView,
} from "./lib/persistence";
import { applyViewToSearch, resolveInitialView } from "./lib/session";
import { preferredDeliverySymbol, targetForFeedSymbol } from "./lib/catalog";
import { displayForConfig, displayForInfo, displayForTarget, mergeDisplay } from "./lib/symbolFormat";

// Binance spot-trade-page arrangement:
//   left column   order book over the trade tape
//   center column candlestick chart over the order tabs
//   right column  buy/sell ticket
function initialView(): TerminalView {
  return resolveInitialView(
    window.location.search,
    window.location.pathname,
    readStoredView(),
  );
}

function TerminalInactive({ onUseHere }: { onUseHere: () => void }) {
  return (
    <main className="terminal-inactive" id="terminal-main">
      <div className="terminal-inactive-card">
        <p className="terminal-inactive-title">Terminal is live in another tab.</p>
        <p className="terminal-inactive-copy">
          Live feeds and order entry stay in one tab so duplicate sockets and orders do not
          race. This tab is standing by.
        </p>
        <button type="button" className="terminal-takeover" onClick={onUseHere}>
          Use here
        </button>
      </div>
    </main>
  );
}

export function App() {
  const { live, takeOver } = useLiveTabControl();
  const feed = useMarketFeed();
  const { setActiveScope } = useNotifications();
  const [userId, setUserId] = useState(() => readStoredUserId());
  const changeUserId = useCallback((next: number) => {
    const normalized = Math.max(0, Math.floor(Number.isFinite(next) ? next : 0));
    setUserId(normalized);
    writeStoredUserId(normalized);
  }, []);
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key !== TERMINAL_USER_KEY) return;
      setUserId(parseStoredUserId(event.newValue));
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);
  const [view, setView] = useState<TerminalView>(initialView);
  const [buildUpdate, setBuildUpdate] = useState<string | null>(null);
  useEffect(() => watchForNewBuild(60_000, (entry) => setBuildUpdate(entry)), []);
  const notificationAccount = notificationAccountForView(view);
  useEffect(() => {
    setActiveScope({ userId, account: notificationAccount });
  }, [userId, notificationAccount, setActiveScope]);
  // The options and wallet pages own their data feeds; keeping the desk poll
  // (and its private socket) alive while hidden only duplicates traffic.
  const tradingView = view === "spot" || view === "perp" || view === "delivery";
  // Desk state is event-driven; discovery/lifecycle metadata is shared from
  // the Binance-style exchangeInfo catalog in `MarketFeedProvider`.
  const desk = useDesk(feed.symbol, userId, tradingView && live);
  const [pendingPrice, setPendingPrice] = useState<string | null>(null);
  const [starred, setStarred] = useState(hasStarred);
  const [debug, setDebug] = useState(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get("debug") === "1" || params.has("debug");
  });
  const [helpOpen, setHelpOpen] = useState(false);
  const [tradeSheetOpen, setTradeSheetOpen] = useState(false);
  const isMobile = useMediaQuery("(max-width: 767px)");
  const tradeTriggerRef = useRef<HTMLButtonElement | null>(null);
  const tradeSheetRef = useRef<HTMLElement | null>(null);
  const tradeSheetWasOpen = useRef(false);
  // Key the target list by content so the options hooks (which reset on a
  // target-list identity change) do not tear down their subscriptions.
  const targetsKey = JSON.stringify(desk.backends?.targets ?? []);
  const targets = useMemo(() => desk.backends?.targets ?? [], [targetsKey]);

  // Keep the page URL-addressable for deep links. The options page owns the
  // underlying/expiry/contract/tab parameters; leaving options strips them so
  // spot/perp/wallet URLs never carry a stale options selection. The active
  // trading user id is mirrored into `user_id` so a stale link parameter cannot
  // disagree with the header input after a user switch or reload.
  useEffect(() => {
    writeStoredView(view);
    const url = new URL(window.location.href);
    url.search = applyViewToSearch(url.search, view, userId);
    window.history.replaceState(null, "", url);
  }, [view, userId]);

  // The build watcher reports a new bundle instead of reloading silently;
  // the banner lets the trader reload when convenient and the persisted
  // session keeps user, market, view and filters across the reload.
  const dismissBuildUpdate = useCallback(() => setBuildUpdate(null), []);
  const reloadForBuild = useCallback(() => {
    setBuildUpdate(null);
    window.location.reload();
  }, []);

  // The options page shares the one `/md/ws` socket but does not need the
  // spot/perp symbol's book/trade/kline streams. Suspend them while options is
  // active so switching products does not leave the previous product's
  // subscriptions (and depth book/trade tape) running.
  const setBaseActive = feed.setBaseActive;
  useEffect(() => {
    setBaseActive(tradingView && live);
  }, [tradingView, live, setBaseActive]);

  // The page tabs own the product. Keep the market feed on a symbol from the
  // active product, including when a shared link opens spot/perp directly.
  useEffect(() => {
    if (!feed.symbol || targets.length === 0) return;
    const targetOf = (symbol: string | null) =>
      targetForFeedSymbol(targets, symbol);
    const product = targetOf(feed.symbol)?.product;
    // A symbol with no desk target (the `!index`/`!optionSymbol` synthetic
    // streams and the option underlying `qqq`) is never a spot or perp
    // selection; switch instead of polling the BFF with an unknown target.
    const validSpot =
      product !== undefined &&
      product !== "perpetual" &&
      product !== "options" &&
      product !== "delivery";
    const validPerp = product === "perpetual";
    const validDelivery = product === "delivery";
    if (view === "spot" && !validSpot) {
      const next = feed.symbols.find((entry) => {
        const candidate = targetOf(entry.symbol)?.product;
        return (
          candidate !== undefined &&
          candidate !== "perpetual" &&
          candidate !== "options" &&
          candidate !== "delivery"
        );
      });
      if (next) feed.setSymbol(next.symbol);
    } else if (view === "perp" && !validPerp) {
      const next = feed.symbols.find(
        (entry) => targetOf(entry.symbol)?.product === "perpetual",
      );
      if (next) feed.setSymbol(next.symbol);
    } else if (view === "delivery" && !validDelivery) {
      const next = preferredDeliverySymbol(feed.symbols, targetOf);
      if (next) feed.setSymbol(next.symbol);
    }
  }, [view, feed.symbol, feed.symbols, feed.setSymbol, targets]);

  const onPrice = useCallback((price: string) => setPendingPrice(price), []);
  const consumePrice = useCallback(() => setPendingPrice(null), []);
  const onStarred = useCallback(() => {
    rememberStarred();
    setStarred(true);
  }, []);
  const onSkipped = useCallback(() => {
    rememberSkipped();
    setStarred(true);
  }, []);
  const toggleDebug = useCallback(() => {
    setDebug((current) => {
      const next = !current;
      const url = new URL(window.location.href);
      if (next) url.searchParams.set("debug", "1");
      else url.searchParams.delete("debug");
      window.history.replaceState(null, "", url);
      return next;
    });
  }, []);

  useEffect(() => {
    setTradeSheetOpen(false);
  }, [view, feed.symbol, userId, live]);

  // Keep the closed mobile ticket out of the tab order, focus into the sheet
  // when it opens and return focus to the Trade trigger when it closes.
  useEffect(() => {
    const sheet = tradeSheetRef.current;
    if (!isMobile) {
      sheet?.removeAttribute("inert");
      tradeSheetWasOpen.current = false;
      return;
    }
    if (tradeSheetOpen) {
      tradeSheetWasOpen.current = true;
      sheet?.removeAttribute("inert");
      const frame = requestAnimationFrame(() => {
        const focusTarget =
          sheet?.querySelector<HTMLElement>(".trade-sheet-close") ?? sheet;
        focusTarget?.focus({ preventScroll: true });
      });
      return () => cancelAnimationFrame(frame);
    }
    sheet?.setAttribute("inert", "");
    if (!tradeSheetWasOpen.current) return;
    tradeSheetWasOpen.current = false;
    const frame = requestAnimationFrame(() =>
      tradeTriggerRef.current?.focus({ preventScroll: true }),
    );
    return () => cancelAnimationFrame(frame);
  }, [isMobile, tradeSheetOpen, live, tradingView]);

  // Global hotkeys: `?` opens the shortcut sheet, Alt+1..5 switches views and
  // Alt+B/S selects the buy/sell side on the active ticket.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const targetEl = event.target as HTMLElement | null;
      const typing =
        targetEl &&
        (targetEl.tagName === "INPUT" ||
          targetEl.tagName === "TEXTAREA" ||
          targetEl.tagName === "SELECT" ||
          targetEl.isContentEditable);
      if (event.key === "?" && !typing) {
        event.preventDefault();
        setHelpOpen((open) => !open);
        return;
      }
      if (event.key === "Escape" && helpOpen) {
        setHelpOpen(false);
        return;
      }
      if (event.key === "Escape" && tradeSheetOpen) {
        event.preventDefault();
        setTradeSheetOpen(false);
        return;
      }
      if (!event.altKey) return;
      if (event.key === "1") {
        event.preventDefault();
        setView("spot");
      } else if (event.key === "2") {
        event.preventDefault();
        setView("perp");
      } else if (event.key === "3") {
        event.preventDefault();
        setView("delivery");
      } else if (event.key === "4") {
        event.preventDefault();
        setView("options");
      } else if (event.key === "5") {
        event.preventDefault();
        setView("wallet");
      } else if (event.key === "6") {
        event.preventDefault();
        setView("grid");
      } else if (event.key.toLowerCase() === "b") {
        event.preventDefault();
        window.dispatchEvent(new CustomEvent("terminal:side", { detail: "Buy" }));
      } else if (event.key.toLowerCase() === "s") {
        event.preventDefault();
        window.dispatchEvent(new CustomEvent("terminal:side", { detail: "Sell" }));
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [helpOpen, tradeSheetOpen]);

  const config = desk.state?.symbol.config ?? null;
  const feedSpec = feed.symbols.find((entry) => entry.symbol === feed.symbol);
  const activeTarget = targetForFeedSymbol(targets, feed.symbol);
  const deliveryActive = view === "delivery";
  const display = useMemo(
    () =>
      mergeDisplay(
        displayForConfig(config),
        displayForTarget(activeTarget),
        displayForInfo(feedSpec),
      ),
    [config, activeTarget, feedSpec],
  );
  // The mid row is driven by the market-data trade tape only; the order-system
  // REST poll is for the desk (own orders/events), not for book display.
  const lastTrade = feed.trades[0]
    ? { price: feed.trades[0].price, side: feed.trades[0].side }
    : null;

  return (
    <>
      <a className="skip-link" href="#terminal-main">
        Skip to trading workspace
      </a>
      <div className="terminal" aria-hidden={starred ? undefined : true}>
        <Header
          targets={targets}
          view={view}
          onView={setView}
          userId={userId}
          onUserId={changeUserId}
          debug={debug}
          onToggleDebug={toggleDebug}
          onHelp={() => setHelpOpen(true)}
        />
        {live && tradingView && activeTarget?.marketHours ? (
          <MarketHoursBar target={activeTarget} />
        ) : null}
        {buildUpdate ? (
          <div className="build-update-banner" role="status" data-build-update={buildUpdate}>
            <span>A new terminal build is available.</span>
            <div className="build-update-actions">
              <button type="button" className="chip-button" onClick={reloadForBuild}>
                Reload
              </button>
              <button type="button" className="ghost" onClick={dismissBuildUpdate}>
                Later
              </button>
            </div>
          </div>
        ) : null}
        {live && desk.warning && view !== "options" && view !== "grid" ? (
          <div className="warning-banner" role="status">
            {humanizeDeskError(desk.warning)}
          </div>
        ) : null}
        {live && desk.catalogError ? (
          <div className="warning-banner">
            order desk unavailable ({desk.catalogError}); retrying the target catalog…
          </div>
        ) : null}
        {live && view === "perp" ? (
          <ContractStats openInterest={desk.state?.perp?.risk?.open_interest ?? null} display={display} debug={debug} />
        ) : null}
        {live && view === "delivery" ? (
          <DeliveryInfoBar
            target={activeTarget ?? null}
            display={display}
            state={desk.state}
            debug={debug}
          />
        ) : null}
        {!live ? (
          <TerminalInactive onUseHere={takeOver} />
        ) : view === "wallet" ? (
          <WalletPage
            backends={desk.backends}
            catalogError={desk.catalogError}
            userId={userId}
            activeTarget={tradingView ? feed.symbol : null}
            activeAssets={tradingView ? desk.assets : null}
            activeState={tradingView ? desk.state?.perp ?? null : null}
          />
        ) : view === "grid" ? (
          <GridPage
            targets={targets}
            ready={desk.backends !== null}
            catalogError={desk.catalogError}
            userId={userId}
          />
        ) : view === "options" ? (
          <OptionsPage
            targets={targets}
            ready={desk.backends !== null}
            catalogError={desk.catalogError}
            userId={userId}
            debug={debug}
          />
        ) : (
          <main className="terminal-grid" id="terminal-main">
            <h1 className="sr-only">
              {view === "perp"
                ? "Perpetual"
                : view === "delivery"
                  ? "Delivery"
                  : "Spot"}{" "}
              trading workspace
            </h1>
            <section className="col market-column">
              <OrderBook
                debug={debug}
                book={feed.book}
                bbo={feed.bbo}
                note={feed.bookNote}
                quoteAsset={config?.quote_asset.code ?? "quote"}
                baseAsset={config?.base_asset.code ?? "base"}
                display={display}
                lastTrade={lastTrade}
                onPrice={onPrice}
              />
              <Trades trades={feed.trades} display={display} />
            </section>
            <section className="col center-column">
              <Chart
                priceTick={display.priceTick}
                priceDecimals={display.priceDecimals}
              />
              <OrdersPanel desk={desk} userId={userId} debug={debug} />
            </section>
            <section
              ref={tradeSheetRef}
              className={`col ticket-column ${tradeSheetOpen ? "sheet-open" : ""}`}
              id="trade-ticket-sheet"
              aria-label="Trade ticket"
              role={isMobile ? "dialog" : undefined}
              aria-modal={isMobile && tradeSheetOpen ? true : undefined}
              tabIndex={-1}
            >
              <button
                type="button"
                className="trade-sheet-close"
                onClick={() => setTradeSheetOpen(false)}
                aria-label="Close trade ticket"
              >
                ✕
              </button>
              <Ticket
                desk={desk}
                userId={userId}
                pendingPrice={pendingPrice}
                onConsumePrice={consumePrice}
                debug={debug}
              />
            </section>
          </main>
        )}
        <footer className="terminal-footer">
          <span>matchengine terminal · demo</span>
          <span>
            {!live
              ? "terminal standing by · live in another tab"
              : view === "options"
                ? "options chain · order entry · pricer marks"
                : view === "grid"
                  ? "spot grid · GBP/USD, SPYI/USD and XAU/USD ledger MVP"
                  : view === "wallet"
                    ? "wallet · spot, perpetual, delivery and options collateral"
                    : desk.reconnecting
                    ? "order desk reconnecting…"
                    : debug && activeTarget
                      ? `${activeTarget.product ?? "spot"} · ${activeTarget.id} · user ${userId}`
                      : "order desk connected"}
          </span>
        </footer>
        {live && tradingView ? (
          <div className="trade-mobile-bar">
            <span className="trade-mobile-symbol mono">
              {config
                ? `${config.base_asset.code}/${config.quote_asset.code}${view === "perp" ? " · PERP" : deliveryActive ? " · DELIVERY" : ""}`
                : feed.symbol ?? ""}
            </span>
            <button
              ref={tradeTriggerRef}
              type="button"
              className="trade-mobile-trigger"
              onClick={() => setTradeSheetOpen(true)}
              aria-expanded={tradeSheetOpen}
              aria-controls="trade-ticket-sheet"
            >
              Trade
            </button>
          </div>
        ) : null}
      </div>
      {live && tradingView && tradeSheetOpen ? (
        <div
          className="trade-sheet-backdrop"
          role="presentation"
          onClick={() => setTradeSheetOpen(false)}
        />
      ) : null}
      <HotkeyHelp open={helpOpen} onClose={() => setHelpOpen(false)} />
      {starred ? null : <StarGate onConfirm={onStarred} onSkip={onSkipped} />}
    </>
  );
}
