export function authenticationRetry(status, body) {
  if (status !== 429 || body?.code !== 'AUTH_RETRY_LATER') return null
  const { retryAfterMs, retryAtMs } = body
  if (!Number.isSafeInteger(retryAfterMs) || retryAfterMs < 1 ||
      !Number.isSafeInteger(retryAtMs) || retryAtMs < retryAfterMs) return null
  return { wait: retryAfterMs, at: retryAtMs }
}

export function secondsRemaining(deadline, now = Date.now()) {
  return Math.max(0, Math.ceil((deadline - now) / 1000))
}
