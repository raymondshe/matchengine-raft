// Wallet page state: spot balances, perp collateral, bridge transfers and open
// perp positions for one user. The BFF is per target, so the page merges every
// configured target into one account overview while the transfer card uses the
// selected perpetual target.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import * as desk from "../lib/desk";
import type {
  DeskAssets,
  DeskBackends,
  DeskPerpPosition,
  DeskState,
  DeskTarget,
  DeskWalletTransfer,
  DeskWalletTransferResult,
} from "../lib/types";

export interface WalletSnapshot {
  targets: DeskTarget[];
  perpTargets: DeskTarget[];
  perpTarget: DeskTarget | null;
  setPerpTarget: (id: string) => void;
  spotTarget: DeskTarget | null;
  assetsByTarget: Record<string, DeskAssets | null>;
  perpAssets: DeskAssets | null;
  spotAssets: DeskAssets | null;
  transfers: DeskWalletTransfer[];
  positions: DeskPerpPosition[];
  perpState: DeskState | null;
  loading: boolean;
  refreshing: boolean;
  error: string | null;
  updatedAt: number | null;
  transfer: (
    direction: "deposit" | "withdraw",
    amount: string,
  ) => Promise<DeskWalletTransferResult>;
  refresh: () => void;
}

const POLL_INTERVAL_MS = 3000;

export function useWallet(
  backends: DeskBackends | null,
  userId: number,
): WalletSnapshot {
  const targets = useMemo(() => backends?.targets ?? [], [backends]);
  const perpTargets = useMemo(
    () => targets.filter((target) => target.product === "perpetual"),
    [targets],
  );
  const spotTargets = useMemo(
    () => targets.filter((target) => target.product !== "perpetual"),
    [targets],
  );

  const [perpId, setPerpId] = useState<string | null>(null);
  const perpTarget = useMemo(() => {
    if (perpTargets.length === 0) return null;
    return perpTargets.find((target) => target.id === perpId) ?? perpTargets[0];
  }, [perpId, perpTargets]);

  // Keep the selected perp target valid when the target list arrives/changes.
  useEffect(() => {
    if (perpTarget && perpTarget.id !== perpId) setPerpId(perpTarget.id);
  }, [perpId, perpTarget]);

  const spotTarget = useMemo(() => {
    if (!perpTarget) return spotTargets[0] ?? null;
    const base = perpTarget.id.replace(/-perp$/, "");
    return (
      spotTargets.find((target) => target.id === base) ??
      spotTargets.find((target) => perpTarget.id.startsWith(target.id)) ??
      spotTargets[0] ??
      null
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
  const inFlight = useRef(false);

  const load = useCallback(async () => {
    if (!backends) return;
    if (inFlight.current) return;
    const run = ++generation.current;
    inFlight.current = true;
    setRefreshing(true);
    try {
      const entries = await Promise.all(
        targets.map(async (target) => {
          const assets = await desk.getAssets(target.id, userId).catch(() => null);
          return [target.id, assets] as const;
        }),
      );
      let nextTransfers: DeskWalletTransfer[] = [];
      let nextPositions: DeskPerpPosition[] = [];
      let nextState: DeskState | null = null;
      if (perpTarget) {
        [nextTransfers, nextPositions, nextState] = await Promise.all([
          desk.getWalletTransfers(perpTarget.id, userId, 64).catch(() => []),
          desk.getPerpPositions(perpTarget.id, userId).catch(() => []),
          desk.getState(perpTarget.id, 1, userId).catch(() => null),
        ]);
      }
      if (run !== generation.current) return;
      const nextAssets: Record<string, DeskAssets | null> = {};
      for (const [id, assets] of entries) nextAssets[id] = assets;
      nextTransfers = [...nextTransfers].sort(
        (left, right) => right.created_ms - left.created_ms,
      );
      setAssetsByTarget(nextAssets);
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
      inFlight.current = false;
    }
  }, [backends, targets, perpTarget, userId]);

  useEffect(() => {
    void load();
    const timer = setInterval(() => void load(), POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [load]);

  const transfer = useCallback(
    async (direction: "deposit" | "withdraw", amount: string) => {
      if (!perpTarget) {
        throw new Error("no perpetual target is configured");
      }
      const result = await desk.walletTransfer({
        user_id: userId,
        target: perpTarget.id,
        direction,
        amount,
        client_transfer_id: desk.newClientId(),
      });
      await load();
      return result;
    },
    [load, perpTarget, userId],
  );

  return {
    targets,
    perpTargets,
    perpTarget,
    setPerpTarget: setPerpId,
    spotTarget,
    assetsByTarget,
    perpAssets: perpTarget ? assetsByTarget[perpTarget.id] ?? null : null,
    spotAssets: spotTarget ? assetsByTarget[spotTarget.id] ?? null : null,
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
