import {revokeAuthenticator} from '../../shared/security/authenticator.js'
import {authenticationRetry} from '../utils/authRetry.js'
import {venueSymbols} from '../utils/venueMarkets.js'
import { accountSnapshot, accountUpdate } from '../utils/accountUpdates.js'
import { chartPreferenceKey, preferredChartZone } from '../utils/chart.js'
import { validProtectionReceipt } from '../utils/accountProtection.js'
import { ref, shallowRef } from 'vue'
import { toast, stamp } from '../utils/format.js'
import { pendingFingerprint, privatePending } from '../utils/pending.js'
import { tradingJournal, isTradingRequest, tradeIntentKey, matchesTradingAck, checkTradingReceipt } from '../utils/tradingRequests.js'

import debugServer from '../config/debug-server.json'
// #ifdef APP-PLUS
import * as appleKeychain from '@/uni_modules/exchange-apple-device'
import { iosDevice } from './iosDevice.js'
// #endif
import { allowsLocalInstallation } from '../../shared/security/request-proof.js'
import { platformSigner, nativeDevice, deviceBody } from './deviceProof.js'
import { fetchStatement, storeStatement } from './statementFiles.js'
import { installationKey, deviceLabel } from './deviceIdentity.js'
import { appSystem, resetAndroidKeys } from './androidKeyStore.js'
// #ifdef H5
import { browserDevice, browserRequest, browserSigningContext, protectedSession } from '../../shared/security/browser-device.js'
import { canonicalBrowserPath } from '../../shared/security/request-proof.js'
import { browserImageBytes } from './c2cEvidence.js'
// #endif

let base = '/api'
// #ifdef APP-PLUS
base = import.meta.env.DEV
  ? 'http://' + debugServer.host + ':' + debugServer.port + '/api'
  : __EXCHANGE_RELEASE_API__
// #endif
// #ifdef H5
if (__EXCHANGE_REQUIRE_TLS__ && typeof location !== 'undefined' && location.protocol !== 'https:') base = ''
// #endif
base = base.replace(/\/$/, '')
export const platformApiOrigin = base
const tradeJournal = tradingJournal(base, {
  get: (k) => uni.getStorageSync(k),
  set: (k, v) => uni.setStorageSync(k, v),
  remove: (k) => uni.removeStorageSync(k)
})
export const tradeRequestRevision = ref(0)
export function pendingTradingRequests(owner) {
  return tradeJournal.visible(owner)
}
function finishTrading(entry) {
  tradeJournal.complete(entry)
  forgetCommand(entry.key, entry.nonce)
  tradeRequestRevision.value++
}
export function originalTradingRequest(body, nonce, zone) {
  const owner = profile.value?.user?.id
  return tradeJournal.reserve(
    owner,
    body,
    nonce,
    commandKey(body),
    zone || preferredChartZone(uni.getStorageSync(chartPreferenceKey))
  )
}
export async function reconcileTrading(entry, end = false) {
  const session = token.value
  if (!session || profile.value?.user?.id !== entry.owner) throw Error('请在原账户核对委托')
  const r = await request(
    '/orders/requests/' + (end ? 'abandon' : 'receipt'),
    'POST',
    entry.body,
    entry.nonce
  )
  if (token.value !== session || profile.value?.user?.id !== entry.owner) throw Error('当前账户会话已变化')
  const receipt = checkTradingReceipt(r, entry)
  if (receipt.status !== 'missing') finishTrading(entry)
  return receipt
}
const pendingKey = 'exchange.platform.pending.v2.' + base
const priorPending = uni.getStorageSync(pendingKey)
if (priorPending && Object.keys(priorPending).some((k) => !k.startsWith('sha256:')))
  uni.setStorageSync(pendingKey, privatePending(priorPending))
const modeKey = 'exchange.platform.mode.v1'
export const liveMode = ref(uni.getStorageSync(modeKey) !== 'practice')
let webDevice, webSession, appDevice
// #ifdef APP-PLUS
appDevice = nativeDevice(base, iosDevice(base, appleKeychain, uni, path => plus.io.convertLocalFileSystemURL(path)))
// #endif
// #ifdef H5
if (base && browserSigningContext()) {
  webDevice = browserDevice('customer:' + base)
  webSession = protectedSession(webDevice, () => localStorage, 'exchange.platform.session.webcrypto.v1.' + base)
}
// #endif
const signer = platformSigner(base, webDevice, appDevice)
const protectedStorage = webSession || appDevice
const installationSessionKey = 'exchange.platform.session.v2.' + base
export const token = ref(protectedStorage ? '' : uni.getStorageSync(installationSessionKey) || '')
export { venueSymbols } from '../utils/venueMarkets.js'
export const profile = shallowRef(null),
  syncError = ref(''),
  syncedAt = ref(0)
export const accountFeedStatus = ref('idle')
export const sessionRestoring = ref(!!protectedStorage)
export const signatureLabel = webDevice ? '浏览器设备密钥签名' : '设备密钥签名'
export const androidHardwareProblem = ref(false)
export function resetLocalAndroidDevice() {
  if (appSystem()!=='android' || !androidHardwareProblem.value) return
  clear()
  resetAndroidKeys(base)
  signer.reset()
  androidHardwareProblem.value=false
}
let restoreFailed = false
let restoreError = ''
function restoreProtectedSession() {
  sessionRestoring.value = true
  restoreFailed = false
  return Promise.resolve().then(async () => {
    uni.removeStorageSync(installationSessionKey)
    uni.removeStorageSync('exchange.device.v1.' + base)
    const restored = await protectedStorage.restore()
    if (restored !== null) token.value = restored
    if (syncError.value === restoreError) syncError.value = ''
    restoreError = ''
  }).catch(error => {
    restoreFailed = true
    restoreError = error.message
    syncError.value = restoreError
  }).finally(() => { sessionRestoring.value = false })
}
let sessionReady = protectedStorage ? restoreProtectedSession() : Promise.resolve()
export function resumeStoredSession() {
  if (restoreFailed && !token.value) sessionReady = restoreProtectedSession()
  return sessionReady
}
// #ifdef H5
if (webSession) window.addEventListener('storage', event => {
  if ((event.key === webSession.slot || event.key === null) && webSession.changed()) clear()
})
// #endif
export function applyAccountUpdate(message) {
  const result = accountUpdate(profile.value, message)
  if (result !== profile.value) profile.value = result
}
export const serverMode = ref('')
export const testLoginScope = ref('')
export const perpetualSource = ref('')
export const installationAccess = ref(protectedStorage ? 'ready' : base ? 'checking' : 'upgrade')
let chartDraft = null
export function stageChartDraft(selection) {
  if (!token.value || profile.value?.user?.id !== selection.owner) return ''
  const id = newKey()
  chartDraft = { id, selection, session: token.value }
  return id
}
export function takeChartDraft(id) {
  if (!id || chartDraft?.id !== id) return null
  const pending = chartDraft
  chartDraft = null
  return pending.session === token.value && pending.selection.owner === profile.value?.user?.id
    ? pending.selection
    : null
}
let healthRequest
function publicHealth() {
  healthRequest ??= request('/health').then(health => {
    if (!protectedStorage) {
      installationAccess.value = allowsLocalInstallation(health) ? 'ready' : 'upgrade'
      if (health.deviceSignatureRequired === true) {
        if (token.value) clear()
        uni.removeStorageSync('exchange.device.v1.' + base)
      }
    }
    return health
  }).catch(error => {
    if (!protectedStorage) installationAccess.value = base ? 'offline' : 'upgrade'
    throw error
  }).finally(() => { healthRequest = undefined })
  return healthRequest
}
export async function identifyServer() {
  try {
    const health = await publicHealth()
    serverMode.value = health.mode || 'platform'
    perpetualSource.value = health.perpetualSource || ''
    testLoginScope.value = /^[a-f0-9]{64}$/.test(health.testLoginScope) ? health.testLoginScope : ''
  } catch {
    testLoginScope.value = ''
    perpetualSource.value = ''
  }
}
let inflight = null
export function changeMode(live) {
  liveMode.value = live
  uni.setStorageSync(modeKey, live ? 'live' : 'practice')
  uni.reLaunch({ url: '/pages/main/main' })
}
function clear(expected = token.value) {
  if (token.value !== expected) return
  const stored = protectedStorage ? '' : uni.getStorageSync(installationSessionKey)
  chartDraft=null
  token.value = ''
  profile.value = null
  syncError.value = ''
  syncedAt.value = 0
  if (protectedStorage ? protectedStorage.clear(expected) : !stored || stored === expected) {
    if (!protectedStorage) uni.removeStorageSync(installationSessionKey)
    uni.removeStorageSync(pendingKey)
  }
  inflight = null
}
export async function signOut() {
  const session = token.value
  try {
    await request('/logout', 'POST')
  } finally {
    clear(session)
  }
}
export async function forgetThisDevice() {
  const session = token.value
  await request('/auth/device/forget', 'POST')
  clear(session)
}
export const protectionNotice = ref(null)
let protectionNoticeTimer
export async function protectAccount(form) {
  const session=token.value, owner=profile.value?.user?.id
  const data={...form,deviceLabel:deviceLabel()}
  let result
  try {
    result=await request('/auth/protection','POST',data)
  } catch(e) {
    if(e.status && e.status<500)throw e
    const { email, purpose, challenge, code }=data
    try { result=await request('/auth/protection/receipt','POST',{email,purpose,challenge,code}) }
    catch { throw Error('未收到操作回执，请用本次验证码再次核对') }
  }
  if(!validProtectionReceipt(result,form.purpose))throw Error('账户保护回执无效，请重新核对')
  if((!session && !token.value) || (owner===result.owner && (session===token.value || !token.value))) {
    // This short-lived notice survives the view change caused by revoking a
    // signed-in session. Financial details remain in the originating view.
    const {id,action,disabledMs,restoreAfterMs,restoredMs,outboundAfterMs}=result
    protectionNotice.value={id,action,disabledMs,restoreAfterMs,restoredMs,outboundAfterMs}
    clearTimeout(protectionNoticeTimer)
    protectionNoticeTimer=setTimeout(()=>{ protectionNotice.value=null },600000)
    if(session && session===token.value)clear(session)
  }
  return result
}
export async function changePassword(data) {
  const session = token.value, owner = profile.value?.user?.id
  if (!session || !owner) throw Error('请先登录本账户')
  const result = await request('/auth/password', 'POST', data)
  if (result?.ok !== true || result.owner !== owner) throw Error('请重新登录核对密码变更结果')
  if (session !== token.value) return false
  clear(session)
  return true
}
export async function finishAuthenticatorRemoval(action,data) {
  const session=token.value, owner=profile.value?.user?.id
  const result=await revokeAuthenticator(action,data,(path,body)=>request(path,'POST',body))
  if(!result?.owner || result.enabled!==false || !Number.isSafeInteger(result.outboundUntil))throw Error('请重新登录并核对验证器状态')
  if(owner===result.owner && session===token.value)clear(session)
  return result
}
export function request(path, method = 'GET', data, nonce) {
  return sendRequest(path, { method, data, nonce })
}
export async function saveStatement(item, owner) {
  const session = token.value
  const current = () => !!session && token.value === session && profile.value?.user?.id === owner
  if (!current() || item.state !== 'ready' || !/^[a-f0-9-]{36}$/.test(item.id) ||
      !/^exchange-(ledger|trades)-[0-9-]+-[a-f0-9-]{36}\.csv$/.test(item.filename)) throw Error('请重新打开本人已生成的账单')
  const local = await sendRequest('/statements/' + item.id + '/file', { method: 'GET', statement: true })
  try {
    if (!local.size || String(local.size) !== item.bytes) throw Error('账单下载不完整，请重新保存')
    let iosExport
    // #ifdef APP-PLUS
    iosExport = appleKeychain.exportStatement
    // #endif
    return await storeStatement(local, item.filename, current, iosExport)
  } finally { local.entry?.remove() }
}
export function protectionChat(access, { query='', data, nonce }={}) {
  return sendRequest('/auth/protection/help/messages'+query,{
    method:data?'POST':'GET',data,nonce,helpAccess:access
  })
}
export function uploadChatPhoto(path,filePath,nonce) {
  return sendRequest(path,{filePath,nonce})
}
export function uploadReceipt(seq, filePath) {
  return sendRequest('/c2c/reviews/' + seq + '/evidence', { filePath })
}
export function uploadFeedbackEvidence(appeal,filePath) {
  return sendRequest('/c2c/feedback/appeals/'+encodeURIComponent(appeal)+'/evidence', {filePath})
}
export function scanPaymentCode(channel,filePath){
  return sendRequest('/c2c/payment-methods/scan/'+encodeURIComponent(channel),{filePath})
}
export function scanWalletCode(filePath){
  return sendRequest('/wallets/pay/scan',{filePath})
}
async function sendRequest(path, { method, data, nonce, filePath, helpAccess, statement }) {
  if (!base) return Promise.reject(new Error('正式平台需通过 HTTPS 连接，请检查访问地址'))
  const t = path === '/health' ? '' : token.value
  await sessionReady
  const authenticating=['/register','/login','/auth/migrate','/auth/recover','/auth/protection','/auth/protection/receipt','/auth/authenticator/reset','/auth/authenticator/receipt'].includes(path) || path.startsWith('/auth/protection/help') ||
    (path === '/auth/challenge' && !['password','authenticator_enable','authenticator_remove'].includes(data?.purpose))
  const protectedRequest=t || authenticating || path.startsWith('/auth/')
  const signed = protectedRequest && (webDevice || appDevice)
  if (protectedRequest && !signed && !allowsLocalInstallation(await publicHealth()))
    throw Error('请通过 HTTPS 打开平台或更新 App，再使用密码和绑定邮箱验证当前设备')
  const device = protectedRequest && !signed ? await installationKey(base) : ''
  const verb = method || 'POST'
  let multipart = !!filePath
  // #ifdef H5
  if (signed && webDevice && filePath) {
    data = await browserImageBytes(filePath)
    multipart = false
  }
  if (signed && webDevice) path = canonicalBrowserPath(base, path)
  // #endif
  const payload = signed ? deviceBody(verb, data, multipart ? filePath : undefined, appDevice?.imageHash) : null
  if (signed) path=path.replace(/[^\x21-\x7e]+/gu,s=>encodeURIComponent(s))
  async function deliver(retry) {
    const proof = signed ? await signer.headers(verb,path,t,nonce,helpAccess,payload.hash) : {}
    if ((filePath && !t) || (path !== '/health' && t !== token.value)) throw Error('登录状态已变更，请重新确认')
    return new Promise((resolve, reject) => {
      const options = {
        url: base + path,
        timeout: 30000,
        header: {
          ...(!multipart ? { 'Content-Type': payload?.contentType || (data instanceof ArrayBuffer ? 'application/octet-stream' : 'application/json') } : {}),
          ...(t ? { Authorization: 'Bearer ' + t } : {}),
          ...(device ? { 'X-Device-Key': device } : {}),
          ...(helpAccess ? { 'X-Protection-Access':helpAccess } : {}),
          ...(nonce ? { 'Idempotency-Key': nonce } : {}),
          ...proof
        },
        success: (r) => {
          if (protectedRequest && t !== token.value) {
            const revokesOwnSession = ['/logout', '/auth/password', '/auth/device/forget', '/auth/protection', '/auth/protection/receipt', '/auth/authenticator/remove', '/auth/authenticator/reset','/auth/authenticator/receipt'].includes(path)
            if (!(revokesOwnSession && t && !token.value && r.statusCode >= 200 && r.statusCode < 300)) {
              if (statement) r.data?.entry?.remove()
              reject(Error('登录账户已变化，请在原账户核对结果'))
              return
            }
          }
          let payload = r.data
          if (filePath && typeof payload === 'string') {
            try { payload = JSON.parse(payload) } catch { payload = null }
          }
          if (signed && retry && r.statusCode===428 && payload?.code==='DEVICE_CHALLENGE_EXPIRED') {
            signer.reset()
            resolve(deliver(false))
            return
          }
          if (r.statusCode >= 200 && r.statusCode < 300) {
            if (filePath && typeof payload?.id !== 'string') reject(new Error('未收到有效的凭证回执，请重试'))
            else resolve(payload)
            return
          }
          if (r.statusCode === 401 && t && !authenticating && t === token.value) clear()
          const e = new Error(payload?.error || '服务请求失败')
          e.status = r.statusCode
          if (payload?.code==='ANDROID_HARDWARE_REQUIRED' && appSystem()==='android') {
            androidHardwareProblem.value=true
            if (t && t===token.value && !authenticating) clear(t)
          }
          e.authRetry = authenticationRetry(r.statusCode, payload)
          if(payload?.code==='TRADE_QUEUE_BUSY' && [429,503].includes(r.statusCode)){
            e.tradeBusy=true
            e.retryAfterMs=Number.isSafeInteger(payload.retryAfterMs) ? payload.retryAfterMs : 1000
          }
          reject(e)
        },
        fail: () => reject(new Error('未能连接平台服务，请检查网络并重试'))
      }
      if (statement) {
        fetchStatement(options.url, options.header).then(options.success).catch(reject)
        return
      }
      // #ifdef H5
      if (signed && webDevice) {
        browserRequest(options.url, verb, options.header, payload.body, options.timeout).then(options.success).catch(reject)
        return
      }
      // #endif
      if (multipart) uni.uploadFile({ ...options, filePath, name: 'receipt' })
      else uni.request({ ...options, method:verb, data:signed ? payload.body : data })
    })
  }
  return deliver(true)
}
export async function signIn(mode, data) {
  const s = await request('/' + mode, 'POST', {...data,deviceLabel:deviceLabel()})
  if(['verify_device','verify_authenticator'].includes(s.step))return s
  if(typeof s.token!=='string'||s.token.length!==72)throw Error('登录响应无效')
  clear()
  androidHardwareProblem.value=false
  protectionNotice.value=null
  if (protectedStorage) await protectedStorage.save(s.token)
  else uni.setStorageSync(installationSessionKey, s.token)
  token.value = s.token
  await refresh(false)
  if (!profile.value) throw new Error(syncError.value || '账户数据加载失败，请重试')
  return s
}
export async function refresh(fresh = true) {
  await sessionReady
  if (!token.value) return
  if (inflight) {
    const previous = inflight
    await previous
    if (!fresh || !token.value) return
    if (inflight && inflight !== previous) return inflight
  }
  const session = token.value
  const atRequestStart = profile.value
  const task = request('/me?positions=paged&c2c=paged&inbox=paged&tradingStream=1&c2cStream=1&riskStream=1&noticeStream=1')
    .then((r) => {
      if (session === token.value) {
        profile.value = accountSnapshot(profile.value, r, atRequestStart)
        serverMode.value = r.environment || (r.sandbox ? 'c2c-sandbox' : 'platform')
        syncedAt.value = Date.now()
        syncError.value = ''
      }
    })
    .catch((e) => {
      if (session === token.value) syncError.value = e.message
    })
  inflight = task
  try {
    await task
  } finally {
    if (inflight === task) inflight = null
  }
}
export function newKey() {
  return (
    Date.now().toString(36) +
    '-' +
    Math.random().toString(36).slice(2) +
    '-' +
    Math.random().toString(36).slice(2)
  )
}
function commandKey(data) {
  return pendingFingerprint(JSON.stringify([profile.value?.user?.id || '', data]))
}
export function pendingCommand(data) {
  const key = commandKey(data)
  const nonce = (uni.getStorageSync(pendingKey) || {})[key]
  return typeof nonce === 'string' ? {key,nonce} : null
}
export function forgetCommand(key, nonce) {
  const rows = uni.getStorageSync(pendingKey) || {}
  if (rows[key] !== nonce) return
  delete rows[key]
  uni.setStorageSync(pendingKey, rows)
}
export function rememberCommand(data, retryNonce) {
  if (!token.value) throw new Error('请先登录交易账户')
  const key = commandKey(data)
  const pending = uni.getStorageSync(pendingKey) || {}
  const nonce = retryNonce || pending[key] || newKey()
  pending[key] = nonce
  uni.setStorageSync(pendingKey, pending)
  return {key,nonce}
}
export async function command(data, retryNonce, chartZone) {
  const owner = profile.value?.user?.id,
    session = token.value
  const trading = isTradingRequest(data)
  const intent = trading ? tradeIntentKey(data) : ''
  const original = trading && tradeJournal.all(owner).find((e) => e.intent === intent)
  if (original && retryNonce !== original.nonce) {
    const e = Error('这笔委托还有待核对的原请求')
    e.commandNonce = original.nonce
    throw e
  }
  if (original && retryNonce && original.retryAt > Date.now()) {
    const e = Error('请等待原请求的重试间隔')
    e.tradeBusy = true
    e.retryAfterMs = original.retryAt - Date.now()
    e.commandNonce = original.nonce
    throw e
  }
  const { key, nonce } = original || rememberCommand(data, retryNonce)
  const entry = trading
    ? tradeJournal.reserve(
        owner,
        data,
        nonce,
        key,
        chartZone || preferredChartZone(uni.getStorageSync(chartPreferenceKey))
      )
    : null
  if (entry && !tradeJournal.sending(entry)) {
    const e = Error('原请求正在提交，请查询原回报')
    e.commandNonce = nonce
    throw e
  }
  try {
    const result = await request('/command', 'POST', data, nonce)
    if (entry) {
      if (!matchesTradingAck(data, result, owner)) throw Error('回报与原委托条款不一致，请查询原回报')
      if (session !== token.value || owner !== profile.value?.user?.id)
        throw Error('会话已变化，请在原账户核对委托')
      finishTrading(entry)
    } else forgetCommand(key, nonce)
    return result
  } catch (e) {
    if (entry) {
      if (e.tradeBusy) tradeJournal.backoff(entry, Date.now() + e.retryAfterMs)
      if (!e.tradeBusy && e.status >= 400 && e.status < 500 && e.status !== 401 && !original)
        finishTrading(entry)
      else e.commandNonce = nonce
    } else if (e.status >= 400 && e.status < 500 && !e.tradeBusy) forgetCommand(key, nonce)
    else e.commandNonce = nonce
    throw e
  } finally {
    if (entry) {
      tradeJournal.settled(entry)
      tradeRequestRevision.value++
    }
  }
}
export async function amendmentReceipt(body, nonce) {
  return lookupCommand('/orders/amendments/receipt', body, nonce)
}
export function conditionReceipt(body, nonce) {
  return lookupCommand('/spot/conditions/receipt', body, nonce)
}
export function merchantBusinessReceipt(body,nonce) {return lookupCommand('/c2c/merchant/business/receipt',body,nonce)}
export function positionExitReceipt(body, nonce) {
  return lookupCommand('/positions/exits/receipt', body, nonce)
}
export async function orderSubmission(body, nonce) {
  return lookupCommand('/orders/receipt', body, nonce)
}
async function lookupCommand(endpoint, body, nonce) {
  const session = token.value
  const owner = profile.value?.user?.id
  const key = commandKey(body)
  const receipt = await request(endpoint, 'POST', body, nonce)
  if (!session || token.value !== session || receipt.owner !== owner ||
      (['amend_order','spot_peg_amend'].includes(body.kind) && receipt.order !== body.id) || !('item' in receipt)) {
    throw Error('回报与当前委托不一致')
  }
  if (receipt.item) forgetCommand(key, nonce)
  return receipt.item
}
export function walletName(w) {
  if(venueSymbols.margin.some(s=>w==='margin:'+s))return w.slice(7)+' 逐仓'
  return (
    {
      spot: '现货账户',
      funding: '资金账户',
      withdrawal: '提币冻结',
      margin: '全部逐仓',
      futures: '合约账户',
      lending: '借贷池',
      merchant_bond: 'U 商履约保证金',
      earn: '活期赚币',
      earn_budget: '活期奖励专户',
      xlan_pool:'持币空投专户',
      launch_pool:'XLAN 奖励专户',
      convert_inventory: '闪兑库存'
    }[w] || w
  )
}
export function free(w, a) {
  return profile.value?.wallets.find((r) => r.wallet === w && r.asset === a)?.free || '0'
}
export function when(t) {
  return stamp(t * 1000)
}
export const stateName = (s) =>
  ({
    open: '挂单中',
    filled: '已完成',
    cancelled: '已取消',
    pending: '待付款',
    paid: '待放币',
    expired: '已过期',
    expired_in_match: '自成交保护到期',
    disputed: '申诉中',
    refunded: '已退回',
    settled: '已结算',
    liquidated: '已强平',
    closed: '已结束'
  })[s] || s
export async function runBusy(busy, fn) {
  if (busy.value) return false
  busy.value = true
  try {
    await fn()
    return true
  } catch (e) {
    toast(e.message)
    return false
  } finally {
    busy.value = false
  }
}
export function livePage(screen, options = {}) {
  const q = Object.entries({ screen, ...options })
    .map(([k, v]) => encodeURIComponent(k) + '=' + encodeURIComponent(v))
    .join('&')
  uni.navigateTo({ url: '/pages/platform/index?' + q })
}
export function contactReceipt(receipt) {
  const query = {receiptType:receipt.type, reference:receipt.id}
  if (receipt.type==='deposit') {
    query.network=receipt.network
    query.entry=String(receipt.index)
  }
  uni.navigateTo({url:'/pages/support/index?'+Object.entries(query).map(([k,v])=>k+'='+encodeURIComponent(v)).join('&')})
}
export async function supportCommand(body) {
  try { return await command(body) }
  catch (error) {
    if (!error.commandNonce) throw error
    const found = await lookupCommand('/tickets/submission',body,error.commandNonce)
    if (found) return found
    throw Error('尚未收到提交回执，可按原内容重试')
  }
}
export function contact(id = '') {
  uni.navigateTo({ url: '/pages/support/index' + (id ? '?id=' + encodeURIComponent(id) : '') })
}
const mapping = {
  'funds/index': 'funds',
  'account/index': 'account',
  'p2p/index': 'p2p',
  'margin/index': 'margin',
  'orders/index': 'orders',
  'services/index': 'services',
  'convert/index': 'convert',
  'earn/index': 'earn',
  'square/index': 'practice'
}
export function platformRoute(path, q = {}) {
  const screen = mapping[path]
  if (liveMode.value && screen === 'orders' && ['spot','futures'].includes(q.section))
    return { path:'platform/index', query:{...q, screen, section:'orders', mode:q.section} }
  return liveMode.value && screen ? { path: 'platform/index', query: { ...q, screen } } : null
}
