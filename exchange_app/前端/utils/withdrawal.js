import Decimal from 'decimal.js'
import sha256 from 'js-sha256'
import { bech32, bech32m } from 'bech32'
const Amount = Decimal.clone({ precision: 48 })
export const withdrawalStates = {
  review: '待审核',
  sign: '待托管签名',
  broadcast: '等待链上确认',
  done: '已到账',
  refunded: '已退回',
  cancelled: '已撤销',
  declined: '审核退回'
}
export const payoutNetwork = { ERC20: 'Ethereum (ERC20)', TRC20: 'TRON (TRC20)', BSC: 'BNB Smart Chain', BTC: 'Bitcoin', SOL: 'Solana' }
export function matchesWithdrawalReceipt(item, owner, terms) {
  if (!owner || !terms || typeof terms.address !== 'string' || item?.owner !== owner ||
      !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(item.id) ||
      (terms.id && item.id !== terms.id) ||
      !(item.state === 'verify' || Object.prototype.hasOwnProperty.call(withdrawalStates,item.state))) return false
  const address = ['ERC20','BSC'].includes(terms.network) ? terms.address.toLowerCase() : terms.address
  return item.address === address && ['asset','network','amount','fee','total'].every(k => item[k] === terms[k])
}
function base58Bytes(value, width) {
  const alphabet = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
  const bytes = new Uint8Array(width)
  for (const ch of value) {
    let carry = alphabet.indexOf(ch)
    if (carry < 0) return null
    for (let i = bytes.length - 1; i >= 0; i--) {
      carry += bytes[i] * 58
      bytes[i] = carry & 255
      carry >>>= 8
    }
    if (carry) return null
  }
  if (value.match(/^1*/)[0].length !== bytes.findIndex((b) => b !== 0)) return null
  return bytes
}
function base58Payload(value) {
  if (value.length < 25 || value.length > 35) return null
  const bytes = base58Bytes(value, 25)
  if (!bytes) return null
  const check = sha256.array(sha256.array(bytes.subarray(0, 21)))
  return bytes.subarray(21).every((b, i) => b === check[i]) ? bytes.subarray(0, 21) : null
}
function bitcoinAddress(value, regtest) {
  const hrp = regtest ? 'bcrt' : 'bc'
  if (value.toLowerCase().startsWith(hrp + '1')) {
    for (const [codec, version] of [[bech32, 0], [bech32m, 1]]) {
      try {
        const { prefix, words } = codec.decode(value)
        const size = codec.fromWords(words.slice(1)).length
        if (prefix === hrp && words[0] === version && (size === 32 || (version === 0 && size === 20)))
          return codec.encode(prefix, words)
      } catch { /* Try the other witness checksum. */ }
    }
  } else {
    const payload = base58Payload(value)
    if (payload && (regtest ? [111, 196] : [0, 5]).includes(payload[0])) return value
  }
  throw Error(regtest ? '请输入有效的 Bitcoin 回归链地址' : '请输入校验有效的 Bitcoin 主网地址')
}
export function payoutAddress(raw, network, regtest = false) {
  const value = String(raw).trim()
  if (network === 'BTC') return bitcoinAddress(value, regtest)
  if (network === 'SOL') {
    if (value.length < 32 || value.length > 44 || !base58Bytes(value, 32) ||
        ['1nc1nerator11111111111111111111111111111111','SysvarRecentB1ockHashes11111111111111111111'].includes(value))
      throw Error('请输入有效的 Solana 收款公钥，保留原始大小写')
    return value
  }
  if (network === 'TRC20') {
    const payload = base58Payload(value)
    if (value.length !== 34 || payload?.[0] !== 0x41 || !payload.subarray(1).some(Boolean))
      throw Error('请输入校验有效的 TRON 收款地址，保留原始大小写')
  } else if (!['ERC20', 'BSC'].includes(network) || !/^0x[0-9a-fA-F]{40}$/.test(value) || /^0x0{40}$/.test(value)) {
    throw Error('请输入完整的非零 EVM 收款地址')
  }
  return value
}
export function initialWithdrawalRoute(routes, asset, network) {
  const matching = routes.filter(r => r.asset === asset)
  return matching.find(r => r.network === network) || matching.find(r => r.enabled) ||
    matching[0] || routes.find(r => r.enabled) || routes[0]
}
export function withdrawalQuote(raw, route, available) {
  const value = String(raw).trim()
  if (!route?.enabled) throw Error('此提币通道尚未开放')
  if (!/^(?:\d{1,18}(?:\.\d{1,8})?|\.\d{1,8})$/.test(value)) throw Error('请输入有效到账数量')
  const amount = new Amount(value)
  if (!amount.gt(0) || amount.dp() > route.decimals)
    throw Error('到账数量须大于零，最多 ' + route.decimals + ' 位小数')
  const total = amount.plus(route.fee)
  if (total.gt(available)) throw Error('资金账户余额不足以支付到账额和手续费')
  return { amount: amount.toFixed(), fee: route.fee, total: total.toFixed() }
}
export function withdrawalMaximum(route, available) {
  if (!route?.enabled) return ''
  const amount = new Amount(available)
    .minus(route.fee)
    .toDecimalPlaces(route.decimals, Decimal.ROUND_DOWN)
  return amount.gt(0) ? amount.toFixed() : ''
}
