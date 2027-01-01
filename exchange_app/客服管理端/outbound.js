import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { ledgerAudit } from './ledger.js'

const path = '/wallets/outbound'
const when = (t) => (t ? beijingTime(t * 1000).replace(' 北京时间', '') : '—')
const pair = (a, b) => el('div', {}, a, el('small', { class: 'muted' }, b))
const short = (s) => s.slice(0, 8) + '…' + s.slice(-6)
const cap = (n) => n ?? '未设置'
const range = (c) => (c === 'ALL' ? '全部币种' : c)
const action = (r) =>
  r.action === 'lock'
    ? '锁定 ' + (r.ends - r.created) / 86400 + ' 天'
    : r.action === 'cancel'
      ? '撤回变更'
      : r.amount === null
        ? '取消限额'
        : r.starts > r.created
          ? '调高限额'
          : r.prior === null
            ? '设置限额'
            : '调低限额'
const changes = [
  ['owner', '顾客 / 变更号', (s, r) => pair(short(s), short(r.id))],
  ['revision', '版本', (s) => '第 ' + s + ' 次'],
  ['asset', '范围 / 操作', (s, r) => pair(range(s), action(r))],
  ['amount', '原限额 → 变更后', (_, r) => (r.ends ? '—' : cap(r.prior) + ' → ' + cap(r.amount))],
  ['created', '确认 / 验证方式', (t, r) => pair(when(t), r.authenticator ? '邮箱与验证器' : '邮箱')],
  ['starts', '原定生效 / 锁定期满', (t, r) => pair(when(t), when(r.ends))]
]
const usage = [
  ['owner', '顾客 UID', short],
  ['id', '业务编号'],
  ['kind', '业务', (k) => ({ pay: '站内付款', withdrawal: '链上提币', c2c: 'C2C 卖出' })[k]],
  ['quantity', '数量', (s, r) => s + ' ' + r.asset],
  [
    'phase',
    '状态',
    (s, r) => pair({ hold: '占用', released: '已释放', settled: '已转出' }[s], r.active ? '计入中' : '未计入')
  ],
  ['at', '发生时间', (s, r) => pair(when(s), r.legacy ? '历史迁入' : '')]
]
export function outboundDesk(host, user, initial = '') {
  const login = session()
  let live = true,
    version = 0
  const field = (name, value = '') =>
    el('input', { 'aria-label': name, placeholder: name, maxlength: 64, value })
  const uid = field('顾客 UID', initial),
    ref = field('变更号或业务编号')
  const coin = el(
    'select',
    { 'aria-label': '转出币种' },
    ['', 'USDT', 'BTC', 'ETH', 'BNB', 'SOL'].map((value) => el('option', { value }, value || '全部币种'))
  )
  const mode = el(
    'select',
    { 'aria-label': '记录类型' },
    el('option', { value: 'rules' }, '变更记录'),
    el('option', { value: 'usage' }, '用量明细')
  )
  const form = el(
    'form',
    { class: 'toolbar twap-query outbound-query' },
    uid,
    ref,
    coin,
    mode,
    el('button', { class: 'btn small primary', type: 'submit' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = ref.value = coin.value = ''
        mode.value = 'rules'
        load([])
      },
      'btn small'
    )
  )
  const heading = el('h3'),
    snap = el('div', { class: 'outbound-summary' }),
    rows = el('div', { class: 'twap-records outbound-records' }),
    pager = el('div', { class: 'row' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '额度与变更查询'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note(
        '只读查询 · 北京时间。输入顾客 UID 查看当前限额。同一币种的提币、站内付款和 C2C 卖出共用滚动 24 小时额度。'
      ),
      form,
      snap,
      el('div', { class: 'panel-head' }, heading, pager),
      rows
    )
  )
  function invalidate() {
    version++
    rows.replaceChildren(note('条件已改变，请重新查询'))
    snap.replaceChildren()
    pager.replaceChildren()
    heading.textContent = ''
  }
  form.addEventListener('input', invalidate)
  form.onsubmit = (e) => {
    e.preventDefault()
    load([])
  }
  mode.onchange = () => {
    ref.value = ''
    load([])
  }
  async function load(pages) {
    const v = ++version,
      current = () => live && v === version && session() === login
    const events = mode.value === 'usage',
      query = new URLSearchParams({ scope: 'platform', limit: '20' })
    for (const [key, node] of Object.entries({ asset: coin, uid, id: ref }))
      if (node.value.trim()) query.set(key, node.value.trim())
    if (pages.length) query.set('before', pages.at(-1))
    rows.replaceChildren(note('读取中…'))
    pager.replaceChildren()
    snap.replaceChildren()
    heading.textContent = events ? '用量明细' : '变更记录'
    try {
      const r = await api(path + (events ? '/usage' : '') + '?' + query)
      if (!current()) return
      if (
        r.owner !== user ||
        r.scope !== 'platform' ||
        !Array.isArray(r.items) ||
        !r.items.every(
          (i) =>
            i.owner &&
            i.id &&
            (!query.has('uid') || i.owner === query.get('uid')) &&
            (!query.has('id') || query.get('id') === i.id) &&
            (!query.has('asset') || i.asset === query.get('asset'))
        )
      )
        throw Error('查询结果与所选条件不匹配')
      const s = r.summary
      if (s) {
        if (!s.uid || s.uid !== query.get('uid')) throw Error('顾客范围不匹配')
        snap.append(
          el('h3', {}, s.revision === '0' ? '尚未设置个人保护' : '当前设置 · 第 ' + s.revision + ' 版'),
          note(s.lockedUntil ? '所有币种锁定至 ' + when(s.lockedUntil) + '。锁定期间实际可转出为 0。' : '未启用全币种锁定'),
          table(s.assets, [
            ['asset', '币种'],
            ['limit', '个人限额', cap],
            ['settled', '已转出'],
            ['held', '待结算'],
            ['remaining', '个人剩余额度', cap],
            ['nextExpiry', '最早移出统计', when],
            ['pending', '待生效', (p) => (p ? pair(p.limit ?? '取消限额', when(p.starts)) : '—')]
          ])
        )
      }
      rows.replaceChildren(
        table(r.items, events ? usage : changes, (r) =>
          button(
            events ? '查看设置' : '查看用量',
            () => {
              uid.value = r.owner
              ref.value = ''
              coin.value = events || r.asset === 'ALL' ? '' : r.asset
              mode.value = events ? 'rules' : 'usage'
              load([])
            },
            'btn small'
          )
        )
      )
      if (pages.length) pager.append(button('上一页', () => load(pages.slice(0, -1)), 'btn small'))
      pager.append(el('span', { class: 'muted' }, '第 ' + (pages.length + 1) + ' 页'))
      if (r.next) pager.append(button('下一页', () => load([...pages, r.next]), 'btn small'))
    } catch (e) {
      if (current()) rows.replaceChildren(note(e.message))
    }
  }
  load([])
  return () => {
    live = false
    version++
  }
}
