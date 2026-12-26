export const studies = {
  MA: { labels: ['短期', '中期', '长期'], defaults: [7, 25, 99] },
  EMA: { labels: ['短期', '中期', '长期'], defaults: [7, 25, 99] },
  BOLL: { labels: ['计算周期', '标准差倍数'], defaults: [20, 2] },
  BBI: { labels: ['周期一', '周期二', '周期三', '周期四'], defaults: [3, 6, 12, 24] },
  MACD: { labels: ['快线周期', '慢线周期', '信号周期'], defaults: [12, 26, 9] },
  RSI: { labels: ['短期', '中期', '长期'], defaults: [6, 12, 24] },
  KDJ: { labels: ['回看周期', 'K 平滑周期', 'D 平滑周期'], defaults: [9, 3, 3] },
  WR: { labels: ['短期', '中期', '长期'], defaults: [6, 10, 14] },
  DMI: { labels: ['趋势周期', 'ADXR 周期'], defaults: [14, 6] },
  OBV: { labels: ['均线周期'], defaults: [30] },
  VOL: { labels: ['短期均量', '长期均量'], defaults: [5, 10] }
}

export function parseStudy(name, draft) {
  const spec = studies[name]
  if (!spec || !Array.isArray(draft) || draft.length !== spec.labels.length)
    throw new Error('指标参数不完整')
  const values = draft.map((raw, i) => {
    const value = String(raw).trim()
    const n = Number(value)
    if (name === 'BOLL' && i === 1) {
      if (!/^\d+(\.\d{1,2})?$/.test(value) || n < 0.1 || n > 10)
        throw new Error('标准差倍数须在 0.1 到 10 之间，最多两位小数')
    } else if (!/^\d+$/.test(value) || n < 1 || n > 250) {
      throw new Error(spec.labels[i] + '须为 1 到 250 的整数')
    }
    return n
  })
  if (name === 'MACD' && values[0] >= values[1]) throw new Error('快线周期须小于慢线周期')
  if (
    ['MA', 'EMA', 'BBI', 'RSI', 'WR', 'VOL'].includes(name) &&
    values.some((v, i) => i > 0 && v <= values[i - 1])
  )
    throw new Error('各条线的周期须从短到长依次递增')
  return values
}

export function savedStudies(stored) {
  const result = {}
  for (const [name, spec] of Object.entries(studies)) {
    try {
      result[name] = parseStudy(name, stored?.[name])
    } catch {
      result[name] = [...spec.defaults]
    }
  }
  return result
}

// Number of earlier candles needed for the first complete set of indicator figures.
export function studyLookback(name, params) {
  if (!studies[name]) return 0
  const p = params || studies[name].defaults
  if (name === 'DMI') return 2 * p[0] + p[1] - 3
  if (name === 'MACD') return p[1] + p[2] - 2
  if (name === 'RSI') return Math.max(...p)
  if (name === 'KDJ' || name === 'BOLL') return p[0] - 1
  return Math.max(...p) - 1
}

export function wilderRsi(rows, { calcParams, figures }) {
  const result = rows.map(() => ({}))
  calcParams.forEach((period, line) => {
    let gain = 0
    let loss = 0
    for (let i = 1; i < rows.length; i++) {
      const change = rows[i].close - rows[i - 1].close
      const up = Math.max(change, 0),
        down = Math.max(-change, 0)
      if (i <= period) {
        gain += up
        loss += down
        if (i < period) continue
        gain /= period
        loss /= period
      } else {
        gain = (gain * (period - 1) + up) / period
        loss = (loss * (period - 1) + down) / period
      }
      result[i][figures[line].key] = gain + loss === 0 ? 50 : 100 * (gain / (gain + loss))
    }
  })
  return result
}
