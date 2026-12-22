// Debounced freeze preview for the ticket, ported from the order desk's
// `scheduleTicketPreview`/`refreshTicketPreview` (250 ms debounce + a
// sequence guard so a slow response cannot overwrite a newer one).

import { useEffect, useRef, useState } from "react";
import * as desk from "../lib/desk";
import type { DeliveryEstimate, PlaceBody } from "../lib/types";

export interface FreezePreviewState {
  loading: boolean;
  error: string | null;
  freeze: {
    amount: string;
    asset: string;
    role: string;
    basis: string;
    fee_rate: string;
    reference_price: string;
  } | null;
  maker: boolean;
  perpetual: {
    leverage: number;
    position: string;
    notional: string;
    initial_margin: string;
    fee: { amount: string; asset: string };
    buffer: string;
  } | null;
  delivery: DeliveryEstimate | null;
}

const EMPTY: FreezePreviewState = {
  loading: false,
  error: null,
  freeze: null,
  maker: false,
  perpetual: null,
  delivery: null,
};

export function useFreezePreview(body: PlaceBody | null, enabled: boolean): FreezePreviewState {
  const [preview, setPreview] = useState<FreezePreviewState>(EMPTY);
  const seq = useRef(0);

  useEffect(() => {
    if (!body || !enabled) {
      // Invalidate any in-flight response so it cannot repopulate a disabled
      // preview when it finally resolves.
      seq.current += 1;
      setPreview(EMPTY);
      return;
    }
    const timer = setTimeout(async () => {
      const id = ++seq.current;
      setPreview((previous) => ({ ...previous, loading: true, error: null }));
      try {
        const response = await desk.freezePreview(body);
        if (id !== seq.current) return;
        const economics = response.economics;
        if (!economics || (!economics.freeze && !economics.perpetual && !economics.delivery)) {
          setPreview({
            loading: false,
            error: response.reason ?? "No estimate available.",
            freeze: null,
            maker: false,
            perpetual: null,
            delivery: null,
          });
          return;
        }
        setPreview({
          loading: false,
          error: null,
          freeze: economics.freeze ?? null,
          maker: Boolean(economics.maker),
          perpetual: economics.perpetual ?? null,
          delivery: economics.delivery ?? null,
        });
      } catch (error) {
        if (id !== seq.current) return;
        setPreview({
          loading: false,
          error: error instanceof Error ? error.message : String(error),
          freeze: null,
          maker: false,
          perpetual: null,
          delivery: null,
        });
      }
    }, 250);
    return () => clearTimeout(timer);
  }, [body, enabled]);

  return preview;
}
