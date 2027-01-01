import { api, session } from './api.js'
import { el, button, table, beijingTime, note } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
import { earnAssets, units } from './earn-rules.js'

const base = '/launchpool'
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

const titles = {
  publish: '发布奖励池',
  pause: '暂停投入',
  resume: '恢复投入',
  stake: '投入',
  redeem: '赎回',
  settle: '到期结算',
  return: '期末退回'
}
const states = { open: '进行中', paused: '暂停投入', paying: '结算中', completed: '已结算' }
const span = (n) => (n % 1440 === 0 ? n / 1440 + ' 天' : n % 60 === 0 ? n / 60 + ' 小时' : n + ' 分钟')
const pair = (a, b) => el('div', { class: 'launch-pair' }, el('span', {}, a), el('small', {}, b))
function validate(q, body, owner) {
  const t = q?.terms
  if (
    t?.owner !== owner ||
    t.action !== body.action ||
    !earnAssets.includes(t.asset) ||
    typeof q.authenticatorRequired !== 'boolean' ||
    !/^[a-f0-9]{64}$/.test(q.stamp) ||
    !Number.isSafeInteger(q.serverMs) ||
    q.serverMs < t.quotedMs ||
    q.serverMs >= t.expiresMs ||
    t.expiresMs !== Math.min(t.quotedMs + 90000, t.endMs ?? Infinity) ||
    !t.id ||
    !t.pool ||
    (t.action === 'publish'
      ? t.pool !== t.id ||
        t.asset !== body.asset ||
        units(t.budget) !== units(body.budget) ||
        units(t.cap) !== units(body.cap) ||
        t.minutes !== body.minutes ||
        units(t.available) < units(t.budget) ||
        t.endMs !== null
      : t.pool !== body.pool)
  )
    throw Error('奖励池试算与操作不符，请重新核对')
}
export function launchDesk(host, owner, goGrant, sandbox) {
  const login = session(),
    slot = 'exchange.staff.launch.v1.' + owner
  let active = true,
    version = 0,
    modal,
    busy = false,
    timer,
    info,
    query = {},
    mode = 'rounds',
    toolbarMode = '',
    rendered = '',
    trail = []
  const live = () => active && login === session()
  const header = el('section', { class: 'panel drop-overview launch-overview' }),
    records = el('section', { class: 'panel drop-records launch-records', 'aria-live': 'polite' })
  const message = el('div', { role: 'status', 'aria-live': 'polite', class: 'drop-feedback' })
  const campaign = el('input', { placeholder: '完整活动编号', 'aria-label': '活动编号', maxlength: 36 })
  const uid = el('input', { placeholder: '顾客账户 UID', 'aria-label': '顾客 UID', maxlength: 64 })
  const record = el('input', { placeholder: '奖励池回执编号', 'aria-label': '奖励池回执编号', maxlength: 36 })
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
    if (
      x.owner !== owner ||
      !['launch_publish', 'launch_pause', 'launch_resume'].includes(x.body?.kind) ||
      !/^[a-f0-9]{36}$/.test(x.nonce)
    )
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

  function acknowledge(r, p) {
    const t = p.body.terms
    if (
      r?.owner !== owner ||
      r.id !== t.id ||
      r.pool !== t.pool ||
      r.asset !== t.asset ||
      r.action !== t.action ||
      (t.action === 'publish' && (!r.credit || !r.debit || r.paid !== t.budget))
    )
      throw Error('回执与奖励池申请不符')
    if (pending()?.nonce === p.nonce) sessionStorage.removeItem(slot)
    report(titles[t.action] + '已确认 · 活动编号 ' + r.pool)
    filter('rounds', r.pool)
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
        note(text || '上次操作结果待确认。核对时会找回原回执，未入账的申请将终止。'),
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
    const p = {
      owner,
      nonce: nonce(),
      body: { kind: 'launch_' + q.terms.action, terms: q.terms, stamp: q.stamp }
    }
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
      t.action === 'publish' ? '确认拨款并发布' : '确认' + titles[t.action],
      () => publish(q, d, err, submit, otp, factor, expiry),
      'btn primary drop-submit'
    )
    const d = dialog(
      '确认' + titles[t.action],
      el(
        'div',
        { class: 'stack' },
        el(
          'h3',
          {},
          t.action === 'publish'
            ? '从资金账户拨出 ' + amount(t.budget, t)
            : amount(t.budget, t) + ' · ' + titles[t.action]
        ),
        facts([
          ['奖励资产', t.asset],
          ['每人投入上限', t.cap + ' XLAN'],
          ['期限', span(t.minutes)],
          ...(t.action === 'publish'
            ? [['当前可用', amount(t.available, t)]]
            : [
                ['活动编号', t.pool],
                ['截止时间', beijingTime(t.endMs)]
              ])
        ]),
        note(
          t.action === 'publish'
            ? '确认后立即开始，预算转入专户。到期按投入量和时间分配至现货账户，余数退回。'
            : '只调整新投入权限，赎回和原定结算不变。'
        ),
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
  async function quote(input, err) {
    if (busy || !live() || pending()) return
    busy = true
    try {
      const q = await api(base + '/preview', 'POST', input)
      if (!live()) return
      validate(q, input, owner)
      review(q)
    } catch (e) {
      if (live()) {
        if (err) err.textContent = e.message
        else report(e.message, true)
      }
    } finally {
      busy = false
    }
  }
  function create() {
    if (!info || !live() || busy || pending()) return
    const asset = el(
      'select',
      { name: 'asset' },
      earnAssets.map((s) => option(s, s))
    )
    const budget = el('input', {
      name: 'budget',
      placeholder: '从资金账户拨出',
      inputmode: 'decimal',
      maxlength: 24
    })
    const cap = el('input', {
      name: 'cap',
      placeholder: '最多 8 位小数',
      inputmode: 'decimal',
      maxlength: 20
    })
    const minutes = el('input', {
      name: 'minutes',
      type: 'number',
      min: 1,
      max: 43200,
      step: 1,
      value: '1440'
    })
    const balance = note(''),
      err = el('div', { role: 'alert', class: 'bad' })
    const hint = () =>
      (balance.textContent = '资金账户可用 ' + info.balances[asset.value] + ' ' + asset.value)
    asset.onchange = hint
    hint()
    const submit = button(
      '核对拨款',
      () => {
        err.textContent = ''
        try {
          if (
            units(budget.value.trim()) <= 0n ||
            units(budget.value.trim()) > units(info.balances[asset.value])
          )
            throw Error('请核对可用余额与拨款数量')
          if (units(cap.value.trim()) <= 0n || units(cap.value.trim()) > 10000000000000000n)
            throw Error('个人上限应大于 0 且不超过 XLAN 发行量')
          const n = Number(minutes.value)
          if (!Number.isSafeInteger(n) || n < 1 || n > 43200) throw Error('期限应为 1 至 43200 分钟的整数')
          quote(
            {
              action: 'publish',
              asset: asset.value,
              budget: budget.value.trim(),
              cap: cap.value.trim(),
              minutes: n
            },
            err
          )
        } catch (e) {
          err.textContent = e.message
        }
      },
      'btn primary launch-preview'
    )
    dialog(
      '发布 XLAN 奖励池',
      el(
        'div',
        { class: 'stack' },
        field('奖励币种', asset),
        balance,
        field('总预算', budget),
        field('单人同时投入上限（XLAN）', cap),
        field('活动期限（分钟）', minutes),
        el(
          'div',
          { class: 'row' },
          [60, 1440, 10080, 43200].map((n) => button(span(n), () => (minutes.value = String(n)), 'btn small'))
        ),
        note('参与者可随时赎回，已累积权重保留。每种奖励币同时限一期。'),
        err,
        submit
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
    for (const [key, input] of Object.entries({
      pool: campaign,
      asset: coin,
      ...(mode === 'receipts' ? { uid, reference: record } : {})
    })) {
      if (input.value.trim()) query[key] = input.value.trim()
    }
    read()
  }
  function poolDetail(p) {
    dialog(
      'XLAN 奖励池详情',
      el(
        'div',
        { class: 'stack' },
        facts([
          ['活动编号', p.id],
          ['状态', states[p.state]],
          ['出资人', p.sponsor],
          ['开始', beijingTime(p.startMs)],
          ['截止', beijingTime(p.endMs)],
          ['预算', amount(p.budget, p)],
          ['每人上限', p.cap + ' XLAN'],
          ['尚未解锁', p.locked + ' XLAN'],
          ['总权重（最小单位 × 毫秒）', p.totalWeight],
          ['结算进度', p.done + ' / ' + p.participants + ' 人'],
          ['已发放', amount(p.paid, p)],
          ['退还', amount(p.returned, p)],
          ['结算时间', p.completedMs ? beijingTime(p.completedMs) : '—']
        ]),
        el(
          'div',
          { class: 'row' },
          button(
            '查看全部流水',
            () => {
              modal.close()
              filter('receipts', p.id)
            },
            'btn small launch-trace'
          ),
          button('奖励专户', () => walletHistory(p.sponsor, 'launch_pool', p.asset), 'btn small'),
          p.sponsor === owner && ['open', 'paused'].includes(p.state)
            ? button(
                p.state === 'paused' ? '恢复投入' : '暂停投入',
                () => {
                  modal.close()
                  quote({ action: p.state === 'paused' ? 'resume' : 'pause', pool: p.id })
                },
                'btn small launch-policy'
              )
            : null
        )
      )
    )
  }
  function entry(r) {
    const wallet = r.action === 'settle' ? 'spot' : 'funding'
    dialog(
      '奖励池回执',
      el(
        'div',
        { class: 'stack' },
        facts([
          ['操作', titles[r.action]],
          ['回执编号', r.id],
          ['活动编号', r.pool],
          ['用户 UID', r.owner],
          ['时间', beijingTime(r.atMs)],
          ['奖励币种', r.asset],
          ['冻结变化', r.delta + ' XLAN'],
          ['剩余投入', r.position + ' XLAN'],
          ['已累积权重', r.weight],
          ['奖励资产划拨', amount(r.paid, r)],
          ['冻结流水', r.lockMove ? '#' + r.lockMove : '—'],
          ['扣款流水', r.debit ? '#' + r.debit : '—'],
          ['入账流水', r.credit ? '#' + r.credit : '—']
        ]),
        el(
          'div',
          { class: 'row' },
          button(
            '查看活动',
            () => {
              modal.close()
              filter('rounds', r.pool)
            },
            'btn small'
          ),
          r.lockMove
            ? button('XLAN 流水', () => walletHistory(r.owner, 'funding', 'XLAN'), 'btn small')
            : null,
          r.credit
            ? button(
                '奖励流水',
                () => walletHistory(r.owner, r.action === 'publish' ? 'launch_pool' : wallet, r.asset),
                'btn small'
              )
            : null
        )
      )
    )
  }
  function draw() {
    header.replaceChildren(
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '活动预算'),
        el(
          'div',
          { class: 'row' },
          button('核对总账', ledgerAudit, 'btn small'),
          button('发布奖励池', create, 'btn primary launch-create')
        )
      ),
      note('资金账户先备付，结束后按每人投入数量与时间占比分配至现货。暂停新投入不影响赎回。'),
      el(
        'div',
        { class: 'drop-balances' },
        earnAssets.map((s) =>
          el('div', {}, el('small', {}, s + ' · 资金可用'), el('strong', {}, info.balances[s]))
        )
      )
    )
    if (info.balances.USDT === '0' && sandbox)
      header.append(button('前往持币空投领取联调余额', goGrant, 'btn small'))
  }
  async function read() {
    if (!live()) return
    const v = ++version,
      events = mode === 'receipts'
    clearTimeout(timer)
    const valid = () => live() && v === version
    const params = new URLSearchParams({ scope: 'platform', limit: '20', ...query })
    if (trail.length) params.set('before', trail.at(-1))
    records.setAttribute('aria-busy', 'true')
    if (toolbarMode !== mode) {
      uid.hidden = record.hidden = !events
      toolbar.replaceChildren(
        button('奖励池', () => filter('rounds'), 'btn small ' + (!events ? 'primary' : '')),
        button('操作记录', () => filter('receipts'), 'btn small ' + (events ? 'primary' : ''))
      )
      toolbarMode = mode
    }
    try {
      const result = await api(base + (events ? '/events' : '') + '?' + params)
      if (!valid()) return
      if (
        result.owner !== owner ||
        result.scope !== 'platform' ||
        !Array.isArray(result.items) ||
        result.items.length > 20 ||
        !result.items.every(
          (x) =>
            x.id &&
            earnAssets.includes(x.asset) &&
            (!query.asset || query.asset === x.asset) &&
            (!query.pool || query.pool === (events ? x.pool : x.id)) &&
            (!query.uid || x.owner === query.uid) &&
            (!query.reference || x.id === query.reference) &&
            (events
              ? !!titles[x.action] && x.owner
              : !!states[x.state] && units(x.budget) >= units(x.paid) + units(x.returned))
        ) ||
        (result.next !== null && result.next !== result.items.at(-1)?.seq)
      )
        throw Error('奖励池数据和查询条件不符')
      if (!events) {
        const changed = !info || earnAssets.some((s) => info.balances[s] !== result.balances[s])
        info = result
        if (changed) draw()
      }
      // Preserve keyboard focus and in-progress clicks across unchanged polls.
      const snapshot = JSON.stringify([mode, params.toString(), trail.length, result.items, result.next])
      if (rendered === snapshot) {
        timer = setTimeout(read, events ? 15000 : 6000)
        return
      }
      const cols = events
        ? [
            ['atMs', '北京时间', (v) => beijingTime(v).replace(' 北京时间', '')],
            ['action', '操作', (v) => titles[v]],
            ['owner', '账户', short],
            ['id', '回执编号', short],
            ['delta', '冻结变化', (v) => v + ' XLAN'],
            ['position', '剩余投入'],
            ['paid', '奖励资产划拨', amount]
          ]
        : [
            ['asset', '奖励 / 编号', (v, x) => pair(v, short(x.id))],
            ['state', '状态', (v) => states[v]],
            ['budget', '预算 / 已发', (v, x) => pair(v, x.paid + ' ' + x.asset)],
            ['locked', '冻结 / 每人上限', (v, x) => pair(v + ' XLAN', x.cap + ' XLAN')],
            ['participants', '已结算 / 参与', (v, x) => x.done + ' / ' + v + ' 人'],
            ['endMs', '截止（北京）', (v) => beijingTime(v).replace(' 北京时间', '')]
          ]
      records.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, events ? '奖励池操作记录' : query.pool || query.asset ? '筛选结果' : '全部奖励池'),
          el(
            'div',
            { class: 'row' },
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
            result.next
              ? button(
                  '下一页',
                  () => {
                    trail.push(result.next)
                    read()
                  },
                  'btn small'
                )
              : null,
            button('刷新', read, 'btn small')
          )
        ),
        table(result.items, cols, (r) =>
          button(
            events ? '查看回执' : '活动详情',
            () => (events ? entry(r) : poolDetail(r)),
            'btn small launch-detail'
          )
        )
      )
      rendered = snapshot
      timer = setTimeout(read, events ? 15000 : 6000)
    } catch (e) {
      if (valid()) {
        rendered = ''
        records.replaceChildren(el('div', { class: 'bad' }, e.message), button('重试', read, 'btn small'))
      }
    } finally {
      if (valid()) records.setAttribute('aria-busy', 'false')
    }
  }
  try {
    showPending()
  } catch (e) {
    report(e.message, true)
  }
  read()
  return () => {
    active = false
    version++
    clearTimeout(timer)
    modal?.close()
  }
}
