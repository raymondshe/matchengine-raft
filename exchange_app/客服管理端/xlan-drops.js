import { api, act, session } from './api.js'
import { el, button, table, beijingTime, note } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
import { earnAssets, units } from './earn-rules.js'

const base = '/xlan/drops'
const periods = { 1: '近 1 小时', 24: '近 1 天', 168: '近 7 天', 720: '近 30 天' }
const option = (value, label) => el('option', { value }, label)
const field = (name, input) => el('label', { class: 'drop-field' }, name, input)
const facts = (pairs) =>
  el(
    'dl',
    { class: 'tron-receipt-facts' },
    pairs.map(([k, v]) => [el('dt', {}, k), el('dd', {}, String(v))])
  )
const short = (s) => el('span', { title: s }, s.slice(0, 7) + '…' + s.slice(-4))
const amount = (n, t) => n + ' ' + t.asset
const nonce = () =>
  Array.from(crypto.getRandomValues(new Uint8Array(18)), (b) => b.toString(16).padStart(2, '0')).join('')
const snapshot = (t) => [
  ['持仓统计', periods[(t.endMs - t.startMs) / 3600000]],
  ['起始时间', beijingTime(t.startMs)],
  ['截止时间', beijingTime(t.endMs)],
  ['每人计入上限', t.cap + ' XLAN'],
  ['符合条件', t.holders + ' 人'],
  ['预计入账', t.recipients + ' 人'],
  ['单户最高', amount(t.largest, t)],
  ['预计发放', amount(t.planned, t)],
  ['预计退回', amount(t.refund, t)],
  ['快照摘要', t.commitment]
]
const same = (x, y) =>
  !!x && !!y && Object.keys(x).length === Object.keys(y).length && Object.keys(x).every((k) => x[k] === y[k])
function validate(q, request, owner) {
  const t = q?.terms
  if (
    !t ||
    typeof q.authenticatorRequired !== 'boolean' ||
    t.owner !== owner ||
    t.asset !== request.asset ||
    !/^[0-9a-f]{64}$/.test(q.stamp) ||
    !/^[0-9a-f]{64}$/.test(t.commitment) ||
    units(t.cap) !== units(request.cap) ||
    units(request.budget) !== units(t.budget) ||
    units(t.planned) + units(t.refund) !== units(t.budget) ||
    units(t.largest) > units(t.planned) ||
    units(t.largest) === 0n ||
    !Number.isSafeInteger(q.serverMs) ||
    !Number.isSafeInteger(t.startMs) ||
    !Number.isSafeInteger(t.endMs) ||
    !Number.isSafeInteger(t.recipients) ||
    !Number.isSafeInteger(t.holders) ||
    t.holders < t.recipients ||
    t.recipients < 1 ||
    t.endMs - t.startMs !== request.hours * 3600000 ||
    t.endMs > q.serverMs ||
    t.expiresMs <= q.serverMs ||
    t.expiresMs - t.endMs !== 120000
  )
    throw Error('试算结果与发布条件不符，请重新核对')
}
export function dropDesk(host, owner) {
  const login = session(),
    slot = 'exchange.staff.xlan.drop.' + owner
  let active = true,
    version = 0,
    modal,
    busy = false,
    timer,
    info,
    query = {},
    mode = 'rounds',
    trail = []
  const live = () => active && login === session()
  const header = el('section', { class: 'panel drop-overview' }),
    records = el('section', { class: 'panel drop-records', 'aria-live': 'polite' })
  const message = el('div', { role: 'status', 'aria-live': 'polite', class: 'drop-feedback' })
  const campaign = el('input', { placeholder: '完整活动编号', 'aria-label': '活动编号', maxlength: 36 })
  const uid = el('input', { placeholder: '顾客账户 UID', 'aria-label': '顾客 UID', maxlength: 64 })
  const record = el('input', { placeholder: '空投回执编号', 'aria-label': '空投回执编号', maxlength: 36 })
  const coin = el(
    'select',
    { 'aria-label': '筛选币种' },
    option('', '全部币种'),
    earnAssets.map((s) => option(s, s))
  )
  const form = el(
    'form',
    {
      class: 'toolbar drop-filters',
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    coin,
    campaign,
    uid,
    record,
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        campaign.value = uid.value = record.value = coin.value = ''
        search()
      },
      'btn small'
    )
  )
  const toolbar = el('div', { class: 'toolbar' })
  host.append(header, message, el('section', { class: 'panel drop-search' }, toolbar, form), records)
  function pending() {
    const raw = sessionStorage.getItem(slot)
    if (!raw) return null
    const x = JSON.parse(raw)
    if (x.owner !== owner || x.body?.kind !== 'xlan_drop_publish' || !/^[a-f0-9]{36}$/.test(x.nonce))
      throw Error('待核对请求与当前账户不符')
    return x
  }
  function dialog(title, body) {
    if (modal?.open) modal.close()
    const d = el('dialog', { class: 'insurance-dialog drop-dialog', 'aria-label': title })
    modal = d
    d.append(
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, title),
        button('关闭', () => d.close(), 'btn small')
      ),
      body
    )
    d.addEventListener(
      'close',
      () => {
        d.remove()
        if (modal === d) modal = null
      },
      { once: true }
    )
    document.body.append(d)
    d.showModal()
    return d
  }
  function report(msg, failed = false) {
    message.replaceChildren(el('div', { class: 'panel ' + (failed ? 'bad' : '') }, msg))
  }
  function acknowledge(result, p) {
    if (
      !result?.id ||
      result.owner !== owner ||
      !same(result.terms, p.body.terms) ||
      !result.debit ||
      !result.reserve
    )
      throw Error('回执与原申请不符')
    if (pending()?.nonce === p.nonce) sessionStorage.removeItem(slot)
    report('已确认空投 #' + result.seq + '，预算已划入专户。活动编号 ' + result.id)
    filter('rounds', result.id)
  }
  async function reconcile() {
    if (busy || !live()) return
    busy = true
    try {
      const p = pending()
      if (!p) return
      const r = await api(base + '/resolve', 'POST', p.body, p.nonce)
      if (!live()) return
      if (r.owner !== owner || r.operation !== p.nonce) throw Error('原请求与当前管理员不符')
      if (r.status === 'posted') acknowledge(r.item, p)
      else if (r.status === 'abandoned' && r.item === null) {
        if (pending()?.nonce === p.nonce) sessionStorage.removeItem(slot)
        report('原请求未扣款，已关闭该编号。可重新试算。')
        read()
      } else throw Error('未能核对发布状态')
    } catch (e) {
      if (live()) showPending(e.message)
    } finally {
      busy = false
    }
  }
  function showPending(text = '') {
    if (!pending()) return
    message.replaceChildren(
      el(
        'div',
        { class: 'panel' },
        note(text || '上次发布结果待确认。核对时会找回原回执，未入账的申请将终止。'),
        button('核对原申请', reconcile, 'btn small drop-resolve')
      )
    )
  }
  async function publish(q, d, err, submit, otp, factor, expiry) {
    if (busy || !live() || pending() || performance.now() >= expiry) return
    const code = factor.hidden ? '' : otp.value.trim()
    if (!factor.hidden && !/^\d{6}$/.test(code)) {
      err.textContent = '请输入六位验证器动态码'
      otp.focus()
      return
    }
    otp.value = ''
    err.textContent = ''
    const p = { owner, nonce: nonce(), body: { kind: 'xlan_drop_publish', terms: q.terms, stamp: q.stamp } }
    busy = true
    submit.disabled = true
    try {
      sessionStorage.setItem(slot, JSON.stringify(p))
      // A lost reply must be resolved with the public terms only.
      const body = code ? { ...p.body, verification: { authenticatorCode: code } } : p.body
      const result = await api('/command', 'POST', body, p.nonce)
      if (!live()) return
      d.close()
      acknowledge(result, p)
    } catch (e) {
      if (!live()) return
      if (e.status >= 400 && e.status < 500 && e.status !== 401 && e.status !== 408) {
        if (pending()?.nonce === p.nonce) sessionStorage.removeItem(slot)
        err.textContent = e.message
        if (!d.open) report(e.message, true)
        else if ((e.status === 428 || (code && e.status === 422)) && performance.now() < expiry) {
          factor.hidden = false
          submit.disabled = false
          otp.focus()
        }
      } else {
        d.close()
        if (pending()) showPending()
        else report(e.message, true)
      }
    } finally {
      busy = false
    }
  }
  function review(q) {
    const t = q.terms,
      err = el('div', { class: 'bad', role: 'alert' }),
      clock = el('small', {})
    const otp = el('input', {
      name: 'authenticatorCode',
      type: 'password',
      inputmode: 'numeric',
      autocomplete: 'one-time-code',
      maxlength: 6,
      placeholder: '6 位动态码'
    })
    const factor = el('div', { hidden: !q.authenticatorRequired }, field('验证器动态码', otp))
    const submit = button(
      '确认拨款并发放',
      () => publish(q, d, err, submit, otp, factor, expiry),
      'btn primary drop-submit'
    )
    const d = dialog(
      '确认持币空投',
      el(
        'div',
        { class: 'stack' },
        el('h3', {}, '从资金账户拨出 ' + amount(t.budget, t)),
        facts(snapshot(t)),
        note('奖励将发到顾客现货账户。确认后不可撤销，尾差退回原账户。'),
        clock,
        factor,
        err,
        submit
      )
    )
    const expiry = performance.now() + q.terms.expiresMs - q.serverMs
    function update() {
      const s = Math.max(0, Math.ceil((expiry - performance.now()) / 1000))
      clock.textContent = s ? '试算有效期还剩 ' + s + ' 秒' : '试算已过期，请重新试算'
      if (!s) submit.disabled = true
    }
    const handle = setInterval(update, 500)
    update()
    d.addEventListener(
      'close',
      () => {
        clearInterval(handle)
        otp.value = ''
      },
      { once: true }
    )
  }
  function create() {
    if (!live() || busy || !info || pending()) return
    const currency = el(
      'select',
      { name: 'asset' },
      earnAssets.map((s) => option(s, s))
    )
    const hours = el(
      'select',
      { name: 'hours' },
      Object.entries(periods).map(([v, label]) => option(v, label))
    )
    hours.value = '24'
    const budget = el('input', {
      name: 'budget',
      inputmode: 'decimal',
      placeholder: '从管理员资金账户扣除',
      maxlength: 21
    })
    const cap = el('input', { name: 'cap', inputmode: 'decimal', value: '100000000', maxlength: 20 })
    const balance = note(''),
      err = el('div', { class: 'bad', role: 'alert' }),
      submit = el('button', { type: 'submit', class: 'btn primary drop-preview' }, '试算分配')
    const form = el(
      'form',
      { class: 'stack' },
      el(
        'div',
        { class: 'earn-fields' },
        field('奖励币种', currency),
        field('持仓统计时段', hours),
        field('奖励预算', budget),
        field('每人计入上限（XLAN）', cap)
      ),
      balance,
      note('按各段 XLAN 余额与持有时长分配。每段超过个人上限的部分不计入。不扣减顾客 XLAN。'),
      err,
      submit
    )
    function update() {
      balance.textContent = '资金账户可用 ' + info.funds[currency.value].funding + ' ' + currency.value
    }
    currency.onchange = update
    update()
    const d = dialog('发起持币空投', form)
    form.onsubmit = async (e) => {
      e.preventDefault()
      if (submit.disabled || !live()) return
      err.textContent = ''
      submit.disabled = true
      try {
        const req = {
          asset: currency.value,
          hours: Number(hours.value),
          budget: budget.value.trim(),
          cap: cap.value.trim()
        }
        if (
          units(req.budget) < 1n ||
          units(req.budget) > 100000000000000000n ||
          units(req.budget) > units(info.funds[req.asset].funding)
        )
          throw Error('请核对预算和资金账户余额')
        if (units(req.cap) < 1n || units(req.cap) > 10000000000000000n)
          throw Error('每人计入上限为 0.00000001 至 1 亿 XLAN')
        const q = await api(base + '/preview', 'POST', req)
        if (!live() || !d.open) return
        validate(q, req, owner)
        d.close()
        review(q)
      } catch (e) {
        err.textContent = e.message
      } finally {
        submit.disabled = false
      }
    }
  }
  function grant() {
    const err = el('div', { role: 'alert', class: 'bad' })
    const d = dialog(
      '领取管理员联调余额',
      el(
        'div',
        { class: 'stack' },
        note(
          '仅用于当前隔离联调库，每个管理员限领一次。确认后资金账户增加 ' +
            info.sandboxGrant.grantUsdt +
            ' 测试 USDT。'
        ),
        err,
        button(
          '确认领取',
          async () => {
            if (busy || !live()) return
            busy = true
            try {
              await act({ kind: 'sandbox_admin_fund' })
              if (live()) {
                d.close()
                read()
              }
            } catch (e) {
              err.textContent = e.message
            } finally {
              busy = false
            }
          },
          'btn primary'
        )
      )
    )
  }
  function filter(view, id = '') {
    mode = view
    campaign.value = id
    uid.value = record.value = coin.value = ''
    search()
  }
  function search() {
    query = {}
    trail = []
    for (const [key, f] of Object.entries({
      campaign,
      asset: coin,
      ...(mode === 'receipts' ? { uid, id: record } : {})
    }))
      if (f.value.trim()) query[key] = f.value.trim()
    read()
  }
  function round(r) {
    const t = r.terms
    const d = dialog(
      '空投活动 #' + r.seq,
      el(
        'div',
        { class: 'stack' },
        facts([
          ['活动编号', r.id],
          ['出资账户', r.sponsor],
          ['预算', amount(t.budget, t)],
          ['扣款 / 备付流水', '#' + r.debit + ' → #' + r.reserve],
          ...snapshot(t),
          ['已处理', r.done + ' / ' + t.holders + ' 人'],
          ['实际发放', amount(r.paid, t)],
          [
            '余数退回',
            r.returned ? '#' + r.giveback + ' → #' + r.returned : r.completedMs ? '无余数' : '待结算'
          ],
          ['完成时间', r.completedMs ? beijingTime(r.completedMs) : '正在发放']
        ]),
        el(
          'div',
          { class: 'toolbar' },
          button(
            '查看发放清单',
            () => {
              d.close()
              filter('receipts', r.id)
            },
            'btn small'
          ),
          button('空投专户流水', () => walletHistory(r.sponsor, 'xlan_pool', t.asset), 'btn small')
        )
      )
    )
  }
  function proof(r) {
    dialog(
      '持币空投凭证',
      el(
        'div',
        { class: 'stack' },
        facts([
          ['顾客 UID', r.owner],
          ['活动编号', r.campaign],
          ['回执编号', r.id],
          ['时间', beijingTime(r.createdMs)],
          ['现货到账', amount(r.amount, r)],
          ['专户 / 现货流水', r.credit ? '#' + r.debit + ' → #' + r.credit : '低于最小单位，未入账'],
          ['预算', amount(r.budget, r)],
          ['持仓统计', beijingTime(r.startMs) + ' 至 ' + beijingTime(r.endMs)],
          ['每人计入上限', r.cap + ' XLAN'],
          ['期初 / 期末 XLAN', r.opening + ' / ' + r.closing],
          ['个人权重', r.weight],
          ['全部权重', r.totalWeight],
          ['快照摘要', r.commitment]
        ]),
        note('权重单位为 0.00000001 XLAN 持有 1 毫秒。按预算乘以个人权重占比，向下取整至 8 位小数。'),
        button('现货账户流水', () => walletHistory(r.owner, 'spot', r.asset), 'btn small')
      )
    )
  }
  function drawTop() {
    const tools = el(
      'div',
      { class: 'toolbar' },
      info.sandboxGrant && !info.sandboxGrant.claimed
        ? button('领取管理员联调余额', grant, 'btn small')
        : null,
      button('核对总账', ledgerAudit, 'btn small'),
      button('发起空投', create, 'btn small primary drop-create')
    )
    tools.lastChild.disabled = !!pending()
    header.replaceChildren(
      el('div', { class: 'panel-head' }, el('h2', {}, '星澜币持有奖励'), tools),
      note('按历史 XLAN 持仓和时长分配。发布前先核对金额与人数，同币种上一期结算完毕后可再次发布。'),
      el(
        'div',
        { class: 'drop-balances' },
        earnAssets.map((s) =>
          el(
            'div',
            {},
            el('small', {}, s + ' · 可用'),
            el('strong', {}, info.funds[s].funding),
            el('small', {}, '备付 ' + info.funds[s].reserved)
          )
        )
      )
    )
    showPending()
  }
  async function read() {
    if (!live()) return
    const v = ++version,
      byPerson = mode === 'receipts'
    clearTimeout(timer)
    uid.hidden = record.hidden = !byPerson
    toolbar.replaceChildren(
      button('空投活动', () => filter('rounds'), 'btn small' + (byPerson ? '' : ' primary')),
      button('发放清单', () => filter('receipts'), 'btn small' + (byPerson ? ' primary' : ''))
    )
    const q = new URLSearchParams({ scope: 'platform', limit: 20, ...query })
    if (trail.length) q.set('before', trail.at(-1))
    try {
      const [data, head] = await Promise.all([
        api(base + (byPerson ? '/receipts' : '') + '?' + q),
        byPerson ? api(base + '?scope=platform') : null
      ])
      if (!live() || version !== v) return
      info = head || data
      if (
        data.scope !== 'platform' ||
        data.owner !== owner ||
        info.scope !== 'platform' ||
        info.owner !== owner ||
        !data.items.every(
          (x) =>
            (!query.campaign || (byPerson ? x.campaign : x.id) === query.campaign) &&
            (!query.asset || query.asset === (byPerson ? x.asset : x.terms.asset)) &&
            (!query.uid || x.owner === query.uid) &&
            (!query.id || x.id === query.id)
        )
      )
        throw Error('空投记录与筛选条件不符')
      drawTop()
      const pager = el(
        'div',
        { class: 'toolbar' },
        trail.length
          ? button(
              '上一页',
              () => {
                trail.pop()
                read()
              },
              'btn small'
            )
          : null,
        '第 ' + (trail.length + 1) + ' 页',
        data.next
          ? button(
              '下一页',
              () => {
                trail.push(data.next)
                read()
              },
              'btn small'
            )
          : null,
        button('刷新', read, 'btn small')
      )
      function date(t) {
        return beijingTime(t).replace(' 北京时间', '')
      }
      const columns = byPerson
        ? [
            ['createdMs', '时间（北京）', date],
            ['campaign', '活动编号', short],
            ['owner', '顾客 UID', short],
            ['id', '凭证编号', short],
            ['amount', '现货到账', (n, r) => amount(n, r)],
            ['credit', '入账流水', (s) => (s ? '#' + s : '不足最小单位')]
          ]
        : [
            ['seq', '期数', (s) => '#' + s],
            ['createdMs', '发布时间（北京）', date],
            ['id', '活动编号', short],
            ['terms', '预算', (t) => amount(t.budget, t)],
            ['terms', '统计时段', (t) => periods[(t.endMs - t.startMs) / 3600000]],
            ['done', '处理进度', (d, r) => d + ' / ' + r.terms.holders],
            ['paid', '已发放', (n, r) => amount(n, r.terms)],
            ['state', '状态', (s) => (s === 'completed' ? '已结算' : '发放中')]
          ]
      records.replaceChildren(
        el('div', { class: 'panel-head' }, el('h2', {}, byPerson ? '发放清单' : '空投活动'), pager),
        data.items.length
          ? table(data.items, columns, (r) =>
              byPerson
                ? button('核对回执', () => proof(r), 'btn small')
                : button('活动详情', () => round(r), 'btn small')
            )
          : note(
              byPerson
                ? '没有符合条件的回执。'
                : '暂无活动。顾客产生有实收手续费的成交并启用 XLAN 后，才会有持仓记录。'
            )
      )
      if (info.items.some((r) => r.state === 'paying')) timer = setTimeout(read, 2400)
    } catch (e) {
      if (live() && version === v) records.replaceChildren(note(e.message), button('重试', read, 'btn small'))
    }
  }
  read()
  return () => {
    active = false
    version++
    clearTimeout(timer)
    modal?.close()
  }
}
