const spotOrigin = 'https://data-api.binance.vision/api/v3'
const futuresOrigin = 'https://fapi.binance.com/fapi/v1'

function get(origin, endpoint, params = {}) {
  const search = Object.entries(params)
    .map(([key, value]) => key + '=' + encodeURIComponent(value))
    .join('&')
  return new Promise((resolve, reject) =>
    uni.request({
      url: origin + '/' + endpoint + (search ? '?' + search : ''),
      method: 'GET',
      timeout: 6500,
      success(response) {
        if (response.statusCode === 200) resolve(response.data)
        else reject(new Error('行情服务暂时无法访问'))
      },
      fail: reject
    })
  )
}

export async function spotTickers(symbols) {
  const rows = await get(spotOrigin, 'ticker/24hr', { symbols: JSON.stringify(symbols) })
  const output = {}
  for (const r of rows) {
    if (!(+r.lastPrice > 0) || !Number.isFinite(+r.priceChangePercent)) continue
    output[r.symbol] = {
      price: +r.lastPrice,
      change: +r.priceChangePercent,
      high: +r.highPrice,
      low: +r.lowPrice,
      volume: +r.quoteVolume,
      at: +r.closeTime
    }
  }
  return output
}

export async function candles(symbol, interval, limit = 96) {
  const rows = await get(spotOrigin, 'klines', { symbol, interval, limit })
  return rows.map((row) => row.slice(0, 6).map(Number))
}

export async function depth(symbol) {
  const result = await get(spotOrigin, 'depth', { symbol, limit: 20 })
  return { bids: result.bids, asks: result.asks }
}

export async function trades(symbol) {
  const result = await get(spotOrigin, 'aggTrades', { symbol, limit: 22 })
  return result.reverse().map((r) => [r.T, +r.p, +r.q, r.m])
}

export async function marks(symbols) {
  const rows = await get(futuresOrigin, 'premiumIndex')
  return Object.fromEntries(
    rows
      .filter((r) => symbols.includes(r.symbol) && +r.markPrice > 0)
      .map((r) => [r.symbol, { price: +r.markPrice, at: +r.time, funding: +r.lastFundingRate }])
  )
}

export const futureDepth = (symbol) => get(futuresOrigin, 'depth', { symbol, limit: 20 })
export async function futureTrades(symbol) {
  const rows = await get(futuresOrigin, 'aggTrades', { symbol, limit: 22 })
  return rows.reverse().map((r) => [r.T, +r.p, +r.q, r.m])
}
