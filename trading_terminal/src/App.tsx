import { useCallback, useState } from "react";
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
import { useDesk } from "./hooks/useDesk";
import { useMarketFeed } from "./hooks/useMarketFeed";

// Binance spot-trade-page arrangement:
//   left column   order book over the trade tape
//   center column candlestick chart over the order tabs
//   right column  buy/sell ticket
export function App() {
  const feed = useMarketFeed();
  const [userId, setUserId] = useState(1);
  const desk = useDesk(feed.symbol, userId);
  const [pendingPrice, setPendingPrice] = useState<string | null>(null);
  const [view, setView] = useState<TerminalView>("trade");
  const [starred, setStarred] = useState(hasStarred);

  const onPrice = useCallback((price: string) => setPendingPrice(price), []);
  const consumePrice = useCallback(() => setPendingPrice(null), []);
  const onStarred = useCallback(() => {
    rememberStarred();
    setStarred(true);
  }, []);

  const config = desk.state?.symbol.config ?? null;
  // The mid row is driven by the market-data trade tape only; the order-system
  // REST poll is for the desk (own orders/events), not for book display.
  const lastTrade = feed.trades[0]
    ? { price: feed.trades[0].price, side: feed.trades[0].side }
    : null;

  return (
    <>
      <div className="terminal" aria-hidden={starred ? undefined : true}>
        <Header
          isPerp={desk.isPerp}
          targets={desk.backends?.targets ?? []}
          view={view}
          onView={setView}
        />
        {desk.warning ? <div className="warning-banner">{desk.warning}</div> : null}
        {view === "trade" && desk.isPerp ? (
          <ContractStats openInterest={desk.state?.perp?.risk?.open_interest ?? null} />
        ) : null}
        {view === "wallet" ? (
          <WalletPage
            backends={desk.backends}
            userId={userId}
            onUserId={setUserId}
          />
        ) : (
          <main className="terminal-grid">
            <section className="col market-column">
              <OrderBook
                book={feed.book}
                bbo={feed.bbo}
                note={feed.bookNote}
                quoteAsset={config?.quote_asset.code ?? "quote"}
                baseAsset={config?.base_asset.code ?? "base"}
                tick={config?.price_tick}
                lastTrade={lastTrade}
                onPrice={onPrice}
              />
              <Trades trades={feed.trades} />
            </section>
            <section className="col center-column">
              <Chart />
              <OrdersPanel desk={desk} />
            </section>
            <section className="col ticket-column">
              <AssetsPanel desk={desk} userId={userId} />
              <Ticket
                desk={desk}
                userId={userId}
                onUserId={setUserId}
                pendingPrice={pendingPrice}
                onConsumePrice={consumePrice}
              />
            </section>
          </main>
        )}
        <footer className="terminal-footer">
          <span>matchengine terminal · demo</span>
          <span>
            {desk.state?.node
              ? `engine ${desk.state.node.http_addr} · ${desk.state.node.ready ? "ready" : "not ready"}${desk.state.node.is_leader ? "" : ` · follower of ${desk.state.node.leader_addr ?? desk.state.node.leader_id}`}`
              : "connecting to the order desk…"}
          </span>
        </footer>
      </div>
      {starred ? null : <StarGate onConfirm={onStarred} />}
    </>
  );
}
