import { api, session } from './api.js'
import { beijingTime, button, el, note, table, yuan } from './ui.js'
import { orderReceipt } from './c2c-order.js'

export function releaseQueue() {
  const modal = el('dialog', {class:'c2c-receipt-dialog', 'aria-label':'平台待核收订单'})
  const content = el('div', {class:'stack'})
  const original = session()
  const pages = []
  let version = 0
  const close = () => modal.close()
  modal.append(el('div', {class:'panel-head'}, el('h2', {}, '平台待核收订单'), button('关闭', close, 'btn small')), content)
  document.body.append(modal)
  addEventListener('staff-logout', close)
  modal.addEventListener('close', () => { removeEventListener('staff-logout', close); modal.remove() }, {once:true})
  modal.showModal()
  async function read() {
    const current = ++version
    const valid = () => modal.open && session() === original && version === current
    content.replaceChildren(note('正在读取待核收订单…'))
    try {
      const after = pages[pages.length-1]
      const r = await api('/c2c/release-queue?limit=30' + (after ? '&after='+encodeURIComponent(after) : ''))
      if (!valid()) return
      content.replaceChildren(
        note('按进入待核收的先后排序 · 更新于 '+beijingTime(r.serverTime)),
        table(r.items, [
          ['order','订单号'], ['method','付款方式'], ['fiat','金额 CNY',value=>yuan.format(value)], ['quantity','托管 USDT'],
          ['startedMs','进入待核收',v=>v ? beijingTime(v) : '历史时间未留存'],
          ['remindedMs','买方最近提醒',v=>v ? beijingTime(v) : '—']
        ], o => button('查看核收回执', () => orderReceipt(o.order), 'btn small')),
        el('div', {class:'toolbar'},
          pages.length ? button('上一页', () => { pages.pop(); read() }, 'btn small') : null,
          r.next ? button('下一页', () => { pages.push(r.next); read() }, 'btn small') : null,
          button('刷新', read, 'btn small'))
      )
    } catch (e) {
      if (valid()) content.replaceChildren(el('p', {class:'bad'}, e.message), button('重试', read, 'btn small'))
    }
  }
  read()
}
