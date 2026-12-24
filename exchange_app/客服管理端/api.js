import { beijingTime } from './ui.js'
import { browserDevice, browserRequest, browserSigningContext, protectedSession } from '../shared/security/browser-device.js'
import { allowsLocalInstallation, canonicalBrowserPath, createRequestSigner } from '../shared/security/request-proof.js'
const key = 'exchange.staff.token'
const pendingStore = 'exchange.staff.pending'
const fingerprint = (s) => 'sha256:' + globalThis.sha256(s)
const previous = JSON.parse(sessionStorage.getItem(pendingStore) || '{}')
if (Object.keys(previous).some((k) => !k.startsWith('sha256:'))) {
  sessionStorage.setItem(
    pendingStore,
    JSON.stringify(
      Object.fromEntries(
        Object.entries(previous).map(([k, v]) => [k.startsWith('sha256:') ? k : fingerprint(k), v])
      )
    )
  )
}
function deviceKey() {
  const slot='exchange.staff.device.v1',stored=localStorage.getItem(slot)
  if (/^[a-f0-9]{64}$/.test(stored||'')) return stored
  const key=Array.from(crypto.getRandomValues(new Uint8Array(32)),n=>n.toString(16).padStart(2,'0')).join('')
  localStorage.setItem(slot,key)
  return key
}
const browser = browserSigningContext() ? browserDevice('staff:/api') : null
const box = browser && protectedSession(browser, () => sessionStorage, 'exchange.staff.session.webcrypto.v1')
let memoryToken = ''
export const staffSessionReady = box ? Promise.resolve().then(async () => {
  sessionStorage.removeItem(key)
  localStorage.removeItem('exchange.staff.device.v1')
  memoryToken = (await box.restore()) || ''
}).catch(() => { memoryToken = '' }) : Promise.resolve()
export const session = () => box ? memoryToken : sessionStorage.getItem(key) || ''

export function setToken(token) {
  if (!token || token !== session()) sessionStorage.removeItem(pendingStore)
  if (!box) {
    if (token) sessionStorage.setItem(key, token)
    else sessionStorage.removeItem(key)
    return
  }
  if (!token) {
    memoryToken = ''
    box.clear()
    return
  }
  return box.save(token).then(() => { memoryToken = token })
}

let healthRequest
function health() {
  healthRequest ??= browserRequest('/api/health', 'GET', {}, undefined, 8000)
    .then(({ statusCode, data }) => {
      if (statusCode !== 200 || typeof data?.mode !== 'string') throw Error('无法连接工作台服务')
      return data
    }).finally(() => { healthRequest = undefined })
  return healthRequest
}
export async function requireStaffTransport() {
  if (location.protocol === 'https:') return
  if (location.protocol === 'http:') {
    const status = await health()
    if (allowsLocalInstallation(status)) return
    if (!box && status.deviceSignatureRequired === true) {
      localStorage.removeItem('exchange.staff.device.v1')
      if (session()) {
        setToken('')
        dispatchEvent(new Event('staff-logout'))
      }
    }
  }
  throw Error('请通过 HTTPS 打开正式交易运营工作台')
}

const signer = browser && createRequestSigner(browser, publicKey =>
  browserRequest('/api/auth/device-challenges', 'POST', { 'Content-Type': 'application/json' },
    JSON.stringify({ publicKey }), 8000), value => globalThis.sha256(value))

export async function api(path, method = 'GET', body = null, nonce = '') {
  if (path === '/health' && method === 'GET') return health()
  const token = session()
  await requireStaffTransport()
  await staffSessionReady
  if (token !== session()) throw Error('工作台会话已切换，请重新核对')
  const image = body instanceof ArrayBuffer
  const text = image ? body : body == null ? undefined : JSON.stringify(body)
  path = canonicalBrowserPath('/api', path)
  const bodyHash = signer ? globalThis.sha256(text || '') : ''
  async function deliver(retry) {
    const proof = signer ? await signer.headers(method, path, token, nonce, '', bodyHash) : { 'X-Device-Key': deviceKey() }
    if (token !== session()) throw Error('工作台会话已切换，请重新核对')
    const { statusCode, data: result } = await browserRequest('/api' + path, method, {
      ...proof, ...(token ? { Authorization: 'Bearer ' + token } : {}),
      ...(text === undefined ? {} : { 'Content-Type': image ? 'application/octet-stream' : 'application/json' }),
      ...(nonce ? { 'Idempotency-Key': nonce } : {})
    }, text)
    if (token !== session()) throw Error('工作台会话已切换，请重新核对')
    if (statusCode >= 200 && statusCode < 300) return result
    if (signer && retry && statusCode === 428 && result.code === 'DEVICE_CHALLENGE_EXPIRED') {
      signer.reset()
      return deliver(false)
    }
    const authFlow = ['/login','/auth/migrate','/auth/recover','/auth/authenticator/reset','/auth/authenticator/receipt'].includes(path) || (path === '/auth/challenge' && !['password','authenticator_enable','authenticator_remove'].includes(body?.purpose))
    if (statusCode === 401 && token && !authFlow) {
      setToken('')
      dispatchEvent(new Event('staff-logout'))
    }
    const e = new Error(result.error || '服务请求失败')
    e.status = statusCode
    e.code = result.code
    if (statusCode === 429 && result.code === 'AUTH_RETRY_LATER' &&
        Number.isSafeInteger(result.retryAfterMs) && result.retryAfterMs > 0 &&
        Number.isSafeInteger(result.retryAtMs) && result.retryAtMs >= result.retryAfterMs) {
      e.authRetryMs = result.retryAfterMs
      e.message += '。可重试时间 ' + beijingTime(result.retryAtMs)
    }
    throw e
  }
  return deliver(true)
}
export async function act(body, chatOwner) {
  const scope=session()
  const storage = pendingStore,
    key = fingerprint(JSON.stringify(body.kind==='set_vip_program'?{...body,verification:undefined}:body))
  const pending = JSON.parse(sessionStorage.getItem(storage) || '{}')
  const nonce =
    pending[key] ||
    Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join(
      ''
    )
  pending[key] = nonce
  sessionStorage.setItem(storage, JSON.stringify(pending))
  const remove = () => {
    const p = JSON.parse(sessionStorage.getItem(storage) || '{}')
    if(p[key]!==nonce || session()!==scope)return
    delete p[key]
    sessionStorage.setItem(storage, JSON.stringify(p))
  }
  try {
    const r = await api('/command', 'POST', body, nonce)
    remove()
    return r
  } catch (e) {
    if (e.status >= 400 && e.status < 500 && e.code !== 'DEVICE_CHALLENGE_EXPIRED') remove()
    else if(chatOwner && ['message','support_return'].includes(body.kind) && session()===scope){
      const receipt=await api('/tickets/submission','POST',body,nonce)
      if(session()===scope && receipt.owner===chatOwner && receipt.item){remove();return receipt.item}
    }
    throw e
  }
}
