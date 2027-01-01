import { api, session } from './api.js'
import { el, button, detailPanel, table, note, beijingTime } from './ui.js'
import { ledgerAudit } from './ledger.js'
const statuses = {
  open: '挂单中',
  filled: '全部成交',
  cancelled: '已撤单',
  expired_in_match: '自成交保护',
  expired: '已结束'
}
const short = (s) => s.slice(0, 8) + '…' + s.slice(-5)
const at = (ms) => beijingTime(ms).replace(' 北京时间', '')
const pair = (main, extra) => el('div', {}, main, el('small', { class: 'muted' }, extra))
const side = (r) => (r.side === 'buy' ? '买入' : '卖出')
const market = (r) => (r.wallet === 'spot' ? '现货' : '逐仓杠杆')
const frozen = (r) => r.reserve + ' ' + (r.side === 'buy' ? 'USDT' : r.symbol)
const part = (v) => '第 ' + v.part + ' / ' + v.parts + ' 段'
function check(r) {
  const v = r?.iceberg
  return (
    r?.owner &&
    r.id &&
    Object.hasOwn(statuses, r.state) &&
    r.venue === 'spot' &&
    ['spot', 'margin:' + r.symbol].includes(r.wallet) &&
    v &&
    Number.isInteger(v.parts) &&
    v.parts >= 2 &&
    v.parts <= 10 &&
    Number.isInteger(v.part) &&
    v.part > 0 &&
    v.part <= v.parts &&
    [r.price, r.quantity, r.filled, r.remaining, r.reserve, v.icebergQty, v.visibleQty, v.hiddenQty].every(
      (s) => typeof s === 'string' && /^\d+(?:\.\d{1,8})?$/.test(s)
    )
  )
}
export function icebergDesk(host, reader, initial = '') {
  const login = session()
  let alive = true,
    version = 0,
    dialog,
    filters = {}
  const input = (name, value = '') =>
    el('input', { 'aria-label': name, placeholder: name, maxlength: 64, value })
  const select = (label, options) =>
    el(
      'select',
      { 'aria-label': label },
      Object.entries(options).map(([value, title]) => el('option', { value }, title))
    )
  const fields = {
    uid: input('冰山顾客 UID', initial),
    id: input('冰山委托编号'),
    market: select('市场', { '': '全部市场', spot: '现货', margin: '逐仓杠杆' }),
    symbol: select('交易对', {
      '': '全部交易对',
      BTC: 'BTC/USDT',
      ETH: 'ETH/USDT',
      BNB: 'BNB/USDT',
      SOL: 'SOL/USDT'
    }),
    state: select('挂单状态', { '': '全部状态', open: '挂单中', ended: '已结束' })
  }
  const form = el(
    'form',
    { class: 'toolbar twap-query scaled-query' },
    Object.values(fields),
    el('button', { class: 'btn small primary', type: 'submit' }, '查询'),
    button(
      '重置',
      () => {
        for (const f of Object.values(fields)) f.value = ''
        load([])
      },
      'btn small'
    )
  )
  const records = el('div', { class: 'twap-records iceberg-records' }),
    pager = el('div', { class: 'row' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '冰山委托'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note('展示量与隐藏量合计为活动委托余量。整笔冻结随成交、保护扣减或撤单更新。时间为北京时间。'),
      form,
      records,
      pager
    )
  )
  const current = () => alive && login === session()
  async function query(extra) {
    const page = await api('/orders/iceberg?' + new URLSearchParams({ scope: 'platform', ...extra }))
    if (
      page.reader !== reader ||
      page.scope !== 'platform' ||
      !Array.isArray(page.items) ||
      !page.items.every(check) ||
      page.items.some(
        (r) =>
          (extra.uid && r.owner !== extra.uid) ||
          (extra.id && r.id !== extra.id) ||
          (extra.symbol && r.symbol !== extra.symbol)
      ) ||
      (page.next != null && (!/^\d+$/.test(page.next) || page.items.at(-1)?.seq !== page.next))
    )
      throw Error('冰山委托回执不完整，请刷新')
    return page
  }
  async function detail(r) {
    dialog?.close()
    const { body, modal } = detailPanel('冰山委托明细')
    dialog = modal
    modal.classList.add('ice-detail')
    body.append(note('正在核对委托与补量记录…'))
    try {
      const [d] = (await query({ id: r.id, uid: r.owner })).items
      if (!current() || !modal.open) return
      if (!d || !Array.isArray(d.iceberg.refills)) throw Error('找不到该笔委托')
      const v = d.iceberg
      const terms = [
        ['委托编号', d.id],
        ['顾客 UID', d.owner],
        [
          '市场',
          market(d) +
            ' · ' +
            side(d) +
            ' ' +
            d.symbol +
            '/USDT · ' +
            (d.timeInForce === 'POST_ONLY' ? '只挂单' : d.timeInForce==='GTD'?'GTD 定时到期':'GTC')
        ],
        ['下单时间', beijingTime(d.created * 1000)],
        ['限价', d.price + ' USDT'],
        ['委托总量', d.quantity + ' ' + d.symbol],
        ['每段上限', v.icebergQty + ' ' + d.symbol],
        ['状态', statuses[d.state] + ' · ' + part(v)],
        ['已成交 / 保护扣减', d.filled + ' / ' + d.preventedQuantity],
        ['剩余 / 当前冻结', d.remaining + ' ' + d.symbol + ' / ' + frozen(d)],
        ['公开展示 / 隐藏', v.visibleQty + ' / ' + v.hiddenQty + ' ' + d.symbol]
      ]
      body.replaceChildren(
        el(
          'dl',
          { class: 'tron-receipt-facts' },
          terms.map(([k, v]) => [el('dt', {}, k), el('dd', {}, v)])
        ),
        el('h3', {}, '补量记录 · ' + v.refills.length + ' 次'),
        v.refills.length
          ? table(v.refills, [
              ['part', '段次'],
              ['atMs', '时间', at],
              ['visibleQty', '补量后展示'],
              ['remaining', '当时余量'],
              ['fill', '触发记录', (n, e) => (n ? '成交 #' + n : '自成交保护 #' + e.prevention)]
            ])
          : note('尚未发生补量')
      )
    } catch (e) {
      if (current() && modal.open) body.replaceChildren(note(e.message))
    }
  }
  async function load(stack) {
    const v = ++version
    const ok = () => v === version && current()
    if (!stack.length)
      filters = Object.fromEntries(
        Object.entries(fields)
          .map(([k, f]) => [k, f.value.trim()])
          .filter(([, s]) => s)
      )
    records.replaceChildren(note('正在查询冰山委托…'))
    pager.replaceChildren()
    try {
      const page = await query({ ...filters, ...(stack.length ? { before: stack.at(-1) } : {}) })
      if (!ok()) return
      records.replaceChildren(
        table(
          page.items,
          [
            ['created', '委托时间 / 编号', (t, r) => pair(at(t * 1000), short(r.id))],
            ['owner', '顾客', short],
            ['symbol', '交易对 / 方向', (s, r) => pair(s + '/USDT', market(r) + ' · ' + side(r))],
            ['price', '限价 (USDT)'],
            ['quantity', '委托 / 成交', (q, r) => pair(q, '已成交 ' + r.filled)],
            ['iceberg', '展示 / 隐藏', (v) => pair(v.visibleQty, '隐藏 ' + v.hiddenQty)],
            ['remaining', '余量 / 冻结', (q, r) => pair(q, '冻结 ' + frozen(r))],
            ['state', '进度', (s, r) => pair(statuses[s], part(r.iceberg))]
          ],
          (r) => button('核对明细', () => detail(r), 'btn small ice-detail-open')
        )
      )
      if (stack.length) pager.append(button('上一页', () => load(stack.slice(0, -1)), 'btn small'))
      pager.append(note('第 ' + (stack.length + 1) + ' 页 · ' + page.items.length + ' 笔'))
      if (page.next) pager.append(button('下一页', () => load([...stack, page.next]), 'btn small'))
    } catch (e) {
      if (ok()) records.replaceChildren(el('p', { role: 'alert', class: 'bad' }, e.message))
    }
  }
  form.onsubmit = (e) => {
    e.preventDefault()
    load([])
  }
  load([])
  return () => {
    alive = false
    dialog?.close()
  }
}
