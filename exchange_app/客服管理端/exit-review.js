import {
  reviewModel,
  reviewRows,
  reviewTitle,
  reviewNote,
  signedEffect
} from '../shared/security/exit-review.js'
import { el, note } from './ui.js'

const valid = reviewModel()
export function reviewFacts(s, order, symbol, plan, breakdown = false) {
  if (!s?.exitReview) return []
  if (!valid(s, order, symbol, plan)) return [['成交复盘', '金额与委托不符，请重新核对']]
  const r = s.exitReview
  const rows = [
    ['成交复盘', reviewTitle(r) + ' · ' + s.quantity + ' ' + symbol],
    [
      '触发线 / ' + (r.workingType === 'mark' ? '标记' : '成交') + ' / 均价',
      r.trigger + ' / ' + r.observed + ' / ' + s.averagePrice
    ],
    [s.bnbFee ? '折算净盈亏' : '平仓净盈亏', signedEffect(r.net) + ' USDT']
  ]
  if (r.estimate) rows.push(['较同量试算', signedEffect(r.estimate.difference) + ' USDT'])
  if (breakdown) rows.push(...reviewRows(s))
  return rows
}
export function reviewBlock(s, plan) {
  if (!s?.exitReview) return null
  if (!valid(s, plan.order.id, plan.symbol, plan)) throw Error('成交复盘与当前条件单不一致，请刷新记录')
  const rows = reviewFacts(s, plan.order.id, plan.symbol, plan).concat(reviewRows(s))
  if (s.bnbFee) rows.push(['实扣 BNB', s.bnbFee + ' BNB'])
  return el(
    'section',
    { class: 'exit-review-block' },
    el(
      'dl',
      {},
      rows.map(([name, value]) => el('div', {}, el('dt', {}, name), el('dd', {}, value)))
    ),
    note(reviewNote(s))
  )
}
