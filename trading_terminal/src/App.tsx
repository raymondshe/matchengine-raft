import { useCallback, useEffect, useMemo, useState } from "react";
import { AssetsPanel } from "./components/AssetsPanel";
import { Chart } from "./components/Chart";
import { ContractStats } from "./components/ContractStats";
import { Header } from "./components/Header";
import type { TerminalView } from "./components/Header";
import { HotkeyHelp } from "./components/HotkeyHelp";
import { OrderBook } from "./components/OrderBook";
import { OrdersPanel } from "./components/OrdersPanel";
import { StarGate, hasStarred, rememberSkipped, rememberStarred } from "./components/StarGate";
import { Ticket } from "./components/Ticket";
import { Trades } from "./components/Trades";
import { WalletPage } from "./components/WalletPage";
import { OptionsPage } from "./components/options/OptionsPage";
import { useDesk } from "./hooks/useDesk";
import { useMarketFeed } from "./hooks/useMarketFeed";
import { useLiveTab } from "./hooks/useLiveTab";
import { useNotifications } from "./hooks/useNotifications";
import { humanizeDeskError } from "./lib/deskErrors";
import { notificationAccountForView } from "./lib/notifications";
import { displayForConfig, displayForInfo, displayForTarget, mergeDisplay } from "./lib/symbolFormat";

// Binance spot-trade-page arrangement:
//   left column   order book over the trade tape
//   center column candlestick chart over the order tabs
//   right column  buy/sell ticket
function initialView(): TerminalView {
  const params = new URLSearchParams(window.location.search);
  const view = params.get("view");
  if (view === "options" || window.location.pathname === "/options") {
    return "options";
  }
  if (view === "wallet") return "wallet";
  if (view === "perp" || view === "perpetuals") return "perp";
  if (view === "spot" || view === "spots" || view === "trade") return "spot";
  // Options deep links carry underlying/expiry/contract instead of `view`.
  // Treat those as an options address so shared links open the chain.
  if (params.has("underlying") || params.has("expiry") || params.has("contract")) {
    return "options";
  }
  return "spot";
}

export function App() {
  const live = useLiveTab();
  const feed = useMarketFeed();
  const { setActiveScope } = useNotifications();
  const [userId, setUserId] = useState(1);
  const [view, setView] = useState<TerminalView>(initialView);
  const notificationAccount = notificationAccountForView(view);
  useEffect(() => {
    setActiveScope({ userId, account: notificationAccount });
  }, [userId, notificationAccount, setActiveScope]);
  // The options and wallet pages own their data feeds; keeping the desk poll
  // (and its private socket) alive while hidden only duplicates traffic.
  const tradingView = view === "spot" || view === "perp";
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
  // `useDesk` receives a fresh backends object from the state poll every
  // second. Key the target list by content so the options hooks (which reset
  // on a target-list identity change) do not tear down their intervals.
  const targetsKey = JSON.stringify(desk.backends?.targets ?? []);
  const targets = useMemo(() => desk.backends?.targets ?? [], [targetsKey]);

  // Keep the page URL-addressable for deep links. The options page owns the
  // underlying/expiry/contract parameters; this effect only owns `view`.
  useEffect(() => {
    const url = new URL(window.location.href);
    if (view === "options") url.searchParams.set("view", "options");
    else if (view === "wallet") url.searchParams.set("view", "wallet");
    else if (view === "perp") url.searchParams.set("view", "perp");
    else url.searchParams.set("view", "spot");
    window.history.replaceState(null, "", url);
  }, [view]);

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
    const targetOf = (id: string) => targets.find((target) => target.id === id);
    const product = targetOf(feed.symbol)?.product;
    // A symbol with no desk target (the `!index`/`!optionSymbol` synthetic
    // streams and the option underlying `qqq`) is never a spot or perp
    // selection; switch instead of polling the BFF with an unknown target.
    const validSpot =
      product !== undefined && product !== "perpetual" && product !== "options";
    const validPerp = product === "perpetual";
    if (view === "spot" && !validSpot) {
      const next = feed.symbols.find((entry) => {
        const candidate = targetOf(entry.symbol)?.product;
        return candidate !== undefined && candidate !== "perpetual" && candidate !== "options";
      });
      if (next) feed.setSymbol(next.symbol);
    } else if (view === "perp" && !validPerp) {
      const next = feed.symbols.find(
        (entry) => targetOf(entry.symbol)?.product === "perpetual",
      );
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

  // Global hotkeys: `?` opens the shortcut sheet, Alt+1..4 switches views and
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
      if (!event.altKey) return;
      if (event.key === "1") {
        event.preventDefault();
        setView("spot");
      } else if (event.key === "2") {
        event.preventDefault();
        setView("perp");
      } else if (event.key === "3") {
        event.preventDefault();
        setView("options");
      } else if (event.key === "4") {
        event.preventDefault();
        setView("wallet");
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
  }, [helpOpen]);

  const config = desk.state?.symbol.config ?? null;
  const feedSpec = feed.symbols.find((entry) => entry.symbol === feed.symbol);
  const activeTarget = targets.find((target) => target.id === feed.symbol);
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
          onUserId={setUserId}
          debug={debug}
          onToggleDebug={toggleDebug}
          onHelp={() => setHelpOpen(true)}
        />
        {desk.warning && view !== "options" ? (
          <div className="warning-banner" role="status">
            {humanizeDeskError(desk.warning)}
          </div>
        ) : null}
        {desk.catalogError ? (
          <div className="warning-banner">
            order desk unavailable ({desk.catalogError}); retrying the target catalog…
          </div>
        ) : null}
        {view === "perp" ? (
          <ContractStats openInterest={desk.state?.perp?.risk?.open_interest ?? null} display={display} debug={debug} />
        ) : null}
        {view === "wallet" ? (
          <WalletPage
            backends={desk.backends}
            catalogError={desk.catalogError}
            userId={userId}
            activeTarget={tradingView ? feed.symbol : null}
            activeAssets={tradingView ? desk.assets : null}
          />
        ) : view === "options" ? (
          live ? (
            <OptionsPage
              targets={targets}
              ready={desk.backends !== null}
              catalogError={desk.catalogError}
              userId={userId}
              debug={debug}
            />
          ) : (
            <main className="terminal-inactive">
              <p>Terminal is live in another tab.</p>
            </main>
          )
        ) : (
          <main className="terminal-grid" id="terminal-main">
            <h1 className="sr-only">
              {view === "perp" ? "Perpetual" : "Spot"} trading workspace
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
              <OrdersPanel desk={desk} userId={userId} />
            </section>
            <section className="col ticket-column">
              <AssetsPanel desk={desk} userId={userId} />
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
            {view === "options"
              ? "options chain · order entry · pricer marks"
              : view === "wallet"
                ? "wallet · spot, perpetual and options collateral"
                : desk.reconnecting
                  ? "order desk reconnecting…"
                  : debug && desk.state?.node
                    ? `engine ${desk.state.node.http_addr} · ${desk.state.node.ready ? "ready" : "not ready"}${desk.state.node.is_leader ? "" : ` · follower of ${desk.state.node.leader_addr ?? desk.state.node.leader_id}`}`
                    : "order desk connected"}
          </span>
        </footer>
      </div>
      <HotkeyHelp open={helpOpen} onClose={() => setHelpOpen(false)} />
      {starred ? null : <StarGate onConfirm={onStarred} onSkip={onSkipped} />}
    </>
  );
}
