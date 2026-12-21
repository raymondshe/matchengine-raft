// Selected-contract market data for the options page.
//
// The chain REST snapshot carries the full surface; this hook owns the faster
// book/tape/chart slice for one contract. It uses the market-data WebSocket
// when the terminal's `/md` upstream advertises the contract feed (the
// Binance-style path) and falls back to the BFF's public `/eapi/v1` reads when
// the feed has no frame for the contract within a short window. Both paths feed
// one `DepthBook`/`BarStore` pair, so the chart and ladder do not care which
// transport is active.

import { useCallback, useEffect, useRef, useState } from "react";
import { BarStore, type Bar, type BarInterval } from "../lib/bars";
import { DepthBook, isBookTickerFrame, mergeBbo, type Bbo, type BookView } from "../lib/book";
import type { FeedStatus } from "../lib/feed";
import { isTransientFeedError } from "../lib/feedErrors";
import { formatLocalDateTime, formatLocalTime } from "../lib/time";
import type { OptionChainRow, OptionContract } from "../lib/options";
import {
  getOptionDepth,
  getOptionKlines,
  getOptionTrades,
  optionFeedIdentity,
  resolveOptionFeedSymbol,
} from "../lib/optionsMarket";
import type { DeskTarget, TradeFrame } from "../lib/types";
import { useMarketFeed, type TapeEntry } from "./useMarketFeed";

const WS_STREAMS = [
  "bookTicker",
  "depth@100ms",
  "trade",
  "kline_1s",
  "kline_1m",
] as const;

const DEPTH_ROWS = 20;
const FLUSH_MS = 120;
const REST_DEPTH_MS = 700;
const REST_TRADES_MS = 1_200;
const WS_FALLBACK_MS = 1_800;
const MAX_TRADES = 60;
const MAX_TRADE_IDS = 600;

export type OptionsMarketSource = "ws" | "rest" | "none";

export interface OptionsMarketState {
  source: OptionsMarketSource;
  status: FeedStatus | "polling" | "unavailable" | "off";
  book: BookView;
  bbo: Bbo;
  trades: TapeEntry[];
  note: string;
  subscribeBars: (interval: BarInterval, handler: (bars: Bar[]) => void) => () => void;
  historyCount: number;
  historyError: string | null;
}

const EMPTY_BBO: Bbo = { bid: null, bidSize: null, ask: null, askSize: null };
const EMPTY_BOOK: BookView = {
  bids: [],
  asks: [],
  lastUpdateId: null,
  stale: false,
  source: null,
};

function tapeEntry(row: {
  id: number;
  price: string;
  qty: string;
  time: number;
  side: "BUY" | "SELL";
}): TapeEntry {
  return {
    id: row.id,
    time: formatLocalTime(row.time),
    title: formatLocalDateTime(row.time),
    side: row.side,
    price: row.price,
    qty: row.qty,
  };
}

function historyRows(rows: unknown[]): Bar[] {
  const bars: Bar[] = [];
  for (const row of rows) {
    if (!Array.isArray(row) || row.length < 6) continue;
    const openMs = Number(row[0]);
    const values = [row[1], row[2], row[3], row[4], row[5]].map(Number);
    if (!Number.isFinite(openMs) || openMs <= 0 || !values.every(Number.isFinite)) continue;
    // The market-data `/klines` endpoint fills quiet windows with zeros. An
    // empty contract history must not paint a zero candle or flatten the
    // scale; only windows with a positive OHLC belong on the chart.
    if (values[1] <= 0 || values[2] <= 0 || values[3] <= 0 || values[4] <= 0) continue;
    const last = row[row.length - 1];
    bars.push({
      time: Math.floor(openMs / 1_000),
      open: values[0],
      high: values[1],
      low: values[2],
      close: values[3],
      volume: values[4],
      closed: last === true || last === 1 || last === "1",
    });
  }
  return bars;
}

export function useOptionsMarket(
  target: DeskTarget | null,
  row: OptionChainRow | null,
  contract: OptionContract | null,
): OptionsMarketState {
  const [source, setSource] = useState<OptionsMarketSource>("none");
  const [status, setStatus] = useState<OptionsMarketState["status"]>("off");
  const [book, setBook] = useState<BookView>(EMPTY_BOOK);
  const [bbo, setBbo] = useState<Bbo>(EMPTY_BBO);
  const [trades, setTrades] = useState<TapeEntry[]>([]);
  const [note, setNote] = useState("Select a contract to load its book.");
  const [historyCount, setHistoryCount] = useState(0);
  const [historyError, setHistoryError] = useState<string | null>(null);

  const bookRef = useRef(new DepthBook());
  const bboRef = useRef<Bbo>(EMPTY_BBO);
  const tradesRef = useRef<TapeEntry[]>([]);
  const tradeIds = useRef(new Set<number>());
  const barsRef = useRef(new BarStore());
  const barHandlers = useRef(
    new Set<{ interval: BarInterval; handler: (bars: Bar[]) => void }>(),
  );
  const noteRef = useRef(note);
  const restFailures = useRef(0);
  const restStale = useRef(false);
  const sharedRef = useRef(false);
  // The options contract joins the app's single `/md/ws` connection instead of
  // opening a second socket. `/mdopt` stays as a fallback for a deployment
  // whose global feed does not cover options.
  const sharedFeed = useMarketFeed();
  const advertisedRef = useRef(sharedFeed.advertised);
  advertisedRef.current = sharedFeed.advertised;
  const sharedStatusRef = useRef(sharedFeed.status);
  sharedStatusRef.current = sharedFeed.status;
  const forceFallbackRef = useRef<(() => void) | null>(null);

  // REST reads use the contract symbol, not the engine feed symbol.
  const contractSymbol =
    row?.symbol?.trim() ||
    target?.options_symbol?.trim() ||
    contract?.symbol?.trim() ||
    "";
  // The feed topic is the engine/registration name; never show it in the UI.
  const targetId = target?.id ?? "";
  const displaySymbol = contractSymbol || targetId;
  // Stress rows are synthetic and have no backend book.
  const synthetic = contractSymbol.includes("STRESS");
  const hasTarget = target !== null;
  // The target carries the ledger contract id before the contract spec request
  // finishes; use it so a contract switch subscribes the new feed symbol
  // immediately instead of briefly re-subscribing the previous contract.
  const feedIdentity = optionFeedIdentity(target, contract, row);
  const contractId = feedIdentity.contractId;
  const feedSymbolHint = target?.market_data_symbol?.trim() ?? "";
  const sharedSymbol = resolveOptionFeedSymbol(
    sharedFeed.symbols,
    feedIdentity,
    feedSymbolHint,
  );
  const feedCatalogReady = sharedFeed.symbols.length > 0;

  const subscribeBars = useCallback(
    (interval: BarInterval, handler: (bars: Bar[]) => void) => {
      const entry = { interval, handler };
      barHandlers.current.add(entry);
      handler(barsRef.current.series(interval));
      return () => {
        barHandlers.current.delete(entry);
      };
    },
    [],
  );

  const reset = useCallback((message: string) => {
    bookRef.current.reset();
    bboRef.current = EMPTY_BBO;
    tradesRef.current = [];
    tradeIds.current.clear();
    barsRef.current.reset();
    restFailures.current = 0;
    restStale.current = false;
    noteRef.current = message;
    setBook(EMPTY_BOOK);
    setBbo(EMPTY_BBO);
    setTrades([]);
    setNote(message);
    setSource("none");
    setStatus("off");
    setHistoryCount(0);
    setHistoryError(null);
    for (const entry of barHandlers.current) {
      entry.handler(barsRef.current.series(entry.interval));
    }
  }, []);

  // ---- pick a transport for this contract feed ----
  // Dependencies are stable contract/feed identities only: a streaming mark
  // tick that replaces `row`/`target` objects must not tear down the socket
  // subscription, reset the book or replay tape snapshots.
  useEffect(() => {
    let cancelled = false;
    let unsubscribe: (() => void) | null = null;
    let flushTimer: ReturnType<typeof setInterval> | null = null;
    let depthTimer: ReturnType<typeof setInterval> | null = null;
    let tradesTimer: ReturnType<typeof setInterval> | null = null;
    let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
    let restStarted = false;
    let restFallback = false;
    let restEpoch = 0;
    let depthSeen = false;
    sharedRef.current = false;

    if (!hasTarget || !contractSymbol || synthetic) {
      reset(
        synthetic
          ? "Synthetic stress row; no live book."
          : "Select a contract to load its book.",
      );
      return;
    }
    reset("Checking the contract feed…");

    const acceptTrade = (entry: TapeEntry) => {
      if (tradeIds.current.has(entry.id)) return;
      tradeIds.current.add(entry.id);
      if (tradeIds.current.size > MAX_TRADE_IDS) tradeIds.current.clear();
      tradesRef.current = [entry, ...tradesRef.current].slice(0, MAX_TRADES);
    };

    const flush = () => {
      const view = bookRef.current.view(DEPTH_ROWS);
      view.stale = view.stale || restStale.current;
      const best = bookRef.current.best();
      // Once a snapshot has established the book it is authoritative even
      // when both sides are empty; a stale bookTicker quote must clear.
      if (view.lastUpdateId !== null) bboRef.current = best;
      setBook(view);
      setBbo({ ...bboRef.current });
      setTrades([...tradesRef.current]);
      setNote(noteRef.current);
      for (const entry of barHandlers.current) {
        entry.handler(barsRef.current.series(entry.interval));
      }
    };

    const ensureFlushTimer = () => {
      if (!flushTimer) flushTimer = setInterval(flush, FLUSH_MS);
    };

    const restNote = () =>
      restFallback
        ? `REST fallback ${contractSymbol} · depth 700ms`
        : `REST ${contractSymbol} · depth 700ms`;

    const stopRestPollers = () => {
      restStarted = false;
      restEpoch += 1;
      if (depthTimer) {
        clearInterval(depthTimer);
        depthTimer = null;
      }
      if (tradesTimer) {
        clearInterval(tradesTimer);
        tradesTimer = null;
      }
    };

    const startRestPollers = () => {
      if (restStarted) return;
      restStarted = true;
      restEpoch += 1;
      const epoch = restEpoch;
      let depthBusy = false;
      let tradesBusy = false;

      const pollDepth = async () => {
        if (depthBusy || document.hidden) return;
        depthBusy = true;
        try {
          const depth = await getOptionDepth(contractSymbol, 20);
          if (cancelled || epoch !== restEpoch) return;
          restFailures.current = 0;
          restStale.current = false;
          bookRef.current.reset();
          bookRef.current.applySnapshot({
            e: "depthSnapshot",
            E: Date.now(),
            s: contractSymbol,
            lastUpdateId: depth.lastUpdateId,
            bids: depth.bids.map(([price, size]) => [price, size, 1]),
            asks: depth.asks.map(([price, size]) => [price, size, 1]),
          });
          bboRef.current = bookRef.current.best();
          noteRef.current = restNote();
        } catch {
          if (cancelled || epoch !== restEpoch) return;
          restFailures.current += 1;
          if (restFailures.current >= 3) restStale.current = true;
          noteRef.current = `REST depth unavailable (${restFailures.current})`;
        } finally {
          depthBusy = false;
        }
      };

      const pollTrades = async () => {
        if (tradesBusy || document.hidden) return;
        tradesBusy = true;
        try {
          const rows = await getOptionTrades(contractSymbol, 50);
          if (cancelled || epoch !== restEpoch) return;
          for (const row of rows) {
            acceptTrade(
              tapeEntry({
                id: row.id,
                price: row.price,
                qty: row.qty,
                time: row.time,
                side: row.side === -1 ? "SELL" : "BUY",
              }),
            );
            if (!Number.isFinite(Number(row.price)) || Number(row.price) <= 0) continue;
            barsRef.current.addTrade(row.time, Number(row.price), Number(row.qty));
          }
          if (rows.length > 0) {
            noteRef.current = `${restNote()} · tape 1.2s`;
          }
        } catch {
          if (!cancelled && epoch === restEpoch && restFailures.current >= 3) {
            noteRef.current = `REST tape unavailable`;
          }
        } finally {
          tradesBusy = false;
        }
      };

      void pollDepth();
      void pollTrades();
      depthTimer = setInterval(pollDepth, REST_DEPTH_MS);
      tradesTimer = setInterval(pollTrades, REST_TRADES_MS);
    };

    const activateRestFallback = (force = false) => {
      if (cancelled || (!force && depthSeen) || restFallback) return;
      restFallback = true;
      startRestPollers();
      ensureFlushTimer();
      setSource("rest");
      setStatus("polling");
      noteRef.current = `Waiting for WebSocket depth — ${restNote()}`;
    };
    const forceRestFallback = () => activateRestFallback(true);
    forceFallbackRef.current = forceRestFallback;

    const stopRestFallback = () => {
      if (!restFallback) return;
      restFallback = false;
      stopRestPollers();
      restFailures.current = 0;
      restStale.current = false;
      if (sharedRef.current) {
        setSource("ws");
        setStatus(sharedStatusRef.current);
        noteRef.current = `WebSocket ${displaySymbol} · depth 100ms`;
      }
    };

    const handleFrame = (data: Record<string, unknown>) => {
      if (cancelled) return;
      if (isBookTickerFrame(data)) {
        bboRef.current = mergeBbo(bboRef.current, {
          b: String(data.b ?? ""),
          B: String(data.B ?? ""),
          a: String(data.a ?? ""),
          A: String(data.A ?? ""),
        });
        return;
      }
      const kind = String(data.e ?? "");
      if (kind === "depthSnapshot") {
        depthSeen = true;
        if (fallbackTimer) {
          clearTimeout(fallbackTimer);
          fallbackTimer = null;
        }
        stopRestFallback();
        const outcome = bookRef.current.applySnapshot(data as never);
        noteRef.current = outcome.note;
        return;
      }
      if (kind === "depthUpdate") {
        const outcome = bookRef.current.applyUpdate(data as never);
        if (outcome.note) noteRef.current = outcome.note;
        return;
      }
      if (kind === "trade") {
        const trade = data as unknown as TradeFrame;
        const ts = Number(trade.T ?? trade.E ?? 0);
        const id = Number(trade.t);
        const price = Number(trade.p);
        const qty = Number(trade.q);
        if (!Number.isFinite(ts) || ts <= 0 || !Number.isFinite(id) || id <= 0) return;
        if (!Number.isFinite(price) || price <= 0) return;
        acceptTrade(
          tapeEntry({
            id,
            price: trade.p,
            qty: trade.q,
            time: ts,
            side: trade.m ? "SELL" : "BUY",
          }),
        );
        if (!trade.snapshot) barsRef.current.addTrade(ts, price, qty);
        return;
      }
      if (kind === "kline") {
        const k = (data as { k?: Record<string, unknown> }).k;
        if (!k) return;
        const tick = {
          time: Math.floor(Number(k.t) / 1000),
          open: Number(k.o),
          high: Number(k.h),
          low: Number(k.l),
          close: Number(k.c),
          volume: Number(k.v),
          closed: Boolean(k.x),
        };
        if ([tick.time, tick.open, tick.high, tick.low, tick.close].every(Number.isFinite)) {
          barsRef.current.applyServerBar(String(k.i ?? ""), tick);
        }
        return;
      }
      if (kind === "resync") {
        const outcome = bookRef.current.markStale(String(data.reason ?? "gap"));
        noteRef.current = outcome.note;
      }
    };

    const startShared = (feedSymbol: string) => {
      sharedRef.current = true;
      setSource("ws");
      setStatus(sharedStatusRef.current);
      noteRef.current = `Waiting for WebSocket depth (${displaySymbol})…`;
      const wanted = WS_STREAMS.filter(
        (stream) =>
          !advertisedRef.current.length || advertisedRef.current.includes(stream),
      );
      unsubscribe = sharedFeed.subscribeFeed(feedSymbol, wanted, handleFrame);
      ensureFlushTimer();
      depthSeen = false;
      fallbackTimer = setTimeout(() => {
        fallbackTimer = null;
        if (cancelled || depthSeen) return;
        activateRestFallback();
      }, WS_FALLBACK_MS);
    };

    const startRest = () => {
      sharedRef.current = false;
      setSource("rest");
      setStatus("polling");
      noteRef.current = restNote();
      startRestPollers();
      ensureFlushTimer();
    };

    // The market-data registry names an option feed from its registration /
    // TradingSymbol, not the ledger contract id or the allocation-order
    // symbol_id. Prefer exchangeInfo's marketDataSymbol, then resolve from the
    // `/md/info` registration metadata. The app already owns one `/md/ws`;
    // reuse it and only fall back to `/mdopt` when the global feed does not
    // advertise this contract.
    if (sharedSymbol) {
      startShared(sharedSymbol);
    } else if (contractId === 0 || !feedCatalogReady) {
      // The exchangeInfo catalog or contract spec is still loading; this
      // effect reruns when either lands. Poll the BFF meanwhile.
      startRest();
    } else {
      // No public feed symbol is advertised for this contract in the
      // exchangeInfo catalog: use the BFF market-data REST projection rather
      // than probing a separate `/info` endpoint.
      startRest();
    }

    return () => {
      cancelled = true;
      if (flushTimer) clearInterval(flushTimer);
      if (depthTimer) clearInterval(depthTimer);
      if (tradesTimer) clearInterval(tradesTimer);
      if (fallbackTimer) clearTimeout(fallbackTimer);
      if (forceFallbackRef.current === forceRestFallback) forceFallbackRef.current = null;
      unsubscribe?.();
    };
  }, [
    sharedSymbol,
    feedCatalogReady,
    hasTarget,
    targetId,
    contractId,
    contractSymbol,
    synthetic,
    reset,
    sharedFeed.subscribeFeed,
  ]);

  // Mirror the shared socket's status while the contract rides that socket.
  useEffect(() => {
    if (!sharedRef.current || source !== "ws") return;
    setStatus(sharedFeed.status);
  }, [source, sharedFeed.status]);

  // If the shared socket is not connected, fall back to REST after the same
  // short guard window even when an earlier depth snapshot existed. The
  // fallback yields back as soon as a WebSocket depth snapshot arrives.
  useEffect(() => {
    if (!sharedRef.current || source !== "ws" || sharedFeed.status === "connected") {
      return;
    }
    const timer = setTimeout(() => forceFallbackRef.current?.(), WS_FALLBACK_MS);
    return () => clearTimeout(timer);
  }, [sharedFeed.status, source]);

  // ---- seed the contract chart from the BFF kline proxy when available ----
  useEffect(() => {
    if (!contractSymbol || synthetic) return;
    let cancelled = false;
    (async () => {
      try {
        const [one, minute] = await Promise.all([
          getOptionKlines(contractSymbol, "1s", 500).catch(() => []),
          getOptionKlines(contractSymbol, "1m", 500).catch(() => []),
        ]);
        if (cancelled) return;
        const seconds = historyRows(one);
        const minutes = historyRows(minute);
        if (seconds.length) barsRef.current.applyHistoryBars("1s", seconds);
        if (minutes.length) barsRef.current.applyHistoryBars("1m", minutes);
        const count = Math.max(seconds.length, minutes.length);
        setHistoryCount(count);
        setHistoryError(null);
        for (const entry of barHandlers.current) {
          entry.handler(barsRef.current.series(entry.interval));
        }
      } catch (error) {
        if (!cancelled) {
          const message = error instanceof Error ? error.message : String(error);
          // Kline history is an enhancement; a cell without a market-data
          // address returns 503 and still has a live tape-derived chart. A
          // rolling BFF is likewise retried on the next mount.
          setHistoryError(
            /503|unavailable/i.test(message) || isTransientFeedError(error)
              ? null
              : message,
          );
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [contractSymbol, synthetic]);

  return {
    source,
    status,
    book,
    bbo,
    trades,
    note,
    subscribeBars,
    historyCount,
    historyError,
  };
}
