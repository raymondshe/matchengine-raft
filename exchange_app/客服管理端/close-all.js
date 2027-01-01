import { api, session } from './api.js'
import { el, button, table, note, id, date } from './ui.js'

const states = { running: '正在平仓', done: '处理完成', stopped: '已停止' }
const legStates = {
  waiting: '等待执行',
  filled: '已成交',
  partial: '部分成交',
  unfilled: '未成交',
  settled: '执行前已结算',
  carried: '转入承接仓位',
  stopped: '已停止'
}
const side = (v) => (v === 'long' ? '多仓' : '空仓')
export const batchColumns = [
  ['createdMs', '确认时间', (v) => date(v / 1000)],
  ['owner', '账户', id],
  ['state', '执行进度', (v) => states[v]],
  ['orders', '已撤挂单'],
  ['conditions', '已撤条件'],
  ['released', '解冻 USDT']
]
export function showCloseBatch(batch) {
  const user = session(),
    modal = el('dialog', { class: 'close-batch-detail', 'aria-label': '市价全部平仓明细' })
  const content = el('div', { class: 'stack' }),
    message = el('p', { role: 'status', class: 'bad' })
  modal.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '市价全部平仓明细'),
      button('关闭', () => modal.close(), 'btn small')
    ),
    content,
    message
  )
  document.body.append(modal)
  modal.showModal()
  let version = 0,
    view = 'legs',
    filter = 'all',
    pages = [],
    order = '',
    audit = null
  const resource = '/positions/close-all/' + encodeURIComponent(batch.id)
  const alive = (n) => modal.open && n === version && session() === user
  function choose(v, f = 'all') {
    view = v
    filter = f
    order = ''
    pages = []
    read()
  }
  async function check() {
    const n = ++version
    try {
      const r = await api(resource + '/audit')
      if (alive(n) && r.owner === batch.owner && r.batch === batch.id) {
        audit = r
        read()
      }
    } catch (e) {
      if (alive(n)) message.textContent = e.message
    }
  }
  async function read() {
    const n = ++version
    message.textContent = ''
    const cursor = pages[pages.length - 1],
      query = 'scope=platform&limit=16' + (cursor ? '&before=' + encodeURIComponent(cursor) : '')
    try {
      const r = await api(
        resource +
          (order
            ? '/fills?order=' + encodeURIComponent(order) + '&'
            : '?view=' + view + '&filter=' + filter + '&') +
          query
      )
      if (!alive(n)) return
      const pagination = el(
        'div',
        { class: 'toolbar' },
        pages.length
          ? button(
              '上一页',
              () => {
                pages.pop()
                read()
              },
              'btn small'
            )
          : null,
        r.next
          ? button(
              '下一页',
              () => {
                pages.push(r.next)
                read()
              },
              'btn small'
            )
          : null
      )
      if (order) {
        if (r.batch !== batch.id || r.owner !== batch.owner || r.order !== order)
          throw Error('成交记录与本批委托不符')
        content.replaceChildren(
          button('返回平仓明细', () => choose('legs'), 'btn small'),
          note('只减仓委托 ' + order),
          table(r.items, [
            ['seq', '成交序号'],
            ['price', '成交价'],
            ['quantity', '成交数量'],
            ['atMs', '成交时间', (v) => date(v / 1000)]
          ]),
          pagination
        )
        return
      }
      if (r.batch.id !== batch.id || r.batch.owner !== batch.owner) throw Error('批次与账户不符')
      const tabs = [
        ['legs', 'all', '仓位'],
        ['legs', 'residual', '未平余量'],
        ['orders', 'all', '已撤委托'],
        ['conditions', 'all', '已撤条件']
      ]
      const totals = table(r.totals, [
        ['symbol', '合约'],
        ['side', '方向', side],
        ['lots', '确认仓位数'],
        ['quantity', '确认数量'],
        ['filled', '本批成交'],
        ['otherClosed', '其他结算'],
        ['remaining', '余量'],
        ['waiting', '待执行']
      ])
      const cols =
        view === 'legs'
          ? [
              ['symbol', '合约'],
              ['side', '方向', side],
              ['state', '执行结果', (v) => legStates[v]],
              ['bound', '保护价'],
              ['quantity', '委托范围'],
              ['filled', '已成交'],
              ['remaining', '本笔余量'],
              ['moved', '转入承接仓位'],
              ['reason', '原因']
            ]
          : [
              ['id', '委托或条件号', id],
              ['symbol', '合约'],
              ['side', '方向', (v) => (v === 'buy' ? '买入' : '卖出')],
              ['quantity', '数量', (v) => v ?? '全部可平'],
              ['released', '解冻 USDT']
            ]
      content.replaceChildren(
        note('批次 ' + batch.id + ' · 账户 ' + batch.owner),
        note(
          states[r.batch.state] +
            ' · 已撤 ' +
            r.batch.orders +
            ' 笔挂单、' +
            r.batch.conditions +
            ' 笔条件 · 解冻 ' +
            r.batch.released +
            ' USDT'
        ),
        totals,
        el(
          'div',
          { class: 'toolbar' },
          tabs.map(([v, f, title]) =>
            button(title, () => choose(v, f), 'btn small' + (view === v && filter === f ? ' primary' : ''))
          ),
          button('刷新进度', read, 'btn small'),
          button('核对账本', check, 'btn small')
        ),
        table(
          r.items,
          cols,
          view === 'legs'
            ? (row) =>
                row.order
                  ? button(
                      '逐笔成交',
                      () => {
                        order = row.order
                        pages = []
                        read()
                      },
                      'btn small'
                    )
                  : null
            : undefined
        ),
        pagination,
        ...(audit
          ? [
              note(
                '本批核对 ' +
                  audit.legs +
                  ' 条仓位记录，金额、成交、撤单和承接数量共有 ' +
                  audit.mismatches +
                  ' 项差异'
              )
            ]
          : [])
      )
    } catch (e) {
      if (alive(n)) message.textContent = e.message
    }
  }
  modal.addEventListener(
    'close',
    () => {
      version++
      modal.remove()
    },
    { once: true }
  )
  read()
}
