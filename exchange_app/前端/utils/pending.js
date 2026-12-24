import sha256 from 'js-sha256'

export const pendingFingerprint = (serialized) => 'sha256:' + sha256(serialized)

// Older clients stored full request bodies as object keys. Preserve their retry
// identifiers while removing order notes, payment details and messages from storage.
export function privatePending(value) {
  const entries = {}
  for (const [key, nonce] of Object.entries(value || {})) {
    if (typeof nonce === 'string')
      entries[key.startsWith('sha256:') ? key : pendingFingerprint(key)] = nonce
  }
  return entries
}
