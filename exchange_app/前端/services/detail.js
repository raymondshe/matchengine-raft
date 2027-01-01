import { ref, shallowRef, watch } from 'vue'
import archive from '../data/market-detail.json'
import spotSnapshot from '../data/market-snapshot.json'
import * as api from '../api/market.js'
import { request, liveMode } from './platform.js'
import { useChartVisibility } from '../components/chart/navigation.js'
import { readDepth } from '../utils/marketDepth.js'
import { publicQuoteStatus, readPublicTape } from '../utils/marketTickers.js'

async function orderBook(symbol, derivative) {
  if (!liveMode.value) return { levels: await (derivative ? api.futureDepth(symbol) : api.depth(symbol)), at: Date.now() }
  const source = derivative ? 'perp' : 'spot'
  const raw = await request('/depth?source=' + source + '&symbol=' + encodeURIComponent(symbol))
  readDepth(raw, { source, symbol })
  return { levels: { bids: raw.bids, asks: raw.asks }, at: raw.checkedAt }
}
async function lastTrades(symbol, derivative) {
  if (liveMode.value && !derivative)
    return readPublicTape(await request('/markets/trades?source=spot&symbol=' + encodeURIComponent(symbol)), symbol)
  return { rows: await (derivative ? api.futureTrades(symbol) : api.trades(symbol)), checkedAt: Date.now() }
}

export function useDepth(symbol, derivative) {
  const book = shallowRef({ bids: [], asks: [] }), prints = shallowRef([])
  const updated = ref(0), live = ref(false), tapeUpdated = ref(0), tapeLive = ref(false)
  const visible = useChartVisibility()
  watch([symbol, derivative, visible, liveMode], ([s, der, active], _, onCleanup) => {
    let current = true, busy = false
    book.value = der ? { bids: [], asks: [] } : archive[s]?.book || { bids: [], asks: [] }
    prints.value = der ? [] : archive[s]?.trades || []
    updated.value = der ? 0 : spotSnapshot[s]?.at || 0
    tapeUpdated.value = prints.value[0]?.[0] || 0
    live.value = tapeLive.value = false
    if (!active) return
    async function load() {
      if (busy) return
      busy = true
      const [levels, recent] = await Promise.allSettled([orderBook(s, der), lastTrades(s, der)])
      busy = false
      if (!current) return
      live.value = levels.status === 'fulfilled'
      if (live.value) {
        book.value = levels.value.levels
        updated.value = levels.value.at
      }
      tapeLive.value = false
      if (recent.status === 'fulfilled') {
        prints.value = recent.value.rows
        tapeUpdated.value = prints.value[0]?.[0] || 0
        tapeLive.value = publicQuoteStatus(tapeUpdated.value, recent.value.checkedAt) === 'live'
      }
    }
    void load()
    const timer = setInterval(load, 12000)
    onCleanup(() => { current = false; clearInterval(timer) })
  }, { immediate: true })
  return { book, prints, updated, live, tapeUpdated, tapeLive }
}
