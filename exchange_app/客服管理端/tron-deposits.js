import { api, session } from './api.js'
import { beijingTime, button, detailPanel, el, empty, note, table } from './ui.js'

const time = seconds => seconds ? beijingTime(seconds * 1000) : '—'
const states = { all:'全部待核对', pending:'等待节点', review:'凭证不符', history:'保护记录' }

export function tronDepositReviews() {
  const owner = session()
  const { modal, body } = detailPanel('TRON 充值凭证复核')
  modal.classList.add('tron-deposit-dialog')
  const select = el('select', { 'aria-label':'筛选固化凭证' },
    ...Object.entries(states).map(([value,label]) => el('option',{value},label)))
  const results = el('div',{class:'stack tron-review-results','aria-live':'polite'})
  const detail = el('div',{class:'stack'})
  let pages = [''], next = '', revision = 0
  const previous = button('上一页',() => { if (pages.length>1) { pages.pop(); read() } },'btn small')
  const forward = button('下一页',() => { if (next) { pages.push(next); read() } },'btn small')
  const pager = el('div',{class:'row'},previous,forward)
  const reload = button('刷新',() => read(),'btn small')
  const current = v => v===revision && modal.open && session()===owner
  function show(row, history) {
    const values = history
      ? [['交易编号',row.txid],['最初发现高度',row.firstHeight],['当前复核高度',row.height],
         [row.txid?'原到账交易':'原账本区块哈希',row.expected],['节点区块哈希',row.observed],
         ['发现时间',time(row.opened)],['核对完成时间',time(row.closed)]]
      : [['到账账户',row.owner],['收款地址',row.address],['交易编号',row.txid],['转账日志序号',row.index],
         ['原入账数量',row.amount+' USDT'],['入账高度',row.height],['上次核对',time(row.checked)],['下次可重试',time(row.retry)]]
    detail.replaceChildren(el('dl',{class:'tron-receipt-facts'},...values.filter(([,v])=>v!=null).flatMap(([label,value])=>
      [el('dt',{},label),el('dd',{},el('code',{},String(value)))])),
      note(row.reason || '等待固化节点返回完整凭证。'))
  }
  async function read() {
    const v = ++revision, state = select.value
    results.dataset.layout = state==='history'?'history':'queue'
    detail.replaceChildren()
    results.replaceChildren(note('正在核对记录…'))
    previous.disabled = forward.disabled = reload.disabled = true
    const params = new URLSearchParams({state,limit:'20'})
    if (pages.at(-1)) params.set('after',pages.at(-1))
    try {
      const r = await api('/staff/deposits/tron-review?'+params)
      if (!current(v)) return
      if (r.state!==state || !Array.isArray(r.items)) throw Error('复核列表响应不符')
      next = r.next
      const history = state==='history'
      const columns = history ? [['opened','发现时间',n=>time(n).replace(' 北京时间','')],['height','区块高度'],['reason','原因'],['closed','状态',n=>n?'已核对恢复':'保护中']]
        : [['txid','交易编号',t=>t.slice(0,9)+'…'+t.slice(-6)],['index','日志'],['amount','到账 USDT'],['height','区块高度'],['state','核对状态',n=>states[n]]]
      results.replaceChildren(r.items.length ? table(r.items,columns,row=>button('详情',()=>show(row,history),'btn small'))
        : empty(history?'暂无固化凭证保护记录':'当前筛选下没有待核对的充值'))
    } catch (e) {
      if (current(v)) { next=''; results.replaceChildren(note(e.message)) }
    } finally {
      if (current(v)) { previous.disabled=pages.length===1; forward.disabled=!next; pager.hidden=previous.disabled && forward.disabled; reload.disabled=false }
    }
  }
  select.onchange = () => { pages=['']; next=''; read() }
  const logout = () => modal.close()
  addEventListener('staff-logout',logout)
  modal.addEventListener('close',()=>{revision++;removeEventListener('staff-logout',logout)},{once:true})
  body.append(el('div',{class:'row'},select,reload),results,pager,detail)
  read()
}
