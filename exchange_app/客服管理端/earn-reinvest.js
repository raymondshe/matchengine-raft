import { api, session } from './api.js'
import { el, button, table, note, detailPanel, beijingTime } from './ui.js'
import { earnRollModel } from '../shared/security/earn-reinvest.js'

export function earnRules(owner, uid = '', product = '') {
  const { modal, body } = detailPanel('活期自动复投授权记录')
  modal.classList.add('earn-authorizations')
  const model = earnRollModel(),
    who = session()
  const person = el('input', {
    value: uid,
    placeholder: '完整账户 UID',
    'aria-label': '授权账户',
    maxlength: 96
  })
  const offer = el('input', {
    value: product,
    placeholder: '完整产品编号',
    'aria-label': '授权产品',
    maxlength: 36
  })
  const rows = el('section', {})
  let serial = 0
  const form = el(
    'form',
    {
      class: 'toolbar',
      oninput: () => {
        serial++
        rows.replaceChildren()
      },
      onsubmit: (e) => {
        e.preventDefault()
        read()
      }
    },
    person,
    offer,
    el('button', { class: 'btn small primary', type: 'submit' }, '查询'),
    button(
      '全部记录',
      () => {
        person.value = offer.value = ''
        read()
      },
      'btn small'
    )
  )
  body.append(
    note('每次开启只适用于同一期连续持仓。已投入按该次授权累计，全部赎回或更换设备后需要重新授权。'),
    form,
    rows
  )
  async function read(stack = []) {
    const n = ++serial,
      uid = person.value.trim(),
      product = offer.value.trim(),
      before = stack.at(-1)
    const params = new URLSearchParams({ scope: 'platform' })
    for (const [k, v] of Object.entries({ uid, product, before })) if (v) params.set(k, v)
    rows.replaceChildren(note('正在读取…'))
    try {
      const r = await api('/earn/auto?' + params)
      if (n !== serial || !modal.open || session() !== who) return
      if (!model.history(r, 'platform', owner, uid, product, before))
        throw Error('复投授权范围或金额与请求不符')
      rows.replaceChildren(
        table(r.items, [
          ['created', '时间', (v) => beijingTime(v * 1000)],
          ['owner', '账户 UID', (v) => v.slice(0, 8) + '…'],
          ['asset', '币种'],
          ['enabled', '操作', (v) => (v ? '开启' : '关闭')],
          ['limit', '累计上限', (v, r) => (r.enabled ? v : '—')],
          ['used', '已复投', (v, r) => (r.enabled ? v : '—')],
          [
            'id',
            '授权详情',
            (_, r) =>
              el(
                'details',
                {},
                el('summary', {}, '查看编号'),
                el('div', {}, '账户 ' + r.owner),
                el('div', {}, '产品 ' + r.product),
                el('div', {}, '本次 ' + r.id),
                r.previous ? el('div', {}, '上次 ' + r.previous) : null,
                el('div', {}, '产品截止 ' + beijingTime(r.ends * 1000))
              )
          ]
        ]),
        el(
          'div',
          { class: 'toolbar' },
          stack.length ? button('上一页', () => read(stack.slice(0, -1)), 'btn small') : null,
          '第 ' + (stack.length + 1) + ' 页',
          r.next ? button('下一页', () => read([...stack, r.next]), 'btn small') : null
        )
      )
    } catch (e) {
      if (n === serial && modal.open) rows.replaceChildren(note(e.message))
    }
  }
  read()
}
