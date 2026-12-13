// Selected-contract spec. Account, margin, positions and orders come from the
// ledger-wide overview (pushed by the private stream); mark/IV/Greeks come from
// the public `optionMarkPrice` stream. This hook only resolves the contract
// terms for the ticket.

import { useCallback, useEffect, useRef, useState } from "react";
import { getOptionContract, type OptionContract } from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
import type { DeskTarget } from "../lib/types";

export interface OptionsAccountState {
  contract: OptionContract | null;
  loading: boolean;
  warning: string | null;
  refresh: () => void;
}

export function useOptionsAccount(target: DeskTarget | null): OptionsAccountState {
  const [contract, setContract] = useState<OptionContract | null>(null);
  const [loading, setLoading] = useState(true);
  const [warning, setWarning] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const generation = useRef(0);

  useEffect(() => {
    generation.current += 1;
    const request = generation.current;
    setContract(null);
    setLoading(true);
    setWarning(null);
    if (!target) return;

    let cancelled = false;
    getOptionContract(target.id)
      .then((next) => {
        if (cancelled || request !== generation.current) return;
        setContract(next);
        setLoading(false);
      })
      .catch((error) => {
        if (cancelled || request !== generation.current) return;
        if (!isTransientFeedError(error)) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
        setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [target, revision]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { contract, loading, warning, refresh };
}
