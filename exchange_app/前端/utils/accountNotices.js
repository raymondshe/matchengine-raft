import Decimal from 'decimal.js'
import { validHistoryPage } from './tradeHistory.js'
import { validJournalPage } from './walletJournal.js'
import { validNoticeSummary, noticeSeq } from './noticeState.js'

const pay = ['站内付款', '站内收款']
const uuid = (v) => typeof v === 'string' && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(v)
export function validNoticePage(data, owner, lane, unread) {
  if (
    !owner ||
    data?.owner !== owner ||
    data.lane !== lane ||
    !['funds', 'trades'].includes(lane) ||
    data.unread !== unread ||
    !validNoticeSummary(data.summary) ||
    !Array.isArray(data.items) ||
    data.items.length > 50
  )
    return false
  const fills = lane === 'trades'
  if (
    !data.items.every(
      (r) =>
        r &&
        typeof r.read === 'boolean' &&
        (!unread || !r.read) &&
        noticeSeq(r.item?.seq) &&
        r.item.seq !== '0' &&
        r.key === (fills ? r.item.seq + ':' + r.item.side : r.item.seq)
    )
  )
    return false
  const items = data.items.map((r) => r.item)
  if (fills) return validHistoryPage({ ...data, items }, owner, {}, true)
  if (
    !validJournalPage(
      { owner, items, next: data.next, wallet: null, asset: null, pockets: [] },
      owner,
      null,
      null
    )
  )
    return false
  return items.every(
    (r) =>
      r.created > 0 &&
      r.ref.length > 0 &&
      r.ref.length <= 256 &&
      r.reason.length > 0 &&
      r.reason.length <= 64 &&
      /^[a-zA-Z0-9:_-]{1,64}$/.test(r.wallet) &&
      /^[A-Z0-9]{1,16}$/.test(r.asset) &&
      (r.refund_original === null ||
        (pay.includes(r.reason) && uuid(r.refund_original) && r.refund_original !== r.ref)) &&
      (!pay.includes(r.reason) ||
        (uuid(r.ref) &&
          r.held_delta === '0' &&
          (r.reason === '站内付款' ? new Decimal(r.free_delta).lt(0) : new Decimal(r.free_delta).gt(0)))) &&
      ['free', 'held'].every((k) => new Decimal(r[k + '_after']).gte(r[k + '_delta']))
  )
}
export function cashTitle(r) {
  if (r.refund_original) return r.reason === '站内收款' ? '退款到账' : '原单退款'
  return r.reason
}
export function tradeTitle(r) {
  const buy = r.side === 'buy'
  if (r.venue === 'perp')
    return r.intent === 'close' ? (buy ? '买入平空' : '卖出平多') : buy ? '买入开多' : '卖出开空'
  return buy ? '买入成交' : '卖出成交'
}
export function sourceLink(r) {
  const order = r.ref
  if (pay.includes(r.reason)) return ['pay', { order }, '收付回执']
  if (['链上提币申请', '提币退回资金账户', '链上提币最终到账'].includes(r.reason))
    return ['funds', { mode: 'withdraw', order, asset: r.asset }, '提币记录']
  if (['C2C 已放币', 'C2C 买币到账', 'C2C 交易退回'].includes(r.reason))
    return ['p2p', { mode: 'orders', order }, 'C2C 订单']
  if (r.reason === '持币空投奖励') return ['drops', { order }, '空投回执']
  if (['奖励池到期解锁', '奖励池发奖'].includes(r.reason)) return ['launch', { order }, '奖励池回执']
  if (r.reason.startsWith('活期')) return ['earn', { order }, '赚币回执']
  if (r.reason.startsWith('星澜币')) return ['xlan', { order }, 'XLAN 回执']
  if (['逐仓借款', '逐仓还款'].includes(r.reason) && r.wallet.startsWith('margin:'))
    return ['marginInterest', { order, symbol: r.wallet.slice(7), asset: r.asset }, '利息明细']
  if (r.reason === 'VIP成交返费') return ['vip', { order }, 'VIP 返费']
  if (['邀请成交返佣', '好友交易返费'].includes(r.reason)) return ['invite', { order }, '邀请回执']
  if (r.reason === '资金费补足划入') return ['fundingCover', { order }, '补足凭证']
  if (r.reason === '合约自动追加保证金') return ['alerts', { order, section: 'guard' }, '合约保护']
  return null
}
export function supportLink(r) {
  if (r.order) return { type: 'order', id: r.order }
  if (pay.includes(r.reason)) return { type: 'wallet_pay', id: r.ref }
  if (['账户划入', '账户划出'].includes(r.reason)) return { type: 'transfer', id: r.ref }
  if (['链上提币申请', '提币退回资金账户', '链上提币最终到账'].includes(r.reason))
    return { type: 'withdrawal', id: r.ref }
  if (['链上充值确认', '原生币链上充值确认', 'ETH 历史尾数结转'].includes(r.reason)) {
    const v = /^(ERC20|TRC20|BTC|BSC|SOL):([^:]+):(\d+)(?::wei)?$/.exec(r.ref)
    if (v) return { type: 'deposit', id: v[2], network: v[1], index: v[3] }
  }
  return null
}
export function noticeJournal(r) {
  return { section: 'flows', order: 'notice-' + r.seq, movement: r.seq, mode: r.wallet, symbol: r.asset }
}
