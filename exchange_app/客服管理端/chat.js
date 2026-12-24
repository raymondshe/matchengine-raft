import {caseFuturesFees} from './futures-bnb-fees.js'
import {caseDeliveries} from './spot-deliveries.js'
import { refundDialog } from './c2c-refunds.js'
import { api, act } from './api.js'
import { photoDesk } from './support-photos.js'
import { receiptPanel } from './support-receipt.js'
import { el, button, empty, note, date, feedback, dialog, beijingDeadline } from './ui.js'
export function inbox(host, user, initial = '', openReview) {
  let active = true,
    selected = initial,
    version = 0,
    cursor = '',
    first = 0,
    loading = false,
    threads = [],
    thread,
    lane = 'all',
    trail = [],
    next = '',
    cardOpened = false,
    peerSeen = '0',
    loadingHistory = false
  const lanes = { all: '全部', waiting: '待接入', assigned: '我接待的', open: '处理中', closed: '已结束' }
  const reached = (seq, mark) =>
    !!seq && mark !== '0' && (seq.length < mark.length || (seq.length === mark.length && seq <= mark))
  const left = el('div', { class: 'thread-list' }),
    head = el('header', {}),
    log = el('div', { class: 'messages', role: 'log' }),
    draft = el('textarea', {
      placeholder: '回复客户',
      rows: 1,
      maxlength: 3000,
      'aria-label': '回复内容'
    })
  const send = el('button', { type: 'submit', class: 'btn primary' }, '发送'),
    composer = el('form', { class: 'composer' }, draft, send)
  const latest = button(
    '查看新消息',
    () => {
      log.scrollTop = log.scrollHeight
      latest.hidden = true
      poll()
    },
    'btn small support-new'
  )
  latest.hidden = true
  const room = el('div', { class: 'conversation' }, head, log, latest, composer)
  const photos=photoDesk(user.id,composer,load)
  host.replaceChildren(el('div', { class: 'workspace-chat' }, left, room))
  function bubble(m) {
    return el(
      'div',
      { class: 'bubble' + (m.sender === user.id ? ' mine' : '') },
      photos.bubble(m),
      el('small', {}, m.nick + ' · ' + date(m.created)),
      m.sender === user.id
        ? el('small', { 'data-sent-seq': m.cursor }, reached(m.cursor, peerSeen) ? '客户已读' : '已发送')
        : null
    )
  }
  async function history() {
    if (!first || loadingHistory) return
    loadingHistory = true
    const ticketVersion = selectionVersion
    const ticket = selected,
      old = log.scrollHeight
    try {
      const r = await api('/tickets/' + ticket + '/messages?before=' + first)
      if (
        !active ||
        selected !== ticket ||
        ticketVersion !== selectionVersion ||
        r.needsClaim ||
        r.owner !== user.id ||
        r.ticket !== ticket
      )
        return
      earlier.remove()
      log.prepend(...r.messages.map(bubble))
      if (r.messages.length === 100) {
        first = r.messages[0].cursor
        log.prepend(earlier)
      } else first = 0
      log.scrollTop += log.scrollHeight - old
    } catch (e) {
      if (active && selectionVersion === ticketVersion) feedback(e.message, true)
    } finally {
      if (selectionVersion === ticketVersion) loadingHistory = false
    }
  }
  const earlier = button('查看更早消息', history, 'btn small')
  let selectionVersion = 0
  function choose(id) {
    photos.reset()
    selectionVersion++
    latest.hidden = true
    cardOpened = false
    peerSeen = '0'
    loadingHistory = false
    thread = null
    head.replaceChildren()
    composer.hidden = true
    version++
    selected = id
    cursor = 0
    first = 0
    draft.value = ''
    log.replaceChildren()
    load()
  }
  async function modify(k) {
    try {
      await act({ kind: k, id: selected })
      await load()
    } catch (e) {
      feedback(e.message, true)
    }
  }
  function header(dispute, card, protection, quality) {
    if (!thread) {
      head.replaceChildren(el('h2', {}, '会话记录'))
      composer.hidden = true
      return
    }
    const controls = []
    if (thread.state === 'open' && !thread.agent)
      controls.push(button('接入会话', () => modify('claim_ticket'), 'btn primary small'))
    const mine = thread.agent === user.id || user.role === 'admin'
    const callback = quality?.room === selected
    if (callback && thread.state === 'open') controls.push(note('等待顾客确认结果'))
    if (quality?.room) controls.push(button(callback?'原会话':'查看回访', () => choose(callback?quality.ticket:quality.room), 'btn small'))
    if (thread.state === 'open' && thread.agent && mine && !callback)
      controls.push(button('交回待接入', () => modify('unclaim_ticket'), 'btn small'))
    if (dispute?.claim_state === 'pending' && dispute.proposed_by === user.id)
      controls.push(
        button(
          '撤回赔付方案',
          () =>
            dialog(
              '撤回赔付方案',
              [{ key: 'reason', label: '撤回原因', area: true }],
              '确认撤回',
              async (f) => {
                await act({ kind: 'bond_withdraw', id: dispute.claim_id, ...f })
                await load()
              }
            ),
          'btn small'
        )
      )
    if (thread.state === 'open' && mine && !callback)
      controls.push(
        button(
          '结束会话',
          () => dialog('结束当前会话', [], '确认结束', () => modify('end_ticket')),
          'btn small'
        )
      )
    if (dispute?.review_id && openReview)
      controls.push(button('查看订单复核', () => openReview(dispute.review_id), 'btn small'))
    if (dispute?.state === 'disputed' && thread.agent === user.id && dispute.claim_state !== 'pending')
      controls.push(button('提出保证金赔付', () => propose(dispute), 'btn small'))
    head.replaceChildren(
      el(
        'div',
        { class: 'row' },
        el(
          'div',
          {},
          el('h2', {}, thread.subject),
          note(
            thread.customer +
              (thread.agent ? ' · ' + (thread.agent_name || '客服已接入') : thread.state === 'open' ? ' · 待接入' : '') +
              (thread.linked ? ' · 订单 ' + thread.linked : '')
          ),
          dispute
            ? note(
                '订单 ' +
                  dispute.quantity +
                  ' USDT · 商家 ' +
                  dispute.merchant_name +
                  ' · 已缴 ' +
                  dispute.bond_posted +
                  ' USDT' +
                  (dispute.payment_reference
                    ? ' · ' +
                      dispute.method +
                      ' 测试到账 ¥' +
                      dispute.fiat +
                      ' · 回执 ' +
                      dispute.payment_reference
                    : '') +
                  (dispute.claim_state === 'pending' ? ' · 赔付待复核' : '')
              )
            : null
        ),
        ...controls
      )
    )
    if (card)
      head.append(
        receiptPanel(card, cardOpened, (value) => {
          cardOpened = value
        })
      )
    if(mine && card?.key?.type==='order' && ((card.current || card.initial)?.wallet==='spot' || (card.current || card.initial)?.wallet?.startsWith('margin:'))) {
      const ticket=selected,order=card.key.id
      head.append(button('查看本单交割流水',()=>caseDeliveries(ticket,order),'btn small'))
    }
    if(mine && card?.key?.type==='order' && (card.current || card.initial)?.wallet==='futures'){
      const ticket=selected,order=card.key.id
      head.append(button('查看本单合约手续费',()=>caseFuturesFees(ticket,order),'btn small'))
    }
    composer.hidden = thread.state !== 'open' || !mine
    if (protection) {
      const state=protection.restoredMs?'账户已恢复':protection.manualBan?'自主停用且有平台封禁':'账户自主停用中'
      head.append(el('p',{class:'receipt-note'},'已验证绑定邮箱 · 保护记录 #'+protection.case+' · '+state+' · 最早恢复 '+beijingDeadline(protection.restoreAfterMs)))
    }
  }
  function propose(dispute) {
    refundDialog(dispute.review_id,
      '向 ' + dispute.beneficiary_name + ' 提出赔付',
      [
        {
          key: 'quantity',
          label: '赔付数量 USDT',
          placeholder: '订单数量 ' + dispute.quantity + ' USDT'
        },
        {
          key: 'disposition',
          label: '同时结算订单托管款',
          options: [
            ['resolve_release', '放给买方'],
            ['resolve_refund', '退回卖方']
          ]
        },
        { key: 'reason', label: '核对的凭证、责任与赔付依据', area: true }
      ],
      '提交独立复核',
      async (fields) => {
        await act({ kind: 'bond_propose', order: dispute.id, review:dispute.review_id, ...fields })
        await load()
      }
    )
  }
  composer.onsubmit = async (e) => {
    e.preventDefault()
    const body = draft.value.trim(),
      id = selected
    if (!body || send.disabled) return
    send.disabled = true
    try {
      await act({ kind: 'message', id, body }, user.id)
      if (selected === id) draft.value = ''
      await load()
    } catch (e) {
      feedback(e.message, true)
    } finally {
      send.disabled = false
    }
  }
  async function load() {
    if (!active) return
    const v = ++version
    try {
      const before = trail[trail.length - 1]
      const page = await api(
        '/tickets/inbox?scope=staff&limit=20&lane=' +
          lane +
          (before ? '&before=' + encodeURIComponent(before) : '') +
          (selected ? '&include=' + encodeURIComponent(selected) : '')
      )
      if (v !== version || !active || page.owner !== user.id || page.scope !== 'staff' || page.lane !== lane)
        return
      threads = page.items
      next = page.next
      if (!selected && threads.length) selected = threads[0].id
      thread = page.selected || threads.find((t) => t.id === selected)
      if (!thread) {
        selected = ''
        photos.reset()
        log.replaceChildren(empty('暂无待处理会话'))
      }
      function pageTo(value) {
        trail = value
        next = ''
        choose('')
      }
      const filters = el(
        'div',
        { class: 'support-lanes' },
        ...Object.entries(lanes).map(([key, name]) =>
          button(
            name,
            () => {
              if (lane !== key) {
                lane = key
                pageTo([])
              }
            },
            'btn small' + (lane === key ? ' primary' : '')
          )
        )
      )
      const pages = el('div', { class: 'support-pages' }, el('small', {}, '第 ' + (trail.length + 1) + ' 页'))
      if (trail.length) pages.append(button('上一页会话', () => pageTo(trail.slice(0, -1)), 'btn small'))
      if (next) pages.append(button('下一页会话', () => pageTo([...trail, next]), 'btn small'))
      left.replaceChildren(
        filters,
        ...(threads.length
          ? threads.map((t) =>
              button(
                el(
                  'div',
                  {},
                  el(
                    'div', { class: 'thread-heading' },
                    el('strong', { title: t.customer }, t.customer),
                    el('small', {}, t.state === 'closed' ? '已结束' : t.agent_name || '待接入')
                  ),
                  el('div', { class: 'thread-preview' },
                    el('p', {}, t.subject + ' · ' + (t.latest || '')),
                    t.unread ? el('small', { 'data-unread-through': t.last_cursor }, t.unread + ' 未读') : null
                  )
                ),
                () => choose(t.id),
                'thread' + (t.id === selected ? ' active' : '')
              )
            )
          : [empty('暂无会话')]),
        pages
      )
      if (!thread) {
        header()
        return
      }
      const r = await api('/tickets/' + selected + '/messages' + (cursor ? '?after=' + cursor : ''))
      if (v !== version || !active) return
      if (r.owner !== user.id || r.ticket !== selected) return
      thread = {
        ...thread,
        state: r.state,
        agent: r.agent,
        agent_name: r.agentName ?? (r.agent === thread.agent ? thread.agent_name : null)
      }
      if (peerSeen !== r.peerReadThrough) {
        peerSeen = r.peerReadThrough || '0'
        for (const tag of log.querySelectorAll('[data-sent-seq]'))
          tag.textContent = reached(tag.dataset.sentSeq, peerSeen) ? '客户已读' : '已发送'
      }
      header(r.dispute, r.caseReceipt, r.protection, r.serviceQuality)
      photos.sync(selected,!r.needsClaim&&!r.protection,!composer.hidden)
      if (r.needsClaim) {
        selectionVersion++
        loadingHistory = false
        cardOpened = false
        cursor = ''
        first = 0
        draft.value = ''
        log.replaceChildren(empty('接待此会话后可查看当事人提交的材料。'))
        return
      }
      const uncovered = !document.hidden && !document.querySelector('dialog[open]')
      const atEnd = !cursor || log.scrollHeight - log.scrollTop - log.clientHeight < 60
      if (!cursor) {
        log.replaceChildren()
        if (r.messages.length === 100) {
          first = r.messages[0].cursor
          log.append(earlier)
        }
      }
      for (const m of r.messages) {
        if (cursor && reached(m.cursor, cursor)) continue
        log.append(bubble(m))
        cursor = m.cursor
      }
      if (atEnd && uncovered) log.scrollTop = log.scrollHeight
      else if (r.messages.length) latest.hidden = false
      const last = log.lastElementChild?.getBoundingClientRect(),
        view = log.getBoundingClientRect()
      const visible =
        uncovered &&
        last?.height &&
        last.bottom > Math.max(0, view.top) &&
        last.bottom <= Math.min(view.bottom, window.innerHeight) + 3
      if (visible) latest.hidden = true
      if (visible && cursor && (thread.unread || !reached(cursor, r.seenThrough))) {
        const id = selected,
          seen = cursor
        const ack = await api('/tickets/' + encodeURIComponent(id) + '/read', 'POST', { seq: seen })
        if (!active || v !== version || selected !== id || ack.owner !== user.id) return
        if (reached(thread.last_cursor, seen)) thread.unread = 0
        const badge = left.querySelector('.thread.active [data-unread-through]')
        if (badge && reached(badge.dataset.unreadThrough, seen)) badge.remove()
      }
    } catch (e) {
      if (active && v === version) feedback(e.message, true)
    }
  }
  async function poll() {
    if (loading || document.hidden) return
    loading = true
    try {
      await load()
    } finally {
      loading = false
    }
  }
  poll()
  const timer = setInterval(poll, 2000)
  return () => {
    active = false
    photos.reset()
    version++
    clearInterval(timer)
  }
}
