// Pending order projection and intent polling rules for async ledger writes.
//
// A 202 response means the durable intent exists but the dispatcher has not
// written the engine yet. The terminal shows an optimistic row from the POST
// body and polls the intent until it is bound/terminal, then asks for one
// authoritative state snapshot.

import type {
  DeskOrderStatus,
  DeskWriteResult,
  OrderType,
  PlaceBody,
  Side,
  Tif,
  VolumeUnit,
} from "./types";

export interface PendingDeskOrder {
  intentId: string;
  target: string;
  userId: number;
  side: Side;
  type: OrderType;
  tif: Tif | "";
  price: string;
  volume: string;
  volumeUnit: VolumeUnit;
  status: string;
  createdAt: number;
  message: string;
}

export function pendingOrderFromResponse(
  body: Omit<PlaceBody, "user_id" | "target">,
  response: DeskWriteResult,
  target: string,
  userId: number,
  now = Date.now(),
): PendingDeskOrder | null {
  const intentId = response.intent_id?.trim();
  if (!intentId) return null;
  const state = (response.state ?? "pending_submit").toLowerCase();
  const pending = !response.sequence || state.startsWith("pending");
  if (!pending) return null;
  return {
    intentId,
    target,
    userId,
    side: body.side,
    type: body.type,
    tif: body.tif ?? "",
    price: body.price ?? "0",
    volume: body.volume,
    volumeUnit: body.volume_unit,
    status: response.state ?? "pending_submit",
    createdAt: now,
    message: response.message ?? "waiting for the dispatcher to bind the intent",
  };
}

export function intentStatusResolved(status: DeskOrderStatus): boolean {
  if (status.cancel_pending || status.amend_pending) return true;
  if (status.engine_sequence !== null && status.engine_sequence !== undefined) return true;
  return !status.state.toLowerCase().startsWith("pending");
}

export function pendingRowKey(entry: Pick<PendingDeskOrder, "target" | "userId" | "intentId">): string {
  return `${entry.target}:${entry.userId}:${entry.intentId}`;
}

export function removePendingOrder(
  current: PendingDeskOrder[],
  target: string,
  userId: number,
  intentId: string,
): PendingDeskOrder[] {
  return current.filter(
    (entry) =>
      !(
        entry.target === target &&
        entry.userId === userId &&
        entry.intentId === intentId
      ),
  );
}
