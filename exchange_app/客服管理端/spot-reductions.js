import { api, session } from './api.js'
import { el, button, table, note, date } from './ui.js'

export function showReductions(plan) {
  const viewer = session(),
    trail = []
  const modal = el('dialog', {
    class: 'position-exit-detail reduction-detail',
    'aria-label': '条件委托减量记录'
  })
  const body = el('div', {})
  let version = 0
  modal.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '条件委托减量记录'),
      button('关闭', () => modal.close(), 'btn small')
    ),
    body
  )
  document.body.append(modal)
  modal.addEventListener(
    'close',
    () => {
      version++
      modal.remove()
    },
    { once: true }
  )
  modal.showModal()
  const current = (v) => modal.open && session() === viewer && v === version
  async function load() {
    const v = ++version,
      before = trail[trail.length - 1]
    try {
      const q = await api(
        '/spot/conditions/' +
          encodeURIComponent(plan.id) +
          '/reductions?scope=platform&limit=20' +
          (before ? '&before=' + encodeURIComponent(before) : '')
      )
      if (!current(v)) return
      if (
        q.scope !== 'platform' ||
        q.plan !== plan.id ||
        q.owner !== plan.owner ||
        !q.items.every((r) => r.id === plan.id && r.owner === plan.owner)
      )
        throw Error('减量回执与所选条件不符')
      const check = note('')
      body.replaceChildren(
        note(plan.symbol + '/USDT · ' + (plan.wallet === 'spot' ? '现货' : '逐仓杠杆') + ' · ' + plan.id),
        table(q.items, [
          [
            'atMs',
            '受理时间 / 资金流水',
            (t, r) => el('div', {}, date(t / 1000), el('code', {}, r.reference))
          ],
          ['remaining', '剩余数量（' + plan.symbol + '）', (left, r) => r.oldRemaining + ' → ' + left],
          [
            'filled',
            '此前执行（' + plan.symbol + '）',
            (filled, r) => el('div', {}, '成交 ' + filled, el('small', {}, '自成交保护 ' + r.prevented))
          ],
          ['marginReturn','逐仓资金分配',(m,r)=>m?'还款 '+m.repaid+' · 净退回 '+m.available+' '+r.asset:'—'],
          ['orderReleased', '挂单解冻'],
          ['conditionReleased', '条件预留解冻'],
          [
            'released',
            '合计解冻',
            (released, r) =>
              el(
                'div',
                {},
                released + ' ' + r.asset,
                el('small', {}, '仍冻结 ' + r.reserved + ' ' + r.asset)
              )
          ],
          [
            'marketPrice',
            '最近一笔成交',
            (price, r) => el('div', {}, price + ' USDT', el('small', {}, '成交 #' + r.marketSeq))
          ]
        ]),
        el(
          'div',
          { class: 'toolbar' },
          trail.length
            ? button(
                '较新记录',
                () => {
                  trail.pop()
                  load()
                },
                'btn small'
              )
            : null,
          q.next
            ? button(
                '更早记录',
                () => {
                  trail.push(q.next)
                  load()
                },
                'btn small'
              )
            : null,
          button(
            '核对减量资金流水',
            async () => {
              try {
                const audit = await api('/spot/reductions/audit')
                if (current(v))
                  check.textContent =
                    '全平台 ' + audit.reductions + ' 次减量 · ' + audit.mismatches + ' 项差异'
              } catch (e) {
                if (current(v)) check.textContent = e.message
              }
            },
            'btn small'
          )
        ),
        check
      )
    } catch (e) {
      if (current(v)) body.replaceChildren(note(e.message), button('重试', load, 'btn small'))
    }
  }
  load()
}
