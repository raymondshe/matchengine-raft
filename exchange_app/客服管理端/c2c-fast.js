import { api, session } from './api.js'
import { el, button, note, date } from './ui.js'

export const fastActions = { fast_release: '广告方快速收币', fast_cancel: '广告方快速取消' }
export const fastStates = {
  held: '三天保障中',
  review: '售后复核中',
  restricted: '受限保留',
  released: '担保已解除',
  compensated: '已全额赔付'
}
export function fastNote(r, showProof = false) {
  const panel = el(
    'div',
    { class: 'stack' },
    el('strong', {}, '三天保证金保障 · ' + fastStates[r.state]),
    note(
      fastActions[r.action] +
        ' · 原单 ' +
        r.quantity +
        ' USDT · 仍占用 ' +
        r.held +
        ' USDT · 已赔付 ' +
        r.paid +
        ' USDT'
    ),
    note('保障期 ' + date(r.startedMs / 1000) + ' 至 ' + date(r.dueMs / 1000)),
    r.endedMs ? note('解除时间 ' + date(r.endedMs / 1000)) : null
  )
  if (showProof && r.proof) {
    const box = el('div', { class: 'proof-preview' }),
      at = session()
    const show = button(
      '查看共享付款凭证',
      async () => {
        if (box.childElementCount) {
          box.replaceChildren()
          show.textContent = '查看共享付款凭证'
          return
        }
        show.disabled = true
        try {
          const out = await api(
            '/c2c/reviews/' + encodeURIComponent(r.review) + '/evidence/' + encodeURIComponent(r.proof)
          )
          if (!panel.isConnected || at !== session()) return
          if (out.id !== r.proof || out.mime !== 'image/jpeg') throw Error('凭证与订单不符')
          box.replaceChildren(
            el('img', {
              src: 'data:image/jpeg;base64,' + out.base64,
              alt: '广告方授权向本单卖方出示的付款凭证'
            })
          )
          show.textContent = '收起凭证'
        } catch (e) {
          if (panel.isConnected && at === session()) box.replaceChildren(note(e.message))
        } finally {
          show.disabled = false
        }
      },
      'btn small'
    )
    panel.append(show, box)
  }
  return panel
}
