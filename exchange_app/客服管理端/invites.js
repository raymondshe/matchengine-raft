import { api, session } from './api.js'
import { el, button, beijingTime, note, table, dialog, feedback } from './ui.js'
import { walletHistory, ledgerAudit } from './ledger.js'
const markets = { spot: '现货', margin: '逐仓', perp: '永续' }
const reasons = { device: '设备条件未满足', direct: '双方直接成交', restricted: '账户受限', ok: '符合条件' }
const time = (n) => beijingTime(n).replace(' 北京时间', '')
const short = (s) => el('span', { title: s }, s.slice(0, 7) + '…' + s.slice(-4))
const pair = (a, b) => el('div', {}, a, el('small', {}, b))
const heading = (text, ...tools) =>
  el('div', { class: 'panel-head' }, el('h2', {}, text), el('div', { class: 'row' }, tools))
const field = (name, n = 36) =>
  el('input', { 'aria-label': name, placeholder: name, maxlength: n, autocomplete: 'off' })
const select = (name, all, opts) =>
  el(
    'select',
    { 'aria-label': name },
    el('option', { value: '' }, all),
    Object.entries(opts).map(([value, label]) => el('option', { value }, label))
  )
const coins = (x) => x + '%'
const seq = (s) => typeof s === 'string' && /^[1-9]\d{0,18}$/.test(s)
const nonce = () =>
  Array.from(crypto.getRandomValues(new Uint8Array(18)), (b) => b.toString(16).padStart(2, '0')).join('')
function details(r) {
  const d = el('dialog', { class: 'insurance-dialog exit-facts invite-facts', 'aria-label': '邀请结算凭证' })
  const money = (x) => x + ' ' + r.asset
  const facts = [
    ['结算编号', r.id],
    ['活动版本 / 邀请码', r.policy + ' / ' + r.code],
    ['结算时间', beijingTime(r.atMs)],
    ['处理结果', reasons[r.reason]],
    ['邀请人 UID', r.owner],
    ['好友 UID', r.guest],
    ['原委托', r.order],
    ['成交', markets[r.market] + ' · ' + r.symbol + '/USDT · #' + r.fill],
    ['实际手续费', money(r.paid)],
    ['抵扣及返费', 'XLAN 返还 ' + money(r.xlanRefund) + ' · VIP 返还 ' + money(r.vipRefund)],
    ['净手续费', money(r.basis)],
    ['邀请人持币', r.xlan + ' XLAN · 总比例 ' + coins(r.rate)],
    ['平台扣款流水', r.debit ? '#' + r.debit : '无'],
    [
      '邀请人 · ' + coins(r.rate - r.share),
      money(r.inviter) + (r.inviterMovement ? ' · #' + r.inviterMovement : '')
    ],
    ['好友 · ' + coins(r.share), money(r.friend) + (r.friendMovement ? ' · #' + r.friendMovement : '')]
  ]
  d.append(
    heading(
      '邀请结算凭证',
      button('关闭', () => d.close(), 'btn small')
    ),
    el(
      'dl',
      { class: 'tron-receipt-facts' },
      facts.map(([k, v]) => [el('dt', {}, k), el('dd', {}, v)])
    ),
    el(
      'div',
      { class: 'row' },
      r.inviterMovement
        ? button('邀请人流水', () => walletHistory(r.owner, 'funding', r.asset), 'btn small')
        : null,
      r.friendMovement
        ? button('好友流水', () => walletHistory(r.guest, 'funding', r.asset), 'btn small')
        : null
    )
  )
  d.addEventListener('close', () => d.remove(), { once: true })
  document.body.append(d)
  d.showModal()
  return d
}
const linkCols = [
  ['atMs', '创建时间（北京）', time],
  ['code', '邀请码'],
  ['owner', '邀请人 UID'],
  ['spot', '现货与逐仓', coins],
  ['perp', '永续', coins],
  ['joined', '注册 / 成交', (x, r) => x + ' / ' + r.traded],
  ['retiredMs', '停用时间', (x) => (x ? time(x) : '有效')]
]
const creditCols = [
  ['atMs', '结算时间（北京）', (v, r) => pair(time(v), '#' + r.fill)],
  ['code', '邀请码 / 结算编号', (v, r) => pair(v, short(r.id))],
  ['owner', '邀请人 / 好友', (v, r) => pair(short(v), short(r.guest))],
  ['market', '市场', (v, r) => pair(markets[v], r.symbol + '/USDT')],
  ['basis', '净手续费', (v, r) => pair(v, r.asset)],
  ['inviter', '返佣', (v, r) => pair(v, coins(r.rate - r.share))],
  ['friend', '返费', (v, r) => pair(v, coins(r.share))],
  ['reason', '条件', (x) => reasons[x]]
]
export function inviteDesk(host, owner) {
  const at = session(),
    slot = 'exchange.invite.policy.' + owner
  let active = true,
    v = 0,
    trail = [],
    query = { view: 'credits' },
    busy = false,
    modal
  const current = () => active && session() === at
  const top = el('section', { class: 'panel invite-top' }),
    status = el('div', { class: 'vip-check invite-check' }),
    rows = el('section', { class: 'panel invite-list' })
  const view = el(
    'select',
    { 'aria-label': '记录类型' },
    el('option', { value: 'credits' }, '结算明细'),
    el('option', { value: 'links' }, '邀请码列表')
  )
  const uid = field('账户 UID', 64),
    code = field('邀请码', 14),
    ref = field('结算编号')
  const market = select('市场', '全部市场', markets),
    asset = select(
      '币种',
      '全部币种',
      Object.fromEntries(['USDT', 'ETH', 'BTC', 'BNB', 'SOL'].map((k) => [k, k]))
    )
  const enabled = select('使用状态', '全部状态', { true: '有效', false: '已停用' })
  const form = el(
    'form',
    { class: 'toolbar exit-filters invite-query' },
    view,
    uid,
    code,
    ref,
    market,
    asset,
    enabled,
    el('button', { type: 'submit', class: 'btn primary small' }, '查询'),
    button(
      '重置',
      () => {
        form.reset()
        apply()
      },
      'btn small'
    )
  )
  function apply() {
    if (busy) return
    const links = view.value === 'links'
    enabled.hidden = !links
    ref.hidden = market.hidden = asset.hidden = links
    query = {
      view: view.value,
      uid: uid.value.trim(),
      code: code.value.trim().toUpperCase(),
      ...(links
        ? { active: enabled.value }
        : { id: ref.value.trim(), market: market.value, asset: asset.value })
    }
    read([])
  }
  form.onsubmit = (e) => {
    e.preventDefault()
    apply()
  }
  view.onchange = apply
  host.append(
    top,
    el(
      'section',
      { class: 'panel' },
      heading(
        '邀请记录',
        button('刷新', () => read(trail), 'btn small')
      ),
      form
    ),
    rows
  )
  function pending() {
    const raw = sessionStorage.getItem(slot)
    if (!raw) return null
    const p = JSON.parse(raw),
      b = p.body
    if (
      p.owner !== owner ||
      !/^[a-f0-9]{36}$/.test(p.nonce) ||
      b?.kind !== 'set_invite_program' ||
      b.version !== 1 ||
      typeof b.active !== 'boolean' ||
      !(b.expected === '0' || seq(b.expected)) ||
      Object.keys(b).length !== 4
    )
      throw Error('原申请异常，请核对变更历史')
    return p
  }
  function clear(p) {
    if (pending()?.nonce === p.nonce) sessionStorage.removeItem(slot)
  }
  function finish(p, r) {
    if (
      r?.active !== p.body.active ||
      r.version !== 1 ||
      !seq(r.revision) ||
      BigInt(r.revision) !== BigInt(p.body.expected) + 1n
    )
      throw Error('变更凭证不匹配，请核对原申请')
    clear(p)
    feedback('邀请返佣已' + (r.active ? '开启' : '暂停') + ' · 版本 ' + r.revision)
  }
  async function resolve() {
    if (busy || !current()) return
    busy = true
    try {
      const p = pending()
      if (!p) return
      const r = await api('/invites/resolve', 'POST', p.body, p.nonce)
      if (!current()) return
      if (r.owner !== owner || r.operation !== p.nonce) throw Error('原申请与管理员不符')
      if (r.status === 'posted') finish(p, r.item)
      else if (r.status === 'abandoned' && r.item === null) {
        clear(p)
        feedback('原申请未受理，已作废')
      } else throw Error('未能核实原申请')
    } catch (e) {
      if (current()) feedback(e.message, true)
    } finally {
      busy = false
      read([])
    }
  }
  function change(r) {
    if (busy || pending() || !current()) return
    const active = !r.policy.active,
      action = active ? '开启' : '暂停'
    const proof = r.authenticatorRequired ? [{ key: 'otp', label: '管理员动态码', max: 6 }] : []
    modal = dialog(
      action + '邀请返佣',
      proof,
      '确认' + action,
      async ({ otp }) => {
        if (!current() || busy || pending()) throw Error('请先核对原申请')
        if (proof.length && !/^\d{6}$/.test(otp)) throw Error('请输入 6 位动态码')
        const body = { kind: 'set_invite_program', expected: r.policy.revision, active, version: 1 }
        const p = { body, owner, nonce: nonce() }
        sessionStorage.setItem(slot, JSON.stringify(p))
        if (pending()?.nonce !== p.nonce) throw Error('无法保存申请编号')
        busy = true
        try {
          const ack = await api(
            '/command',
            'POST',
            otp ? { ...body, verification: { authenticatorCode: otp } } : body,
            p.nonce
          )
          if (current()) finish(p, ack)
        } catch (e) {
          if (!current()) return
          if (e.status >= 400 && e.status < 500 && ![401, 408, 409].includes(e.status)) {
            clear(p)
            throw e
          }
          feedback('响应中断，请核对原申请', true)
        } finally {
          busy = false
          read([])
        }
      },
      note(
        active
          ? '新注册可绑定邀请码。对开启后的有效成交，从平台净手续费中分配 10% 至 20%，按实际扣费币种进入双方资金账户。'
          : '暂停新邀请和新成交返佣。已绑定关系保留，待结算的旧成交按原规则发放。'
      )
    )
    const otp = modal.querySelector('input')
    if (otp) {
      otp.autocomplete = 'one-time-code'
      otp.inputMode = 'numeric'
    }
  }
  async function audit() {
    status.replaceChildren(note('正在核对成交、分成与钱包流水…'))
    try {
      const r = await api('/fees/audit')
      if (!current()) return
      if (!Number.isSafeInteger(r.invite?.entries) || !Number.isSafeInteger(r.mismatches))
        throw Error('对账结果不完整')
      status.replaceChildren(
        el(
          'p',
          { class: r.mismatches ? 'bad' : '' },
          '邀请结算 ' + r.invite.entries + ' 笔 · 手续费对账差异 ' + r.mismatches + ' 项',
          r.invite.amounts.length
            ? ' · 合计 ' + r.invite.amounts.map((x) => x.amount + ' ' + x.asset).join('，')
            : ''
        )
      )
    } catch (e) {
      if (current()) status.replaceChildren(note(e.message))
    }
  }
  function display(r) {
    const p = r.policy,
      s = r.summary,
      links = r.view === 'links'
    const label = p.active ? '进行中' : p.revision === '0' ? '未开启' : '已暂停'
    const history = el(
      'details',
      { class: 'vip-history' },
      el('summary', {}, '活动规则与最近 20 次变更'),
      note(
        '按成交前邀请人的 XLAN 持有量计算。低于 0.5 枚分配 10%，满 0.5 枚分配 15%，满 5 枚分配 20%。好友比例由邀请码固定在 0% 至 10%，邀请人获得剩余比例。按扣除抵扣与 VIP 返费后的实收金额逐笔计算。'
      ),
      note(
        '仅注册时绑定，停用邀请码后已绑定关系保留。仅限直接邀请，双方直接成交、账户受限或设备不符合要求时不发放。'
      ),
      r.log.length
        ? table(r.log, [
            ['revision', '版本'],
            ['active', '状态', (v) => (v ? '开启' : '暂停')],
            ['afterFill', '生效前末笔成交', (n) => '#' + n],
            ['actor', '管理员 UID'],
            ['atMs', '变更时间（北京）', time]
          ])
        : note('暂无活动变更')
    )
    top.replaceChildren(
      heading(
        '邀请返佣 · ' + label,
        button('核对手续费', audit, 'btn small invite-audit'),
        button('钱包对账', ledgerAudit, 'btn small'),
        pending()
          ? button('核对原申请', resolve, 'btn small invite-resolve')
          : button(p.active ? '暂停活动' : '开启活动', () => change(r), 'btn primary small invite-switch')
      ),
      note('全平台活动版本 ' + p.revision + ' · 生效前末笔成交 #' + p.afterFill),
      history,
      status
    )
    const header = el(
      'div',
      { class: 'row invite-stats' },
      el('b', {}, r.owner ? '账户累计' : '平台累计'),
      el('span', {}, s.live + ' / ' + s.links + ' 有效码'),
      el('span', {}, s.joined + ' 人注册'),
      r.owner ? el('span', {}, s.balance + ' XLAN · 当前档 ' + s.rate + '%') : null
    )
    const sums = el(
      'div',
      { class: 'row invite-sums' },
      s.totals.map((x) => el('span', {}, x.asset + '　返佣 ' + x.inviter + ' · 返费 ' + x.friend))
    )
    const pagers = el(
      'div',
      { class: 'row vip-pages' },
      trail.length ? button('上一页', () => read(trail.slice(0, -1)), 'btn small') : null,
      note('第 ' + (trail.length + 1) + ' 页'),
      r.next ? button('下一页', () => read([...trail, r.next]), 'btn small') : null
    )
    rows.replaceChildren(
      header,
      ...(r.owner
        ? [
            note(
              '账户 ' +
                r.owner +
                (s.binding
                  ? ' · 注册邀请码 ' +
                    s.binding.code +
                    ' · 好友返费 现货与逐仓 ' +
                    s.binding.spot +
                    '% / 永续 ' +
                    s.binding.perp +
                    '%'
                  : ' · 未绑定邀请人')
            )
          ]
        : []),
      sums,
      table(r.items, links ? linkCols : creditCols, (x) =>
        links
          ? button(
              '看结算',
              () => {
                form.reset()
                code.value = x.code
                apply()
              },
              'btn small invite-by-code'
            )
          : button(
              '凭证',
              () => {
                modal = details(x)
              },
              'btn small invite-detail'
            )
      ),
      pagers
    )
  }
  async function read(next) {
    if (!current() || busy) return
    const generation = ++v,
      q = new URLSearchParams({ scope: 'platform', limit: '20' })
    for (const [k, x] of Object.entries(query)) if (x) q.set(k, x)
    if (next.length) q.set('before', next.at(-1))
    rows.replaceChildren(note('正在核对邀请记录…'))
    try {
      const r = await api('/invites?' + q)
      if (!current() || generation !== v) return
      if (
        r.actor !== owner ||
        r.scope !== 'platform' ||
        r.view !== query.view ||
        r.owner !== (query.uid || null) ||
        r.policy.version !== 1 ||
        typeof r.policy.active !== 'boolean' ||
        typeof r.authenticatorRequired !== 'boolean' ||
        !Array.isArray(r.items) ||
        r.items.some(
          (x) =>
            (query.uid && x.owner !== query.uid && x.guest !== query.uid) ||
            (query.code && x.code !== query.code) ||
            (query.id && x.id !== query.id) ||
            (query.asset && x.asset !== query.asset) ||
            (query.market && x.market !== query.market) ||
            (query.active && String(x.retiredMs === null) !== query.active)
        )
      )
        throw Error('邀请数据与查询条件不符，请刷新')
      trail = next
      display(r)
    } catch (e) {
      if (current() && generation === v) {
        top.replaceChildren(note('暂时无法读取活动状态'))
        rows.replaceChildren(
          el('p', { class: 'bad' }, e.message),
          button('重试', () => read(next), 'btn small')
        )
      }
    }
  }
  apply()
  return () => {
    active = false
    v++
    modal?.close()
  }
}
