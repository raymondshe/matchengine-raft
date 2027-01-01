import { el, button, table, note, beijingTime } from './ui.js'
const label = (w) => (w === 'funding' ? '资金账户' : '现货账户')
const short = (x) => el('span', { title: x }, x.slice(0, 8) + '…' + x.slice(-5))
export function smallExchange({ refresh, receipt, current }) {
  const target = el(
    'select',
    { 'aria-label': '到账币种' },
    ['', 'BNB', 'USDT', 'BTC', 'ETH'].map((x) => el('option', { value: x }, x || '全部到账币种'))
  )
  const uid = el('input', { placeholder: '顾客 UID', maxlength: 64, 'aria-label': '顾客 UID' })
  const key = el('input', { placeholder: '批次或成交编号', maxlength: 64, 'aria-label': '批次或成交编号' })
  let criteria = {},
    modal
  const form = el(
    'form',
    { class: 'toolbar small-filters' },
    target,
    uid,
    key,
    el('button', { type: 'submit', class: 'btn primary small' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = key.value = target.value = ''
        apply()
      },
      'btn small'
    )
  )
  function apply() {
    criteria = { uid: uid.value.trim(), reference: key.value.trim(), target: target.value }
    refresh()
  }
  form.onsubmit = (e) => {
    e.preventDefault()
    apply()
  }
  function path() {
    const p = new URLSearchParams({ scope: 'platform' })
    for (const [k, v] of Object.entries(criteria)) if (v) p.set(k, v)
    return '/convert/small/history?' + p + '&'
  }
  function show(r) {
    if (!current()) return
    modal = el('dialog', { class: 'convert-receipt small-facts', 'aria-label': '小额兑换回执' })
    const d = modal
    d.append(
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '小额兑换回执'),
        button('关闭', () => d.close(), 'btn small')
      ),
      el('strong', {}, (r.wallet==='spot'?'现货账户兑换':label(r.wallet)+' → 现货账户') + ' · 实收 ' + r.receive + ' ' + r.target),
      note(
        '折合 ' +
          r.gross +
          ' ' +
          r.target +
          ' · 服务费 ' +
          r.fee +
          ' ' +
          r.target +
          '（' +
          r.feeBps / 100 +
          '%）'
      ),
      note('顾客 ' + r.owner),
      note('批次 ' + r.id),
      note('报价 ' + beijingTime(r.issuedMs) + ' · 成交 ' + beijingTime(r.atMs)),
      note('单币筛选低于 ' + r.ceiling + ' USDT · 下次可兑换 ' + beijingTime(r.nextMs)),
      table(
        r.items,
        [
          ['asset', '支付币种'],
          ['pay', '支付数量'],
          ['fromPrice', '支付币参考价'],
          ['toPrice', '到账币参考价'],
          ['fee', '费用 · ' + r.target],
          ['receive', '实收 · ' + r.target],
          ['fill', '成交编号', short]
        ],
        (x) =>
          button(
            '核对流水',
            () => {
              if (current()) {
                d.close()
                receipt(x.fill)
              }
            },
            'btn small show-small-fill'
          )
      )
    )
    d.addEventListener('close', () => d.remove(), { once: true })
    document.body.append(d)
    d.showModal()
  }
  function results(data, owner) {
    const q = criteria
    if (
      data.owner !== owner ||
      data.scope !== 'platform' ||
      !Array.isArray(data.items) ||
      data.items.length > 20 ||
      !data.items.every(
        (r) =>
          r.kind === 'convert_small' &&
          r.feeBps === 200 &&
          r.items?.length > 0 &&
          r.items.length <= 4 &&
          (!q.uid || r.owner === q.uid) &&
          (!q.target || r.target === q.target) &&
          (!q.reference || r.id === q.reference || r.items.some((x) => x.fill === q.reference))
      )
    )
      throw Error('小额兑换记录与筛选条件不符')
    return el(
      'section',
      { class: 'small-records' },
      form,
      table(
        data.items,
        [
          ['atMs', '成交时间', beijingTime],
          ['owner', '顾客 UID', short],
          ['wallet', '支付账户', label],
          ['items', '币种', (items) => items.map((x) => x.asset).join(' / ')],
          ['receive', '现货到账', (v, r) => v + ' ' + r.target],
          ['fee', '服务费', (v, r) => v + ' ' + r.target],
          ['id', '批次', short]
        ],
        (r) => button('核对回执', () => show(r), 'btn small show-small')
      )
    )
  }
  return { path, results, dispose: () => modal?.open && modal.close() }
}
