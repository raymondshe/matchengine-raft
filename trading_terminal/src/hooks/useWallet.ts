// Wallet page state: spot balances, perp collateral, options collateral,
// bridge transfers and open perp positions for one user. The BFF is per
// target, so the page merges the spot/perp/options accounts into one overview
// while transfers route through the selected derivative targets.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { usePrivateAssets } from "./usePrivateAssets";
import { useLiveTab } from "./useLiveTab";
import { useNotifications } from "./useNotifications";
import * as desk from "../lib/desk";
import { mergeSpotBalances } from "../lib/transfers";
import type {
  DeskAssets,
  DeskBalance,
  DeskBackends,
  DeskPerpPosition,
  DeskState,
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
  spotTarget: DeskTarget | null;
  assetsByTarget: Record<string, DeskAssets | null>;
  perpAssets: DeskAssets | null;
  optionsAssets: DeskAssets | null;
  spotAssets: DeskAssets | null;
  /** Spot balances merged across every spot target (the ledger is shared). */
  spotBalances: DeskBalance[];
  transfers: DeskWalletTransfer[];
  positions: DeskPerpPosition[];
  perpState: DeskState | null;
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

const POLL_INTERVAL_MS = 3000;
/// A perp<->options route can return before the source leg reaches spot. The
/// BFF route is idempotent, so repeat with the same client id until the
/// destination leg is created.
const RESUME_ATTEMPTS = 5;
const RESUME_DELAY_MS = 1000;

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function useWallet(
  backends: DeskBackends | null,
  userId: number,
  activeTarget: string | null = null,
  activeAssets: DeskAssets | null = null,
): WalletSnapshot {
  const live = useLiveTab();
  const { notifyTransfer, notifyTransferResult } = useNotifications();
  const targets = useMemo(() => backends?.targets ?? [], [backends]);
  const perpTargets = useMemo(
    () => targets.filter((target) => target.product === "perpetual"),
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

  // The perp account moves on fills/funding/transfers; push it over the
  // private socket instead of polling `/demo/api/assets` every three seconds.
  // When the wallet's perp target is also the desk's active market, the desk
  // private socket already carries its balances; do not open a second one.
  const perpUsesDesk =
    Boolean(perpTarget && activeTarget === perpTarget.id && activeAssets);
  const perpPrivate = usePrivateAssets(
    perpTarget?.id ?? "",
    userId,
    Boolean(perpTarget) && !perpUsesDesk && live,
  );
  const perpPrivateReady =
    !perpUsesDesk && perpPrivate.connected && perpPrivate.assets !== null;
  const perpPrivatePending =
    !perpUsesDesk && perpPrivate.connecting && perpPrivate.assets === null;
  const perpPrivateReadyRef = useRef(perpPrivateReady);
  perpPrivateReadyRef.current = perpPrivateReady;
  const perpPrivatePendingRef = useRef(perpPrivatePending);
  perpPrivatePendingRef.current = perpPrivatePending;
  const perpPrivateHasDataRef = useRef(false);
  perpPrivateHasDataRef.current = perpPrivate.assets !== null;
  const perpPrivateGraceUntil = useRef(0);

  // A new perp target gets a short handshake window before the wallet falls
  // back to `/demo/api/assets`.
  useEffect(() => {
    perpPrivateGraceUntil.current = Date.now() + 2_000;
  }, [perpTarget?.id, userId]);

  const [optionsId, setOptionsId] = useState<string | null>(null);
  const optionsTarget = useMemo(() => {
    if (optionsTargets.length === 0) return null;
    return (
      optionsTargets.find((target) => target.id === optionsId) ??
      optionsTargets[0]
    );
  }, [optionsId, optionsTargets]);

  // Keep the selected derivative targets valid when the list arrives/changes.
  useEffect(() => {
    if (perpTarget && perpTarget.id !== perpId) setPerpId(perpTarget.id);
  }, [perpId, perpTarget]);
  useEffect(() => {
    if (optionsTarget && optionsTarget.id !== optionsId) {
      setOptionsId(optionsTarget.id);
    }
  }, [optionsId, optionsTarget]);

  const spotTarget = useMemo(() => {
    if (spotTargets.length === 0) return null;
    const base = perpTarget?.id.replace(/-perp$/, "");
    return (
      spotTargets.find((target) => target.id === base) ??
      (perpTarget
        ? spotTargets.find((target) => perpTarget.id.startsWith(target.id))
        : undefined) ??
      spotTargets[0]
    );
  }, [perpTarget, spotTargets]);

  const [assetsByTarget, setAssetsByTarget] = useState<
    Record<string, DeskAssets | null>
  >({});
  const [transfers, setTransfers] = useState<DeskWalletTransfer[]>([]);
  const [positions, setPositions] = useState<DeskPerpPosition[]>([]);
  const [perpState, setPerpState] = useState<DeskState | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [updatedAt, setUpdatedAt] = useState<number | null>(null);

  const generation = useRef(0);
  // A perp<->options route whose source leg has not reached spot yet keeps
  // its client id so a retry completes the same route instead of moving the
  // source funds twice.
  const pendingRoute = useRef<{
    key: string;
    clientId: string;
  } | null>(null);
  const transferStates = useRef(new Map<string, string>());

  const load = useCallback(async () => {
    if (!backends || !live) return;
    const run = ++generation.current;
    setRefreshing(true);
    try {
      // Only the spot pairs plus the selected perp/options accounts are
      // polled. The options cell can have dozens of contract targets that all
      // share one ledger account, so querying every target multiplied the
      // engine/Raft read load.
      const accounts = [...spotTargets, perpTarget, optionsTarget].filter(
        (target): target is DeskTarget => Boolean(target),
      );
      // The perp socket owns that account while it is connected; polling it
      // too would restore the duplicate `/demo/api/assets` request.
      const waitingForPerpSocket =
        perpPrivatePendingRef.current ||
        (!perpPrivateHasDataRef.current &&
          Date.now() < perpPrivateGraceUntil.current);
      const polledAccounts = accounts.filter(
        (target) =>
          !(
            (perpPrivateReadyRef.current || waitingForPerpSocket) &&
            target.id === perpTarget?.id
          ),
      );
      const [entries, nextTransfers] = await Promise.all([
        Promise.all(
          polledAccounts.map(async (target) => {
            const assets = await desk
              .getAssets(target.id, userId)
              .catch(() => null);
            return [target.id, assets] as const;
          }),
        ),
        desk.getWalletTransfers(userId, 64).catch(() => []),
      ]);
      let nextPositions: DeskPerpPosition[] = [];
      let nextState: DeskState | null = null;
      if (perpTarget) {
        nextState = await desk
          .getState(perpTarget.id, 1, userId)
          .catch(() => null);
        nextPositions = nextState?.perp?.positions ?? [];
      }
      if (run !== generation.current) return;
      const nextAssets: Record<string, DeskAssets | null> = {};
      for (const [id, assets] of entries) nextAssets[id] = assets;
      setAssetsByTarget(nextAssets);
      for (const entry of nextTransfers) {
        const previous = transferStates.current.get(entry.transfer_id);
        if (previous && previous !== entry.state) {
          notifyTransfer(entry, { userId, account: "wallet" });
        }
        transferStates.current.set(entry.transfer_id, entry.state);
      }
      setTransfers(nextTransfers);
      setPositions(nextPositions);
      setPerpState(nextState);
      setUpdatedAt(Date.now());
      setError(null);
    } catch (caught) {
      if (run === generation.current) {
        setError(caught instanceof Error ? caught.message : String(caught));
      }
    } finally {
      if (run === generation.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [
    backends,
    perpTarget,
    perpUsesDesk,
    live,
    notifyTransfer,
    spotTargets,
    spotTarget,
    optionsTarget,
    userId,
  ]);

  // Immediately clear one user's wallet data when the selected user changes;
  // stale in-flight loads are dropped by the generation check above.
  useEffect(() => {
    generation.current += 1;
    setAssetsByTarget({});
    setTransfers([]);
    setPositions([]);
    setPerpState(null);
    setUpdatedAt(null);
    setError(null);
    setLoading(true);
    setRefreshing(false);
    pendingRoute.current = null;
    transferStates.current.clear();
  }, [userId]);

  // The spot ledger is account-wide, so a page that only reads the GBP/USD
  // target would miss USDT held for the perp. Merge every spot pair and show
  // each asset once.
  const spotBalances = useMemo(
    () =>
      mergeSpotBalances(
        assetsByTarget,
        spotTargets.map((target) => target.id),
      ) as DeskBalance[],
    [assetsByTarget, spotTargets],
  );

  useEffect(() => {
    void load();
    const timer = setInterval(() => void load(), POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [load]);

  const transfer = useCallback(
    async (from: DeskTransferAccount, to: DeskTransferAccount, amount: string) => {
      const key = `${from}:${to}:${amount}`;
      const clientTransferId =
        pendingRoute.current?.key === key
          ? pendingRoute.current.clientId
          : desk.newClientId();
      let result = await desk.walletTransfer({
        user_id: userId,
        from,
        to,
        amount,
        client_transfer_id: clientTransferId,
      });
      for (
        let attempt = 0;
        result.resume && attempt < RESUME_ATTEMPTS;
        attempt += 1
      ) {
        await delay(RESUME_DELAY_MS);
        result = await desk.walletTransfer({
          user_id: userId,
          from,
          to,
          amount,
          client_transfer_id: clientTransferId,
        });
      }
      pendingRoute.current = result.resume
        ? { key, clientId: clientTransferId }
        : null;
      notifyTransferResult(result, { userId, account: "wallet" });
      await load();
      return result;
    },
    [load, userId, notifyTransferResult],
  );

  return {
    targets,
    perpTargets,
    perpTarget,
    setPerpTarget: setPerpId,
    optionsTargets,
    optionsTarget,
    setOptionsTarget: setOptionsId,
    spotTarget,
    assetsByTarget,
    perpAssets: perpTarget
      ? perpUsesDesk
        ? activeAssets
        : perpPrivate.connected
          ? perpPrivate.assets ?? assetsByTarget[perpTarget.id] ?? null
          : assetsByTarget[perpTarget.id] ?? perpPrivate.assets ?? null
      : null,
    optionsAssets: optionsTarget
      ? assetsByTarget[optionsTarget.id] ?? null
      : null,
    spotAssets: spotTarget ? assetsByTarget[spotTarget.id] ?? null : null,
    spotBalances,
    transfers,
    positions,
    perpState,
    loading,
    refreshing,
    error,
    updatedAt,
    transfer,
    refresh: () => void load(),
  };
}
