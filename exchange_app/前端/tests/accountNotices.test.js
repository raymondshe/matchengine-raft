import test from 'node:test'
import assert from 'node:assert/strict'
import { accountSnapshot, accountUpdate, validAccountCursor } from '../utils/accountUpdates.js'
import { validNoticeSummary, notificationEntry } from '../utils/noticeState.js'
import {
  cashTitle,
  tradeTitle,
  validNoticePage,
  noticeJournal,
  sourceLink,
  supportLink
} from '../utils/accountNotices.js'
import { repaymentAnchor, matchesRepayment } from '../utils/walletJournal.js'
const owner = 'owner'
const status = (revision = '0', unread = false, muted = false) => ({ revision, unread, muted })
const summary = { funds: status('3', true), trades: status('2', true) }
const data = { owner, summary, lane: 'funds', next: null, unread: false }
const row = {
  wallet: 'funding',
  asset: 'USDT',
  created: 1730000001,
  seq: '9007199254740993',
  free_delta: '2.3456789',
  free_after: '90',
  held_delta: '0',
  held_after: '0',
  reason: '站内收款',
  ref: '1760afad-418c-4e92-96fb-0ac011e2e83c',
  refund_original: '852ed08a-62f2-406e-9327-20bd5348e902'
}
const note = { read: false, key: row.seq, item: row }
const fill = {
  wallet: 'futures',
  venue: 'perp',
  symbol: 'SOL',
  seq: '9007199254740995',
  price: '102',
  quantity: '0.1',
  amount: '10.2',
  intent: 'close',
  side: 'sell',
  realizedPnl: '0.2',
  atMs: 1730000000021,
  precision: 'ms',
  role: 'taker',
  order: 'trade-a'
}
const execution = { read: false, key: fill.seq + ':sell', item: fill }
const cursor = { orders: '2', movements: row.seq, fills: fill.seq, notices: '5' }
const current = {
  user: { id: owner },
  accountStream: { owner, notices: summary, cursor, executions: [], latestOrder: null }
}
test('账户通知红点按风险优先，分类静音保留未读', () => {
  assert.equal(notificationEntry(current).section, 'funds')
  assert.equal(notificationEntry({ ...current, alertUnread: true }).section, 'events')
  assert.equal(notificationEntry({ ...current, alertUnread: true, marginCallUnread: true }).section, 'margin')
  assert.equal(
    notificationEntry({ ...current, marginCallUnread: true, positionGuardUnread: true }).section,
    'guard'
  )
  const muted = { accountStream: { notices: { ...summary, funds: status('4', true, true) } } }
  assert.equal(notificationEntry(muted).section, 'trades')
  muted.accountStream.notices.trades = status('3', true, true)
  assert.equal(notificationEntry(muted).dot, false)
  assert.equal(notificationEntry(muted).label, '通知中心')
})
test('签名通知快照与流使用同一个修订版本，迟到的 HTTP 响应不能覆盖新状态', () => {
  assert.ok(validNoticeSummary(summary, '5'))
  assert.ok(!validNoticeSummary(summary, '52'))
  assert.ok(!validAccountCursor({ ...cursor, notices: '1.5' }))
  const start = accountSnapshot(null, current, null)
  const patch = {
    owner,
    event: 'update',
    from: cursor,
    cursor: { ...cursor, notices: '6' },
    notices: { ...summary, funds: status('4') }
  }
  const after = accountUpdate(start, patch)
  assert.equal(after.accountStream.notices.funds.unread, false)
  assert.equal(accountSnapshot(after, current, start).accountStream, after.accountStream)
  assert.equal(accountUpdate(after, patch), after)
  for (const wrong of [
    undefined,
    summary,
    { trades: status('4'), funds: status('2') },
    { trades: status('2'), funds: status('4', '1') }
  ]) {
    assert.throws(() => accountUpdate(start, { ...patch, notices: wrong }))
  }
  assert.throws(() =>
    accountUpdate(start, {
      ...patch,
      cursor: { ...cursor, movements: '9007199254740996' },
      notices: undefined
    })
  )
  assert.throws(() =>
    accountSnapshot(
      null,
      { ...current, accountStream: { ...current.accountStream, notices: undefined } },
      null
    )
  )
})
test('资金通知区分退款并精确定位原流水，不能接受错误方向、余额和其他账户的数据', () => {
  const page = { ...data, items: [note], next: note.key }
  assert.ok(validNoticePage(page, owner, 'funds', false))
  assert.equal(cashTitle(row), '退款到账')
  assert.equal(cashTitle({ ...row, reason: '站内付款' }), '原单退款')
  assert.equal(cashTitle({ ...row, refund_original: null }), '站内收款')
  assert.deepEqual(sourceLink(row), ['pay', { order: row.ref }, '收付回执'])
  assert.deepEqual(supportLink(row), { type: 'wallet_pay', id: row.ref })
  assert.deepEqual(supportLink({ ...row, reason: '链上充值确认', ref: 'ERC20:hash:17' }), {
    type: 'deposit',
    id: 'hash',
    network: 'ERC20',
    index: '17'
  })
  for (const change of [
    { reason: '站内付款' },
    { reason: '账户划出' },
    { free_after: '0' },
    { refund_original: row.ref },
    { ref: 'other' },
    { held_delta: '1' }
  ]) {
    assert.ok(
      !validNoticePage({ ...page, items: [{ ...note, item: { ...row, ...change } }] }, owner, 'funds', false)
    )
  }
  for (const change of [
    { owner: 'other' },
    { lane: 'trades' },
    { next: '2' },
    { items: [note, note] },
    { unread: true }
  ])
    assert.ok(!validNoticePage({ ...page, ...change }, owner, 'funds', false))
  assert.ok(
    !validNoticePage({ ...page, unread: true, items: [{ ...note, read: true }] }, owner, 'funds', true)
  )
  const p = noticeJournal(row)
  const anchor = repaymentAnchor(p.movement, p.order, p.mode, p.symbol)
  assert.equal(anchor.before, '9007199254740994')
  assert.ok(matchesRepayment({ items: [row] }, anchor))
  assert.ok(!matchesRepayment({ items: [{ ...row, seq: '9007199254740992' }] }, anchor))
  assert.ok(!repaymentAnchor('0', 'notice-0', 'spot', 'BNB'))
})
test('逐笔成交核对买卖方向、手续费、精确金额和同号双边分页', () => {
  const page = { ...data, lane: 'trades', items: [execution], next: execution.key }
  assert.ok(validNoticePage(page, owner, 'trades', false))
  assert.equal(tradeTitle(fill), '卖出平多')
  assert.equal(tradeTitle({ ...fill, side: 'buy' }), '买入平空')
  assert.equal(tradeTitle({ ...fill, side: 'buy', intent: 'open' }), '买入开多')
  assert.equal(tradeTitle({ ...fill, venue: 'spot' }), '卖出成交')
  assert.deepEqual(supportLink(fill), { type: 'order', id: 'trade-a' })
  const other = { ...execution, key: fill.seq + ':buy', item: { ...fill, order: 'trade-b', side: 'buy' } }
  assert.ok(validNoticePage({ ...page, items: [other, execution] }, owner, 'trades', false))
  assert.ok(!validNoticePage({ ...page, items: [execution, other] }, owner, 'trades', false))
  for (const change of [
    { side: 'buy' },
    { amount: '1' },
    { commission: { paid: '0' } },
    { wallet: 'spot' },
    { realizedPnl: '-2x' }
  ]) {
    assert.ok(
      !validNoticePage(
        { ...page, items: [{ ...execution, item: { ...fill, ...change } }] },
        owner,
        'trades',
        false
      )
    )
  }
})
