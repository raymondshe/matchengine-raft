import { dateInput } from './chart.js'
import { channelNames } from './p2pQuote.js'

export const incomingReasons = {
  wrong_entry: '资料录入有误',
  wrong_order: '关联了错误订单',
  reversed: '收款账户已冲正'
}
export const comparisons = { same: '双方流水号一致', different: '双方流水号不同', absent: '买方未填写流水号' }
export const statementColumns = ['通道', '流水号', '实收金额', '币种', '收支', '状态', '到账时间']
export const statementLimit = 256 * 1024

export function incomingReference(value) {
  const key = String(value ?? '')
    .trim()
    .replace(/[！-～]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0))
  return /^[a-zA-Z0-9_./:-]{1,96}$/.test(key) && /[a-zA-Z0-9]/.test(key) ? key.toUpperCase() : ''
}
export function incomingCents(value) {
  const match = /^(\d{1,12})(?:\.(\d{1,2}))?$/.exec(String(value ?? '').trim())
  if (!match) return null
  const cents = Number(match[1]) * 100 + Number((match[2] || '').padEnd(2, '0'))
  // The Rust ledger stores one CNY cent as one million signed 64-bit atoms.
  return cents > 0 && cents <= 9_223_372_036_854 ? cents : null
}
export function incomingTime(value) {
  const match = /^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}:\d{2})$/.exec(String(value ?? '').trim())
  return match ? dateInput(match[1], 'Asia/Shanghai', match[2]) / 1000 : NaN
}
export function excessTerms(fiat, amount) {
  const due = incomingCents(fiat), actual = incomingCents(amount)
  if (due === null || actual === null || actual <= due) return null
  const cents = actual - due
  const decimal = (n) => String(Math.floor(n / 100)) + (n % 100 ? '.' + String(n % 100).padStart(2,'0').replace(/0$/, '') : '')
  return {orderFiat: decimal(due), excess: decimal(cents)}
}

function csvRows(value) {
  if (typeof value !== 'string' || value.length > statementLimit) throw Error('账单最多 256 KB')
  let bytes = 0
  for (const c of value) {
    const code = c.codePointAt(0)
    bytes += code < 128 ? 1 : code < 2048 ? 2 : code < 65536 ? 3 : 4
    if (bytes > statementLimit) throw Error('账单最多 256 KB')
  }
  const s = value.replace(/^\uFEFF/, '')
  if (/[\0\uFFFD]/.test(s)) throw Error('请选择 UTF-8 编码的 CSV 账单')
  const rows = []
  let row = [],
    field = '',
    quoted = false,
    closed = false
  function finishField() {
    if (row.length >= 80) throw Error('账单每行最多 80 列')
    row.push(field.trim())
    field = ''
    closed = false
  }
  function finishRow() {
    finishField()
    if (row.some(Boolean)) rows.push(row)
    if (rows.length > 1001) throw Error('一次最多核对 1000 行账单')
    row = []
  }
  for (let i = 0; i < s.length; i++) {
    const c = s[i]
    if (quoted) {
      if (c !== '"') field += c
      else if (s[i + 1] === '"') {
        field += '"'
        i++
      } else {
        quoted = false
        closed = true
      }
    } else if (c === ',') finishField()
    else if (c === '\r' || c === '\n') {
      if (c === '\r' && s[i + 1] === '\n') i++
      finishRow()
    } else if (closed || (c === '"' && field)) throw Error('CSV 引号格式无效')
    else if (c === '"') quoted = true
    else field += c
  }
  if (quoted) throw Error('CSV 引号未闭合')
  finishRow()
  return rows
}

function rail(value) {
  return Object.keys(channelNames).find(
    (k) => k === value || channelNames[k] === value || (k === 'wechat' && value === '微信')
  )
}

// A preview is local to one order. References are compared across every row,
// including reversal and outgoing rows, before any candidate can be selected.
export function previewStatement(text, { channel, fiat, created, overpaid = false }, now = Date.now() / 1000) {
  const [header = [], ...rows] = csvRows(text)
  const indices = statementColumns.map((col) => {
    const idx = header.indexOf(col)
    if (idx < 0 || header.lastIndexOf(col) !== idx) throw Error('请提供唯一的账单列「' + col + '」')
    return idx
  })
  const counts = new Map(),
    possible = []
  for (const row of rows) {
    if (row.length !== header.length) throw Error('账单列数不一致，请检查包含逗号的字段是否已加引号')
    const [method, ref, amount, currency, direction, status, time] = indices.map((i) => row[i])
    const reference = incomingReference(ref)
    if (rail(method) !== channel || !reference) continue
    counts.set(reference, (counts.get(reference) || 0) + 1)
    const cents = incomingCents(amount),
      received = incomingTime(time)
    if (
      cents === null ||
      (overpaid ? !excessTerms(fiat,amount) : cents !== incomingCents(fiat)) ||
      !(received >= created && received <= now) ||
      !['CNY', '人民币'].includes(currency.toUpperCase()) ||
      !['收入', '入账', '贷方', 'credit'].includes(direction.toLowerCase()) ||
      !['已到账', '已入账', 'posted', 'settled'].includes(status.toLowerCase())
    )
      continue
    possible.push({ reference, amount, received, time })
  }
  const items = possible.filter((r) => counts.get(r.reference) === 1)
  return { items, total: rows.length, omitted: rows.length - items.length }
}
