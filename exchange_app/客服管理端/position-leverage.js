import {el, button, beijingTime, id} from './ui.js'
import {walletHistory} from './ledger.js'

const market = r => r.symbol + '/USDT · ' + (r.side==='long'?'多仓':'空仓')
const pair = (a,b) => (a || '—')+' → '+(b || '—')
const levels = r => pair(r.previous+'×', r.target+'×')
const fact=(a,b)=>el('div',{},a,el('small',{},b))
export const leverageColumns=[
  ['createdMs','北京时间',t=>beijingTime(t).replace(' 北京时间','')],
  ['owner','顾客 / 仓位',(v,r)=>fact(id(v),id(r.contract))],
  ['symbol','合约',(v,r)=>fact(market(r),r.quantity+' '+v)],
  ['target','杠杆倍数',(_,r)=>levels(r)],
  ['marginAfter','保证金 USDT',(v,r)=>fact(pair(r.marginBefore,v),r.movement?'流水 #'+r.movement:'无资金变动')],
  ['triggerAfter','本方强平触发价',(v,r)=>fact(pair(r.triggerBefore,v),'标记价 '+r.mark)]
]
export function showLeverage(r){
  const d=el('dialog',{class:'insurance-dialog pay-facts leverage-facts'})
  const rows=[['顾客 UID',r.owner],['仓位编号',r.contract],['调整回执',r.id],['调整时间',beijingTime(r.createdMs)],
    ['合约与方向',market(r)+' · '+r.quantity+' '+r.symbol],['杠杆倍数',levels(r)],
    ['核对标记价',r.mark+' · '+beijingTime(r.markAt)],
    ['本仓保证金',pair(r.marginBefore,r.marginAfter)+' USDT'],['钱包可用',pair(r.freeBefore,r.freeAfter)+' USDT'],
    ['本方强平触发价',pair(r.triggerBefore,r.triggerAfter)],['钱包流水',r.movement?'#'+r.movement:'无资金变动']]
  d.append(el('div',{class:'panel-head'},el('h2',{},'持仓杠杆调整回执'),button('关闭',()=>d.close(),'btn small')),
    el('dl',{class:'tron-receipt-facts'},rows.map(([k,v])=>[el('dt',{},k),el('dd',{},v)])))
  if(r.movement)d.append(el('div',{class:'toolbar'},button('查看合约账户流水',()=>walletHistory(r.owner,'futures','USDT'),'btn small')))
  document.body.append(d)
  d.addEventListener('close',()=>d.remove(),{once:true})
  d.showModal()
}
