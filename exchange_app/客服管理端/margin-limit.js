import { api, session } from './api.js'
import { beijingTime, button, detailPanel, el, note, table } from './ui.js'
import { validLimitHistory } from '../shared/security/margin-limits.js'

export function showMarginLimit({ uid = '', symbol = 'ETH' }) {
  const { modal, body } = detailPanel('逐仓杠杆设置')
  modal.classList.add('margin-limit-sheet')
  const login = session()
  const owner = el('input', { 'aria-label': '顾客 UID', placeholder: '顾客 UID', maxlength: 64, value: uid })
  const pair = el(
    'select',
    { 'aria-label': '逐仓交易对' },
    ...['ETH', 'BTC', 'BNB', 'SOL'].map((s) => el('option', { value: s }, s + '/USDT'))
  )
  pair.value = symbol
  const results = el('div', { role: 'status', class: 'margin-limit-results' })
  const pages = []
  let version = 0
  function clear() {
    version++
    pages.length = 0
    results.replaceChildren()
  }
  owner.oninput = pair.onchange = clear
  async function read() {
    const who = owner.value.trim(),
      market = pair.value,
      turn = ++version
    if (!who) {
      results.replaceChildren(note('请输入顾客 UID 并选择逐仓交易对。'))
      return
    }
    results.replaceChildren(note('正在查询调整记录…'))
    const current = () => version === turn && modal.open && session() === login
    try {
      const query = new URLSearchParams({ scope: 'platform', uid: who, symbol: market })
      const before = pages.at(-1)
      if (before) query.set('before', before)
      const p = await api('/margin/limits?' + query)
      if (!current()) return
      if (!validLimitHistory(p, who, market, before)) throw Error('设置与所选账户或交易对不符')
      results.replaceChildren(
        el('strong', {}, market + '/USDT · 当前上限 ' + p.factor + '×'),
        note('仅供核对。受限笔数只统计本档生效期间按自选上限核验的借款与逐仓划出，默认 3 倍档沿用平台规则。'),
        table(p.items, [
          ['revision', '版本', (x) => '#' + x],
          ['changedMs', '生效时间', beijingTime],
          ['factor', '上限变化', (x, r) => r.previous + '× → ' + x + '×'],
          ['draws', '受限借款'],
          ['transfers', '受限划出'],
          ['id', '设置凭证']
        ]),
        el(
          'div',
          { class: 'toolbar' },
          pages.length
            ? button(
                '较新记录',
                () => {
                  pages.pop()
                  read()
                },
                'btn small'
              )
            : null,
          p.next
            ? button(
                '更早记录',
                () => {
                  pages.push(p.next)
                  read()
                },
                'btn small'
              )
            : null
        )
      )
    } catch (e) {
      if (current()) results.replaceChildren(note(e.message), button('重试', read, 'btn small'))
    }
  }
  body.append(
    el(
      'form',
      {
        class: 'toolbar',
        onsubmit: (e) => {
          e.preventDefault()
          clear()
          read()
        }
      },
      owner,
      pair,
      el('button', { type: 'submit', class: 'btn small' }, '查询')
    ),
    results
  )
  if (uid) read()
}
