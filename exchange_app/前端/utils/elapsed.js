let androidClock

export function elapsed() {
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') return performance.now()
  // #ifdef APP-PLUS
  if (typeof plus !== 'undefined' && plus.os?.name === 'Android') {
    try {
      androidClock ||= plus.android.importClass('android.os.SystemClock')
      return Number(androidClock.elapsedRealtime())
    } catch {}
  }
  // #endif
  return Date.now()
}
