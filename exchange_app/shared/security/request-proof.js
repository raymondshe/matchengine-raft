export function proofText(hash, nonce, method, path, token, requestId, supportAccess, bodyHash) {
  return [
    'exchange-device-proof-v1', nonce, method, path, hash(token ? 'Bearer ' + token : ''),
    hash(requestId || ''), hash(supportAccess || ''), bodyHash
  ].join('\n')
}

// A signer owns one pool for one backend and installation. Concurrent requests
// share issuance, but never a nonce. Dropping an expired pool also drops any
// refill still pending for that pool.
export function createRequestSigner(device, issue, hash) {
  let pool
  async function next(key) {
    if (pool?.key !== key) pool = { key, items: [], until: 0, pending: null }
    const current = pool
    for (;;) {
      if (Date.now() < current.until && current.items.length) return current.items.pop()
      if (!current.pending) {
        const started = Date.now()
        current.pending = issue(key).then(({ statusCode, data }) => {
          if (statusCode === 404 || statusCode === 405) throw Error('当前后端尚未提供设备签名验证')
          const list = data?.nonces
          if (statusCode !== 200 || data?.lifetimeSeconds !== 60 || !Array.isArray(list) ||
              list.length !== 8 || new Set(list).size !== 8 ||
              !list.every(n => typeof n === 'string' && /^[a-f0-9]{48}$/.test(n)))
            throw Error(data?.error || '平台未能签发有效的设备挑战')
          current.items = list.slice()
          current.until = started + 50000
        }).finally(() => { current.pending = null })
      }
      await current.pending
    }
  }
  return {
    reset() { pool = undefined },
    async headers(method, path, token, requestId, supportAccess, bodyHash) {
      const key = await device.publicKey()
      const nonce = await next(key)
      const text = proofText(hash, nonce, method, path, token, requestId, supportAccess, bodyHash)
      const headers = {
        'X-Device-Public-Key': key, 'X-Device-Challenge': nonce,
        'X-Device-Content-SHA256': bodyHash, 'X-Device-Signature': await device.sign(text)
      }
      const extra = await device.hardwareSignatures?.(text)
      if (extra?.length) headers['X-Device-Hardware-Signature'] = extra.join(',')
      return headers
    }
  }
}

export function canonicalBrowserPath(base, path) {
  const root = new URL(base, location.href)
  if (!path.startsWith('/') || path.includes('#')) throw Error('平台请求路径无效')
  const target = new URL(root.href + path)
  const prefix = root.pathname.replace(/\/$/, '')
  if (target.origin !== root.origin || !target.pathname.startsWith(prefix + '/'))
    throw Error('平台请求路径无效')
  return target.pathname.slice(prefix.length) + target.search
}

export function allowsLocalInstallation(health) {
  if (health?.service !== 'exchange' || health.status !== 'ok' ||
      (health.deviceSignatureRequired !== undefined && health.deviceSignatureRequired !== false)) return false
  return (health.mode === 'platform' && /^[a-f0-9]{64}$/.test(health.testLoginScope || '')) ||
    ['c2c-sandbox', 'tron-lab', 'btc-regtest', 'sol-lab'].includes(health.mode)
}
