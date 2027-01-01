import { api, act, session } from './api.js'
import { el, button, dialog, feedback, empty, note, beijingTime, id } from './ui.js'
import { qualityStatus, qualityTags, returnBody } from '../shared/security/support-quality.js'

const lanes = {
  all: '全部评价',
  waiting: '待回访',
  contacted: '回访中',
  confirmed: '确认解决',
  withdrawn: '已撤回',
  rated: '未申请',
  low: '1–2 星',
  unsolved: '首次未解决'
}
const metric = (title, n, sub) =>
  el(
    'div',
    { class: 'metric' },
    el('small', {}, title),
    el('strong', { class: 'metric-value' }, n),
    note(sub)
  )
const clock = (ms) => beijingTime(ms).replace(' 北京时间', '')
function metrics(s) {
  return el(
    'div',
    { class: 'metrics' },
    metric(
      '平均评分',
      s.ratings ? (s.starSum / s.ratings).toFixed(2) + ' / 5' : '—',
      s.ratings + ' 条评价 · ' + s.low + ' 条低分'
    ),
    metric(
      '首次解决率',
      s.ratings ? ((s.solved * 100) / s.ratings).toFixed(1) + '%' : '—',
      s.solved + ' 件首次解决'
    ),
    metric('待回访', s.waiting, '申请回访 ' + s.requested + ' 件'),
    metric('回访中', s.contacted, '等待顾客确认'),
    metric('顾客确认已解决', s.confirmed, '另有 ' + s.withdrawn + ' 件已撤回')
  )
}

export function qualityDesk(host, user, open) {
  const scope = session()
  let active = true,
    revision = 0,
    lane = 'all',
    agent = null,
    trail = [],
    popup
  const alive = () => active && session() === scope && user.role === 'admin'
  function contact(q) {
    if (!alive()) return
    popup = dialog(
      '发起站内回访',
      [
        {
          key: 'body',
          label: '给顾客的第一条答复',
          area: true,
          max: 1000,
          placeholder: '请说明处理进展，不要索要密码或验证码。'
        }
      ],
      '发送并打开会话',
      async ({ body }) => {
        if (!alive()) throw Error('登录状态已变更')
        const r = await act(returnBody(q, body), user.id)
        if (!alive()) return
        if (r.operation !== 'support_return' || r.ticket !== q.ticket || !r.room)
          throw Error('请刷新核对回访记录')
        feedback('已发送站内回访')
        open(r.room)
      },
      el(
        'div',
        { class: 'stack quality-context' },
        el('strong', {}, q.customer + ' · ' + q.subject),
        note('仅发送下方答复。原会话和评价记录均保留。')
      )
    )
  }
  function card(q) {
    const title = el(
      'div',
      { class: 'quality-title' },
      el('strong', {}, q.subject),
      el(
        'span',
        { class: q.stars <= 2 ? 'bad' : 'muted' },
        q.stars + ' 星 · ' + (q.solved ? '首次已解决' : '首次未解决')
      ),
      q.tag ? el('span', { class: 'quality-tag' }, qualityTags[q.tag]) : null
    )
    const actions = el(
      'div',
      { class: 'row' },
      button('原会话', () => open(q.ticket), 'btn small'),
      q.room ? button('查看回访', () => open(q.room), 'btn small') : null,
      q.status === 'waiting' ? button('发起回访', () => contact(q), 'btn primary small') : null
    )
    return el(
      'article',
      { class: 'quality-card' },
      el(
        'div',
        { class: 'quality-body' },
        title,
        note(q.customer + ' · ' + id(q.owner) + '　' + clock(q.ratedMs)),
        q.note ? el('div', { class: 'quality-note' }, q.note) : null,
        el(
          'div',
          { class: 'row' },
          note('最后答复人'),
          button(
            q.agentName + ' · ' + id(q.responder),
            () => {
              agent = q
              load([])
            },
            'btn small'
          )
        )
      ),
      el(
        'div',
        { class: 'quality-state' },
        el('strong', {}, qualityStatus[q.status]),
        q.contactedMs ? note(q.contactedBy + ' · ' + clock(q.contactedMs)) : null,
        q.closedMs ? note('结束于 ' + clock(q.closedMs)) : null,
        actions
      )
    )
  }
  async function load(next) {
    const rid = ++revision
    const p = new URLSearchParams({ lane, limit: '15' })
    if (agent) p.set('responder', agent.responder)
    if (next.length) p.set('before', next.at(-1))
    host.setAttribute('aria-busy', 'true')
    try {
      const page = await api('/tickets/quality?' + p)
      if (!alive() || rid !== revision) return
      if (page.owner !== user.id || !Array.isArray(page.items) || !page.summary)
        throw Error('无法核实服务评价')
      trail = next
      const filters = el(
        'div',
        { class: 'row quality-filters' },
        Object.entries(lanes).map(([k, label]) => {
          const b = button(
            label,
            () => {
              lane = k
              load([])
            },
            'btn small' + (k === lane ? ' primary' : '')
          )
          b.setAttribute('aria-pressed', String(k === lane))
          return b
        })
      )
      const paging = el(
        'div',
        { class: 'row' },
        trail.length ? button('上一页', () => load(trail.slice(0, -1)), 'btn small') : null,
        note('第 ' + (trail.length + 1) + ' 页'),
        page.next ? button('下一页', () => load([...trail, page.next]), 'btn small') : null
      )
      host.replaceChildren(
        ...(agent
          ? [
              button(
                '答复人 · ' + agent.agentName + '　× 清除筛选',
                () => {
                  agent = null
                  load([])
                },
                'btn small quality-agent'
              )
            ]
          : []),
        metrics(page.summary),
        el(
          'section',
          { class: 'panel quality-desk' },
          el(
            'div',
            { class: 'panel-head' },
            el('h2', {}, '服务评价'),
            button('更新队列', () => load([]), 'btn small')
          ),
          note('统计涵盖所选答复人的全部评价。下方按评价时间倒序排列，时间为北京时间。'),
          filters,
          ...(page.items.length ? page.items.map(card) : [empty('当前筛选下暂无评价')]),
          paging
        )
      )
    } catch (e) {
      if (alive() && revision === rid)
        host.replaceChildren(
          note(e.message),
          button('重试', () => load(next))
        )
    } finally {
      if (alive() && revision === rid) host.removeAttribute('aria-busy')
    }
  }
  load([])
  return () => {
    active = false
    popup?.close()
  }
}
