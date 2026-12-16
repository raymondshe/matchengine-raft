import { useCallback, useEffect, useMemo, useState } from "react";
import { AssetsPanel } from "./components/AssetsPanel";
import { Chart } from "./components/Chart";
import { ContractStats } from "./components/ContractStats";
import { Header } from "./components/Header";
import type { TerminalView } from "./components/Header";
import { OrderBook } from "./components/OrderBook";
import { OrdersPanel } from "./components/OrdersPanel";
import { StarGate, hasStarred, rememberStarred } from "./components/StarGate";
import { Ticket } from "./components/Ticket";
import { Trades } from "./components/Trades";
import { WalletPage } from "./components/WalletPage";
import { OptionsPage } from "./components/options/OptionsPage";
import { useDesk } from "./hooks/useDesk";
import { useMarketFeed } from "./hooks/useMarketFeed";
import { useLiveTab } from "./hooks/useLiveTab";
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
  const [userId, setUserId] = useState(1);
  const [view, setView] = useState<TerminalView>(initialView);
  // The options and wallet pages own their data feeds; keeping the desk poll
  // (and its private socket) alive while hidden only duplicates traffic.
  const tradingView = view === "spot" || view === "perp";
  // Spot/perp and options both need the compact lifecycle refresh so a
  // closed ledger gate disables new risk before submission. Desk state remains
  // event-driven with no periodic `/demo/api/state` poll.
  const desk = useDesk(feed.symbol, userId, tradingView && live, live && (tradingView || view === "options"));
  const [pendingPrice, setPendingPrice] = useState<string | null>(null);
  const [starred, setStarred] = useState(hasStarred);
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
      <div className="terminal" aria-hidden={starred ? undefined : true}>
        <Header
          targets={targets}
          view={view}
          onView={setView}
          userId={userId}
          onUserId={setUserId}
        />
        {desk.warning && view !== "options" ? (
          <div className="warning-banner">{desk.warning}</div>
        ) : null}
        {desk.catalogError ? (
          <div className="warning-banner">
            order desk unavailable ({desk.catalogError}); retrying the target catalog…
          </div>
        ) : null}
        {view === "perp" ? (
          <ContractStats openInterest={desk.state?.perp?.risk?.open_interest ?? null} display={display} />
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
            />
          ) : (
            <main className="terminal-inactive">
              <p>Terminal is live in another tab.</p>
            </main>
          )
        ) : (
          <main className="terminal-grid">
            <section className="col market-column">
              <OrderBook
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
              <OrdersPanel desk={desk} />
            </section>
            <section className="col ticket-column">
              <AssetsPanel desk={desk} userId={userId} />
              <Ticket
                desk={desk}
                userId={userId}
                pendingPrice={pendingPrice}
                onConsumePrice={consumePrice}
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
                  : desk.state?.node
                    ? `engine ${desk.state.node.http_addr} · ${desk.state.node.ready ? "ready" : "not ready"}${desk.state.node.is_leader ? "" : ` · follower of ${desk.state.node.leader_addr ?? desk.state.node.leader_id}`}`
                    : "connecting to the order desk…"}
          </span>
        </footer>
      </div>
      {starred ? null : <StarGate onConfirm={onStarred} />}
    </>
  );
}
