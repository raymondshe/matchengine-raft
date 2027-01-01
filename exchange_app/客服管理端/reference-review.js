import { api, session } from './api.js'
import { el, note, table, button, beijingTime } from './ui.js'
import { verifiedReview, reasons } from '../shared/security/reference-review.js'
import { ppmText, dualSource, dualStatus } from '../shared/security/dual-reference.js'
const states = {
  eligible: '可申请首次绑定',
  bound: '已绑定双源',
  bitget: '已绑定隔离行情',
  blocked: '当前无法绑定'
}
const clock = (t) =>
  t ? beijingTime(t).replace(' 北京时间', '') + '.' + String(t % 1000).padStart(3, '0') : '—'
const environments = {
  platform: '平台账本',
  'c2c-sandbox': 'C2C 隔离账本',
  'btc-regtest': 'Bitcoin 回归链',
  'sol-lab': 'Solana 验证链',
  'tron-lab': 'TRON 私链'
}
function samples(values, title, healthy, time) {
  const entry = (q, key) => (q.status ? '—' : el('span', {}, q[key].mark, el('br'), q[key].index))
  const quote = (q) =>
    q.status
      ? el('span', { class: 'bad' }, dualStatus(q.status))
      : el('strong', {}, q.mark, el('br'), q.index)
  return el(
    'div',
    { class: 'reference-samples' },
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, title),
      el('span', { class: healthy ? 'ledger-ok' : 'bad' }, healthy ? '四市核对通过' : '未通过预检')
    ),
    note(clock(time) + ' 北京时间 · 每列上行是标记价，下行是指数价。价格单位为 USDT。'),
    table(values, [
      ['symbol', '合约', (s) => s + '/USDT'],
      ['bitget', 'Bitget', (_, r) => entry(r, 'bitget')],
      ['mexc', 'MEXC', (_, r) => entry(r, 'mexc')],
      ['mark', '等权报价', (_, r) => quote(r)],
      [
        'markPpm',
        '跨源偏差',
        (_, r) => (r.status ? '—' : el('span', {}, ppmText(r.markPpm), el('br'), ppmText(r.indexPpm)))
      ],
      ['atMs', '源时间差', (_, r) => (r.status ? '—' : Math.abs(r.bitget.atMs - r.mexc.atMs) + ' ms')],
      [
        'receivedMs',
        '接收延迟',
        (_, r) => (r.status ? '—' : r.receivedMs - Math.min(r.bitget.atMs, r.mexc.atMs) + ' ms')
      ]
    ]),
    note(
      '两家采样时间差上限 5 秒，接收延迟上限 15 秒。跨源同类价格偏差上限 0.5%，每家标记价与指数价偏差上限 2%。'
    )
  )
}
function render(v) {
  const bound = v.state === 'bound'
  const total = v.legacy.reduce((n, row) => n + row.rows, 0)
  const info = el(
    'div',
    { class: 'reference-review-body' },
    el(
      'div',
      { class: 'panel-head' },
      el('strong', {}, (environments[v.environment] || v.environment) + ' · ' + states[v.state]),
      note((v.boundMs ? '绑定时间 ' + clock(v.boundMs) : '核对时间 ' + clock(v.serverMs)) + ' 北京时间')
    ),
    v.blockers.length
      ? el(
          'div',
          { class: 'ref-blockers' },
          v.blockers.map((k) => el('span', {}, reasons[k]))
        )
      : null,
    v.state === 'eligible'
      ? note('该账本尚无阻止首次绑定的永续记录。首次绑定须在停服后由运营人员显式配置。绑定后不能切回原来源。')
      : null,
    v.state === 'blocked' ? note('保留原有用价及历史记录。行情中断不会改变该账本的计价来源。') : null,
    v.preflight
      ? samples(v.preflight.quotes, '候选行情 · 本次预检', v.preflight.healthy, v.preflight.checkedMs)
      : null,
    bound
      ? v.activation
        ? el(
            'details',
            { class: 'ref-proof' },
            el('summary', {}, '查看首次绑定凭证'),
            samples(v.activation.quotes, '首次绑定时的预检', true, v.activation.boundMs)
          )
        : note('此账本由旧版绑定，仅留存绑定时间，未保存首次预检快照。可在上方逐笔核对已采纳的双源报价。')
      : null,
    el(
      'details',
      { class: 'ref-legacy' },
      el('summary', {}, '查看旧标记价分界 · ' + total.toLocaleString('zh-CN') + ' 条'),
      note('按分界时刻保留原始记录。它们不会被重新标为双源报价。'),
      table(v.activation?.legacy || v.legacy, [
        ['symbol', '合约', (s) => s + '/USDT'],
        ['rows', '旧记录数'],
        ['throughMs', '原标记价截止（北京）', clock],
        ['cutoverMs', '独立计价启用（北京）', clock],
        ...(v.activation ? [['sha256', '历史摘要', (s) => el('code', { class: 'ref-hash' }, s)]] : [])
      ])
    )
  )
  return info
}
export function reviewPanel(host, owner) {
  const login = session()
  let active = true,
    revision = 0
  const current = () => active && session() === login
  const body = el('div', { 'aria-live': 'polite' })
  const refresh = button('核对账本', () => read(false), 'btn small ref-state')
  const run = button('预检双源', () => read(true), 'btn small primary ref-check')
  host.append(
    el(
      'section',
      { class: 'panel source-review' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '计价来源与预检'),
        el('div', { class: 'row' }, refresh, run)
      ),
      note(
        '预检从 Bitget 和 MEXC 独立读取四个永续市场。页面只读，结果不会写入标记价、触发风控或更改当前行情源。'
      ),
      body
    )
  )
  async function read(check) {
    const stamp = ++revision
    refresh.disabled = run.disabled = true
    body.replaceChildren(note(check ? '正在读取两家公开报价并复算价格…' : '正在核对该账本的合约记录…'))
    try {
      const r = await (check
        ? api('/staff/perp-reference/check', 'POST', { target: dualSource })
        : api('/staff/perp-reference'))
      if (!current() || stamp !== revision) return
      if (!verifiedReview(r, owner, check)) throw Error('账本来源、报价或采样时间不一致，已停止展示')
      body.replaceChildren(render(r))
      run.hidden = !['platform', 'c2c-sandbox'].includes(r.environment)
    } catch (e) {
      if (current() && stamp === revision)
        body.replaceChildren(
          el('div', { class: 'bad' }, e.message),
          button('重试', () => read(check), 'btn small')
        )
    } finally {
      if (current() && stamp === revision) refresh.disabled = run.disabled = false
    }
  }
  read(false)
  return () => {
    active = false
    revision++
  }
}
