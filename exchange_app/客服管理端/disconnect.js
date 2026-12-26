import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'

const states = { armed: '保护中', stopped: '主动关闭', fired: '超时已撤单', finished: '委托已结束' }
export const disconnectState = (s) => states[s] || s
const market = (o) => (o.wallet === 'spot' ? '现货' : o.wallet === 'futures' ? '永续' : '逐仓')
export const disconnectSide = (o) => market(o) + ' · ' + o.symbol + ' ' + (o.side === 'buy' ? '买入' : '卖出')
export const disconnectResult = (r) =>
  r.applied
    ? '解冻 ' + r.released + (r.repaid !== '0' ? ' · 还款 ' + r.repaid : '')
    : { open: '挂单中', filled: '已成交', cancelled: '另行撤销', expired: '已到期' }[r.state] || '已结束'
export function disconnectDesk(host, user, initial) {
  const login = session()
  let active = true,
    version = 0,
    criteria = {},
    stack = []
  const mine = el('input', {
    'aria-label': '保护账户 UID',
    placeholder: '账户 UID',
    value: initial || '',
    maxlength: 128
  })
  const ref = el('input', { 'aria-label': '保护编号', placeholder: '完整保护编号', maxlength: 36 })
  const panel = el('section', { class: 'panel dg-desk' })
  const results = el('div', { class: 'dg-records' })
  const detail = el('div', { class: 'dg-receipt' })
  const state = el('div', { class: 'dg-audit', role: 'status' })
  const check = button(
    '核对断线保护',
    async () => {
      check.disabled = true
      try {
        const r = await api('/orders/disconnect/audit')
        if (!active || session() !== login) return
        state.replaceChildren(
          el('strong', { class: r.mismatches ? 'bad' : 'good' }, r.mismatches ? '存在差异' : '核对通过'),
          note(
            '保护 ' +
              r.guards +
              ' 组 · 委托 ' +
              r.protected +
              ' 笔 · 超时撤单 ' +
              r.cancelled +
              ' 笔 · 差异 ' +
              r.mismatches +
              ' 项'
          )
        )
      } catch (e) {
        if (active) state.replaceChildren(note(e.message))
      } finally {
        check.disabled = false
      }
    },
    'btn small'
  )
  const search = () => {
    criteria = { scope: 'platform' }
    if (mine.value.trim()) criteria.owner = mine.value.trim()
    if (ref.value.trim()) criteria.reference = ref.value.trim()
    stack = []
    load()
  }
  const clear = () => {
    mine.value = ''
    ref.value = ''
    search()
  }
  const form = el(
    'form',
    {
      class: 'toolbar',
      onsubmit: (e) => {
        e.preventDefault()
        search()
      }
    },
    mine,
    ref,
    el('button', { type: 'submit', class: 'btn small dg-search' }, '查询'),
    button('清空', clear, 'btn small')
  )
  panel.append(
    el('div', { class: 'panel-head' }, el('h2', {}, '断线撤单保护'), check),
    note('仅限顾客勾选的挂单。心跳超时后撤销剩余部分，逐仓按原单设置还款。以下时间均为北京时间。'),
    state,
    form,
    detail,
    results
  )
  host.append(panel)
  function view(r) {
    detail.replaceChildren(
      el(
        'div',
        { class: 'panel-head' },
        el('h3', {}, disconnectState(r.state) + ' · 已撤 ' + r.cancelled + ' / ' + r.size + ' 笔'),
        button('收起', () => detail.replaceChildren(), 'btn small')
      ),
      note('保护编号 ' + r.id + ' · 账户 ' + r.owner),
      note('超时 ' + r.seconds + ' 秒 · 确认心跳 ' + r.beat + ' 次 · 最后确认 ' + beijingTime(r.lastMs)),
      note('截止 ' + beijingTime(r.deadlineMs) + (r.endMs ? ' · 处理 ' + beijingTime(r.endMs) : '')),
      table(r.orders, [
        ['id', '委托编号'],
        ['symbol', '账户与方向', (_, o) => disconnectSide(o)],
        ['price', '限价'],
        ['result', '已成交 / 剩余', (x) => x.filled + ' / ' + x.remaining],
        ['asset', '资金处理', (s, o) => disconnectResult(o.result) + (o.result.applied ? ' ' + s : '')],
        ['result', '解冻流水', (x) => (x.movement ? '#' + x.movement : '—')],
        ['result', '还款编号', (x) => x.repayment || '—']
      ])
    )
  }
  async function load(id) {
    const v = ++version
    const q = new URLSearchParams(criteria)
    if (id) q.set('reference', id)
    if (stack.length) q.set('before', stack.at(-1))
    if (!id) {
      detail.replaceChildren()
      results.replaceChildren(note('读取中…'))
    }
    try {
      const r = await api('/orders/disconnect?' + q.toString())
      if (!active || v !== version || session() !== login) return
      if (r.owner !== user || r.scope !== 'platform') throw Error('当前登录或权限已变化')
      if (r.item) {
        if (r.item.id !== q.get('reference') || (criteria.owner && criteria.owner !== r.item.owner))
          throw Error('保护凭证与查询范围不符')
        view(r.item)
        if (!id) results.replaceChildren()
        return
      }
      results.replaceChildren(
        table(
          r.items,
          [
            ['startMs', '开启时间', beijingTime],
            ['owner', '账户 UID', (s) => s.slice(0, 8) + '…'],
            ['id', '保护编号', (s) => s.slice(0, 8) + '…'],
            ['seconds', '超时', (n) => n + ' 秒'],
            ['state', '状态', disconnectState],
            ['cancelled', '已撤 / 所选', (n, g) => n + ' / ' + g.size],
            ['deadlineMs', '截止时间', beijingTime]
          ],
          (g) => button('查看凭证', () => load(g.id), 'btn small')
        ),
        el(
          'div',
          { class: 'toolbar' },
          stack.length
            ? button(
                '上一页',
                () => {
                  stack.pop()
                  load()
                },
                'btn small'
              )
            : null,
          r.next
            ? button(
                '下一页',
                () => {
                  stack.push(r.next)
                  load()
                },
                'btn small'
              )
            : null
        )
      )
    } catch (e) {
      if (active && v === version) (id ? detail : results).replaceChildren(note(e.message))
    }
  }
  search()
  return () => {
    active = false
    version++
  }
}
