import { api, session } from './api.js'
import { el, button, table, note, beijingTime } from './ui.js'
import { showCloseBatch } from './close-all.js'
import { ledgerAudit } from './ledger.js'
import { targetState, triggerSource, targetLine, executionState } from './pnl-labels.js'
const path = '/positions/pnl-targets?scope=platform'
const stamp = (ms) => beijingTime(ms).replace(' 北京时间', '')
const short = (s) => s.slice(0, 8) + '…' + s.slice(-6)
const pair = (a, b) => el('div', {}, a, el('small', { class: 'muted' }, b))
const uuid = (s) => typeof s === 'string' && /^[a-f0-9]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(s)
function validate(data, actor, uid, id, active) {
  if (
    data?.scope !== 'platform' ||
    data.actor !== actor ||
    data.owner !== (uid || null) ||
    !Array.isArray(data.items) ||
    !data.items.every(
      (p) =>
        uuid(p.id) &&
        uuid(p.owner) &&
        (!uid || uid === p.owner) &&
        (!id || id === p.id) &&
        (!active || String(p.state === 'armed') === active) &&
        Object.hasOwn(targetState, p.state) &&
        Object.hasOwn(triggerSource, p.source) &&
        Array.isArray(p.initial?.items) &&
        (!p.batch ||
          (uuid(p.batch) && Object.hasOwn(executionState, p.execution) && Array.isArray(p.trigger?.items)))
    )
  )
    throw Error('账户、计划或批次范围不符，请重新查询')
}
function lines(frame, title) {
  return [
    el('h3', {}, title + ' · ' + frame.total + ' USDT'),
    note(beijingTime(frame.atMs) + ' · ' + frame.lots + ' 笔持仓'),
    table(frame.items, [
      ['symbol', '合约 / 方向', (v, r) => v + 'USDT · ' + (r.side === 'long' ? '多' : '空')],
      ['quantity', '数量 / 笔数', (v, r) => v + ' / ' + r.lots],
      ['margin', '保证金'],
      ['price', '参考价 / 时间', (v, r) => pair(v + (r.fill ? ' · 成交 #' + r.fill : ''), stamp(r.atMs))],
      ['mark', '标记价 / 时间', (v, r) => pair(v, stamp(r.markMs))],
      ['bound', '保护价', (v, r) => (r.side === 'long' ? '≥ ' : '≤ ') + v],
      ['pnl', '浮动盈亏']
    ])
  ]
}
function inspect(row, actor, valid) {
  const dlg = el('dialog', {
    class: 'insurance-dialog twap-info grid-info target-info',
    'aria-label': '盈亏全平明细'
  })
  const body = el('div', { class: 'twap-events grid-events stack' })
  dlg.append(
    el(
      'div',
      { class: 'panel-head' },
      el('h2', {}, '盈亏全平明细'),
      el(
        'div',
        { class: 'row' },
        button('刷新', () => read(plan), 'btn small'),
        button('关闭', () => dlg.close(), 'btn small')
      )
    ),
    body
  )
  let version = 0,
    plan = row.id
  async function read(id) {
    if (!valid() || !dlg.open) return
    plan = id
    const v = ++version,
      ok = () => valid() && dlg.open && v === version
    body.replaceChildren(note('核对计划中…'))
    try {
      const data = await api(path + '&uid=' + encodeURIComponent(row.owner) + '&id=' + encodeURIComponent(id))
      if (!ok()) return
      validate(data, actor, row.owner, id, false)
      if (data.items.length !== 1) throw Error('未找到该顾客的计划')
      const r = data.items[0]
      const info = [
        ['顾客 UID', r.owner],
        ['计划编号', r.id],
        ['计划状态', targetState[r.state]],
        ['触发价源', triggerSource[r.source]],
        ['条件', targetLine(r) + ' USDT'],
        ['有效期', r.days + ' 天'],
        ['创建时间', stamp(r.createdMs)],
        ['到期时间', stamp(r.expiresMs)],
        ['结束时间', r.finishedMs ? stamp(r.finishedMs) : '—'],
        ['说明', r.reason || '监控中']
      ]
      const actions = el('div', { class: 'row' })
      if (r.previous) actions.append(button('上一版条件', () => read(r.previous), 'btn small'))
      if (r.replacement) actions.append(button('下一版条件', () => read(r.replacement), 'btn small'))
      if (r.batch) {
        info.push(
          ['平仓批次', r.batch],
          ['执行进度', executionState[r.execution] + ' · ' + r.residual + ' 笔有余仓'],
          ['已撤委托 / 条件', r.orders + ' / ' + r.conditions],
          ['解冻保证金', r.release + ' USDT']
        )
        actions.append(
          button(
            '查看平仓批次',
            () => {
              if (ok()) showCloseBatch({ id: r.batch, owner: r.owner })
            },
            'btn primary small'
          )
        )
      }
      body.replaceChildren(
        el(
          'dl',
          { class: 'tron-receipt-facts' },
          info.flatMap(([k, v]) => [el('dt', {}, k), el('dd', {}, v)])
        ),
        actions
      )
      const now = data.status?.[r.source]
      if (r.state === 'armed') {
        if (now) body.append(...lines(now, '当前估算'))
        else body.append(note('报价不全，暂停盈亏判断'))
      }
      if (r.trigger) body.append(...lines(r.trigger, '触发时总盈亏'))
      body.append(
        ...lines(r.initial, '生效时总盈亏'),
        note(
          '金额单位为 USDT。触发盈亏为按逐仓保证金封顶的浮动盈亏，实际结算请核对平仓批次、成交费用和合约收支。'
        )
      )
    } catch (e) {
      if (ok()) body.replaceChildren(note(e.message))
    }
  }
  document.body.append(dlg)
  dlg.addEventListener(
    'close',
    () => {
      version++
      dlg.remove()
    },
    { once: true }
  )
  dlg.showModal()
  read(plan)
  return dlg
}
export function targetDesk(host, actor, initial = '') {
  let alive = true,
    version = 0,
    dlg
  const login = session()
  const input = (title, value = '') =>
    el('input', { 'aria-label': title, placeholder: title, value, maxlength: 64 })
  const uid = input('盈亏全平顾客 UID', initial),
    id = input('计划编号')
  const active = el(
    'select',
    { 'aria-label': '监控状态' },
    el('option', { value: '' }, '全部状态'),
    el('option', { value: 'true' }, '监控中'),
    el('option', { value: 'false' }, '已结束')
  )
  const form = el(
    'form',
    { class: 'toolbar twap-query target-query' },
    uid,
    id,
    active,
    el('button', { type: 'submit', class: 'btn primary small' }, '查询'),
    button(
      '重置',
      () => {
        uid.value = id.value = active.value = ''
        load([])
      },
      'btn small'
    )
  )
  const records = el('div', { class: 'twap-records target-records' }),
    pager = el('div', { class: 'row' })
  host.append(
    el(
      'section',
      { class: 'panel' },
      el(
        'div',
        { class: 'panel-head' },
        el('h2', {}, '盈亏全平'),
        button('核对总账', ledgerAudit, 'btn small')
      ),
      form,
      el('div', { class: 'panel-head' }, note('总浮动盈亏 · USDT · 北京时间'), pager),
      records
    )
  )
  function reset() {
    version++
    dlg?.close()
    pager.replaceChildren()
    records.replaceChildren()
  }
  form.oninput = reset
  form.onsubmit = (e) => {
    e.preventDefault()
    load([])
  }
  async function load(pages) {
    reset()
    const v = version,
      ok = () => alive && v === version && session() === login
    const params = new URLSearchParams({ limit: 20 })
    const values = { uid: uid.value.trim(), id: id.value.trim(), active: active.value }
    for (const [k, val] of Object.entries(values)) if (val) params.set(k, val)
    if (pages.length) params.set('before', pages.at(-1))
    records.append(note('正在读取…'))
    try {
      const r = await api(path + '&' + params)
      if (!ok()) return
      validate(r, actor, values.uid, values.id, values.active)
      records.replaceChildren(
        table(
          r.items,
          [
            ['createdMs', '创建时间', stamp],
            ['owner', '顾客 / 计划', (v, p) => pair(short(v), short(p.id))],
            [
              'source',
              '条件 / 价源',
              (v, p) => pair(targetLine(p), triggerSource[v] + ' · ' + p.days + ' 天')
            ],
            [
              'state',
              '计划 / 执行',
              (v, p) => pair(targetState[v], p.execution ? executionState[p.execution] : '—')
            ],
            ['trigger', '触发盈亏 / 余仓', (v, p) => (v ? pair(v.total, p.residual + ' 笔有余仓') : '—')]
          ],
          (row) =>
            button(
              '计划明细',
              () => {
                if (ok()) dlg = inspect(row, actor, ok)
              },
              'btn small'
            )
        )
      )
      if (pages.length) pager.append(button('上一页', () => load(pages.slice(0, -1)), 'btn small'))
      pager.append(
        button('刷新', () => load(pages), 'btn small'),
        note('第 ' + (pages.length + 1) + ' 页')
      )
      if (r.next) pager.append(button('下一页', () => load([...pages, r.next]), 'btn small'))
    } catch (e) {
      if (ok())
        records.replaceChildren(
          note(e.message),
          button('重试', () => load(pages))
        )
    }
  }
  load([])
  return () => {
    alive = false
    reset()
  }
}
