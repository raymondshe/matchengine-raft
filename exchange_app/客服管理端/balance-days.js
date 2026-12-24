import { api } from './api.js'
import { el, button, note, table } from './ui.js'

const amount = (n) => {
  if (typeof n !== 'string' || !/^-?\d+(\.\d{1,8})?$/.test(n)) throw Error('余额精度不符')
  const [a, b = ''] = n.replace('-', '').split('.')
  return (n.startsWith('-') ? -1n : 1n) * BigInt(a + b.padEnd(8, '0'))
}
function checked(v) {
  if (amount(v.free) + amount(v.held) !== amount(v.total)) throw Error('请核对可用与冻结余额')
  return amount(v.total)
}
export function balanceDays(actor, owner, item, current, names) {
  const dialog = el('dialog', {
    class: 'insurance-dialog twap-info day-history',
    'aria-label': '顾客每日余额'
  })
  let version = 0,
    range = '30d'
  const pending = el('div', { class: 'stack', 'aria-live': 'polite' })
  const initial = item?.asset || 'USDT'
  const asset = el(
    'select',
    { 'aria-label': '历史币种' },
    ['USDT', 'BTC', 'ETH', 'BNB', 'SOL', 'XLAN'].map((a) =>
      el('option', { value: a, selected: a === initial }, a)
    )
  )
  const wallet = el('select', { 'aria-label': '历史账户' }, el('option', { value: '' }, '全部账户'))
  const zone = el(
    'select',
    { 'aria-label': '历史时区' },
    el('option', { value: 'UTC+8' }, '北京时间'),
    el('option', { value: 'UTC' }, 'UTC')
  )
  const period = el(
    'select',
    { 'aria-label': '余额日期' },
    Object.entries({
      '7d': '近 7 天',
      '30d': '近 30 天',
      '90d': '近 90 天',
      month: '本月',
      custom: '自选日期'
    }).map(([k, t]) => el('option', { value: k, selected: k === range }, t))
  )
  const start = el('input', { type: 'date', min: '1970-01-01', 'aria-label': '起始日' }),
    end = el('input', { type: 'date', min: '1970-01-01', 'aria-label': '截止日' })
  const custom = el('span', { class: 'history-bounds', hidden: true }, start, ' 至 ', end)
  function options(keys, key) {
    wallet.replaceChildren(
      el('option', { value: '' }, '全部账户'),
      ...keys.map((w) => el('option', { value: w, selected: w === key }, names(w)))
    )
  }
  if (item) options([item.wallet], item.wallet)
  const form = el(
    'form',
    { class: 'toolbar' },
    asset,
    wallet,
    zone,
    period,
    custom,
    el('button', { type: 'submit', class: 'btn small primary' }, '查询')
  )
  dialog.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '每日余额'),
      button('关闭', () => dialog.close(), 'btn small')
    ),
    note('顾客 ' + owner + ' · 按原币统计，含借入资产，未抵扣本息或计入合约浮盈亏。'),
    form,
    pending
  )
  document.body.append(dialog)
  dialog.addEventListener(
    'close',
    () => {
      version++
      dialog.remove()
    },
    { once: true }
  )
  dialog.showModal()
  const valid = (n) => dialog.open && current() && version === n
  const scope = () => ({
    scope: 'platform',
    uid: owner,
    asset: asset.value,
    zone: zone.value,
    ...(wallet.value ? { wallet: wallet.value } : {})
  })
  const match = (r, sel) => {
    if (
      !r ||
      r.scope !== 'platform' ||
      r.owner !== owner ||
      r.actor !== actor ||
      r.wallet !== (sel.wallet || null) ||
      r.zone !== sel.zone ||
      r.asset !== sel.asset ||
      !Array.isArray(r.items)
    )
      throw Error('数据与当前账户或币种不一致')
  }
  const fail = (e, retry) => pending.replaceChildren(note(e.message), button('重新读取', retry, 'btn small'))
  async function load() {
    const n = ++version,
      sel = scope()
    pending.replaceChildren(note('正在核对流水和原币余额…'))
    const dates = range === 'custom' ? { start: start.value, end: end.value } : { period: range }
    try {
      const r = await api('/wallets/balance-days?' + new URLSearchParams({ ...sel, ...dates }))
      if (!valid(n)) return
      match(r, sel)
      let sum = checked(r.opening)
      for (const x of r.items) {
        sum += checked(x.delta)
        if (sum !== checked(x.balance)) throw Error('该日余额与流水不符')
      }
      options([...new Set([...r.wallets, ...(sel.wallet ? [sel.wallet] : [])])], sel.wallet)
      start.value = r.start
      end.value = r.end
      start.max = end.max = r.today
      const render = () => {
        if (!valid(n)) return
        const highest = r.items.reduce((v, x) => {
          const m = amount(x.balance.total)
          return m > v ? m : v
        }, 0n)
        const bars = el('div', { class: 'day-bars' })
        for (const x of r.items) {
          const label = x.day + ' · ' + x.balance.total + ' ' + r.asset + ' · ' + x.count + ' 笔'
          const b = button('', () => details(x, []), 'day-bar')
          b.setAttribute('aria-label', label)
          b.title = label
          b.disabled = !x.count
          const height = highest ? Number((amount(x.balance.total) * 10000n) / highest) / 100 : 0
          b.append(el('span', { style: 'height:' + height + '%' }))
          bars.append(b)
        }
        const list = table(
          [...r.items].reverse(),
          [
            ['day', '日期'],
            ['balance', '总量', (v) => v.total],
            ['balance', '可用 / 持仓', (v) => v.free],
            ['balance', '冻结', (v) => v.held],
            ['delta', '当日变动', (v) => v.total],
            ['count', '流水笔数']
          ],
          (x) => (x.count ? [button('单日流水', () => details(x, []), 'btn small')] : [])
        )
        pending.replaceChildren(
          el(
            'strong',
            {},
            r.start +
              ' 至 ' +
              r.end +
              '　期初 ' +
              r.opening.total +
              '　期末 ' +
              r.items.at(-1).balance.total +
              ' ' +
              r.asset
          ),
          bars,
          list
        )
        dialog.scrollTop = 0
      }
      async function details(x, trail) {
        if (!valid(n) || !x.snapshot) return
        pending.replaceChildren(note('正在读取本日明细…'))
        dialog.scrollTop = 0
        try {
          const args = { ...sel, day: x.day, snapshot: x.snapshot, limit: 20 }
          if (trail.length) args.before = trail.at(-1)
          const v = await api('/wallets/balance-days/entries?' + new URLSearchParams(args))
          if (!valid(n)) return
          match(v, sel)
          if (
            x.day !== v.day ||
            x.snapshot !== v.snapshot ||
            v.items.length !== Math.min(20, x.count - trail.length * 20) ||
            v.items.some((i) => i.asset !== sel.asset || (sel.wallet && i.wallet !== sel.wallet))
          )
            throw Error('明细与所选余额日期不符')
          pending.replaceChildren(
            el(
              'div',
              { class: 'panel-head' },
              el(
                'strong',
                {},
                x.day +
                  ' · ' +
                  sel.asset +
                  '　总量 ' +
                  x.balance.total +
                  '　冻结 ' +
                  x.balance.held +
                  '　' +
                  x.count +
                  ' 笔'
              ),
              button('返回每日余额', render, 'btn small')
            ),
            table(v.items, [
              ['seq', '流水'],
              [
                'created',
                '时间',
                (s) => new Date((s + (sel.zone === 'UTC' ? 0 : 28800)) * 1000).toISOString().slice(11, 19)
              ],
              ['wallet', '账户', names],
              ['reason', '业务'],
              ['free_delta', '可用变动'],
              ['held_delta', '冻结变动'],
              ['free_after', '期后可用'],
              ['held_after', '期后冻结'],
              ['ref', '业务编号', (v) => el('span', { class: 'daily-ref' }, v)]
            ]),
            el(
              'div',
              { class: 'toolbar' },
              trail.length ? button('上一页', () => details(x, trail.slice(0, -1)), 'btn small') : null,
              note('第 ' + (trail.length + 1) + ' 页'),
              v.next ? button('下一页', () => details(x, [...trail, v.next]), 'btn small') : null
            )
          )
        } catch (e) {
          if (valid(n)) fail(e, () => details(x, trail))
        }
      }
      render()
    } catch (e) {
      if (valid(n)) fail(e, load)
    }
  }
  form.onsubmit = (e) => {
    e.preventDefault()
    load()
  }
  form.onchange = (e) => {
    if (e.target === asset) options([], null)
    range = period.value
    custom.hidden = range !== 'custom'
    if (range === 'custom' && [period, start, end].includes(e.target)) {
      version++
      pending.replaceChildren(note('选择不超过 92 天的日期区间，然后点查询。'))
    } else load()
  }
  load()
  return dialog
}
