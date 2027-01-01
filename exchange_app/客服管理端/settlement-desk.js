import { api, session } from './api.js'
import { el, button, table, note } from './ui.js'
import { ledgerAudit } from './ledger.js'

export function settlementDesk(
  host,
  owner,
  { title, market, hint, placeholder, action, path, cols, detail, validate }
) {
  const login = session()
  let live = true,
    version = 0,
    query = {},
    pages = [],
    modal
  const symbol = el(
    'select',
    { 'aria-label': '筛选' + market },
    ['', 'BTC', 'ETH', 'BNB', 'SOL'].map((s) => el('option', { value: s }, s ? s + '/USDT' : '全部' + market))
  )
  const uid = el('input', { maxlength: 64, placeholder: '顾客 UID', 'aria-label': '顾客 UID' })
  const reference = el('input', {
    maxlength: 64,
    placeholder,
    'aria-label': '业务编号'
  })
  const results = el('section', { class: 'panel exit-records', 'aria-live': 'polite' })
  const form = el(
    'form',
    { class: 'toolbar exit-filters' },
    symbol,
    uid,
    reference,
    el('button', { class: 'btn small primary', type: 'submit' }, '查询'),
    button(
      '重置',
      () => {
        symbol.value = uid.value = reference.value = ''
        apply()
      },
      'btn small'
    )
  )
  form.onsubmit = (e) => {
    e.preventDefault()
    apply()
  }
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, title),
        el('div', { class: 'row' }, action, button('核对总账', ledgerAudit, 'btn small'))
      ),
      note(hint),
      form
    ),
    results
  )
  function apply() {
    query = { symbol: symbol.value, uid: uid.value.trim(), reference: reference.value.trim() }
    read([])
  }
  async function read(trail) {
    const id = ++version
    const current = () => live && login === session() && version === id
    const params = new URLSearchParams({ scope: 'platform', limit: '20' })
    for (const [k, v] of Object.entries(query)) if (v) params.set(k, v)
    if (trail.length) params.set('before', trail.at(-1))
    results.replaceChildren(note('正在核对记录…'))
    try {
      const r = await api(path + '?' + params)
      if (!current()) return
      if (
        r.owner !== owner ||
        r.scope !== 'platform' ||
        !Array.isArray(r.items) ||
        r.items.length > 20 ||
        !r.items.every((x) => validate(x, query)) ||
        !(r.next === null || (r.items.length === 20 && r.next === r.items.at(-1).seq))
      )
        throw Error('返回范围与当前筛选不符')
      pages = trail
      results.replaceChildren(
        el(
          'div',
          { class: 'panel-head' },
          el('strong', {}, title + '记录'),
          el(
            'div',
            { class: 'row' },
            pages.length ? button('上一页', () => read(pages.slice(0, -1)), 'btn small') : null,
            '第 ' + (pages.length + 1) + ' 页',
            r.next ? button('下一页', () => read([...pages, r.next]), 'btn small') : null,
            button('刷新', () => read(pages), 'btn small')
          )
        ),
        table(r.items, cols, (x) =>
          button(
            '核对回执',
            () => {
              if (current()) modal = detail(x)
            },
            'btn small exit-check'
          )
        )
      )
    } catch (e) {
      if (current())
        results.replaceChildren(
          el('p', { class: 'bad' }, e.message),
          button('重新读取', () => read(trail), 'btn small')
        )
    }
  }
  apply()
  return () => {
    live = false
    version++
    if (modal?.open) modal.close()
  }
}
