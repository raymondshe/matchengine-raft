import { api, act, session } from './api.js'
import { el, button, note, dialog } from './ui.js'

const states = { open: '待处理', kept: '已保留', removed: '已移除', superseded: '评价已变更' }
export function feedbackDesk(host, user, openTicket) {
  let alive = true,
    generation = 0,
    state = 'open',
    before = [],
    next = null
  const controls = el('div', { class: 'toolbar' }),
    list = el('div', { class: 'stack' }),
    error = el('p', { role: 'status', class: 'bad' })
  host.append(controls, error, list)
  async function render() {
    const v = ++generation
    error.textContent = ''
    controls.replaceChildren(
      ...Object.entries(states).map(([k, label]) =>
        button(
          label,
          () => {
            state = k
            before = []
            render()
          },
          'btn small' + (k === state ? ' primary' : '')
        )
      ),
      button('刷新', render, 'btn small')
    )
    try {
      const page = await api(
        '/c2c/feedback/appeals?scope=desk&state=' +
          state +
          '&limit=20' +
          (before.length ? '&before=' + encodeURIComponent(before.at(-1)) : '')
      )
      if (!alive || v !== generation) return
      if (page.owner !== user.id || page.scope !== 'desk' || page.state !== state)
        throw Error('复核队列与当前工作人员不符')
      next = page.next
      list.replaceChildren(...page.items.map(record))
      if (!page.items.length) list.append(note('暂无这类评价复核申请'))
      if (before.length || next)
        list.append(
          el(
            'div',
            { class: 'toolbar' },
            before.length
              ? button(
                  '上一页',
                  () => {
                    before.pop()
                    render()
                  },
                  'btn small'
                )
              : null,
            next
              ? button(
                  '下一页',
                  () => {
                    before.push(next)
                    render()
                  },
                  'btn small'
                )
              : null
          )
        )
    } catch (e) {
      if (alive && v === generation) error.textContent = e.message
    }
  }
  function record(r) {
    const actions = el(
      'div',
      { class: 'toolbar' },
      button('打开客服会话', () => openTicket(r.ticket), 'btn small')
    )
    const preview = el('div', { class: 'proof-preview' })
    for (const [i, file] of (r.evidence || []).entries()) {
      actions.append(
        button(
          '查看凭证 ' + (i + 1),
          async () => {
            try {
              const data = await api('/c2c/feedback/appeals/' + r.appeal + '/evidence/' + file)
              if (!alive || !actions.isConnected) return
              if (
                data.owner !== user.id ||
                data.appeal !== r.appeal ||
                data.id !== file ||
                data.mime !== 'image/jpeg'
              )
                throw Error('凭证与本案不符')
              preview.replaceChildren(
                el('img', { src: 'data:image/jpeg;base64,' + data.base64, alt: '评价复核凭证' }),
                button('收起图片', () => preview.replaceChildren(), 'btn small')
              )
            } catch (e) {
              if (alive && actions.isConnected) error.textContent = e.message
            }
          },
          'btn small'
        )
      )
    }
    if (r.canDecide)
      for (const [action, label] of [
        ['keep', '保留评价'],
        ['remove', '移除评价']
      ]) {
        actions.append(
          button(
            label,
            () =>
              dialog(
                label + ' · 申请 #' + r.appeal,
                [{ key: 'reason', label: '双方可见的核验意见', area: true }],
                label,
                async (fields) => {
                  const scope = session()
                  const ack = await act({
                    kind: 'c2c_feedback_' + action,
                    feedback: r.feedback,
                    expected: r.expected,
                    appeal: r.appeal,
                    evidenceHead: r.evidenceHead,
                    ...fields
                  })
                  if (!alive || session() !== scope) return
                  if (
                    ack.owner !== user.id ||
                    ack.feedback !== r.feedback ||
                    ack.action !== action ||
                    ack.type !== 'c2cFeedback'
                  )
                    throw Error('复核回执与本申请不一致')
                  await render()
                },
                note(r.text || '仅评分')
              ),
            'btn small' + (action === 'remove' ? ' danger' : '')
          )
        )
      }
    return el(
      'section',
      { class: 'panel stack' },
      el('h3', {}, '评价复核 #' + r.appeal + ' · ' + states[r.state]),
      note((r.anonymous ? '匿名评价' : '署名评价') + ' · ' + (r.rating === 'positive' ? '好评' : '差评')),
      r.text ? el('p', {}, r.text) : null,
      r.reason ? note('申请原因 · ' + r.reason) : note('接待关联客服会话后可核对订单与申请原因'),
      r.order ? note('关联订单 ' + r.order) : null,
      r.decision ? note('核验意见 · ' + r.decision) : null,
      actions,
      preview
    )
  }
  render()
  return () => {
    alive = false
    generation++
  }
}
