import { exposureDialog } from './exposure.js'
import { spotBasis } from './spot-basis.js'
import { balanceDays } from './balance-days.js'
import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
const names = {
  funding: '资金账户',
  spot: '现货账户',
  futures: '合约账户',
  withdrawal: '提币冻结',
  merchant_bond: 'U 商保证金',
  earn: '活期赚币'
}
const pocket = (w) => names[w] || (w.startsWith('margin:') ? w.slice(7) + ' 逐仓' : w)
const sources = {
  order: '交易挂单',
  condition: '条件委托预留',
  proceeds: '组合委托所得',
  position: '合约保证金',
  convert: '限价闪兑',
  ad: '卖币广告库存',
  escrow: 'C2C 订单托管',
  withdrawal: '提币及手续费',
  launch: 'XLAN 奖励池',
  bond: 'U 商保证金'
}
const amount = (s) => s ?? '—'
function identity(r, actor, owner) {
  if (!r || r.actor !== actor || r.owner !== owner || r.scope !== 'platform' || !Array.isArray(r.items))
    throw Error('返回数据与查询账户不一致')
}
function detail(actor, owner, b, active) {
  const d = el('dialog', {
    class: 'insurance-dialog twap-info portfolio-reserves',
    'aria-label': '顾客冻结明细'
  })
  const status = el('div', { class: 'stack' })
  d.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, pocket(b.wallet) + ' · ' + b.asset + ' 冻结明细'),
      button('关闭', () => d.close(), 'btn small')
    ),
    note('顾客 UID ' + owner),
    status
  )
  document.body.append(d)
  d.showModal()
  let request = 0
  d.addEventListener(
    'close',
    () => {
      request++
      d.remove()
    },
    { once: true }
  )
  async function read(trail) {
    const version = ++request,
      current = () => d.open && active() && version === request
    status.replaceChildren(note('正在核对…'))
    const args = new URLSearchParams({
      scope: 'platform',
      uid: owner,
      wallet: b.wallet,
      asset: b.asset,
      limit: 20
    })
    if (trail.length) args.set('before', trail.at(-1))
    try {
      const r = await api('/wallets/reserves?' + args)
      if (!current()) return
      identity(r, actor, owner)
      if (
        r.wallet !== b.wallet ||
        r.asset !== b.asset ||
        r.offset !== trail.length * 20 ||
        !r.items.every(
          (x) =>
            x.wallet === r.wallet &&
            x.asset === r.asset &&
            x.state === 'reserved' &&
            Object.hasOwn(sources, x.source)
        )
      )
        throw Error('冻结明细与所选钱包不一致')
      const sum = el(
        'div',
        { class: 'panel-head' },
        el(
          'strong',
          {},
          '钱包冻结 ' + r.held + ' · 业务占用 ' + r.explained + ' ' + r.asset + ' · ' + r.count + ' 笔'
        ),
        button('资金流水', () => walletHistory(owner, r.wallet, r.asset), 'btn small')
      )
      const controls = el(
        'div',
        { class: 'toolbar' },
        button('刷新', () => read([]), 'btn small'),
        trail.length ? button('上一页', () => read(trail.slice(0, -1)), 'btn small') : null,
        note('第 ' + (trail.length + 1) + ' 页'),
        r.next ? button('下一页', () => read([...trail, r.next]), 'btn small') : null
      )
      status.replaceChildren(
        sum,
        note(beijingTime(r.serverMs)),
        table(r.items, [
          ['created', '创建时间', (n) => beijingTime(n * 1000)],
          ['source', '来源', (s) => sources[s]],
          ['symbol', '相关币种', (s) => s || '—'],
          ['amount', '冻结数量'],
          ['reference', '业务编号']
        ]),
        controls
      )
      if (r.held !== r.explained)
        status.prepend(el('strong', { class: 'bad' }, '存在冻结差额，请核对总账与明细'))
    } catch (e) {
      if (current())
        status.replaceChildren(
          note(e.message),
          button('重新读取', () => read([]), 'btn small')
        )
    }
  }
  read([])
  return d
}
export function portfolioDesk(host, actor, initial = '') {
  const login = session(),
    input = el('input', {
      type: 'search',
      value: initial,
      required: true,
      maxlength: 64,
      placeholder: '完整顾客 UID',
      'aria-label': '资产顾客 UID'
    })
  let alive = true,
    version = 0,
    dialog
  const results = el('div', { class: 'portfolio-results stack', 'aria-live': 'polite' })
  const form = el(
    'form',
    { class: 'toolbar portfolio-query' },
    input,
    el('button', { type: 'submit', class: 'btn primary' }, '查询'),
    button(
      '清空',
      () => {
        input.value = ''
        reset()
        input.focus()
      },
      'btn small'
    )
  )
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '资产分析'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      form,
      results
    )
  )
  function reset() {
    version++
    dialog?.close()
    results.replaceChildren(note('可从「账户与 U 商」的顾客行进入，或按完整 UID 查询。'))
  }
  form.oninput = reset
  form.onsubmit = (e) => {
    e.preventDefault()
    load()
  }
  async function load() {
    reset()
    const owner = input.value.trim()
    if (!owner) return
    const n = version,
      current = () => alive && session() === login && n === version && owner === input.value.trim()
    results.replaceChildren(note('读取顾客钱包、持仓和逐仓负债…'))
    try {
      const r = await api('/wallets/portfolio?' + new URLSearchParams({ scope: 'platform', uid: owner }))
      if (!current()) return
      identity(r, actor, owner)
      if (!r.details || typeof r.reconciled !== 'boolean') throw Error('未取得业务占用明细')
      const t = r.total
      const header = el(
        'div',
        { class: 'panel-head' },
        note('顾客 ' + owner + ' · ' + beijingTime(r.asOfMs)),
        el(
          'div',
          { class: 'toolbar' },
          button('合约风险',()=>{dialog=exposureDialog(actor,owner,current)},'btn small desk-exposure-open'),
          button('现货成本',()=>{dialog=spotBasis(actor,owner,current)},'btn small desk-basis-open'),
          button(
            '每日余额',
            () => {
              dialog = balanceDays(actor, owner, null, current, pocket)
            },
            'btn small'
          ),
          button('刷新', load, 'btn small')
        )
      )
      const stats = el(
        'div',
        { class: 'customer-equity' },
        Object.entries({
          net: '净资产估值',
          gross: '资产总值',
          debt: '逐仓负债',
          unrealized: '合约浮盈亏'
        }).map(([k, label]) =>
          el('div', {}, el('span', {}, label + ' · USDT'), el('strong', {}, amount(t[k])))
        )
      )
      const main = table(
        r.items,
        [
          ['wallet', '账户', pocket],
          ['asset', '币种'],
          ['free', '可用 / 持仓'],
          ['held', '冻结'],
          ['explained', '来源合计', (v, b) => el('span', { class: v !== b.held ? 'bad' : '' }, v)],
          ['principal', '本金'],
          ['interest', '利息'],
          ['net', '净值 USDT', (v, b) => (b.excluded ? '不计估值' : amount(v))]
        ],
        (b) => [
          b.locks || b.held !== '0'
            ? button(
                '冻结明细',
                () => {
                  dialog = detail(actor, owner, b, current)
                },
                'btn small'
              )
            : null,
          button(
            '每日余额',
            () => {
              dialog = balanceDays(actor, owner, b, current, pocket)
            },
            'btn small'
          ),
          button('流水', () => walletHistory(owner, b.wallet, b.asset), 'btn small')
        ]
      )
      const quotes = el(
        'details',
        {},
        el('summary', {}, '核对估值依据与持仓'),
        table(r.quotes, [
          ['symbol', '币种'],
          ['venue', '来源', (v) => (v === 'spot' ? '现货参考价' : '永续标记价')],
          ['price', '价格 USDT', (p, q) => (q.fresh ? p : '已缺失或过期')],
          ['observedMs', '采样时间', (t) => (t ? beijingTime(t) : '—')]
        ]),
        table(r.positions, [
          ['symbol', '合约'],
          ['open', '在持仓位'],
          ['unrealized', '浮盈亏 USDT']
        ])
      )
      results.replaceChildren(
        header,
        stats,
        el(
          'div',
          { class: r.reconciled ? 'muted' : 'bad' },
          (r.reconciled ? '冻结金额与业务占用一致' : '存在冻结差异，请核对总账') + ' · 截至流水 #' + r.through
        ),
        main,
        quotes
      )
      if (t.net === null) results.insertBefore(note('部分参考价未更新，暂不显示总净值。'), main)
    } catch (e) {
      if (current()) results.replaceChildren(note(e.message), button('重试', load, 'btn small'))
    }
  }
  if (initial) load()
  else reset()
  return () => {
    alive = false
    reset()
  }
}
