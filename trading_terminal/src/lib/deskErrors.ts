// Human-readable mapping for order-desk error envelopes.

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

function errorCode(error: unknown): string {
  const message = errorText(error).trim();
  if (
    error &&
    typeof error === "object" &&
    "body" in error
  ) {
    const body = (error as { body?: unknown }).body as
      | { error?: { message?: unknown; kind?: unknown } }
      | null
      | undefined;
    const bodyMessage = body?.error?.message;
    if (typeof bodyMessage === "string" && bodyMessage.trim() !== "") {
      return bodyMessage.trim();
    }
  }
  return message;
}

export function isTargetClosedError(error: unknown): boolean {
  const text = `${errorCode(error)} ${errorText(error)}`.toLowerCase();
  return text.includes("target_closed");
}

export function humanizeDeskError(error: unknown): string {
  if (isTargetClosedError(error)) {
    return "This market is temporarily closed for new orders. Existing orders can still be cancelled.";
  }
  return errorText(error);
}
