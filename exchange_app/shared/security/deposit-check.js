export const canonicalId = (value) =>
  typeof value === 'string' &&
  /^[1-9]\d{0,18}$/.test(value) &&
  (value.length < 19 || value <= '9223372036854775807')
const decimal = (value, places) =>
  typeof value === 'string' &&
  value.length <= 48 &&
  /^(0|[1-9]\d*)(\.\d+)?$/.test(value) &&
  (value.split('.')[1]?.length || 0) <= places
const whole = (n) => Number.isSafeInteger(n) && n >= 0
const earlier = (a, b) => (a.length !== b.length ? a.length < b.length : a < b)
export const solidStatusLabel = {
  verified: '已核对固化区块',
  pending: '历史凭证待核验',
  review: '入账凭证复核中'
}

export function validDepositRows(rows, asset, network) {
  const places = { ETH: 18, BNB: 18, SOL: 9, BTC: 8, USDT: 6 }[asset]
  return rows.every(
    (r, i) =>
      r &&
      canonicalId(r.seq) &&
      (!i || earlier(r.seq, rows[i - 1].seq)) &&
      typeof r.txid === 'string' &&
      r.txid.length > 0 &&
      r.txid.length <= 88 &&
      Number.isSafeInteger(r.index) &&
      r.index >= -1 &&
      (asset !== 'USDT' || r.index >= 0) &&
      (asset !== 'ETH' || r.index === -1) &&
      whole(r.height) &&
      whole(r.created) &&
      r.created > 0 &&
      (r.blockTime == null || whole(r.blockTime)) &&
      (r.blockHash == null || (typeof r.blockHash === 'string' && r.blockHash.length > 0)) &&
      (r.solidStatus == null ||
        (network === 'TRC20' &&
          Object.prototype.hasOwnProperty.call(solidStatusLabel, r.solidStatus) &&
          (r.solidStatus !== 'verified' ||
            (typeof r.blockHash === 'string' && /^[a-f0-9]{64}$/.test(r.blockHash) && r.blockTime > 0)))) &&
      decimal(r.amount, 8) &&
      decimal(r.carried, 8) &&
      (r.native === null || decimal(r.native, places)) &&
      (r.remainder === null || decimal(r.remainder, places)) &&
      (r.amount !== '0' || r.native !== null)
  )
}

const routes = ['ERC20:USDT', 'TRC20:USDT', 'ERC20:ETH', 'BTC:BTC', 'BSC:BNB', 'SOL:SOL']
const alphabet = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
function signature(value) {
  if (value.length < 64 || value.length > 88) return false
  const bytes = []
  for (const character of value) {
    let carry = alphabet.indexOf(character)
    if (carry < 0) return false
    for (let i = 0; i < bytes.length; i++) {
      carry += bytes[i] * 58
      bytes[i] = carry % 256
      carry = Math.floor(carry / 256)
    }
    while (carry) {
      bytes.push(carry % 256)
      carry = Math.floor(carry / 256)
    }
  }
  return bytes.length > 0 && bytes.length + value.match(/^1*/)[0].length === 64
}

export function depositCheckKey(network, asset, raw) {
  const pair = network + ':' + asset
  if (
    typeof network !== 'string' ||
    typeof asset !== 'string' ||
    typeof raw !== 'string' ||
    !routes.includes(pair)
  )
    return null
  let txid = raw.trim()
  if (network === 'SOL') {
    if (!signature(txid)) return null
  } else {
    const evm = network === 'ERC20' || network === 'BSC'
    if (evm) txid = txid.replace(/^0x/i, '')
    if (!/^[a-fA-F0-9]{64}$/.test(txid)) return null
    txid = (evm ? '0x' : '') + txid.toLowerCase()
  }
  return { type: 'deposit_check', id: pair + ':' + txid }
}

export function checkParts(key) {
  if (
    key?.type !== 'deposit_check' ||
    typeof key.id !== 'string' ||
    key.id.length > 128 ||
    key.network != null ||
    key.index != null
  )
    return null
  const [network, asset, txid] = key.id.split(':')
  return depositCheckKey(network, asset, txid)?.id === key.id ? { network, asset, txid } : null
}

const canonicalAmount = (value) => decimal(value, 8) && (!value.includes('.') || !value.endsWith('0'))
export function validCheckRecord(row, search) {
  const parts = checkParts(row?.key)
  return (
    !!parts &&
    row.network === parts.network &&
    row.asset === parts.asset &&
    row.wallet === 'funding' &&
    canonicalAmount(row.amount) &&
    ['unmatched', 'remainder', 'credited'].includes(row.state) &&
    (row.state === 'credited') === (row.amount !== '0') &&
    (!search || search === row.key.id || search === parts.txid)
  )
}

// Work in 10^-8 units, including amounts larger than an exact JS integer.
function units(value) {
  const [whole, fraction = ''] = value.split('.')
  return (whole + fraction.padEnd(8, '0')).replace(/^0+(?=\d)/, '')
}
function add(a, b) {
  let sum = '',
    carry = 0
  for (let i = a.length - 1, j = b.length - 1; i >= 0 || j >= 0 || carry; i--, j--) {
    carry += Number(a[i] || 0) + Number(b[j] || 0)
    sum = String(carry % 10) + sum
    carry = Math.floor(carry / 10)
  }
  return sum
}
export function validDepositCheck(key, f) {
  const parts = checkParts(key)
  if (
    !parts ||
    !f ||
    parts.txid !== f.txid ||
    !validCheckRecord({ ...f, key }) ||
    typeof f.chainReview !== 'boolean' ||
    !whole(f.matched) ||
    !whole(f.remainderCount) ||
    f.remainderCount > f.matched ||
    !Array.isArray(f.lines) ||
    f.lines.length !== Math.min(6, f.matched) ||
    !validDepositRows(f.lines, f.asset, f.network) ||
    f.latest !== (f.lines[0]?.created ?? null)
  )
    return false
  if (f.state !== (f.matched === 0 ? 'unmatched' : f.matched === f.remainderCount ? 'remainder' : 'credited'))
    return false
  let visible = '0',
    dust = 0
  const indexes = new Set()
  for (const r of f.lines) {
    if (
      r.asset !== f.asset ||
      r.txid !== f.txid ||
      indexes.has(r.index) ||
      !canonicalAmount(r.amount) ||
      r.state !== (r.amount === '0' ? 'remainder' : 'credited') ||
      ['ETH', 'BNB'].includes(f.asset) !== (r.index === -1)
    )
      return false
    indexes.add(r.index)
    visible = add(visible, units(r.amount))
    if (r.amount === '0') dust++
  }
  if (dust > f.remainderCount) return false
  const unseenCredits = f.matched - f.lines.length - (f.remainderCount - dust)
  const total = units(f.amount)
  return unseenCredits === 0 ? visible === total : unseenCredits > 0 && earlier(visible, total)
}
export const checkStates = { unmatched: '暂未查到', remainder: '尾数已累计', credited: '已到账' }
export function checkSummary(f) {
  return f.state === 'credited' ? '已到账 ' + f.amount + ' ' + f.asset : checkStates[f.state]
}
export function checkLine(r, network) {
  const source =
    r.index === -1
      ? '原币转入'
      : (network === 'BTC' ? '输出 ' : network === 'SOL' ? '指令 ' : '日志 ') + r.index
  return source + ' · ' + (network === 'SOL' ? '槽位 ' : '区块 ') + r.height
}
