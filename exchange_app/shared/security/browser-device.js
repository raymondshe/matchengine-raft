const databaseName = 'exchange.browser.devices.v1'
const keyStore = 'keys'
let opening

export function browserSigningContext() {
  return typeof location !== 'undefined' && (location.protocol === 'https:' || globalThis.isSecureContext === true)
}

function database() {
  if (!opening) {
    opening = new Promise((resolve, reject) => {
      if (!globalThis.crypto?.subtle || !globalThis.indexedDB)
        throw Error('请使用支持 Web Crypto 和 IndexedDB 的安全浏览器')
      const request = indexedDB.open(databaseName, 1)
      let blocked = false
      request.onblocked = () => {
        blocked = true
        reject(Error('设备密钥库正在更新，请关闭同一站点的旧页面后重试'))
      }
      request.onupgradeneeded = () => request.result.createObjectStore(keyStore)
      request.onerror = () => reject(Error('无法打开浏览器设备密钥库，请检查站点存储权限'))
      request.onsuccess = () => {
        const db = request.result
        if (blocked) { db.close(); return }
        db.onversionchange = () => { db.close(); opening = undefined }
        resolve(db)
      }
    }).catch(e => { opening = undefined; throw e })
  }
  return opening
}

// Private bodies and signed headers are only valid at the original URL.
export async function browserRequest(url, method, headers, body, timeout = 30000) {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeout)
  try {
    const response = await fetch(url, {
      method, headers, body, cache: 'no-store', credentials: 'omit', redirect: 'error', signal: controller.signal
    })
    const text = await response.text()
    let data = text
    if (text && response.headers.get('content-type')?.includes('json')) data = JSON.parse(text)
    return { statusCode: response.status, data }
  } catch (error) {
    if (error.name === 'SyntaxError') throw Error('平台回执格式无效，请核对原操作')
    throw Error(error.name === 'AbortError' ? '平台响应超时，请核对原操作' : '未能连接平台服务，请检查网络并重试')
  } finally {
    clearTimeout(timer)
  }
}

function validRecord(record) {
  return record?.sign?.type === 'private' && record.sign.extractable === false &&
    record.sign.algorithm?.name === 'ECDSA' && record.sign.algorithm.namedCurve === 'P-256' &&
    record.seal?.type === 'secret' && record.seal.extractable === false &&
    record.seal.algorithm?.name === 'AES-GCM' && record.seal.algorithm.length === 256 &&
    typeof record.publicKey === 'string' && record.publicKey.length === 124
}

function readOrInstall(db, scope, candidate) {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(keyStore, candidate ? 'readwrite' : 'readonly')
    const store = tx.objectStore(keyStore)
    const get = store.get(scope)
    let winner
    get.onsuccess = () => {
      if (validRecord(get.result)) winner = get.result
      else if (candidate) { winner = candidate; store.put(candidate, scope) }
    }
    tx.oncomplete = () => resolve(winner)
    tx.onabort = () => reject(Error('浏览器未能保存设备密钥，请检查站点存储权限'))
  })
}

const base64 = bytes => btoa(String.fromCharCode(...new Uint8Array(bytes)))
const unbase64 = text => Uint8Array.from(atob(text), c => c.charCodeAt(0))
const utf8 = value => new TextEncoder().encode(value)
const validToken = value => typeof value === 'string' && /^[a-f0-9-]{72}$/.test(value)

async function keysFor(scope) {
  const db = await database()
  const existing = await readOrInstall(db, scope)
  if (existing) return existing
  // Key generation is asynchronous and cannot run inside an IndexedDB
  // transaction. Re-read under a write transaction so two tabs elect one key.
  const [pair, seal] = await Promise.all([
    crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']),
    crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt'])
  ])
  const publicKey = base64(await crypto.subtle.exportKey('spki', pair.publicKey))
  return readOrInstall(db, scope, { sign: pair.privateKey, publicKey, seal })
}

// Web Crypto produces fixed-width r||s. The Rust and Android protocol uses
// ASN.1 DER with two minimally encoded positive integers.
export function derSignature(raw) {
  const bytes = new Uint8Array(raw)
  if (bytes.length !== 64) throw Error('浏览器设备签名格式无效')
  function integer(part) {
    let start = 0
    while (start < part.length - 1 && part[start] === 0) start++
    const value = part.subarray(start)
    const pad = (value[0] & 128) !== 0
    return [2, value.length + Number(pad), ...(pad ? [0] : []), ...value]
  }
  const r = integer(bytes.subarray(0, 32)), s = integer(bytes.subarray(32))
  return new Uint8Array([48, r.length + s.length, ...r, ...s])
}

export function browserDevice(scope) {
  let pending
  function keys() {
    pending ??= keysFor(scope).catch(error => { pending = undefined; throw error })
    return pending
  }
  const aad = () => utf8('exchange.browser.session.v1\n' + scope)
  return {
    async publicKey() { return (await keys()).publicKey },
    async sign(message) {
      const key = (await keys()).sign
      const raw = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key, utf8(message))
      return base64(derSignature(raw))
    },
    async seal(token) {
      if (!validToken(token)) throw Error('登录响应无效')
      const key = (await keys()).seal
      const iv = crypto.getRandomValues(new Uint8Array(12))
      const data = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: aad() }, key, utf8(token))
      return base64(iv) + '.' + base64(data)
    },
    async open(envelope) {
      if (typeof envelope !== 'string' || envelope.length !== 137 || envelope[16] !== '.') return ''
      const key = (await keys()).seal
      try {
        const iv = unbase64(envelope.slice(0, 16)), data = unbase64(envelope.slice(17))
        if (iv.length !== 12 || data.length !== 88) return ''
        const plain = await crypto.subtle.decrypt({ name: 'AES-GCM', iv, additionalData: aad() }, key, data)
        const value = new TextDecoder().decode(plain)
        return validToken(value) ? value : ''
      } catch { return '' }
    }
  }
}

// A stale logout/401 in one tab must not erase a newer login in another.
export function protectedSession(device, storage, slot) {
  let seen = '', revision = 0
  const stored = () => storage().getItem(slot) || ''
  return {
    slot,
    changed() { return stored() !== seen },
    async restore() {
      const turn = ++revision, value = stored()
      const token = value ? await device.open(value) : ''
      if (turn !== revision || stored() !== value) return null
      seen = value
      if (!token && value) { storage().removeItem(slot); seen = '' }
      return token
    },
    async save(token) {
      const turn = ++revision, before = stored(), value = await device.seal(token)
      if (turn !== revision || stored() !== before) throw Error('登录状态已变化，请重新确认')
      storage().setItem(slot, value)
      if (stored() !== value) throw Error('浏览器会话保存失败')
      seen = value
    },
    clear() {
      revision++
      const same = stored() === seen
      if (same) storage().removeItem(slot)
      seen = ''
      return same
    }
  }
}
