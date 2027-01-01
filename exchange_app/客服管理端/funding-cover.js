import { api, session } from './api.js'
import { el, button, table, beijingTime, note, detailPanel } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
export const coverStates = {
  armed: '待结算',
  stopped: '已撤销',
  waived: '本期免收',
  blocked: '账户受限',
  device: '设备授权失效',
  no_charge: '无应付',
  sufficient: '合约余额充足',
  empty: '无可用补足额',
  partial: '部分补足',
  covered: '已足额补足'
}
export const coverName = (k) => coverStates[k] || k

const markets = ['BTC', 'ETH', 'BNB', 'SOL']
const wallet = (k) => (k === 'spot' ? '现货' : '资金')
const brief = (id) => id.slice(0, 8) + '…' + id.slice(-4)
const fmt = (x) => (x == null ? '—' : x + ' USDT')
const seq = (x) => typeof x === 'string' && /^[1-9]\d{0,18}$/.test(x)
function value(x) {
  if (typeof x !== 'string' || !/^\d{1,31}(?:\.\d{1,8})?$/.test(x)) throw Error('补足金额格式异常')
  const [a, b = ''] = x.split('.')
  return BigInt(a + b.padEnd(8, '0'))
}
function check(r, q) {
  if (
    !r?.owner ||
    !r.id ||
    !seq(r.seq) ||
    !markets.includes(r.symbol) ||
    !['funding', 'spot'].includes(r.source) ||
    r.asset !== 'USDT' ||
    !Object.hasOwn(coverStates, r.state) ||
    (q.uid && r.owner !== q.uid) ||
    (q.symbol && r.symbol !== q.symbol) ||
    (q.reference && r.id !== q.reference)
  )
    return false
  const moved = value(r.amount)
  if (
    moved > value(r.cap) ||
    (moved
      ? !seq(r.debit) || !seq(r.credit) || BigInt(r.credit) !== BigInt(r.debit) + 1n
      : r.credit !== null || r.debit !== null)
  )
    return false
  if (r.state === 'armed' || r.state === 'stopped') return !moved && r.period == null && r.expected == null
  if (!seq(r.period)) return false
  const gap = value(r.expected) - value(r.futuresBefore)
  return (
    (gap > 0n ? gap : 0n) === moved + value(r.remaining) &&
    (!moved || value(r.sourceBefore) >= moved + value(r.keep)) &&
    Boolean(moved) === ['partial', 'covered'].includes(r.state)
  )
}
function detail(r, auditFunding) {
  const { modal, body } = detailPanel('资金费补足回执')
  modal.classList.add('cover-detail')
  const row = (k, v) => [el('dt', {}, k), el('dd', {}, v)]
  const action = (k, seq) =>
    button(
      (k === 'futures' ? '合约划入' : wallet(k) + '划出') + ' #' + seq,
      () => walletHistory(r.owner, k, 'USDT'),
      'btn small'
    )
  body.append(
    el('strong', {}, r.symbol + '/USDT 永续 · ' + coverName(r.state) + ' · ' + fmt(r.amount)),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      row('授权编号', r.id),
      row('顾客 UID', r.owner),
      row('授权时间', beijingTime(r.armedMs)),
      row('本期结算', beijingTime(r.endsMs)),
      row('处理时间', r.closedMs ? beijingTime(r.closedMs) : '等待结算'),
      row('账户路径', wallet(r.source) + ' → 合约'),
      row('补足上限', fmt(r.cap)),
      row('至少保留', fmt(r.keep)),
      r.period
        ? [
            row('结算费率', r.ratePercent == null ? '—' : r.ratePercent + '%'),
            row('结算标记价', fmt(r.mark)),
            row('来源可用', fmt(r.sourceBefore)),
            row('合约可用', fmt(r.futuresBefore)),
            row('当期应付', fmt(r.expected)),
            row('实际补足', fmt(r.amount)),
            row('补足后缺口', fmt(r.remaining))
          ]
        : null
    ),
    note('可用余额取自划转前。缺口按当期应付计算，实际扣费和未收付金额请查看周期对账。'),
    el(
      'div',
      { class: 'row' },
      r.credit ? [action(r.source, r.debit), action('futures', r.credit)] : null,
      r.period ? button('周期对账 #' + r.period, () => auditFunding(r), 'btn small primary') : null
    )
  )
  return modal
}
export function coverDesk(host, owner, auditFunding) {
  const login = session(),
    output = el('div', { class: 'cover-records', 'aria-live': 'polite' })
  let active = true,
    version = 0,
    modal,
    q = {},
    trail = []
  const live = () => active && session() === login
  const field = (name, placeholder) =>
    el('input', { name, placeholder, 'aria-label': placeholder, maxlength: 64 })
  function search(e) {
    e?.preventDefault()
    q = Object.fromEntries(
      Array.from(new FormData(form))
        .map(([k, v]) => [k, v.trim()])
        .filter(([, v]) => v)
    )
    trail = []
    load()
  }
  const form = el(
    'form',
    { class: 'toolbar drop-filters', onsubmit: search },
    el(
      'select',
      { name: 'symbol', 'aria-label': '合约' },
      el('option', { value: '' }, '全部合约'),
      markets.map((value) => el('option', { value }, value + '/USDT'))
    ),
    field('uid', '顾客 UID'),
    field('reference', '授权编号'),
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        form.reset()
        search()
      },
      'btn small'
    )
  )
  host.append(
    el(
      'section',
      { class: 'panel cover-desk' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '资金费补足'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note('每份授权只对一个合约的一期结算有效。金额单位为 USDT，授权时不冻结余额。'),
      form,
      output
    )
  )
  async function load() {
    if (!live()) return
    const v = ++version
    output.replaceChildren(note('正在核对授权记录…'))
    try {
      const args = new URLSearchParams({ scope: 'platform', limit: '20', ...q })
      if (trail.length) args.set('before', trail.at(-1))
      const p = await api('/funding/cover/history?' + args)
      if (v !== version || !live()) return
      if (
        p.owner !== owner ||
        p.scope !== 'platform' ||
        !Array.isArray(p.items) ||
        p.items.length > 20 ||
        !p.items.every((r, i) => check(r, q) && (!i || BigInt(p.items[i - 1].seq) > BigInt(r.seq))) ||
        (p.next !== null && (p.items.length !== 20 || p.items.at(-1).seq !== p.next))
      )
        throw Error('授权或划转明细未通过核对')
      output.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, '授权记录 · 第 ' + (trail.length + 1) + ' 页'),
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
            ['endsMs', '结算时间（北京）', (t) => beijingTime(t).replace(' 北京时间', '')],
            ['owner', '顾客 UID', brief],
            ['symbol', '合约'],
            ['source', '来源', wallet],
            ['cap', '上限'],
            ['expected', '应付'],
            ['amount', '补足'],
            ['state', '状态', coverName]
          ],
          (r) =>
            button(
              '查看回执',
              () => {
                if (live()) modal = detail(r, auditFunding)
              },
              'btn small cover-show'
            )
        )
      )
    } catch (e) {
      if (v === version && live())
        output.replaceChildren(
          el('div', { role: 'alert', class: 'bad' }, e.message),
          button('重试', load, 'btn small')
        )
    }
  }
  load()
  return () => {
    active = false
    modal?.close()
  }
}
