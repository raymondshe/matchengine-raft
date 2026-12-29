# API-SPT-04 — Post-only / LIMIT_MAKER

Rests a native `post_only` order at the interior midpoint, checks the public
book `post_only` flag, rejects a crossing amend while preserving the original
terms/sequence, and proves cancel releases the hold. A crossing native post-only
and a crossing `/api/v3` `LIMIT_MAKER` reject with no fill, hold or working
order; a non-crossing `LIMIT_MAKER` rests and cancels.
