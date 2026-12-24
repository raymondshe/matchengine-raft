import {api, session} from './api.js'
import {el, button, note} from './ui.js'
import {bnbFeeFields} from './fee-format.js'

export async function futuresFeeReceipt(order, fill, ticket) {
  const modal=el('dialog',{class:'insurance-dialog'}), body=el('div'), owner=session()
  modal.append(el('div',{class:'panel-head'},el('h2',{},'合约手续费资金流水'),button('关闭',()=>modal.close(),'btn small')),body)
  modal.addEventListener('close',()=>modal.remove(),{once:true});document.body.append(modal);modal.showModal()
  body.append(note('正在核对资金流水'))
  try {
    const params=new URLSearchParams(ticket?{order,fill,ticket}:{order,fill,scope:'platform'})
    const r=await api('/fees/bnb/futures/receipt?'+params)
    if(!modal.open || session()!==owner)return
    if(r.order!==order || r.fill!==String(fill) || r.discount?.wallet!=='futures')throw Error('凭证与所选成交不符')
    body.replaceChildren(note(r.symbol+'/USDT · 成交 #'+r.fill),
      el('dl',{class:'sol-custody-balances'},...bnbFeeFields(r.discount).flatMap(([k,v])=>[el('dt',{},k),el('dd',{},v)])))
    if(!r.movements.length)body.append(note('本笔成交未产生手续费扣款'))
    for(const m of r.movements){
      body.append(note('#'+m.seq+' · '+m.kind+' · '+m.freeDelta+' '+m.asset))
      if(!ticket && m.balance)body.append(note('可用 '+m.balance.freeBefore+' → '+m.balance.freeAfter+' '+m.asset))
    }
  } catch(e){if(modal.open && session()===owner)body.replaceChildren(note(e.message))}
}

export function caseFuturesFees(ticket,order){
  const modal=el('dialog',{class:'insurance-dialog'}), body=el('div'), owner=session(), pages=[]
  modal.append(el('div',{class:'panel-head'},el('h2',{},'本单合约手续费'),button('关闭',()=>modal.close(),'btn small')),body)
  modal.addEventListener('close',()=>modal.remove(),{once:true});document.body.append(modal);modal.showModal()
  async function read(){
    body.replaceChildren(note('正在读取本单成交'))
    try {
      const q=new URLSearchParams({ticket,order})
      if(pages.length)q.set('before',pages.at(-1))
      const r=await api('/fees/bnb/futures/fills?'+q)
      if(!modal.open || session()!==owner)return
      if(r.order!==order || r.ticket!==ticket)throw Error('凭证与工单不符')
      body.replaceChildren(...r.items.map(fill=>button('查看成交 #'+fill,()=>futuresFeeReceipt(order,fill,ticket),'btn small')))
      if(!r.items.length)body.append(note('本单暂无开启 BNB 抵扣后的收费成交'))
      if(pages.length)body.append(button('上一页',()=>{pages.pop();read()},'btn small'))
      if(r.next)body.append(button('下一页',()=>{pages.push(r.next);read()},'btn small'))
    }catch(e){if(modal.open && session()===owner)body.replaceChildren(note(e.message))}
  }
  read()
}
