import { api } from './api.js'
import { el, button, table, beijingTime, note } from './ui.js'
import { ledgerAudit, walletHistory } from './ledger.js'

export const guardStates = {
  warning: '保证金预警',
  added: '已自动追加',
  alert: '已触及维持线',
  limit: '剩余额度不足',
  balance: '可用余额不足',
  stale: '标记价已过期',
  depleted: '仓位权益耗尽',
  paired: '双方触线',
  restricted: '追加受限'
}
const modes = { off: '关闭', auto: '自动追加', alert: '仅提醒' }
const side = (r) =>
  r.symbol + '/USDT · ' + (r.side === 'long' ? '多仓' : '空仓') + (r.leverage ? ' ' + r.leverage + '×' : '')
const short = (s) => el('span', { title: s }, s.slice(0, 6) + '…' + s.slice(-4))
const status = (r) =>
  r.revokedMs
    ? '已撤销'
    : r.active
      ? '生效中'
      : r.mode === 'off'
        ? '已关闭'
        : r.lotState === 'open'
          ? '已变更'
          : '已平仓'
const amount = (x) => x + ' USDT'
export function guardFields(r) {
  return [
    ['合约', side(r)],
    ['仓位编号', r.contract],
    ['采样时间', beijingTime(r.markAt)],
    ['标记价', r.mark],
    ['持仓数量', r.quantity + ' ' + r.symbol],
    ['本仓权益 / 维持线', r.equity + ' / ' + amount(r.maintenance)],
    ['保证金率', r.ratioPercent === null ? '权益耗尽' : r.ratioPercent + '%'],
    ['本仓保证金', r.marginBefore + ' → ' + amount(r.marginAfter)],
    ['本方强平价', (r.triggerBefore || '—') + ' → ' + (r.triggerAfter || '—')],
    ['合约资金流水', r.movement ? '#' + r.movement : '未变动']
  ]
}
export function positionGuardDesk(host, owner) {
  let active = true,
    version = 0,
    filter = 'history',
    query = {},
    trail = [],
    dialog
  const uid = el('input', { 'aria-label': '账户 UID', placeholder: '完整账户 UID', maxlength: 64 })
  const contract = el('input', { 'aria-label': '仓位编号', placeholder: '完整仓位编号', maxlength: 36 })
  const receipt = el('input', { 'aria-label': '记录编号', placeholder: '回执或设置编号', maxlength: 36 })
  const form = el(
    'form',
    {
      class: 'toolbar pay-filters',
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    uid,
    contract,
    receipt,
    el('button', { type: 'submit', class: 'btn small primary' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = ''
        contract.value = ''
        receipt.value = ''
        search()
      },
      'btn small'
    )
  )
  const tabs = el('div', { class: 'toolbar guard-filters' }),
    records = el('section', { class: 'panel guard-records', 'aria-live': 'polite' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '逐仓合约保护'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      note('按时间倒序查询顾客授权、预警和自动追加。余额以触发时的合约账户为准。只有持仓人可以修改授权。'),
      tabs,
      form
    ),
    records
  )
  function search() {
    query = {}
    for (const [key, input] of Object.entries({ uid, contract, id: receipt }))
      if (input.value.trim()) query[key] = input.value.trim()
    trail = []
    read()
  }
  function detail(r, settings) {
    const modal = el('dialog', { class: 'insurance-dialog pay-facts guard-facts' })
    dialog = modal
    const fields = [
      ['账户 UID', r.owner],
      ['记录编号', r.id],
      ['记录时间', beijingTime(r.createdMs)],
      ['保护方式', modes[r.mode]],
      ['累计上限 / 保留余额', r.mode === 'auto' ? r.cap + ' / ' + amount(r.keepFree) : '不追加']
    ]
    if (settings) {
      fields.push(
        ['合约', side(r)],
        ['仓位编号', r.contract],
        ['设置时持仓', r.quantity + ' ' + r.symbol],
        ['设置时保证金', amount(r.margin)],
        ['设置时已用', amount(r.usedAtChange)],
        ['本仓累计已用', amount(r.spent)],
        ['当前状态', status(r)]
      )
      if (r.revokedMs) fields.push(['撤销时间', beijingTime(r.revokedMs)])
    } else
      fields.push(
        ['授权编号', r.authorization],
        ['处理结果', guardStates[r.state]],
        ['追加金额', amount(r.amount)],
        ...guardFields(r),
        ['合约可用', r.freeBefore + ' → ' + amount(r.freeAfter)],
        ['当时累计 / 剩余', r.spent + ' / ' + amount(r.remaining)],
        ['站内通知', r.read ? '已读' : '未读']
      )
    modal.append(
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, settings ? '合约保护授权' : '合约保护回执'),
        button('关闭', () => modal.close(), 'btn small')
      ),
      el(
        'dl',
        { class: 'tron-receipt-facts' },
        fields.map(([k, v]) => [el('dt', {}, k), el('dd', {}, v)])
      ),
      el(
        'div',
        { class: 'toolbar' },
        button('合约账户流水', () => walletHistory(r.owner, 'futures', 'USDT'), 'btn small'),
        button(
          settings ? '查看本仓通知' : '核对授权',
          () => {
            modal.close()
            filter = settings ? 'history' : 'rules'
            uid.value = r.owner
            contract.value = r.contract
            receipt.value = settings ? '' : r.authorization
            search()
          },
          'btn small'
        )
      )
    )
    modal.addEventListener(
      'close',
      () => {
        modal.remove()
        if (dialog === modal) dialog = null
      },
      { once: true }
    )
    document.body.append(modal)
    modal.showModal()
  }
  async function read() {
    const v = ++version,
      settings = filter !== 'history'
    tabs.replaceChildren(
      ...Object.entries({ history: '保护通知', active: '生效中', rules: '授权记录' }).map(([k, label]) =>
        button(
          label,
          () => {
            if (k !== filter) receipt.value = ''
            filter = k
            search()
          },
          'btn small' + (filter === k ? ' primary' : '')
        )
      )
    )
    const params = new URLSearchParams({ ...query, scope: 'platform', limit: 20 })
    if (filter === 'active') params.set('active', 'true')
    if (trail.length) params.set('before', trail.at(-1))
    records.replaceChildren(note('正在读取合约记录…'))
    try {
      const data = await api('/positions/guard/' + (settings ? 'settings' : 'history') + '?' + params)
      if (!active || v !== version) return
      if (
        data.owner !== owner ||
        data.scope !== 'platform' ||
        !data.items.every(
          (r) =>
            (!query.uid || query.uid === r.owner) &&
            (!query.id || query.id === r.id) &&
            (!query.contract || query.contract === r.contract) &&
            (filter !== 'active' || r.active)
        )
      )
        throw Error('记录与当前筛选条件不符')
      const columns = [
        [
          'createdMs',
          '记录时间（北京）',
          (t) => el('time', { title: beijingTime(t) }, beijingTime(t).replace(' 北京时间', ''))
        ],
        ['owner', '账户 UID', short],
        ['contract', '仓位', short],
        ['symbol', '合约', (_, r) => side(r)],
        ['mode', '保护方式', (m) => modes[m]],
        ...(settings
          ? [
              ['cap', '累计上限 / 保留', (_, r) => (r.mode === 'auto' ? r.cap + ' / ' + r.keepFree : '—')],
              ['spent', '累计已用'],
              ['active', '状态', (_, r) => status(r)]
            ]
          : [
              ['state', '处理结果', (s) => guardStates[s]],
              ['mark', '标记价'],
              ['amount', '追加 USDT'],
              ['movement', '流水', (s) => (s ? '#' + s : '—')]
            ])
      ]
      records.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('h2', {}, settings ? '逐仓保护设置' : '预警与追加记录'),
          el(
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
        ),
        table(data.items, columns, (r) =>
          button(settings ? '查看授权' : '查看回执', () => detail(r, settings), 'btn small')
        )
      )
    } catch (e) {
      if (active && v === version) records.replaceChildren(note(e.message), button('重试', read, 'btn small'))
    }
  }
  read()
  return () => {
    active = false
    version++
    dialog?.close()
  }
}
