import { reviewPanel } from './reference-review.js'
import { api, session } from './api.js'
import { el, button, note, table, beijingTime, detailPanel } from './ui.js'
import { dualSource, dualStatus, ppmText, proofReader } from '../shared/security/dual-reference.js'

const symbols = ['BTC', 'ETH', 'BNB', 'SOL']
const source = (s) =>
  s === dualSource
    ? 'Bitget / MEXC 等权'
    : s === 'bitget-usdt-futures'
      ? 'Bitget · 隔离联调'
      : s === 'usd-m-premium-index'
        ? 'USDⓈ-M 永续'
        : '来源未知'
const verify = proofReader()
const time = (t) =>
  Number.isSafeInteger(t)
    ? beijingTime(t).replace(' 北京时间', '') + '.' + String(t % 1000).padStart(3, '0')
    : '—'
const cell = (k, v) => [el('dt', {}, k), el('dd', {}, v)]
const state = (s) =>
  el('strong', { class: ['ok', 'queued', 'waiting', 'unchanged'].includes(s) ? '' : 'bad' }, dualStatus(s))
function quoteDialog(symbol, quote, at) {
  const { modal, body } = detailPanel(symbol + '/USDT · 双源采样')
  modal.classList.add('dual-audit')
  const stamp = () => modal.open && session() === at
  let trail = [],
    version = 0,
    initial = quote
  async function read(next) {
    if (!stamp()) return
    const id = ++version
    const before = next.at(-1)
    const q = { symbol, limit: 12, before, at: initial?.atMs, mark: initial?.mark, index: initial?.index }
    body.replaceChildren(note('正在核对原始价格与入账时间…'))
    try {
      const page = await api(
        '/market/references?symbol=' +
          symbol +
          '&limit=12' +
          (q.at ? '&at=' + q.at : before ? '&before=' + before : '')
      )
      if (!stamp() || version !== id) return
      if (!verify(page, q)) throw Error('采样与原始价格不符，已停止展示')
      trail = next
      const detail = el('div', { class: 'stack dual-readout' })
      const history = el('div', { class: 'dual-history' })
      function inspect(row) {
        detail.replaceChildren(
          el(
            'div',
            { class: 'panel-head' },
            el('strong', {}, '合约标记价 ' + row.mark + ' · 永续指数价 ' + row.index),
            el('span', { class: 'ledger-ok' }, '核对一致')
          ),
          table(
            [
              { name: 'Bitget', ...row.bitget },
              { name: 'MEXC', ...row.mexc }
            ],
            [
              ['name', '来源'],
              ['atMs', '采样时间（北京）', time],
              ['mark', '标记价'],
              ['index', '指数价']
            ]
          ),
          el(
            'dl',
            { class: 'tron-receipt-facts' },
            cell('合成时间', time(row.atMs)),
            cell('接收时间', time(row.receivedMs)),
            cell('来源时间差', Math.abs(row.bitget.atMs - row.mexc.atMs) + ' ms'),
            cell('标记价 / 指数价偏差', ppmText(row.markPpm) + ' / ' + ppmText(row.indexPpm)),
            cell('计价来源绑定于', time(page.boundMs))
          ),
          note(
            '每家按 8 位小数四舍五入，再等权取均值。两源最大时间差 5 秒，报价接收时最多滞后 15 秒。同类偏差上限 0.5%，单家标记与指数偏差上限 2%。'
          )
        )
        body.parentElement.scrollTop = 0
      }
      if (page.items.length) inspect(page.items[0])
      else detail.append(note('还没有可核对的采样。'))
      if (!initial)
        history.append(
          table(
            page.items,
            [
              ['atMs', '合成时间（北京）', time],
              ['mark', '标记价'],
              ['index', '指数价'],
              ['markPpm', '标记偏差', ppmText],
              ['indexPpm', '指数偏差', ppmText]
            ],
            (r) => button('核对', () => inspect(r), 'btn small inspect-sample')
          )
        )
      body.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          state(page.feed.status),
          el(
            'div',
            { class: 'row' },
            initial
              ? button(
                  '查看历史',
                  () => {
                    initial = null
                    read([])
                  },
                  'btn small quote-all'
                )
              : [
                  button('刷新最新', () => read([]), 'btn small'),
                  trail.length ? button('上一页', () => read(trail.slice(0, -1)), 'btn small') : null,
                  page.next ? button('下一页', () => read([...trail, page.next]), 'btn small') : null
                ]
          )
        ),
        detail,
        history
      )
    } catch (e) {
      if (stamp() && id === version)
        body.replaceChildren(
          el('div', { class: 'bad', role: 'alert' }, e.message),
          button('重试', () => read(next), 'btn small')
        )
    }
  }
  read([])
  return modal
}

export function referenceDesk(host, owner) {
  let active = true,
    version = 0,
    timer,
    modal
  const login = session()
  const current = () => active && session() === login
  const output = el('div', { class: 'reference-health', 'aria-live': 'polite' })
  const refresh = button('刷新', () => read(), 'btn small')
  host.append(
    el(
      'section',
      { class: 'panel reference-panel' },
      el('div', { class: 'panel-head' }, el('h2', {}, '合约参考行情'), refresh),
      note('标记价用于逐仓风险和强平，指数价用于资金费溢价。这里展示站内采纳的报价。每 10 秒刷新一次。'),
      output
    )
  )
  const disposeReview = reviewPanel(host, owner)
  async function read() {
    clearTimeout(timer)
    if (!current() || document.hidden) return
    const v = ++version
    refresh.disabled = true
    try {
      const rows = await Promise.all(
        symbols.map(async (symbol) => {
          try {
            const r = await api('/market?venue=perp&symbol=' + symbol),
              feed = r.referenceFeed
            const mark = r.mark,
              index = r.index
            if (
              !feed ||
              !!mark !== !!index ||
              (mark &&
                (mark.source !== feed.source || index.source !== feed.source || mark.atMs !== index.atMs))
            )
              throw Error('采样来源不一致')
            return {
              symbol,
              feed,
              mark: mark?.price,
              index: index?.price,
              atMs: mark?.atMs,
              fresh: mark?.fresh && index?.fresh,
              checked: feed.checkedAtMs
            }
          } catch (e) {
            return { symbol, issue: e.message }
          }
        })
      )
      if (!current() || v !== version) return
      const live = rows.filter((r) => r.fresh).length
      output.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, '有效合约 ' + live + ' / 4'),
          note(source(rows.find((r) => r.feed)?.feed.source))
        ),
        table(
          rows,
          [
            ['symbol', '合约', (s) => s + '/USDT'],
            ['mark', '标记价'],
            ['index', '指数价'],
            ['atMs', '采样时间（北京）', time],
            ['checked', '最近检查（北京）', time],
            ['feed', '采集状态', (f, r) => r.issue || state(f.status)],
            [
              'fresh',
              '风控用价',
              (v) => el('span', { class: v ? 'ledger-ok' : 'bad' }, v ? '有效' : '等待采样')
            ]
          ],
          (r) =>
            r.feed?.source === dualSource
              ? button(
                  r.atMs ? '核对报价' : '采样记录',
                  () => {
                    if (current()) modal = quoteDialog(r.symbol, r.atMs ? r : null, login)
                  },
                  'btn small quote-proof'
                )
              : '—'
        ),
        note('采集失败时，最近一次有效报价最多保留 90 秒。过期后依赖标记价的操作等待新采样。')
      )
    } finally {
      if (current() && version === v) {
        refresh.disabled = false
        timer = setTimeout(read, 10000)
      }
    }
  }
  document.addEventListener('visibilitychange', read)
  output.append(note('正在读取四个永续合约的行情…'))
  read()
  return () => {
    active = false
    disposeReview()
    clearTimeout(timer)
    modal?.close()
    document.removeEventListener('visibilitychange', read)
  }
}
