export function el(tag, attrs = {}, ...children) {
  const n = document.createElement(tag)
  for (const [key, value] of Object.entries(attrs)) {
    if (value == null || value === false) continue
    if (key.startsWith('on')) n.addEventListener(key.slice(2), value)
    else if (key === 'class') n.className = value
    else if (key === 'value') n.value = value
    else n.setAttribute(key, value === true ? '' : String(value))
  }
  for (const child of children.flat(Infinity))
    if (child != null) n.append(child instanceof Node ? child : document.createTextNode(String(child)))
  return n
}
export const button = (label, fn, cls = 'btn') =>
  el('button', { type: 'button', class: cls, onclick: fn }, label)
export const empty = (text) => el('div', { class: 'empty' }, text)
export const note = (text) => el('p', { class: 'muted' }, text)
export const date = (t) => (t ? new Date(t * 1000).toLocaleString('zh-CN', { hour12: false }) : '—')
export const yuan = new Intl.NumberFormat('zh-CN', { minimumFractionDigits: 2, maximumFractionDigits: 2 })
const beijingClock = new Intl.DateTimeFormat('zh-CN', { timeZone:'Asia/Shanghai', dateStyle:'short', timeStyle:'medium', hourCycle:'h23' })
export const beijingTime = (ms) => beijingClock.format(ms) + ' 北京时间'
export const beijingDeadline = (ms) => beijingTime(Math.ceil(ms / 1000) * 1000)
export function bookPricing(mode) {
  const parts=/^(OPPONENT|QUEUE)(?:_(5|10|20))?$/.exec(mode)
  return parts ? (parts[1]==='QUEUE'?'排队价':'对手价')+' · 第 '+(parts[2] || '1')+' 档' : ''
}
export const id = (s) => (s ? String(s).slice(0, 8) : '—')
export function table(rows, columns, actions) {
  if (!rows.length) return empty('当前没有记录')
  return el(
    'div',
    { class: 'table-wrap' },
    el(
      'table',
      {},
      el(
        'thead',
        {},
        el(
          'tr',
          {},
          columns.map((c) => el('th', {}, c[1])),
          actions ? el('th', {}, '操作') : null
        )
      ),
      el(
        'tbody',
        {},
        rows.map((r) =>
          el(
            'tr',
            {},
            columns.map(([k, _, format]) =>
              el('td', { title: String(r[k] ?? '') }, format ? format(r[k], r) : (r[k] ?? '—'))
            ),
            actions ? el('td', {}, el('div', { class: 'row' }, actions(r))) : null
          )
        )
      )
    )
  )
}
export function dialog(title, fields, confirm, submit, context) {
  const d = el('dialog', {})
  const form = el('form', { class: 'stack' })
  const error = el('div', { class: 'bad', role: 'alert' })
  const entries = fields.map((f) => {
    const input = f.options
      ? el(
          'select',
          { name: f.key, required: true },
          ...f.options.map(([value, label]) => el('option', { value }, label))
        )
      : el(f.area ? 'textarea' : 'input', {
          name: f.key,
          required: true,
          placeholder: f.placeholder || '',
          maxlength: f.max || 500,
          ...(!f.area ? { type: f.type || 'text' } : {})
        })
    form.append(el('label', { class: 'field' }, f.label, input))
    if (f.value != null) input.value = f.value
    return [f.key, input]
  })
  const ok = el('button', { class: 'btn primary', type: 'submit' }, confirm)
  form.append(
    error,
    el(
      'div',
      { class: 'row' },
      button('取消', () => d.close()),
      ok
    )
  )
  form.onsubmit = async (e) => {
    e.preventDefault()
    if (ok.disabled) return
    ok.disabled = true
    try {
      await submit(Object.fromEntries(entries.map(([k, input]) => [k, input.value.trim()])))
      d.close()
    } catch (e) {
      error.textContent = e.message
    } finally {
      ok.disabled = false
    }
  }
  d.append(el('h2', {}, title), ...(context ? [context] : []), form)
  document.body.append(d)
  d.addEventListener('close', () => d.remove(), { once: true })
  d.showModal()
  return d
}
let timer
export function feedback(message, err = false) {
  const host = document.querySelector('#feedback')
  host.replaceChildren(el('div', { class: 'notice' + (err ? ' bad' : '') }, message))
  clearTimeout(timer)
  timer = setTimeout(() => host.replaceChildren(), 3600)
}
export const statuses = {
  open: '进行中',
  pending: '待付款',
  paid: '待放币',
  filled: '已完成',
  cancelled: '已取消',
  expired: '已超时',
  expired_in_match: '自成交保护到期',
  disputed: '申诉中',
  refunded: '已退回',
  liquidated: '强平结算',
  settled: '已平仓',
  closed: '已结束',
  none: '未申请',
  approved: '已通过',
  rejected: '已退回'
}
export const status = (s) => statuses[s] || s

export function detailPanel(title) {
  const modal = el('dialog',{class:'funding-audit','aria-label':title})
  const body = el('div',{class:'stack'})
  modal.append(el('div',{class:'panel-head'},el('h2',{},title),button('关闭',()=>modal.close(),'btn small')),body)
  document.body.append(modal)
  modal.addEventListener('close',()=>modal.remove(),{once:true})
  modal.showModal()
  return {modal,body}
}
