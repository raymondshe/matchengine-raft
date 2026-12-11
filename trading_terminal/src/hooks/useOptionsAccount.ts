// Selected-contract account read: spec, collateral/margin state and the
// replicated mark. The chain remains the live surface; this hook supplies the
// ticket/account strip and refreshes after a mutation.

import { useCallback, useEffect, useRef, useState } from "react";
import {
  getOptionContract,
  getOptionMark,
  getOptionState,
  type OptionContract,
  type OptionMark,
  type OptionStateView,
} from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
import type { DeskTarget } from "../lib/types";

const ACCOUNT_INTERVAL_MS = 1000;

export interface OptionsAccountState {
  contract: OptionContract | null;
  state: OptionStateView | null;
  mark: OptionMark | null;
  loading: boolean;
  warning: string | null;
  refresh: () => void;
}

export function useOptionsAccount(
  target: DeskTarget | null,
  userId: number,
  externalRevision = 0,
): OptionsAccountState {
  const [contract, setContract] = useState<OptionContract | null>(null);
  const [state, setState] = useState<OptionStateView | null>(null);
  const [mark, setMark] = useState<OptionMark | null>(null);
  const [loading, setLoading] = useState(true);
  const [warning, setWarning] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const generation = useRef(0);
  const busy = useRef(false);

  useEffect(() => {
    generation.current += 1;
    const request = generation.current;
    setContract(null);
    setState(null);
    setMark(null);
    setLoading(true);
    setWarning(null);
    if (!target) return;

    let cancelled = false;
    getOptionContract(target.id)
      .then((next) => {
        if (!cancelled && request === generation.current) setContract(next);
      })
      .catch((error) => {
        if (
          !cancelled &&
          request === generation.current &&
          !isTransientFeedError(error)
        ) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
      });

    const tick = async () => {
      if (busy.current || document.hidden) return;
      busy.current = true;
      try {
        const [nextState, nextMark] = await Promise.all([
          getOptionState(target.id, userId),
          getOptionMark(target.id).catch(() => null),
        ]);
        if (cancelled || request !== generation.current) return;
        setState(nextState.state);
        if (nextMark) setMark(nextMark);
        setWarning(null);
      } catch (error) {
        if (
          !cancelled &&
          request === generation.current &&
          !isTransientFeedError(error)
        ) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
      } finally {
        busy.current = false;
        if (!cancelled && request === generation.current) setLoading(false);
      }
    };

    void tick();
    const timer = setInterval(tick, ACCOUNT_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [target, userId, revision, externalRevision]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { contract, state, mark, loading, warning, refresh };
}
