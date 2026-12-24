import { api, session } from './api.js'
import { el, button, table, beijingTime, note } from './ui.js'
import { ledgerAudit, walletHistory } from './ledger.js'
import { auditMarginLoans } from './margin-conditions.js'
import { units } from './earn-rules.js'

const markets = ['BTC', 'ETH', 'BNB', 'SOL']
const labels = { margin: '本逐仓', funding: '资金', spot: '现货' }
const opt = (value, title = value) => el('option', { value }, title)
const short = (v) => el('span', { title: v }, v.slice(0, 7) + '…' + v.slice(-5))
const wallet = (v) => labels[v] || v.slice(7) + ' 逐仓'
const identity = (v) => typeof v === 'string' && /^[a-f0-9-]{36}$/.test(v)
function consistent(r, q) {
  const keys = new Set()
  if (
    !identity(r?.id) ||
    !r.owner ||
    (q.uid && q.uid !== r.owner) ||
    !Array.isArray(r.items) ||
    r.items.length < 1 ||
    r.items.length > 8 ||
    !Array.isArray(r.sources) ||
    r.sources.length < 1 ||
    r.sources.length > 3 ||
    new Set(r.sources).size !== r.sources.length ||
    r.sources.some((s) => !Object.hasOwn(labels, s))
  )
    return false
  if (q.reference && q.reference !== r.id && !r.items.some((x) => x.repayment === q.reference)) return false
  if (!r.items.some((x) => (!q.symbol || x.symbol === q.symbol) && (!q.asset || x.asset === q.asset)))
    return false
  let count = 0
  for (const p of r.items) {
    const key = p.symbol + '/' + p.asset
    if (
      keys.has(key) ||
      !identity(p.repayment) ||
      !markets.includes(p.symbol) ||
      !['USDT', p.symbol].includes(p.asset) ||
      p.parts.length !== r.sources.length ||
      units(p.paid) <= 0n ||
      units(p.paid) !== units(p.principal) + units(p.interest) ||
      units(p.paid) > units(p.limit)
    )
      return false
    keys.add(key)
    if (!units(p.principalAfter) && !units(p.interestAfter)) count++
    let sum = 0n,
      max = 0n
    for (const [i, d] of p.parts.entries()) {
      const w = r.sources[i]
      if ((w === 'margin' ? 'margin:' + p.symbol : w) !== d.wallet || units(d.amount) > units(d.limit))
        return false
      if (w !== 'margin' && units(d.amount) > 0n && (!d.credit || !d.debit)) return false
      sum += units(d.amount)
      max += units(d.limit)
    }
    if (sum !== units(p.paid) || max !== units(p.limit)) return false
  }
  return count === r.cleared
}
function detail(r) {
  const d = el('dialog', { class: 'insurance-dialog exit-facts repay-facts', 'aria-label': '多账户还款回执' })
  const fact = (k, v) => [el('dt', {}, k), el('dd', {}, v)]
  d.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '多账户还款回执'),
      button('关闭', () => d.close(), 'btn small')
    ),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      fact('批次号', r.id),
      fact('顾客 UID', r.owner),
      fact('还款时间', beijingTime(r.atMs)),
      fact('账户顺序', r.sources.map((k) => labels[k]).join(' → '))
    ),
    ...r.items.map((p) =>
      el(
        'section',
        { class: 'exit-leg' },
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, p.symbol + ' 逐仓 · ' + p.paid + ' ' + p.asset),
          button(
            '逐仓流水 #' + p.movement,
            () => walletHistory(r.owner, 'margin:' + p.symbol, p.asset),
            'btn small'
          )
        ),
        el(
          'dl',
          { class: 'tron-receipt-facts' },
          fact('还款号', p.repayment),
          fact('核定上限', p.limit + ' ' + p.asset),
          fact('已还本金 / 利息', p.principal + ' / ' + p.interest),
          fact('剩余本金 / 利息', p.principalAfter + ' / ' + p.interestAfter),
          p.parts
            .filter((x) => x.amount !== '0')
            .map((x) =>
              fact(
                wallet(x.wallet) + '扣款',
                x.debit
                  ? button(
                      x.amount + ' ' + p.asset + ' · #' + x.debit + ' → #' + x.credit,
                      () => walletHistory(r.owner, x.wallet, p.asset),
                      'btn small repay-origin'
                    )
                  : x.amount + ' ' + p.asset
              )
            )
        )
      )
    )
  )
  d.addEventListener('close', () => d.remove(), { once: true })
  document.body.append(d)
  d.showModal()
  return d
}
export function repayDesk(host, owner) {
  let active = true,
    version = 0,
    q = {},
    trail = [],
    modal
  const login = session()
  const valid = () => active && session() === login
  const select = (name, title, items) =>
    el(
      'select',
      { name, 'aria-label': title },
      opt('', title),
      items.map((s) => opt(s))
    )
  const field = (name, title) => el('input', { name, placeholder: title, 'aria-label': title, maxlength: 64 })
  const output = el('div', { class: 'repay-records', 'aria-live': 'polite' })
  const form = el(
    'form',
    {
      class: 'toolbar drop-filters',
      onsubmit: (e) => {
        e.preventDefault()
        q = Object.fromEntries(
          Array.from(new FormData(form))
            .map(([k, v]) => [k, v.trim()])
            .filter(([, v]) => v)
        )
        trail = []
        load()
      }
    },
    select('symbol', '全部逐仓', markets),
    select('asset', '全部币种', ['USDT', ...markets]),
    field('uid', '顾客 UID'),
    field('reference', '批次号或还款号'),
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        form.reset()
        trail = []
        q = {}
        load()
      },
      'btn small'
    )
  )
  host.append(
    el(
      'section',
      { class: 'panel repay-desk' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '多账户还款'),
        el(
          'div',
          { class: 'row' },
          button('核对逐仓借贷', auditMarginLoans, 'btn small'),
          button('核对总账', ledgerAudit, 'btn small')
        )
      ),
      note('筛选后展示包含匹配负债的完整批次，可从回执进入扣款账户和逐仓流水。'),
      form,
      output
    )
  )
  async function load() {
    if (!valid()) return
    const v = ++version
    output.replaceChildren(note('正在核对还款记录…'))
    try {
      const params = new URLSearchParams({ scope: 'platform', limit: '20', ...q })
      if (trail.length) params.set('before', trail.at(-1))
      const p = await api('/margin/repayments?' + params)
      if (!valid() || version !== v) return
      if (
        p.owner !== owner ||
        p.scope !== 'platform' ||
        !Array.isArray(p.items) ||
        p.items.length > 20 ||
        !p.items.every((r) => consistent(r, q)) ||
        (p.next !== null && (p.items.length !== 20 || p.next !== p.items.at(-1).seq))
      )
        throw Error('多账户还款明细未通过核对')
      output.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, '还款批次 · 第 ' + (trail.length + 1) + ' 页'),
          el(
            'div',
            { class: 'row' },
            trail.length
              ? button(
                  '上一页',
                  () => {
                    trail.pop()
                    load()
                  },
                  'btn small'
                )
              : null,
            p.next
              ? button(
                  '下一页',
                  () => {
                    trail.push(p.next)
                    load()
                  },
                  'btn small'
                )
              : null,
            button('刷新', load, 'btn small')
          )
        ),
        table(
          p.items,
          [
            ['atMs', '还款时间（北京）', (t) => beijingTime(t).replace(' 北京时间', '')],
            ['owner', '顾客 UID', short],
            ['id', '批次号', short],
            ['items', '逐仓', (items) => [...new Set(items.map((p) => p.symbol))].join(' / ')],
            ['sources', '账户顺序', (s) => s.map((k) => labels[k]).join(' → ')],
            ['cleared', '还清 / 还款', (n, r) => n + ' / ' + r.items.length + ' 笔']
          ],
          (r) =>
            button(
              '查看回执',
              () => {
                if (valid()) modal = detail(r)
              },
              'btn small repay-detail'
            )
        )
      )
    } catch (e) {
      if (valid() && v === version) output.replaceChildren(note(e.message), button('重试', load, 'btn small'))
    }
  }
  load()
  return () => {
    active = false
    version++
    modal?.close()
  }
}
