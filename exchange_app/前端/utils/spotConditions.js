import Decimal from 'decimal.js'
import {spotTrailFilter,trailingDelta,trailPercent,hasTrail} from './spotTrailing.js'
import {spotPegTerms,pegPolicyAllowed,spotPegLabel,validSpotPeg} from './spotPeg.js'
import {defaultPrevention,checkPrevention} from './selfTrade.js'
import { venueSymbols, quantityStep } from './venueMarkets.js'
import { rangePeriod, shiftCalendarMonths } from './chart.js'
import { orderAmount } from './orderTicket.js'
import { conditionCredit } from './marginConditions.js'

const owns = (map, key) => Object.prototype.hasOwnProperty.call(map, key)
export const legNames = { takeProfit: '止盈', stopLoss: '止损' }
export const conditionModes = { oco: 'OCO 二选一', takeProfit: '单独止盈', stopLoss: '单独止损' }
export const executionNames = { maker: '只挂单', market: '保护市价', limit: '触发限价' }
export const conditionStates = {
  armed: '等待触发',
  working: '子单挂单中',
  filled: '已全部成交',
  cancelled: '已撤销余量',
  expired: '已到期'
}

export const conditionKeys=mode=>mode==='oco'?['takeProfit','stopLoss']:[mode]
export const conditionFields=leg=>leg.execution==='maker'?(leg.pegMode?[]:['price']):(leg.pegMode && leg.execution==='limit'?['trigger']:['trigger','price'])
export function newCondition(row) {
  const leg = (part, fallback) => ({
    execution: part?.execution || fallback,
    trigger: part?.trigger || '',
    trailing: part?.trailingDelta!=null, callbackRate:part?.trailingDelta!=null?trailPercent(part.trailingDelta):'1',
    price: part?.price || '',
    pegMode:part?.pegPriceType || '', pegRank:String((part?.pegOffsetValue ?? 0)+1), nominal:part?.pegPriceType && part?.price || '',
    timeInForce: part?.execution === 'limit' ? part.timeInForce : 'GTC'
  })
  return {
    mode:
      row?.takeProfit && !row.stopLoss
        ? 'takeProfit'
        : row?.stopLoss && !row.takeProfit
          ? 'stopLoss'
          : 'oco',
    selfTradePreventionMode:row?.selfTradePreventionMode || defaultPrevention,
    quantity: row?.preventedQuantity && row.preventedQuantity!=='0' ? new Decimal(row.quantity).minus(row.preventedQuantity).toFixed() : row?.quantity || '',
    takeProfit: leg(row?.takeProfit, 'maker'),
    stopLoss: leg(row?.stopLoss, 'limit')
  }
}

export function conditionTicket({ draft, side, symbol, wallet, last, replace, makerQuote, pending=false, sizeOnFill=false, trailingFilter=spotTrailFilter, referenceLabel = '本站最新成交价' }) {
  if (!['spot', 'margin'].includes(wallet) || !venueSymbols[wallet].includes(symbol) || !['buy', 'sell'].includes(side))
    throw Error('请选择当前开放的现货或逐仓账户')
  if (!last) throw Error('尚无本站现货成交，暂不能设置条件委托')
  const ref = orderAmount(last, '.01', '本站最近成交价')
  const qty = orderAmount(draft.quantity, quantityStep('spot',symbol), '数量')
  const oco = draft.mode === 'oco'
  if (!oco && !owns(legNames, draft.mode)) throw Error('请选择止盈或止损')
  const body = { kind: 'spot_condition', symbol, wallet, side, quantity: qty.toFixed() }
  if(draft.selfTradePreventionMode)body.selfTradePreventionMode=checkPrevention('spot',draft.selfTradePreventionMode)
  if (replace) body.replace = replace
  let maxPrice
  for (const [key, name] of Object.entries(legNames)) {
    if (!oco && draft.mode !== key) continue
    const part = draft[key],
      kind = part.execution
    const maker = kind === 'maker'
    if (!owns(executionNames, kind) || (maker && !(oco && key === 'takeProfit')))
      throw Error(name + '执行方式无效')
    const delta=part.trailing ? trailingDelta(part.callbackRate,trailingFilter,side,key) : null
    if(maker && delta!==null)throw Error('只挂单不接受跟踪条件')
    const peg=part.pegMode?spotPegTerms(part.pegMode,part.pegRank):null
    if(peg && (kind==='market' || !pegPolicyAllowed(peg.pegPriceType,maker?'POST_ONLY':part.timeInForce)))throw Error(name+'盘口和有效方式不匹配')
    const nominal=peg && part.nominal?orderAmount(part.nominal,'.01',name+'指定报价'):null
    if(!sizeOnFill && nominal && qty.times(nominal).lt(5))throw Error(name+'指定报价金额须至少 5 USDT')
    if(maker && peg && !pending && !validSpotPeg(makerQuote,symbol,side,peg))throw Error('请重新读取只挂单盘口')
    const raw=peg ? maker ? pending ? (nominal?.toFixed() || last) : makerQuote.peggedPrice : nominal?.toFixed() || part.trigger || (delta!==null?last:'') : part.price
    const price = orderAmount(raw, '.01', name + '执行价')
    if (!sizeOnFill && !(pending && maker && peg && !nominal) && qty.times(price).lt(5))
      throw Error(name + '执行金额须至少 5 USDT')
    const upper = (side === 'sell') === (key === 'takeProfit')
    const correct = (p) => (upper ? p.gt(ref) : p.lt(ref))
    const trigger = maker ? price : delta!==null && !part.trigger ? null : orderAmount(part.trigger, '.01', name + (delta!==null?'激活价':'触发价'))
    if (trigger && !(maker && peg && pending) && !correct(trigger))
      throw Error(
        name + (maker ? '挂单价' : delta!==null?'激活价':'触发价') + '须' + (upper ? '高于' : '低于') + referenceLabel
      )
    if (oco && key === 'takeProfit' && kind === 'limit' && delta===null && !correct(price))
      throw Error('OCO 止盈限价须位于'+referenceLabel+'的止盈方向')
    const leg = { execution:kind }
    if(peg){Object.assign(leg,peg);if(nominal)leg.price=nominal.toFixed();body.kind='spot_peg_condition'}
    else leg.price=price.toFixed()
    if (!maker && trigger) leg.trigger = trigger.toFixed()
    if (delta!==null) leg.trailingDelta=delta
    if (kind === 'limit') {
      if (!['GTC', 'IOC', 'FOK'].includes(part.timeInForce)) throw Error('限价有效方式无效')
      leg.timeInForce = part.timeInForce
    }
    body[key] = leg
    if (!maxPrice || price.gt(maxPrice)) maxPrice = price
  }
  if(hasTrail(body))body.kind='spot_trailing_condition'
  return {
    body,
    reference: ref.toFixed(),
    reserved: side === 'buy' ? qty.times(maxPrice).toFixed() : qty.toFixed(),
    asset: side === 'buy' ? 'USDT' : symbol
  }
}

export function conditionPoint(row, observed) {
  const time = observed ? row.observedAt : row.referenceAt
  const price = observed ? row.observedPrice : row.referencePrice
  if (!Number.isSafeInteger(time) || !price) return null
  return {
    source: 'venue-spot',
    symbol: row.symbol + 'USDT',
    interval: '1m',
    eventTime: time,
    windowStart: observed ? row.createdAt : null,
    openTime: Math.floor(time / 60000) * 60000,
    price,
    field: 'cursor',
    label: observed ? '实际触发成交' : '设单参考成交'
  }
}

export function describe(key, leg) {
  if (!leg) return ''
  return (
    legNames[key] +
    ' · ' +
    executionNames[leg.execution] +
    ' ' +
    (leg.trailingDelta ? '跟踪 '+trailPercent(leg.trailingDelta)+'% · '+(leg.trigger?leg.trigger+' 激活，':'从下一笔成交开始，') : leg.trigger ? leg.trigger + ' 触发，' : '') +
    (leg.pegPriceType ? spotPegLabel(leg)+(leg.price?' · 指定报价 '+leg.price:'') : leg.price) +
    (leg.execution === 'limit' ? ' ' + leg.timeInForce : ' USDT')
  )
}

export const eventDurations = {
  minute: [60_000, '1 分钟'],
  quarterHour: [900_000, '15 分钟'],
  hour: [3_600_000, '1 小时'],
  fourHours: [14_400_000, '4 小时'],
  day: [86_400_000, '1 天'],
  week: [604_800_000, '7 天'],
  monthSpan: [2_592_000_000, '30 天']
}
export function eventRangePrefix(point) {
  const prefix = { 'spot-trailing':'跟踪前后', 'margin-call':'预警采样前后','position-exit':'条件行情前后','adl-price':'减仓结算前后','clearing-mark':'结算采样前后','liquidation-mark':'强平采样前后','liquidation-fill':'强平成交前后',pricing:'取价前后', prevention:'防护前后', expiry:'到期前后', reduction:'参考成交前后' }[point?.eventKind]
  return typeof prefix === 'string' ? prefix : '成交前后'
}
export function conditionWindow(point, mode, now = Date.now()) {
  const at = point?.eventTime
  if (!Number.isSafeInteger(at)) return null
  let from, end, label
  if (Object.prototype.hasOwnProperty.call(eventDurations, mode)) {
    const [radius, name] = eventDurations[mode]
    from = at - radius
    end = Math.min(at + radius, Math.max(at, now))
    label = eventRangePrefix(point) + ' ' + name
  } else if (mode === 'life' && Number.isSafeInteger(point.windowStart) && point.windowStart <= at) {
    from = point.windowStart
    end = at
    label = point.windowLabel || '设单至触发'
  } else if (mode==='lastPricingFill' && point.eventKind==='pricing' && point.source==='venue-spot' &&
             Number.isSafeInteger(point.windowEnd) && point.windowEnd>=at) {
    from=at
    end=point.windowEnd
    label='取价至最近成交'
  } else if (mode === 'toReceipt' && point.eventKind === 'reduction' &&
             Number.isSafeInteger(point.windowEnd) && point.windowEnd >= at) {
    from = at
    end = point.windowEnd
    label = '最近成交至减量受理'
  } else {
    return null
  }
  return eventRange(point, from, end, label, mode)
}

export const eventUnits = {minute:'分钟', hour:'小时', day:'天', week:'周', month:'个月', year:'年'}
export function customEventWindow(point, before, after, unit, zone, now=Date.now()) {
  const at=point?.eventTime
  if (!Number.isSafeInteger(at) || at<1230768000000 || at>now || !owns(eventUnits,unit) ||
      ![before,after].every(v=>/^(?:0|[1-9]\d{0,3})$/.test(String(v))) || Number(before)+Number(after)===0) return null
  function offsetTime(n) {
    return unit==='month'||unit==='year' ? shiftCalendarMonths(at,n*(unit==='year'?12:1),zone) :
      at+n*({minute:60000,hour:3600000,day:86400000,week:604800000}[unit])
  }
  const name=eventUnits[unit]
  return eventRange(point,offsetTime(-Number(before)),Math.min(now,offsetTime(Number(after))),
    '事件前 '+before+' '+name+' · 后 '+after+' '+name,'custom')
}

function eventRange(point, from, end, label, mode) {
  const start = Math.floor(Math.max(1230768000000, from) / 1000) * 1000
  if (start > end) return null
  return {
    kind: 'range',
    start,
    end,
    frame: rangePeriod(start, end, !['mark', 'mark-archive'].includes(point.source)),
    timed: true,
    label,
    eventWindow: mode,
    step: { unit: 'span', anchor: start, span: end - start + 1 }
  }
}

export function followUpTerms(order,draft,sizing,credit,trailingFilter=spotTrailFilter) {
  if(order.venue!=='spot' || !['limit','limit_maker'].includes(order.type))throw Error('请使用现货或逐仓限价主单')
  if(sizing==='proceeds' && (order.side!=='buy' || (order.wallet || 'spot')!=='spot'))throw Error('锁定成交所得仅适用于现货买入主单')
  if(!['net','fixed','proceeds'].includes(sizing) || (sizing==='net' && (order.side!=='buy' || ['AUTO_REPAY','AUTO_BORROW_REPAY'].includes(order.sideEffectType))))throw Error('当前主单须指定后续数量')
  const side=order.side==='buy'?'sell':'buy'
  const ticket=conditionTicket({draft:{...draft,quantity:sizing==='fixed'?draft.quantity:order.quantity},side,symbol:order.symbol,wallet:order.wallet || 'spot',last:order.price,pending:true,sizeOnFill:sizing==='proceeds',trailingFilter,referenceLabel:'主单限价'})
  const {body}=ticket
  const result={sizing,selfTradePreventionMode:body.selfTradePreventionMode}
  if(sizing==='fixed')result.quantity=body.quantity
  for(const k of ['takeProfit','stopLoss'])if(body[k])result[k]=body[k]
  if(order.wallet==='margin' && credit && credit.effect!=='NO_SIDE_EFFECT')
    Object.assign(result,conditionCredit(ticket,credit,{pending:true}).body)
  return result
}

export function validProceedsList(row) {
  if (row?.sizing!=='proceeds') return row?.proceeds==null
  const p=row.proceeds, working=row.working, stage=row.activation
  if (!p || !working || row.wallet!=='spot' || working.side!=='buy' || row.side!=='sell' ||
      !venueSymbols.spot.includes(row.symbol) || p.asset!==row.symbol || row.specified!==null ||
      !['waiting','activated','cancelled','rejected'].includes(stage)) return false
  const amount=x=>typeof x==='string' && /^(?:0|[1-9]\d{0,18})(?:\.\d{1,8})?$/.test(x)
  if (![p.secured,p.feeFromProceeds,p.held,p.assigned,p.returned,working.filled].every(amount)) return false
  const secured=new Decimal(p.secured), waiting=stage==='waiting', concluded=['activated','rejected'].includes(stage)
  const rounded=secured.div(quantityStep('spot',row.symbol)).floor().times(quantityStep('spot',row.symbol))
  return secured.plus(p.feeFromProceeds).eq(working.filled) && secured.eq(new Decimal(p.held).plus(p.assigned).plus(p.returned)) &&
    new Decimal(p.held).eq(waiting?secured:0) && (concluded?amount(row.actual) && rounded.eq(row.actual):row.actual===null) &&
    new Decimal(p.assigned).eq(stage==='activated'?rounded:0) &&
    (waiting || secured.isZero()?p.releaseMovement===null:typeof p.releaseMovement==='string' && /^[1-9]\d{0,18}$/.test(p.releaseMovement))
}
