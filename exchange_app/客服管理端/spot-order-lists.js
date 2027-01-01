import {api,session} from './api.js'
import {el,button,beijingTime} from './ui.js'
import {creditLabels} from './margin-conditions.js'

const states={waiting:'等待主单全成',armed:'后续等待触发',working:'后续挂单中',queued:'条件已触发',filled:'已成交',expired:'已到期',cancelled:'已撤销',rejected:'后续未启用'}
const kind=r=>r.sizing==='proceeds'?(r.takeProfit && r.stopLoss?'OPOCO':'OPO'):(r.takeProfit && r.stopLoss?'OTOCO':'OTO')
function proceedsLines(r) {
  const p=r.proceeds
  if(!p)return [r.sizing==='net'?'按实际净得':'指定 '+r.specified+' '+r.symbol]
  if(r.activation==='waiting')return ['锁定成交所得','已锁定 '+p.held+' '+p.asset]
  const amounts=[]
  if(p.assigned!=='0')amounts.push('转入后续委托 '+p.assigned+' '+p.asset)
  if(p.returned!=='0')amounts.push('退回 '+p.returned+' '+p.asset)
  return ['锁定成交所得',...(amounts.length?amounts:['累计锁定 0 '+p.asset])]
}
const stack=(...lines)=>el('div',{class:'list-cell'},...lines.map((s,i)=>el(i?'small':'span',{},s)))
export const listColumns=[
  ['symbol','交易对',(symbol,r)=>stack(symbol+'/USDT',kind(r)+' · '+(r.wallet==='spot'?'现货':'逐仓'))],
  ['working','主单成交 / 数量',(w,r)=>stack(w.filled+' / '+w.quantity,(w.side==='buy'?'买入 ':'卖出 ')+w.price+' USDT')],
  ['state','组合进度',s=>el('span',{class:'badge'},states[s]||s)],
  ['proceeds','后续数量与资金',(_,r)=>stack(...proceedsLines(r))]
]

export function showList(row,legTerms,versions) {
  const modal=el('dialog',{class:'insurance-dialog list-receipt','aria-label':'组合委托明细'})
  const body=el('div',{}),owner=session()
  const close=()=>modal.close()
  modal.append(el('div',{class:'panel-head'},el('h2',{},'组合委托明细'),button('关闭',close,'btn small')),body)
  document.body.append(modal)
  modal.addEventListener('close',()=>{removeEventListener('staff-logout',close);modal.remove()},{once:true})
  addEventListener('staff-logout',close);modal.showModal()
  let generation=0
  async function sizes(r,cursors=[]) {
    const current=++generation, before=cursors.at(-1)
    body.replaceChildren(button('返回组合明细',()=>{generation++;display(r)},'btn small'))
    try {
      const page=await api('/spot/order-lists/'+encodeURIComponent(r.id)+'/reductions?scope=platform&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if(!modal.open || session()!==owner || current!==generation)return
      if(page.owner!==r.owner || page.id!==r.id || page.scope!=='platform' || !Array.isArray(page.items) ||
        !page.items.every(x=>x.owner===r.owner && x.id===r.id && x.kind==='reduce_spot_list' && x.symbol===r.symbol && x.wallet===r.wallet && ['working','pending'].includes(x.leg)))throw Error('记录与当前账户或组合委托不一致')
      body.append(el('h3',{},'数量调整记录'))
      for(const x of page.items){
        const working=x.leg==='working',fields=[['调整对象',working?'主单余量':'后续数量'],['调整前后',(working?x.before.remaining:x.before.pendingQuantity)+' → '+x.remaining+' '+x.symbol],['调整时间',beijingTime(x.createdMs)]]
        if(working)fields.push(['原顺位改单','#'+x.amendment],['解除冻结',x.released+' '+x.asset])
        if(x.movement)fields.push(['资金流水','#'+x.movement])
        if(x.repayment)fields.push(['逐仓还款',x.repaid+' '+x.asset+' · '+x.repayment],['退回可用',x.available+' '+x.asset])
        if(x.before.lockedProceeds!=null)fields.push(['当时已锁所得',x.before.lockedProceeds+' '+x.symbol])
        body.append(el('dl',{},...fields.flatMap(([k,v])=>[el('dt',{},k),el('dd',{},v)])))
      }
      if(cursors.length)body.append(button('上一页',()=>sizes(r,cursors.slice(0,-1)),'btn small'))
      if(page.next)body.append(button('下一页',()=>sizes(r,[...cursors,page.next]),'btn small'))
    }catch(e){if(modal.open && session()===owner && current===generation)body.append(el('p',{class:'bad',role:'alert'},e.message))}
  }
  function display(r){
    const entries=[['交易对',r.symbol+'/USDT · '+kind(r)],['主单号',r.id],['账户',r.owner],['设单时间',beijingTime(r.created)],
      ['主单成交',r.working.filled+' / '+r.working.quantity+' '+r.symbol],['进度',states[r.state]||r.state],
      ['后续数量',proceedsLines(r).join(' · ')]]
    if(r.actual!=null)entries.push(['全成时核算',r.actual+' '+r.symbol])
    if(r.proceeds?.releaseMovement)entries.push(['结转流水','#'+r.proceeds.releaseMovement])
    if(r.planRevision)entries.push(['后续条件版本',String(r.planRevision)])
    for(const [label,leg] of [['止盈',r.plan?r.effectiveTake:r.takeProfit],['止损',r.plan?r.effectiveStop:r.stopLoss]]){
      if(leg)entries.push([label,legTerms(leg)])
    }
    if(r.activationFill)entries.push(['主单最后成交','#'+r.activationFill.seq+' · '+r.activationFill.price+' USDT'])
    const m=r.pendingMargin
    if(m)entries.push(['后续借还',creditLabels[m.sideEffectType]+(m.maxBorrow==null?'':' · 上限 '+m.maxBorrow)])
    if(r.child)entries.push(['后续成交',r.child.filled+' '+r.symbol+' · '+r.child.id])
    if(r.reason)entries.push(['结束原因',r.reason])
    body.replaceChildren(el('dl',{},...entries.flatMap(([k,v])=>[el('dt',{},k),el('dd',{},v)])))
    if(r.listRevision && r.listRevision!=='0')body.append(button('数量调整记录',()=>sizes(r),'btn small'))
    if(r.plan)body.append(button('后续版本记录',()=>{close();versions(r)},'btn small'))
  }
  body.append(el('p',{class:'muted'},'正在读取组合明细…'))
  api('/spot/order-lists?scope=platform&id='+encodeURIComponent(row.id)).then(page=>{
    if(!modal.open || session()!==owner || generation!==0)return
    const latest=page.items?.[0]
    if(latest?.id!==row.id || latest.owner!==row.owner)throw Error('请重新打开当前组合委托')
    display(latest)
  }).catch(e=>{if(modal.open && session()===owner)body.replaceChildren(el('p',{class:'bad',role:'alert'},e.message))})
}
