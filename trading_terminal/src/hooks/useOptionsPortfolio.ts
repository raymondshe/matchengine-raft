// Ledger-wide options account snapshot for the options page.
//
// The ledger's `user_overview` read returns the account, every position, the
// user's orders, transfers, settlements and aggregate risk in one response.
// Binance-style, the private user-data stream is the update source: the BFF
// pushes the full overview as a `SNAPSHOT` frame on connect, then only changed
// sections as `OVERVIEW_PATCH` frames. REST is only the first-paint /
// disconnected fallback; while the socket has delivered a snapshot there is no
// recurring `/options/v1/overview` read.

import { useCallback, useEffect, useRef, useState } from "react";
import { getOptionOverview, type OptionOverview } from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
import { isPendingTransferState } from "../lib/transfers";
import type { DeskTarget } from "../lib/types";

// Fallback reconciliation when the private stream is not delivering snapshots.
const OVERVIEW_INTERVAL_MS = 30_000;
const FALLBACK_INTERVAL_MS = 5_000;
// A fill emits several private frames. Coalesce a dirty fallback read.
const PRIVATE_REFRESH_INTERVAL_MS = 2_000;
const MIN_REFRESH_MS = 1_000;
// Track a pending options collateral bridge until the ledger settles it. The
// private overview stream does not guarantee transfer-only patches, so read
// the authoritative overview at the wallet's pending-transfer cadence.
const PENDING_TRANSFER_POLL_MS = 1_000;
// Give the private socket time to deliver its connect snapshot before the
// first REST fallback.
const SOCKET_GRACE_MS = 1_200;

export interface OptionsPortfolioState {
  overview: OptionOverview | null;
  source: DeskTarget | null;
  warning: string | null;
  refresh: () => void;
}

export function useOptionsPortfolio(
  source: DeskTarget | null,
  userId: number,
  externalRevision = 0,
  pushedOverview: OptionOverview | null = null,
  streamConnected = false,
): OptionsPortfolioState {
  const [overview, setOverview] = useState<OptionOverview | null>(null);
  const [warning, setWarning] = useState<string | null>(null);
  const busy = useRef(false);
  const lastFetch = useRef(0);
  const dirty = useRef(false);
  const latestSeq = useRef(0);
  const pushedRef = useRef<OptionOverview | null>(pushedOverview);
  pushedRef.current = pushedOverview;
  const connectedRef = useRef(streamConnected);
  connectedRef.current = streamConnected;
  // The overview is ledger-wide. Re-addressing it by another contract in the
  // same underlying must not clear the visible snapshot while the refetch runs.
  const lastLedger = useRef<string | null>(null);
  const forceTickRef = useRef<((force?: boolean) => Promise<void>) | null>(null);
  const pendingForce = useRef(false);

  // A pushed SNAPSHOT is authoritative and replaces the old REST read.
  useEffect(() => {
    if (!pushedOverview) return;
    latestSeq.current = Math.max(latestSeq.current, pushedOverview.seq ?? 0);
    setOverview(pushedOverview);
    setWarning(null);
    dirty.current = false;
  }, [pushedOverview]);

  // A non-snapshot pushed frame marks the fallback path dirty. When the socket
  // is connected and has delivered a snapshot, the next SNAPSHOT frame wins and
  // no REST read is needed.
  useEffect(() => {
    if (externalRevision !== 0) dirty.current = true;
  }, [externalRevision]);

  useEffect(() => {
    let cancelled = false;
    const ledger = source?.options_underlying ?? source?.id ?? null;
    if (lastLedger.current !== ledger) {
      lastLedger.current = ledger;
      latestSeq.current = 0;
      setOverview(null);
    }
    setWarning(null);
    pendingForce.current = false;
    if (!source) return;

    const tick = async (force = false) => {
      if (busy.current || document.hidden) {
        if (force) pendingForce.current = true;
        return;
      }
      if (!force && connectedRef.current && pushedRef.current) {
        dirty.current = false;
        return;
      }
      if (!force && Date.now() - lastFetch.current < MIN_REFRESH_MS) return;
      busy.current = true;
      dirty.current = false;
      lastFetch.current = Date.now();
      try {
        const response = await getOptionOverview(source.id, userId);
        if (cancelled) return;
        if ((response.overview.seq ?? 0) >= latestSeq.current) {
          latestSeq.current = response.overview.seq ?? 0;
          setOverview(response.overview);
        }
        setWarning(null);
      } catch (error) {
        if (cancelled) return;
        // Keep the last snapshot through a BFF roll; only a real API error
        // surfaces a warning.
        if (!isTransientFeedError(error)) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
      } finally {
        busy.current = false;
        if (!cancelled && pendingForce.current) {
          pendingForce.current = false;
          void tick(true);
        }
      }
    };

    forceTickRef.current = tick;
    const initial = window.setTimeout(() => {
      if (!pushedRef.current) void tick(true);
    }, SOCKET_GRACE_MS);
    const reconcile = setInterval(() => {
      if (!(connectedRef.current && pushedRef.current)) void tick(true);
    }, OVERVIEW_INTERVAL_MS);
    const fallback = setInterval(() => {
      if (!(connectedRef.current && pushedRef.current)) void tick();
    }, FALLBACK_INTERVAL_MS);
    const refresh = setInterval(() => {
      if (dirty.current && !(connectedRef.current && pushedRef.current)) {
        void tick();
      }
    }, PRIVATE_REFRESH_INTERVAL_MS);
    return () => {
      cancelled = true;
      pendingForce.current = false;
      if (forceTickRef.current === tick) forceTickRef.current = null;
      window.clearTimeout(initial);
      clearInterval(reconcile);
      clearInterval(fallback);
      clearInterval(refresh);
    };
  }, [source, userId]);

  const refresh = useCallback(() => {
    dirty.current = true;
    // Writes need an authoritative read even while the private socket is
    // connected, so a sell margin record appears without waiting for a push.
    void forceTickRef.current?.(true);
  }, []);

  const pendingTransfer =
    overview?.transfers?.some((transfer) => isPendingTransferState(transfer.state)) ??
    false;
  useEffect(() => {
    if (!pendingTransfer || !source || !userId) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) void forceTickRef.current?.(true);
    }, PENDING_TRANSFER_POLL_MS);
    return () => window.clearInterval(timer);
  }, [pendingTransfer, source, userId]);

  return { overview, source, warning, refresh };
}
