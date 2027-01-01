import { api } from './api.js'
import { el, button, note, table, beijingTime } from './ui.js'
import {
  basisQuery,
  basisModel,
  basisAssets,
  basisLabel,
  basisWallet,
  basisKind,
  basisViews,
  basisSigned,
  basisUp,
  basisRules
} from '../shared/security/spot-basis.js'
export function spotBasis(actor, owner, current) {
  const dialog = el('dialog', {
    class: 'insurance-dialog twap-info day-history desk-basis',
    'aria-label': '现货成本与盈亏'
  })
  const asset = el(
    'select',
    { 'aria-label': '持仓币种' },
    basisAssets.map((a) => el('option', { value: a }, a))
  )
  const body = el('div', { class: 'stack desk-basis-results', 'aria-live': 'polite' })
  const model = basisModel()
  const small = (t, fn) => button(t, fn, 'btn small')
  let version = 0,
    expiry
  const bar = (...items) => el('div', { class: 'toolbar' }, items)
  const pair = (k, v) => el('div', {}, el('span', {}, k), el('strong', {}, v ?? '—'))
  const detail = (r, parts) => {
    const val = (label, text) => el('div', {}, label + '　' + text)
    const d = el(
      'details',
      {},
      el('summary', {}, '核对明细'),
      val('现货流水', '#' + r.seq),
      val('时间', beijingTime(r.created * 1000).replace(' 北京时间', ''))
    )
    if (parts) {
      if (r.origin) d.append(val('来源', basisWallet(r.origin.wallet) + ' #' + r.origin.seq))
      d.append(val('原始数量', r.initial), val('原始成本', r.initialCost ?? '未知'))
    } else {
      if (r.carry)
        d.append(val('划出', basisWallet(r.carry.from) + ' #' + r.carry.debit), val('批次', r.carry.lots))
      if (r.order) d.append(val('委托', r.order), val('成交', '#' + r.fill))
      if (r.swap) d.append(val('闪兑', r.swap))
      if (r.cash !== null) d.append(val(basisUp(r) ? '支付' : '收入', r.cash + ' USDT'))
      if (r.fee !== '0') d.append(val('实扣手续费', r.fee + ' ' + (basisUp(r) ? asset.value : 'USDT')))
      if (r.bnb !== '0') d.append(val('实扣手续费', r.bnb + ' BNB · 折合 ' + r.bnbValue + ' USDT'))
      d.append(val('成本已知数量', r.known))
      if (r.proceeds !== null) d.append(val('对应净收入', r.proceeds + ' USDT'))
    }
    return d
  }
  async function read(view = 'history', trail = [], event = '', previous = null) {
    const n = ++version,
      q = {
        actor,
        owner,
        scope: 'platform',
        asset: asset.value,
        view,
        event,
        match: previous?.match,
        cursor: trail.at(-1)
      },
      started = Date.now()
    const live = () => dialog.open && current() && n === version
    clearTimeout(expiry)
    body.replaceChildren(note('正在读取现货流水…'))
    try {
      const data = await api(basisQuery(q))
      if (!live()) return
      if (!model.valid(data, q)) throw Error('持仓金额或账户范围不符，请刷新核对')
      const s = data.summary,
        parts = ['lots', 'sources', 'received'].includes(view)
      const nav = bar(
        ...['history', 'lots', 'sales'].map((k) =>
          button(basisViews[k], () => read(k), 'btn small' + (k === view ? ' primary' : ''))
        )
      )
      if (previous)
        nav.append(
          small('返回' + basisViews[previous.view], () =>
            read(previous.view, previous.trail, previous.event, previous.previous)
          )
        )
      const next = (target, seq, match) => read(target, [], seq, { view, trail, event, previous, match })
      const mark = pair('浮动盈亏 · USDT', basisSigned(s.floating))
      const price = pair('参考价 · USDT', s.price)
      const stats = el(
        'div',
        { class: 'customer-equity' },
        pair('现货持仓 · ' + q.asset, s.total),
        pair('成本已知 · ' + q.asset, s.known),
        pair('剩余成本 · USDT', s.known === '0' ? null : s.cost),
        pair('持仓均价 · USDT', s.average),
        price,
        mark,
        pair('累计已实现 · USDT', basisSigned(s.realized)),
        pair('成本未知 · ' + q.asset, s.unknown)
      )
      const meta = note('仅核算已知成本部分 · ' + beijingTime(data.asOfMs) + ' · 金额单位 USDT')
      const nodes = [stats, meta, nav]
      if (s.price !== null)
        expiry = setTimeout(
          () => {
            if (live()) {
              price.querySelector('strong').textContent = '报价过期'
              mark.querySelector('strong').textContent = '—'
            }
          },
          Math.max(0, s.priceAt + 90000 - data.asOfMs - (Date.now() - started))
        )
      if (s.unpriced !== '0')
        nodes.push(
          note(
            '另有 ' +
              s.unpriced +
              ' ' +
              q.asset +
              ' 卖出成本未知，净收入 ' +
              s.unpricedProceeds +
              ' USDT 未计入盈亏。'
          )
        )
      if (s.expense !== '0')
        nodes.push(note('买入数量全部扣作手续费，支出 ' + s.expense + ' USDT 已计入亏损。'))
      if (view === 'sales')
        nodes.push(
          note(
            '成本已知的卖出合计 ' +
              s.priced +
              ' ' +
              q.asset +
              ' · 对应净收入 ' +
              s.proceeds +
              ' · 对应成本 ' +
              s.saleCost
          )
        )
      if (view === 'path') {
        const lot = data.target,
          origin = lot.origin
        nodes.push(
          el(
            'strong',
            { class: 'origin-view' },
            '原始入账 · ' +
              basisWallet(origin.wallet) +
              ' #' +
              origin.seq +
              ' · ' +
              origin.reason +
              ' · ' +
              origin.quantity +
              ' ' +
              q.asset +
              ' · ' +
              (origin.cost === null ? '成本未知' : origin.cost + ' USDT')
          ),
          note(
            '本批划入 ' +
              lot.initial +
              ' ' +
              q.asset +
              ' · 带入成本 ' +
              (lot.initialCost ?? '未知') +
              ' · 以下为整笔数量，最新在前。'
          ),
          table(data.items, [
            ['created', '时间（北京）', (v) => beijingTime(v * 1000).split(' 北京')[0]],
            ['reason', '业务', (_, r) => basisKind(r)],
            ['debit', '划出流水', (v, r) => basisWallet(r.from) + ' #' + v],
            ['seq', '划入流水', (v, r) => basisWallet(r.to) + ' #' + v],
            ['quantity', '整笔数量 · ' + q.asset],
            ['reference', '业务编号', (v) => el('span', { class: 'path-ref' }, v)]
          ])
        )
      } else {
        if (data.target)
          nodes.push(
            el(
              'strong',
              {},
              basisLabel(data.target) +
                ' #' +
                event +
                ' · 已知成本 ' +
                (data.target.cost ?? '—') +
                ' USDT · 共 ' +
                data.count +
                ' 批，最新在前'
            )
          )
        nodes.push(
          table(
            data.items,
            [
              ['seq', '现货流水', (v) => '#' + v],
              ['created', '时间（北京）', (v) => beijingTime(v * 1000).split(' 北京')[0]],
              ['reason', '变动', (_, r) => basisLabel(r)],
              [
                'quantity',
                view === 'lots' ? '剩余数量' : parts ? '采用数量' : '数量',
                (v, r) => (parts ? '' : basisUp(r) ? '+' : '−') + v
              ],
              ['cost', '已知成本', (v) => v ?? '未知'],
              ...(parts ? [] : [['realized', '已实现', basisSigned]])
            ],
            (r) => [
              detail(r, parts),
              r.origin ? small('划转路径', () => next('path', r.rank, r)) : null,
              r.carry ? small('划入批次', () => next('received', r.seq)) : null,
              r.sources ? small('查来源', () => next('sources', r.seq)) : null
            ]
          )
        )
      }
      nodes.push(
        bar(
          trail.length ? small('上一页', () => read(view, trail.slice(0, -1), event, previous)) : null,
          note('第 ' + (trail.length + 1) + ' 页 · 共 ' + data.count + ' 笔'),
          data.next ? small('下一页', () => read(view, [...trail, data.next], event, previous)) : null
        )
      )
      body.replaceChildren(...nodes)
    } catch (e) {
      if (live())
        body.replaceChildren(
          note(e.message),
          small('重新读取', () => read())
        )
    }
  }
  asset.onchange = () => read()
  dialog.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '现货成本与盈亏'),
      bar(
        asset,
        small('刷新', () => read()),
        small('关闭', () => dialog.close())
      )
    ),
    note('顾客 ' + owner),
    body,
    el('details', {}, el('summary', {}, '先进先出计算规则'), basisRules.map(note))
  )
  document.body.append(dialog)
  dialog.addEventListener(
    'close',
    () => {
      version++
      clearTimeout(expiry)
      dialog.remove()
    },
    { once: true }
  )
  dialog.showModal()
  read()
  return dialog
}
