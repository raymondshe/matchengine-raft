// Wallet page state: spot balances, perp collateral, options collateral,
// bridge transfers and open perp positions for one user. The BFF is per
// target, so the page merges the spot/perp/options accounts into one overview
// while transfers route through the selected derivative targets.
//
// Updates are push-first and adaptive: the desk private stream for the perp
// target pushes perp + shared spot balances, positions and account risk (the
// only private socket on the wallet page); the options collateral and merged
// transfer history are read on initial paint, on pending-transfer polling,
// after transfer completion, on visibility and on a slow idle reconciliation.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLiveTab } from "./useLiveTab";
import { useNotifications } from "./useNotifications";
import { usePrivateFeed, type DeskStreamSnapshotPayload } from "./usePrivateFeed";
import * as desk from "../lib/desk";
import { patchDeskPerpState } from "../lib/deskPatch";
import { feedSymbolForTarget } from "../lib/catalog";
import {
  hasPendingTransfers,
  transferNeedsAssetRefresh,
} from "../lib/transfers";
import type {
  DeskAccountUpdate,
  DeskAssets,
  DeskBalance,
  DeskBackends,
  DeskPerpPosition,
  DeskPerpState,
  DeskTarget,
  DeskTransferAccount,
  DeskWalletTransfer,
  DeskWalletTransferResult,
} from "../lib/types";

export interface WalletSnapshot {
  targets: DeskTarget[];
  perpTargets: DeskTarget[];
  perpTarget: DeskTarget | null;
  setPerpTarget: (id: string) => void;
  optionsTargets: DeskTarget[];
  optionsTarget: DeskTarget | null;
  setOptionsTarget: (id: string) => void;
  deliveryTargets: DeskTarget[];
  deliveryTarget: DeskTarget | null;
  setDeliveryTarget: (id: string) => void;
  spotTarget: DeskTarget | null;
  assetsByTarget: Record<string, DeskAssets | null>;
  perpAssets: DeskAssets | null;
  deliveryAssets: DeskAssets | null;
  optionsAssets: DeskAssets | null;
  spotAssets: DeskAssets | null;
  /** Spot balances merged across every spot target (the ledger is shared). */
  spotBalances: DeskBalance[];
  transfers: DeskWalletTransfer[];
  positions: DeskPerpPosition[];
  perpState: DeskPerpState | null;
  deliveryState: DeskPerpState | null;
  loading: boolean;
  refreshing: boolean;
  error: string | null;
  updatedAt: number | null;
  transfer: (
    from: DeskTransferAccount,
    to: DeskTransferAccount,
    amount: string,
  ) => Promise<DeskWalletTransferResult>;
  refresh: () => void;
}

const PENDING_TRANSFER_POLL_MS = 1_000;
const IDLE_RECONCILE_MS = 30_000;
const VISIBILITY_REFRESH_MS = 15_000;
const DISCONNECTED_STATE_FALLBACK_MS = 15_000;
/// A perp<->options route can return before the source leg reaches spot. The
/// BFF route is idempotent, so repeat with the same client id until the
/// destination leg is created.
const RESUME_ATTEMPTS = 5;
const RESUME_DELAY_MS = 1_000;

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function useWallet(
  backends: DeskBackends | null,
  userId: number,
  activeTarget: string | null = null,
  activeAssets: DeskAssets | null = null,
  activeState: DeskPerpState | null = null,
): WalletSnapshot {
  const live = useLiveTab();
  const { notifyTransfer, notifyTransferResult } = useNotifications();
  const targets = useMemo(() => backends?.targets ?? [], [backends]);
  const perpTargets = useMemo(
    () => targets.filter((target) => target.product === "perpetual"),
    [targets],
  );
  const deliveryTargets = useMemo(
    () => targets.filter((target) => target.product === "delivery"),
    [targets],
  );
  const optionsTargets = useMemo(
    () =>
      targets.filter(
        (target) => target.product === "options" && target.options_ledger,
      ),
    [targets],
  );
  const spotTargets = useMemo(
    () => targets.filter((target) => target.product === "spot"),
    [targets],
  );

  const [perpId, setPerpId] = useState<string | null>(null);
  const perpTarget = useMemo(() => {
    if (perpTargets.length === 0) return null;
    return perpTargets.find((target) => target.id === perpId) ?? perpTargets[0];
  }, [perpId, perpTargets]);

  // Keep the selected derivative targets valid when the list arrives/changes.
  const [optionsId, setOptionsId] = useState<string | null>(null);
  const optionsTarget = useMemo(() => {
    if (optionsTargets.length === 0) return null;
    return (
      optionsTargets.find((target) => target.id === optionsId) ??
      optionsTargets[0]
    );
  }, [optionsId, optionsTargets]);
  const [deliveryId, setDeliveryId] = useState<string | null>(null);
  const deliveryTarget = useMemo(() => {
    if (deliveryTargets.length === 0) return null;
    return (
      deliveryTargets.find((target) => target.id === deliveryId) ??
      deliveryTargets[0]
    );
  }, [deliveryId, deliveryTargets]);

  useEffect(() => {
    if (perpTarget && perpTarget.id !== perpId) setPerpId(perpTarget.id);
  }, [perpId, perpTarget]);
  useEffect(() => {
    if (optionsTarget && optionsTarget.id !== optionsId) {
      setOptionsId(optionsTarget.id);
    }
  }, [optionsId, optionsTarget]);
  useEffect(() => {
    if (deliveryTarget && deliveryTarget.id !== deliveryId) {
      setDeliveryId(deliveryTarget.id);
    }
  }, [deliveryId, deliveryTarget]);

  const spotTarget = useMemo(() => {
    if (spotTargets.length === 0) return null;
    const base =
      perpTarget?.id.replace(/-perp$/, "") ??
      deliveryTarget?.id.split(/[-_]/)[0];
    return (
      spotTargets.find((target) => target.id === base) ??
      (perpTarget
        ? spotTargets.find((target) => perpTarget.id.startsWith(target.id))
        : undefined) ??
      spotTargets[0]
    );
  }, [deliveryTarget, perpTarget, spotTargets]);

  // The perp desktop socket already carries the same account and shared spot
  // balances when the wallet is embedded beside an active desk market.
  const matchesActive = (target: DeskTarget | null): boolean =>
    Boolean(
      target &&
        (activeTarget === target.id ||
          activeTarget === feedSymbolForTarget(target)),
    );
  const perpUsesDesk = Boolean(
    perpTarget && matchesActive(perpTarget) && activeAssets,
  );
  const deliveryUsesDesk = Boolean(
    deliveryTarget && matchesActive(deliveryTarget) && activeAssets,
  );

  const userIdRef = useRef(userId);
  userIdRef.current = userId;
  const liveRef = useRef(live);
  liveRef.current = live;
  const perpIdRef = useRef<string | null>(perpTarget?.id ?? null);
  perpIdRef.current = perpTarget?.id ?? null;
  const optionsIdRef = useRef<string | null>(optionsTarget?.id ?? null);
  optionsIdRef.current = optionsTarget?.id ?? null;
  const deliveryIdRef = useRef<string | null>(deliveryTarget?.id ?? null);
  deliveryIdRef.current = deliveryTarget?.id ?? null;
  const spotIdRef = useRef<string | null>(spotTarget?.id ?? null);
  spotIdRef.current = spotTarget?.id ?? null;

  const [assetsByTarget, setAssetsByTarget] = useState<
    Record<string, DeskAssets | null>
  >({});
  const [transfers, setTransfers] = useState<DeskWalletTransfer[]>([]);
  const [perpState, setPerpState] = useState<DeskPerpState | null>(null);
  const [deliveryState, setDeliveryState] = useState<DeskPerpState | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error] = useState<string | null>(null);
  const [updatedAt, setUpdatedAt] = useState<number | null>(null);

  const lastSyncRef = useRef(0);
  const touch = useCallback(() => {
    const now = Date.now();
    lastSyncRef.current = now;
    setUpdatedAt(now);
  }, []);

  const lastPerpStateAt = useRef(0);
  const applyAccountUpdate = useCallback(
    (update: DeskAccountUpdate) => {
      setPerpState((current) => {
        if (!current) return current;
        const next = patchDeskPerpState(
          current,
          current.positions ?? null,
          update,
          userIdRef.current,
        );
        return next.perp;
      });
      touch();
    },
    [touch],
  );

  const applyPerpSnapshot = useCallback(
    (snapshot: DeskStreamSnapshotPayload) => {
      const targetId = perpTarget?.id;
      if (!targetId || !snapshot.perp) return;
      if (snapshot.target && snapshot.target !== targetId) return;
      if (
        snapshot.user_id !== undefined &&
        snapshot.user_id !== userIdRef.current
      ) {
        return;
      }
      lastPerpStateAt.current = Date.now();
      setPerpState(snapshot.perp);
      setLoading(false);
      touch();
    },
    [perpTarget?.id, touch],
  );

  // One private desk stream on the wallet page: the connect SNAPSHOT pushes
  // the perp account/positions/risk (plus balances), AssetHub frames push perp
  // balances + shared spot_balances, ACCOUNT_UPDATE frames patch positions/
  // risk/mark, and the hook falls back to REST assets only while the socket
  // is unavailable.
  const perpFeed = usePrivateFeed(
    perpTarget?.id ?? "",
    userId,
    Boolean(perpTarget) && !perpUsesDesk && live,
    false,
    { onSnapshot: applyPerpSnapshot, onAccount: applyAccountUpdate },
  );

  // Mirror pushed asset frames into the display map so a targeted REST refresh
  // after transfer completion and the socket feed share one latest snapshot.
  useEffect(() => {
    const targetId = perpTarget?.id;
    const assets = perpFeed.assets;
    if (!targetId || !assets) return;
    if (assets.user_id !== undefined && assets.user_id !== userIdRef.current) return;
    setAssetsByTarget((current) => {
      if (current[targetId] === assets) return current;
      return { ...current, [targetId]: assets };
    });
    touch();
  }, [perpTarget?.id, perpFeed.assets, touch]);

  const loadPerpState = useCallback(async () => {
    const targetId = perpTarget?.id;
    if (!targetId || !live) return;
    const requestUser = userId;
    lastPerpStateAt.current = Date.now();
    try {
      const next = await desk.getPerpAccount(targetId, requestUser);
      if (
        requestUser !== userIdRef.current ||
        targetId !== perpIdRef.current ||
        !liveRef.current
      ) {
        return;
      }
      setPerpState(next);
      touch();
    } catch {
      // Keep the last pushed/REST snapshot; reconnects and visibility retry.
    } finally {
      if (requestUser === userIdRef.current && targetId === perpIdRef.current) {
        setLoading(false);
      }
    }
  }, [live, perpTarget?.id, touch, userId]);

  const loadPerpAssets = useCallback(async () => {
    const targetId = perpTarget?.id;
    if (!targetId || !live) return;
    const requestUser = userId;
    try {
      const assets = await desk.getAssets(targetId, requestUser);
      if (
        requestUser !== userIdRef.current ||
        targetId !== perpIdRef.current ||
        !liveRef.current
      ) {
        return;
      }
      setAssetsByTarget((current) => ({ ...current, [targetId]: assets }));
      touch();
    } catch {
      // Keep the last pushed balance; the socket reconnect resyncs.
    } finally {
      if (requestUser === userIdRef.current && targetId === perpIdRef.current) {
        setLoading(false);
      }
    }
  }, [live, perpTarget?.id, touch, userId]);

  const seenFeedHistory = useRef(perpFeed.historyVersion);
  useEffect(() => {
    if (perpFeed.historyVersion === seenFeedHistory.current) return;
    seenFeedHistory.current = perpFeed.historyVersion;
    if (perpTarget?.id) {
      void loadPerpState();
      void loadPerpAssets();
    }
  }, [perpFeed.historyVersion, perpTarget?.id, loadPerpState, loadPerpAssets]);

  const loadDeliveryState = useCallback(async () => {
    const targetId = deliveryTarget?.id;
    if (!targetId || !live) return;
    const requestUser = userId;
    try {
      const next = await desk.getPerpAccount(targetId, requestUser);
      if (
        requestUser !== userIdRef.current ||
        targetId !== deliveryIdRef.current ||
        !liveRef.current
      ) {
        return;
      }
      setDeliveryState(next);
      touch();
    } catch {
      // Keep the last snapshot; visibility/idle reconciliation retries.
    } finally {
      if (requestUser === userIdRef.current && targetId === deliveryIdRef.current) {
        setLoading(false);
      }
    }
  }, [deliveryTarget?.id, live, touch, userId]);

  const loadDeliveryAssets = useCallback(async () => {
    const targetId = deliveryTarget?.id;
    if (!targetId || !live) return;
    const requestUser = userId;
    try {
      const assets = await desk.getAssets(targetId, requestUser);
      if (
        requestUser !== userIdRef.current ||
        targetId !== deliveryIdRef.current ||
        !liveRef.current
      ) {
        return;
      }
      setAssetsByTarget((current) => ({ ...current, [targetId]: assets }));
      touch();
    } catch {
      // Adaptive reads keep the last delivery collateral during a BFF roll.
    } finally {
      if (requestUser === userIdRef.current && targetId === deliveryIdRef.current) {
        setLoading(false);
      }
    }
  }, [deliveryTarget?.id, live, touch, userId]);

  const loadOptionsAssets = useCallback(async () => {
    const targetId = optionsTarget?.id;
    if (!targetId || !live) return;
    const requestUser = userId;
    try {
      const assets = await desk.getAssets(targetId, requestUser);
      if (
        requestUser !== userIdRef.current ||
        targetId !== optionsIdRef.current ||
        !liveRef.current
      ) {
        return;
      }
      setAssetsByTarget((current) => ({ ...current, [targetId]: assets }));
      touch();
    } catch {
      // Adaptive reads keep the last options balance during a BFF roll.
    } finally {
      if (requestUser === userIdRef.current && targetId === optionsIdRef.current) {
        setLoading(false);
      }
    }
  }, [live, optionsTarget?.id, touch, userId]);

  const loadSpotAssets = useCallback(async () => {
    const targetId = spotTarget?.id;
    if (!targetId || !live) return;
    const requestUser = userId;
    try {
      const assets = await desk.getAssets(targetId, requestUser);
      if (
        requestUser !== userIdRef.current ||
        targetId !== spotIdRef.current ||
        !liveRef.current
      ) {
        return;
      }
      setAssetsByTarget((current) => ({ ...current, [targetId]: assets }));
      touch();
    } catch {
      // The perp socket SNAPSHOT carries shared spot balances in normal cells.
    } finally {
      if (requestUser === userIdRef.current && targetId === spotIdRef.current) {
        setLoading(false);
      }
    }
  }, [live, spotTarget?.id, touch, userId]);

  const generation = useRef(0);
  // A perp<->options route whose source leg has not reached spot yet keeps
  // its client id so a retry completes the same route instead of moving the
  // source funds twice.
  const pendingRoute = useRef<{
    key: string;
    clientId: string;
  } | null>(null);
  const transferStates = useRef(new Map<string, string>());
  const refreshAssetsAfterTransferRef = useRef<() => void>(() => {});

  const loadTransfers = useCallback(async () => {
    if (!live) return;
    const requestUser = userId;
    try {
      const next = await desk.getWalletTransfers(requestUser, 64);
      if (requestUser !== userIdRef.current || !liveRef.current) return;
      let assetRefresh = false;
      for (const entry of next) {
        const previous = transferStates.current.get(entry.transfer_id);
        if (previous !== undefined && previous !== entry.state) {
          notifyTransfer(entry, { userId: requestUser, account: "wallet" });
          if (transferNeedsAssetRefresh(previous, entry.state)) assetRefresh = true;
        }
        transferStates.current.set(entry.transfer_id, entry.state);
      }
      setTransfers(next);
      touch();
      if (assetRefresh) refreshAssetsAfterTransferRef.current();
    } catch {
      // Keep the last history; pending polling or the next refresh retries.
    } finally {
      if (requestUser === userIdRef.current) setLoading(false);
    }
  }, [live, notifyTransfer, touch, userId]);

  const refreshAssetsAfterTransfer = useCallback(() => {
    void loadPerpState();
    void loadDeliveryState();
    void loadDeliveryAssets();
    void loadOptionsAssets();
    if (perpTarget) void loadPerpAssets();
    else void loadSpotAssets();
  }, [
    loadDeliveryAssets,
    loadDeliveryState,
    loadOptionsAssets,
    loadPerpAssets,
    loadPerpState,
    loadSpotAssets,
    perpTarget?.id,
  ]);
  refreshAssetsAfterTransferRef.current = refreshAssetsAfterTransfer;

  // Immediately clear one user's wallet data when the selected user changes;
  // stale in-flight responses are dropped by the target/user guards above.
  useEffect(() => {
    generation.current += 1;
    setAssetsByTarget({});
    setTransfers([]);
    setPerpState(null);
    setDeliveryState(null);
    setUpdatedAt(null);
    setLoading(true);
    setRefreshing(false);
    pendingRoute.current = null;
    transferStates.current.clear();
    lastPerpStateAt.current = 0;
    lastSyncRef.current = 0;
  }, [userId]);

  useEffect(() => {
    setPerpState(null);
    lastPerpStateAt.current = 0;
  }, [perpTarget?.id]);

  useEffect(() => {
    setDeliveryState(null);
  }, [deliveryTarget?.id]);

  // Seed each account once; push/adaptive triggers below keep it current.
  useEffect(() => {
    if (!live || !backends) return;
    void loadTransfers();
  }, [backends, live, loadTransfers]);

  useEffect(() => {
    if (!live || !optionsTarget) return;
    void loadOptionsAssets();
  }, [live, loadOptionsAssets, optionsTarget?.id, userId]);

  useEffect(() => {
    if (!live || !deliveryTarget) return;
    void loadDeliveryState();
    void loadDeliveryAssets();
  }, [
    deliveryTarget?.id,
    live,
    loadDeliveryAssets,
    loadDeliveryState,
    userId,
  ]);

  // Slow state fallback only while the private stream is disconnected.
  useEffect(() => {
    if (!live || !perpTarget || perpUsesDesk || perpFeed.connected) return;
    const timer = setInterval(() => {
      if (!document.hidden) void loadPerpState();
    }, DISCONNECTED_STATE_FALLBACK_MS);
    return () => clearInterval(timer);
  }, [
    live,
    loadPerpState,
    perpFeed.connected,
    perpTarget?.id,
    perpUsesDesk,
  ]);

  // Poll the merged transfer history quickly only while a bridge leg is
  // pending; an idle wallet performs no transfer polling.
  const pendingTransfers = useMemo(
    () => hasPendingTransfers(transfers),
    [transfers],
  );
  useEffect(() => {
    if (!live || !backends || !pendingTransfers) return;
    const timer = setInterval(() => {
      if (!document.hidden) void loadTransfers();
    }, PENDING_TRANSFER_POLL_MS);
    return () => clearInterval(timer);
  }, [backends, live, loadTransfers, pendingTransfers]);

  // Keep options collateral/transfer reconciliation slow while idle, and
  // refresh once when the tab becomes visible after being away.
  const reconcileRef = useRef<() => void>(() => {});
  const connectedNowRef = useRef(false);
  connectedNowRef.current = perpFeed.connected;
  reconcileRef.current = () => {
    void loadTransfers();
    void loadOptionsAssets();
    void loadDeliveryState();
    void loadDeliveryAssets();
    if (!connectedNowRef.current) void loadPerpState();
  };
  useEffect(() => {
    if (!live || !backends) return;
    const timer = setInterval(() => {
      if (!document.hidden) reconcileRef.current();
    }, IDLE_RECONCILE_MS);
    const onVisible = () => {
      if (document.hidden) return;
      if (Date.now() - lastSyncRef.current < VISIBILITY_REFRESH_MS) return;
      void loadTransfers();
      void loadPerpState();
      void loadOptionsAssets();
      void loadDeliveryState();
      void loadDeliveryAssets();
      void loadPerpAssets();
      if (!perpTarget) void loadSpotAssets();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [
    backends,
    live,
    loadDeliveryAssets,
    loadDeliveryState,
    loadOptionsAssets,
    loadPerpAssets,
    loadPerpState,
    loadSpotAssets,
    loadTransfers,
    perpTarget?.id,
  ]);

  const perpAssets = perpTarget
    ? perpUsesDesk
      ? activeAssets
      : assetsByTarget[perpTarget.id] ?? perpFeed.assets ?? null
    : null;
  const deliveryAssets = deliveryTarget
    ? deliveryUsesDesk
      ? activeAssets
      : assetsByTarget[deliveryTarget.id] ?? null
    : null;
  const deliveryStateView =
    deliveryUsesDesk && activeState ? activeState : deliveryState;
  const optionsAssets = optionsTarget
    ? assetsByTarget[optionsTarget.id] ?? null
    : null;
  const spotFallback = spotTarget ? assetsByTarget[spotTarget.id] ?? null : null;
  const spotFromPerp = perpTarget ? perpAssets?.spot_balances ?? null : null;
  const hasSpotFromPerp = Boolean(spotFromPerp);
  // If the perp asset frame did not carry shared spot balances (older BFF or a
  // non-ledger perp target), load the spot account adaptively.
  useEffect(() => {
    if (!live || !spotTarget) return;
    if (!perpTarget || (perpAssets && !hasSpotFromPerp)) {
      void loadSpotAssets();
    }
  }, [
    hasSpotFromPerp,
    live,
    loadSpotAssets,
    perpAssets,
    perpTarget?.id,
    spotTarget?.id,
  ]);
  const spotAssets: DeskAssets | null = spotTarget
    ? spotFromPerp
      ? {
          target: spotTarget.id,
          user_id: userId,
          enforced: perpAssets?.enforced ?? true,
          ledger: perpAssets?.ledger ?? true,
          source_target: perpAssets?.source_target ?? spotTarget.id,
          balances: spotFromPerp,
          spot_balances: null,
        }
      : spotFallback
    : null;
  const spotBalances = spotAssets?.balances ?? [];
  const positions = useMemo(
    () => perpState?.positions ?? [],
    [perpState],
  );

  const refresh = useCallback(() => {
    if (!live || !backends) return;
    setRefreshing(true);
    const tasks = [
      loadTransfers(),
      loadPerpState(),
      loadOptionsAssets(),
      loadDeliveryState(),
      loadDeliveryAssets(),
      loadPerpAssets(),
    ];
    if (!perpTarget) tasks.push(loadSpotAssets());
    void Promise.allSettled(tasks).finally(() => setRefreshing(false));
  }, [
    backends,
    live,
    loadDeliveryAssets,
    loadDeliveryState,
    loadOptionsAssets,
    loadPerpAssets,
    loadPerpState,
    loadSpotAssets,
    loadTransfers,
    perpTarget?.id,
  ]);

  const transfer = useCallback(
    async (from: DeskTransferAccount, to: DeskTransferAccount, amount: string) => {
      const key = `${from}:${to}:${amount}`;
      const clientTransferId =
        pendingRoute.current?.key === key
          ? pendingRoute.current.clientId
          : desk.newClientId();
      const deliveryTransfer = from === "delivery" || to === "delivery";
      const makeBody = (clientId: string) => ({
        user_id: userId,
        from,
        to,
        amount,
        client_transfer_id: clientId,
        ...(deliveryTransfer && deliveryTarget?.id
          ? { target: deliveryTarget.id }
          : {}),
      });
      let result = await desk.walletTransfer(makeBody(clientTransferId));
      for (
        let attempt = 0;
        result.resume && attempt < RESUME_ATTEMPTS;
        attempt += 1
      ) {
        await delay(RESUME_DELAY_MS);
        result = await desk.walletTransfer(makeBody(clientTransferId));
      }
      pendingRoute.current = result.resume
        ? { key, clientId: clientTransferId }
        : null;
      notifyTransferResult(result, { userId, account: "wallet" });
      // Read the created row first (so pending polling starts), then read the
      // affected account snapshots; completion refreshes them again immediately.
      await loadTransfers();
      await Promise.allSettled([
        loadPerpState(),
        loadDeliveryState(),
        loadDeliveryAssets(),
        loadOptionsAssets(),
        perpTarget ? loadPerpAssets() : loadSpotAssets(),
      ]);
      return result;
    },
    [
      deliveryTarget?.id,
      loadDeliveryAssets,
      loadDeliveryState,
      loadOptionsAssets,
      loadPerpAssets,
      loadPerpState,
      loadSpotAssets,
      loadTransfers,
      notifyTransferResult,
      perpTarget?.id,
      userId,
    ],
  );

  const assetsView = {
    ...assetsByTarget,
    ...(perpTarget && perpAssets ? { [perpTarget.id]: perpAssets } : {}),
    ...(deliveryTarget && deliveryAssets
      ? { [deliveryTarget.id]: deliveryAssets }
      : {}),
    ...(optionsTarget && optionsAssets ? { [optionsTarget.id]: optionsAssets } : {}),
    ...(spotTarget && spotAssets ? { [spotTarget.id]: spotAssets } : {}),
  };

  return {
    targets,
    perpTargets,
    perpTarget,
    setPerpTarget: setPerpId,
    optionsTargets,
    optionsTarget,
    setOptionsTarget: setOptionsId,
    deliveryTargets,
    deliveryTarget,
    setDeliveryTarget: setDeliveryId,
    spotTarget,
    assetsByTarget: assetsView,
    perpAssets,
    deliveryAssets,
    optionsAssets,
    spotAssets,
    spotBalances,
    transfers,
    positions,
    perpState,
    deliveryState: deliveryStateView,
    loading,
    refreshing,
    error,
    updatedAt,
    transfer,
    refresh,
  };
}
