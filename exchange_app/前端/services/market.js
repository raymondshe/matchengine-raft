import { computed, ref, shallowRef } from 'vue'
import snapshot from '../data/market-snapshot.json'
import futuresSnapshot from '../data/futures-snapshot.json'
import * as api from '../api/market.js'
import { liveMode, request } from './platform.js'
import { publicQuoteStatus, rankedMarkets, readTickerBatch } from '../utils/marketTickers.js'

const cacheKey = 'exchange.pro.public-quotes.1'
const initial = { ...snapshot }
for (const key of Object.keys(initial)) initial[key] = { ...initial[key] }
export const quotes = shallowRef(initial)
export const futures = shallowRef({ ...futuresSnapshot })
export const quoteList = computed(() => Object.values(quotes.value))
export const marketStatus = ref('snapshot')
const symbolStatus = shallowRef({})
export const statusForQuote = symbol => symbolStatus.value[symbol] || 'snapshot'
export const futureStatus = ref('snapshot')
export const lastTick = computed(() => Math.max(...Object.values(quotes.value).map((row) => row.at)))
export const prices = computed(() => {
  const result = { USDT: 1 }
  for (const row of quoteList.value) if (row.quote === 'USDT' && row.price > 0) result[row.base] = row.price
  return result
})
const symbols = Object.keys(snapshot)
export const contractSymbols = Object.keys(futuresSnapshot)
const weekly = new Map()
let nextSparkBatch = 0

function mergeQuotes(newQuotes) {
  const next = { ...quotes.value }
  for (const [symbol, update] of Object.entries(newQuotes || {})) {
    if (next[symbol] && update && (update.price > 0 || update.price === null) && update.at >= next[symbol].at)
      next[symbol] = { ...next[symbol], ...update }
  }
  quotes.value = next
}

export function restoreMarket() {
  marketStatus.value = 'snapshot'
  symbolStatus.value = {}
  futureStatus.value = 'snapshot'
  try {
    const stored = uni.getStorageSync(cacheKey)
    const restored = {}
    for (const [symbol, row] of Object.entries(stored?.quotes || {})) {
      if (!Object.prototype.hasOwnProperty.call(initial, symbol) || !row || row.symbol !== symbol || !Number.isSafeInteger(row.at) ||
          row.at<1 || row.at>Date.now()+5000 || ![row.price,row.high,row.low,row.change,row.volume].every(n=>n===null || Number.isFinite(n)) ||
          (row.price!==null && row.price<=0) || !Array.isArray(row.spark) || row.spark.length>128 ||
          !row.spark.every(n=>n===null || (Number.isFinite(n) && n>0))) continue
      restored[symbol] = { ...row, symbol, base:initial[symbol].base, quote:initial[symbol].quote }
    }
    mergeQuotes(restored)
    const next = { ...futures.value }
    for (const [s, r] of Object.entries(stored?.marks || {}))
      if (next[s] && r.price > 0 && r.at >= next[s].at) next[s] = r
    futures.value = next
  } catch {}
}

export async function refreshMarket() {
  try {
    const batch = liveMode.value
      ? readTickerBatch(await request('/markets/tickers?source=spot&symbols='+encodeURIComponent(symbols.join(','))), 'spot', symbols)
      : null
    const tickers = batch ? batch.rows : await api.spotTickers(symbols)
    if (!Object.keys(tickers).length) throw new Error('缺少行情')
    mergeQuotes(tickers)
    const time = batch?.serverTime ?? Date.now(), fresh = {}
    for (const s of symbols) {
      if (tickers[s]?.price > 0 && tickers[s].at === quotes.value[s].at && publicQuoteStatus(tickers[s].at,time)==='live') fresh[s]='live'
    }
    symbolStatus.value = fresh
    const count = Object.keys(fresh).length
    marketStatus.value = count===symbols.length ? 'live' : count ? 'partial' : 'snapshot'
    try {
      uni.setStorageSync(cacheKey, { quotes: quotes.value, marks: futures.value })
    } catch {}
    return Object.fromEntries(Object.keys(fresh).map(s=>[s,tickers[s]]))
  } catch {
    marketStatus.value = 'snapshot'
    symbolStatus.value = {}
    return {}
  }
}

export async function refreshFutures() {
  try {
    const next = await api.marks(contractSymbols)
    if (!Object.keys(next).length) throw new Error('缺少合约行情')
    futures.value = { ...futures.value, ...next }
    futureStatus.value = Object.values(next).every((r) => Date.now() - r.at < 120000)
      ? 'live'
      : 'snapshot'
    return next
  } catch {
    futureStatus.value = 'snapshot'
    return {}
  }
}

export async function refreshSparks() {
  const batch = symbols.slice(nextSparkBatch, nextSparkBatch + 4)
  nextSparkBatch = nextSparkBatch + 4 >= symbols.length ? 0 : nextSparkBatch + 4
  await Promise.all(
    batch.map(async (s) => {
      if (Date.now() - (weekly.get(s) || 0) < 3600000) return
      try {
        const bars = liveMode.value
          ? await request('/klines?source=spot&symbol='+s+'&interval=4h&limit=43')
          : await api.candles(s, '4h', 43)
        if (bars.length > 2) {
          const spark = bars.map(r=>Number(r[4]))
          if (!spark.every(n=>Number.isFinite(n) && n>0)) return
          quotes.value = { ...quotes.value, [s]: { ...quotes.value[s], spark } }
          weekly.set(s, Date.now())
        }
      } catch {}
    })
  )
}

export function marketRows({ group = '热门', quote = 'USDT', favorites = [], sort = '' } = {}) {
  let rows = quoteList.value.filter(
    (row) => (!quote || row.quote === quote) && (group !== '自选' || favorites.includes(row.symbol))
  )
  return rankedMarkets(rows, sort || group)
}
