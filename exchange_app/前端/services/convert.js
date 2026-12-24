import { newKey, platformApiOrigin, profile, request, token } from './platform.js'
import { checkConvertAck, validConvertIntent } from '../utils/convert.js'
const prefix = (owner) =>
  'exchange.convert.requests.v1/' +
  encodeURIComponent(platformApiOrigin) +
  '/' +
  encodeURIComponent(owner) +
  '/'
const path = (e) => prefix(e.owner) + e.nonce
export function pendingConversions(owner) {
  if (!owner) return []
  return (uni.getStorageInfoSync().keys || [])
    .filter((k) => k.startsWith(prefix(owner)))
    .flatMap((k) => {
      const e = uni.getStorageSync(k)
      return e?.owner === owner && typeof e.nonce === 'string' && k === path(e) && e.body?.kind ? [e] : []
    })
}
export function reserveConversion(owner, body, quote) {
  if (!token.value || profile.value?.user.id !== owner) throw Error('请在原账户确认兑换')
  if (!validConvertIntent(body)) throw Error('兑换条款无效，请重新核对')
  if (pendingConversions(owner).length) throw Error('请先核对上一次兑换请求')
  const record = {
    owner,
    nonce: newKey(),
    body,
    quote: quote ? { pair: quote.pair, pay: quote.pay, receive: quote.receive } : null
  }
  uni.setStorageSync(path(record), record)
  return record
}
export async function conversionRequest(entry, action) {
  const session = token.value
  if (!session || entry.owner !== profile.value?.user?.id) throw Error('请在原账户核对兑换')
  if (!['send', 'receipt', 'abandon'].includes(action) || !validConvertIntent(entry.body))
    throw Error('原兑换请求资料不完整，请从兑换记录核对')
  const execute = action === 'send'
  const data = await request(
    execute ? '/command' : '/convert/requests/' + action,
    'POST',
    entry.body,
    entry.nonce
  )
  if (session !== token.value || entry.owner !== profile.value?.user?.id)
    throw Error('登录设备已变化，请重新核对原请求')
  const state = execute ? 'posted' : data.status,
    item = execute ? data : data.item
  if (
    !execute &&
    (data.owner !== entry.owner ||
      data.operation !== entry.nonce ||
      !['posted', 'missing', 'abandoned'].includes(state))
  )
    throw Error('兑换回报与账户不一致')
  if (state === 'posted' && !checkConvertAck(item, entry)) throw Error('兑换回报与确认条款不一致')
  if (state !== 'missing') uni.removeStorageSync(path(entry))
  return { state, item }
}
