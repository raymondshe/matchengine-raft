// Draft editing helpers for the terminal header's trading user-id field.
// The header keeps the raw field text while focused so clear-and-retype,
// paste and select-all edits never get clamped to 0 mid-keystroke.

export function sanitizeUserIdInput(raw: string): string {
  return raw.replace(/[^0-9]/g, "");
}

export function parseUserIdInput(raw: string, fallback: number): number {
  const digits = sanitizeUserIdInput(raw);
  if (!digits) return fallback;
  const value = Number(digits);
  if (!Number.isFinite(value)) return fallback;
  return Math.max(0, Math.floor(value));
}
