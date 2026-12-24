import { api, act, session } from './api.js'
import { el, button, beijingTime, note, table, dialog, feedback } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
const markets = { spot: '现货', margin: '逐仓', perp: '永续' }
const market = (r) => (r.wallet === 'futures' ? 'perp' : r.wallet === 'spot' ? 'spot' : 'margin')
export const states = {
  pending: '等待 BNB 结算',
  counted: '已计成交额',
  dust: '低于入账精度',
  credited: '已返费'
}
const short = (s) => el('span', { title: s }, s.slice(0, 7) + '…' + s.slice(-4))
const pair = (a, b) => el('div', {}, a, el('small', {}, b))
const dt = (k, v) => [el('dt', {}, k), el('dd', {}, v)]
const time = (n) => beijingTime(n).replace(' 北京时间', '')
const heading = (label, ...children) =>
  el('div', { class: 'panel-head' }, el('h2', {}, label), el('div', { class: 'row' }, children))
const receipt = (r) => {
  const d = el('dialog', { class: 'insurance-dialog exit-facts', 'aria-label': 'VIP 返费凭证' })
  d.append(
    heading(
      'VIP 返费凭证',
      button('关闭', () => d.close(), 'btn small')
    ),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      dt('顾客 UID', r.uid),
      dt('业务编号', r.id),
      dt(
        '成交',
        r.symbol + '/USDT · ' + markets[market(r)] + ' · ' + (r.maker ? '挂单' : '吃单') + ' · #' + r.fill
      ),
      dt('原委托', r.order),
      dt('成交时间', beijingTime(r.matchedMs)),
      dt('本笔成交额', r.volume + ' USDT'),
      dt('成交前现货及逐仓', r.spot + ' USDT'),
      dt('成交前永续', r.perp + ' USDT'),
      dt('成交前持有', r.xlan + ' XLAN'),
      dt('等级及返费比例', 'VIP ' + r.level + ' · ' + r.percent + '%'),
      r.xlanOffset !== '0' ? dt('XLAN 已返还', r.xlanOffset + ' ' + r.asset) : null,
      r.bnb
        ? dt('BNB 抵扣', { applied: '已扣 BNB', pending: '待结算', standard: '按原币收取' }[r.bnb])
        : null,
      dt('实收净手续费', r.asset ? r.basis + ' ' + r.asset : '等待确认'),
      dt('返费', r.asset ? r.amount + ' ' + r.asset + ' · ' + states[r.state] : states[r.state]),
      r.movement ? dt('平台 → 资金账户', '#' + r.debit + ' → #' + r.movement) : null,
      r.settledMs ? dt('结算时间', beijingTime(r.settledMs)) : null,
      dt('生效版本', r.revision)
    ),
    el(
      'div',
      { class: 'row' },
      r.movement ? button('核对资金流水', () => walletHistory(r.uid, 'funding', r.asset), 'btn small') : null
    )
  )
  d.addEventListener('close', () => d.remove(), { once: true })
  document.body.append(d)
  d.showModal()
  return d
}
const cols = [
  ['matchedMs', '时间（北京）', (v) => time(v)],
  ['uid', '顾客 / 返费编号', (v, r) => pair(short(v), short(r.id))],
  ['symbol', '市场', (v, r) => pair(v + '/USDT', markets[market(r)] + ' · ' + (r.maker ? '挂单' : '吃单'))],
  ['volume', '成交额', (v) => v + ' USDT'],
  ['level', '等级', (v, r) => pair('VIP ' + v, r.percent + '%')],
  ['basis', '净手续费', (v, r) => (r.asset ? v + ' ' + r.asset : '待结算')],
  ['amount', '资金到账', (v, r) => pair(r.asset ? v + ' ' + r.asset : '—', states[r.state])]
]
const rules = (levels) =>
  table(levels.slice(1), [
    ['level', '等级', (n) => 'VIP ' + n],
    ['spot', '现货及逐仓 (USDT)'],
    ['perp', '永续 (USDT)'],
    ['xlan', '持有 XLAN'],
    ['percent', '返费比例', (n) => n + '%']
  ])
export function vipDesk(host, owner) {
  const login = session()
  let live = true,
    version = 0,
    query = {},
    modal,
    trail = []
  const current = () => live && login === session()
  const top = el('section', { class: 'panel vip-admin' }),
    result = el('section', { class: 'panel exit-records', 'aria-live': 'polite' })
  const status = el('div', { class: 'vip-check', 'aria-live': 'polite' })
  const scope = el(
    'select',
    { 'aria-label': '筛选市场' },
    el('option', { value: '' }, '全部市场'),
    Object.entries(markets).map(([value, label]) => el('option', { value }, label))
  )
  const uid = el('input', { placeholder: '顾客 UID', 'aria-label': '顾客 UID', maxlength: 64 })
  const ref = el('input', { placeholder: '返费编号或原委托号', 'aria-label': '业务编号', maxlength: 64 })
  const credits = el('input', { type: 'checkbox' })
  const form = el(
    'form',
    { class: 'toolbar exit-filters vip-filter' },
    scope,
    uid,
    ref,
    el('label', { class: 'row' }, credits, '仅已返费'),
    el('button', { class: 'btn primary small', type: 'submit' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = ref.value = scope.value = ''
        credits.checked = false
        apply()
      },
      'btn small'
    )
  )
  function apply() {
    query = {
      market: scope.value,
      uid: uid.value.trim(),
      reference: ref.value.trim(),
      credits: credits.checked
    }
    read([])
  }
  form.onsubmit = (e) => {
    e.preventDefault()
    apply()
  }
  host.append(
    top,
    el(
      'section',
      { class: 'panel' },
      heading(
        '返费记录',
        button('刷新', () => read(trail), 'btn small')
      ),
      form
    ),
    result
  )
  async function audit() {
    status.replaceChildren(note('正在重算等级与返费流水…'))
    try {
      const r = await api('/fees/audit')
      if (!current()) return
      if (!r.vip || !Number.isSafeInteger(r.mismatches)) throw Error('核对结果不完整')
      status.replaceChildren(
        el(
          'p',
          { class: r.mismatches ? 'bad' : '' },
          '会员成交 ' +
            r.vip.entries +
            ' 笔 · 实际返费 ' +
            r.vip.credits +
            ' 笔 · 手续费对账差异 ' +
            r.mismatches +
            ' 项'
        )
      )
      if (r.mismatches)
        status.append(
          table(r.issues, [
            ['id', '编号'],
            ['issue', '问题']
          ])
        )
    } catch (e) {
      if (current()) status.replaceChildren(note(e.message))
    }
  }
  function change(r) {
    if (!current()) return
    const p = r.policy,
      active = !p.active
    const terms = { kind: 'set_vip_program', version: 1, expected: p.revision, active }
    const label = active ? '开启 VIP 返费' : '暂停 VIP 返费'
    const fields = r.authenticatorRequired
      ? [{ key: 'code', type: 'password', label: '管理员验证器动态码', max: 6, placeholder: '6 位动态码' }]
      : []
    const msg = active
      ? '生效后所有顾客按每笔成交前的等级结算，包含此前挂出的订单。平台从实收净手续费中返还 5% 至 20%。历史成交不补发。'
      : '从下一笔成交起暂停新增计量和返费，已成交的待结算凭证继续兑现。原有计量按 30 天到期。'
    modal = dialog(
      label,
      fields,
      active ? '确认开启' : '确认暂停',
      async (values) => {
        if (!current()) throw Error('登录状态已变更')
        if (fields.length && !/^\d{6}$/.test(values.code)) throw Error('请输入六位动态码')
        let ack
        try {
          ack = await act({
            ...terms,
            ...(fields.length ? { verification: { authenticatorCode: values.code } } : {})
          })
        } catch (e) {
          if (!current()) return
          await read([])
          if (!e.status || e.status >= 500)
            throw Error('响应中断，请核对当前版本与变更记录。可按原申请重试。')
          throw e
        }
        if (!current()) return
        if (ack.active !== active || ack.revision === p.revision) throw Error('设置已变化，请刷新后核对')
        feedback('已' + (active ? '开启' : '暂停') + ' VIP 返费 · 版本 ' + ack.revision)
        await read([])
      },
      el('div', {}, note(msg), rules(r.levels))
    )
    const input = modal.querySelector('input')
    if (input) {
      input.setAttribute('autocomplete', 'one-time-code')
      input.inputMode = 'numeric'
    }
  }
  function display(r) {
    const p = r.policy
    const history = el(
      'details',
      { class: 'vip-history' },
      el('summary', {}, '查看等级门槛与最近变更'),
      rules(r.levels),
      r.changes.length
        ? table(r.changes, [
            ['revision', '版本'],
            ['active', '状态', (x) => (x ? '启用' : '暂停')],
            ['afterFill', '生效前末笔成交', (s) => '#' + s],
            ['actor', '管理员'],
            ['atMs', '时间（北京）', time]
          ])
        : note('该账本还未启用 VIP 返费')
    )
    const label = p.active ? '已开启' : p.revision === '0' ? '尚未开启' : '已暂停'
    top.replaceChildren(
      heading(
        'VIP 返费 · ' + label,
        button('核对手续费', audit, 'btn small vip-audit'),
        button('核对总账', ledgerAudit, 'btn small'),
        button(
          p.active ? '暂停返费' : '开启返费',
          () => change(r),
          'btn small vip-toggle ' + (p.active ? '' : 'primary')
        )
      ),
      note(
        '版本 ' +
          p.revision +
          ' · 近 30 天现货及逐仓或永续成交额达标，同时持有对应数量的 XLAN。返费直接记入顾客资金账户。'
      ),
      history,
      status
    )
    const s = r.summary,
      q = s.progress
    const total = s.totals.map((t) => t.amount + ' ' + t.asset).join(' · ') || '尚无返费到账'
    result.replaceChildren(
      heading((q ? '该顾客' : '全平台') + '累计返费'),
      el('p', { class: 'vip-sum' }, total),
      note(
        '共计入 ' +
          s.count +
          ' 笔收费成交' +
          (q
            ? ' · VIP ' +
              q.level +
              ' · 近 30 天现货及逐仓 ' +
              q.spot +
              ' USDT · 永续 ' +
              q.perp +
              ' USDT · 持有 ' +
              q.xlan +
              ' XLAN'
            : '') +
          '。下方筛选仅影响记录列表。'
      ),
      table(r.items, cols, (r) => [
        button(
          '凭证',
          () => {
            modal = receipt(r)
          },
          'btn small vip-proof'
        )
      ]),
      el(
        'div',
        { class: 'row vip-pages' },
        trail.length ? button('上一页', () => read(trail.slice(0, -1)), 'btn small') : null,
        note('第 ' + (trail.length + 1) + ' 页'),
        r.next ? button('下一页', () => read([...trail, r.next]), 'btn small') : null
      )
    )
  }
  async function read(pages) {
    const token = ++version
    const params = new URLSearchParams({ scope: 'platform', limit: '20' })
    for (const [k, v] of Object.entries(query)) if (v) params.set(k, String(v))
    if (pages.length) params.set('before', pages.at(-1))
    result.replaceChildren(note('正在核对成交…'))
    try {
      const r = await api('/fees/vip?' + params)
      if (!current() || token !== version) return
      if (
        r.owner !== owner ||
        r.scope !== 'platform' ||
        r.subject !== (query.uid || null) ||
        !r.policy ||
        r.policy.version !== 1 ||
        typeof r.policy.active !== 'boolean' ||
        typeof r.authenticatorRequired !== 'boolean' ||
        !Array.isArray(r.levels) ||
        r.levels.length !== 6 ||
        !Array.isArray(r.items) ||
        r.items.length > 20 ||
        !r.items.every(
          (x) =>
            x &&
            states[x.state] &&
            (!query.uid || x.uid === query.uid) &&
            (!query.reference || [x.id, x.order].includes(query.reference)) &&
            (!query.market || market(x) === query.market) &&
            (!query.credits || x.state === 'credited')
        ) ||
        !(r.next === null || (r.items.length === 20 && r.next === r.items.at(-1).seq))
      )
        throw Error('VIP 返回数据与筛选范围不符')
      trail = pages
      display(r)
    } catch (e) {
      if (!current() || token !== version) return
      top.replaceChildren(heading('VIP 返费'))
      result.replaceChildren(
        note(e.message),
        button('重新读取', () => read(pages))
      )
    }
  }
  read([])
  return () => {
    live = false
    version++
    if (modal?.open) modal.close()
  }
}
export async function openFeeBenefit(row, parent) {
  const login = session()
  const q = new URLSearchParams({ scope: 'platform', uid: row.uid, reference: row.vip.id })
  try {
    const r = await api('/fees/vip?' + q),
      item = r.items?.[0]
    if (!parent.open || login !== session()) return
    if (
      r.scope !== 'platform' ||
      r.subject !== row.uid ||
      r.items?.length !== 1 ||
      item.uid !== row.uid ||
      item.id !== row.vip.id ||
      item.order !== row.order ||
      item.fill !== row.fill ||
      item.level !== row.vip.level ||
      (row.vip.amount !== null && (item.amount !== row.vip.amount || item.asset !== row.vip.asset))
    )
      throw Error('返费凭证与原始成交不符，请刷新后核对')
    receipt(item)
  } catch (e) {
    if (parent.open && login === session()) feedback(e.message, true)
  }
}
