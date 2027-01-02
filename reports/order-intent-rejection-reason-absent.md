# Order intent status omits rejection reason and client order ID

## Summary

When a durable order intent ends in `state=rejected` / `status=REJECTED`, `GET
/api/v1/orders/{intent_id}` returns no rejection reason and no `client_order_id`.
The matching rejected event on `GET /api/v1/events` carries `reason` (for example
`amend_would_cross`) but not the client order ID, and a rejected submission never
receives an `engine_sequence`, so a client cannot correlate the reason back to the
order that was rejected.

## Evidence

Raw intent status observed for rejected perp order
`O-20270102-011600-001-001-25090` (`intent_id=7726012933873978049716`):

```json
{
  "schema_version": 3,
  "target": "btcusdt-perp",
  "product": "perpetual",
  "intent_id": "7726012933873978049716",
  "state": "rejected",
  "status": "REJECTED",
  "engine_sequence": null,
  "cancel_pending": false,
  "amend_pending": false,
  "submit": "done",
  "cancel": null,
  "amend": null,
  "client_order_id": "O-20270102-011600-001-001-25090"
}
```

There is no `reason`/`error` field. The corresponding rejected match event:

```json
{
  "event_id": {"log_index": 8522376, "ordinal": 0},
  "kind": "rejected",
  "order_sequence": 8536284,
  "side": "Sell",
  "counterparty_sequence": null,
  "price": "46745.97",
  "volume": "0.001",
  "quote_volume": "0",
  "volume_unit": "base",
  "taker_fee_asset": null,
  "maker_fee_asset": null,
  "taker_fee": "0",
  "maker_fee": "0",
  "error": [],
  "reason": "amend_would_cross"
}
```

It has no `client_order_id`; the rejected intent response has `engine_sequence:
null`. The public OpenAPI/order-status response model (`OrderStatusResponse` in
`order_system/src/state.rs`) likewise has no rejection-reason field.

## Impact

- Adapters polling a pending-submit intent see only `state=rejected` and must
  surface a generic `rejected` reason; actionable reasons such as `post_only`,
  `insufficient_balance`, price-band or risk-halt messages are lost for the order
  that produced the intent.
- Rejected submission events cannot be mapped back to the client order because
  the event has no client order ID and the intent has no engine sequence.
- Operators and automated recovery logic cannot distinguish a deterministic
  rejection (do not retry the same price/side) from a transient risk halt.

## Suggested fix

Expose the ledger/engine rejection reason on the intent status response (for
example `rejection_reason` or `error.kind`/`error.message`) and include either
`client_order_id` in rejected match events or `engine_sequence`/`client_order_id`
in the rejected intent response so clients can correlate the reason.
