import Decimal from 'decimal.js'
import { bucketStart } from './chart.js'

const assets = ['BTC', 'ETH', 'BNB', 'SOL']
const amount = value => typeof value === 'string' && /^-?(?:0|[1-9]\d*)(?:\.\d{1,8})?$/.test(value)
const positive = value => amount(value) && new Decimal(value).gt(0)
const unsigned = value => amount(value) && !value.startsWith('-')
const timestamp = value => Number.isSafeInteger(value) && value >= 1230739200000
export const liquidationRoutes = { book: '盘口强平成交', paired: '剩余仓位配对结算', adl: '自动减仓', legacy: '历史配对结算' }
export const adlRoles = { liquidated:'本仓触发强平', reduced:'本仓被自动减仓', carried:'本仓接续持有' }
export function validLiquidation(r) {
  if (!r || typeof r.id !== 'string' || typeof r.origin !== 'string' || !assets.includes(r.symbol) ||
    !['long','short'].includes(r.affectedSide) || !['long','short'].includes(r.side) ||
    !Object.prototype.hasOwnProperty.call(liquidationRoutes,r.route) || !timestamp(r.atMs) ||
    ![r.quantity,r.mark,r.entry,r.exit].every(positive) ||
    ![r.gap,r.covered,r.uncovered,r.myCredit,r.margin].every(unsigned) ||
    ![r.marginPnl,r.realized].every(amount)) return false
  if (r.route === 'legacy' ? r.markMs !== null : !timestamp(r.markMs)) return false
  if (r.route === 'book' ? !timestamp(r.fillMs) || typeof r.fillSeq!=='string' || !/^[1-9]\d*$/.test(r.fillSeq)
    : r.fillSeq !== null || r.fillMs !== null) return false
  if (r.route==='adl' && (!Object.prototype.hasOwnProperty.call(adlRoles,r.adlRole) ||
    !unsigned(r.adlAbsorbed) || !unsigned(r.profitDifference) || r.covered!=='0' || r.uncovered!=='0' ||
    (r.adlRole==='carried' && !r.carriedContract) || (r.adlRole==='liquidated' && r.side!==r.affectedSide) ||
    (r.adlRole==='reduced' && r.side===r.affectedSide))) return false
  return new Decimal(r.covered).plus(r.uncovered).plus(r.route==='adl'?r.adlAbsorbed:0).eq(r.gap) &&
    new Decimal(r.marginPnl).plus(r.myCredit).eq(r.realized) &&
    new Decimal(r.myCredit).eq(r.side === r.affectedSide ? 0 : r.covered)
}
export function validFund(r,symbol) {
  const members = symbol === 'SOL' ? ['SOL'] : ['BTC','ETH','BNB']
  return !!r && r.symbol===symbol && assets.includes(symbol) && r.asset==='USDT' &&
    r.pool===(symbol==='SOL'?'sol':'major') && Array.isArray(r.symbols) && r.symbols.join('/')===members.join('/') && unsigned(r.balance) &&
    Array.isArray(r.items) && r.items.every(e => timestamp(e.atMs) && unsigned(e.balance) && amount(e.amount) &&
      (e.kind==='capital'?new Decimal(e.amount).gt(0):e.kind==='cover' && new Decimal(e.amount).lt(0)))
}
export function liquidationPoint(r,kind) {
  if (!validLiquidation(r)) return null
  const fill=kind==='fill'
  const adl=kind==='adl'
  if (adl && r.route!=='adl') return null
  const eventTime=fill?r.fillMs:r.markMs
  if (!timestamp(eventTime)) return null
  return {symbol:r.symbol+'USDT', source:fill?'venue-perp':'venue-mark', interval:'1m', field:'cursor',
    eventKind:fill?'liquidation-fill':adl?'adl-price':'liquidation-mark', eventTime, openTime:bucketStart(eventTime,'1m'),
    price:fill||adl?r.exit:r.mark, label:fill?'强平成交价':adl?'自动减仓结算价':'强平触发标记价'}
}
export function validLiquidationPoint(p,symbol) {
  return !!p && assets.includes(symbol?.replace(/USDT$/,'')) && p.symbol===symbol &&
    (['liquidation-mark','clearing-mark','adl-price'].includes(p.eventKind) && p.source==='venue-mark' ||
      p.eventKind==='liquidation-fill' && p.source==='venue-perp') && p.field==='cursor' &&
    p.interval==='1m' && timestamp(p.eventTime) && p.openTime===bucketStart(p.eventTime,'1m') &&
    positive(p.price) && new Decimal(p.price).lte('1000000000')
}
export function validAdlRank(r, contract, symbol) {
  if (!r || r.contract!==contract || r.symbol!==symbol || !['long','short'].includes(r.side) ||
      !positive(r.mark) || !timestamp(r.markMs) || typeof r.eligible!=='boolean') return false
  if (!r.eligible) return r.level===0 && r.rank===null && r.total===null
  return Number.isSafeInteger(r.rank) && Number.isSafeInteger(r.total) && r.rank>0 && r.rank<=r.total &&
    r.level===5-Math.floor((r.rank-1)*5/r.total)
}

export const clearingStages = {positions:'正在复核仓位', conditions:'正在处理条件单', done:'已完成结算'}
export function validClearing(run, symbol, id) {
  return !!run && assets.includes(symbol) && run.symbol === symbol && typeof run.id === 'string' &&
    /^[1-9]\d*$/.test(run.id) && (!id || run.id === id) &&
    Object.prototype.hasOwnProperty.call(clearingStages, run.stage) && positive(run.mark) &&
    timestamp(run.sampleMs) && timestamp(run.startedMs) && run.startedMs >= run.sampleMs &&
    [run.checkedLots, run.bookFills, run.slices, run.waitingSamples].every(n => Number.isSafeInteger(n) && n >= 0) &&
    (run.stage === 'done' ? timestamp(run.finishedMs) && run.finishedMs >= run.startedMs : run.finishedMs === null)
}
export function clearingPoint(run) {
  if (!validClearing(run, run?.symbol)) return null
  return {symbol:run.symbol+'USDT', source:'venue-mark', interval:'1m', field:'cursor',
    eventKind:'clearing-mark', eventTime:run.sampleMs, openTime:bucketStart(run.sampleMs,'1m'),
    price:run.mark, label:'本批风控标记价'}
}
