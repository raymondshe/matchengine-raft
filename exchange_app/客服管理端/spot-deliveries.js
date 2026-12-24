import {bnbFeeFields} from './fee-format.js'
import {api} from './api.js'
import {el,button,note,table,beijingTime} from './ui.js'

function windowFor(title) {
  const modal=el('dialog',{class:'insurance-dialog'})
  const body=el('div',{})
  modal.append(el('div',{class:'panel-head'},el('h2',{},title),button('关闭',()=>modal.close(),'btn small')),body)
  document.body.append(modal)
  modal.addEventListener('close',()=>modal.remove(),{once:true})
  modal.showModal()
  return {modal,body}
}
export function quoteOrderFields(q,symbol,side) {
  return [['委托金额',q.requested+' USDT'],['实际成交额',q.gross+' USDT'],['未成交金额',q.unfilled+' USDT'],
    ['成交数量',q.baseFilled+' '+symbol],['交割时所得币扣费',q.fee+' '+q.feeAsset],...(q.paidByAsset?[['实际手续费',q.paidByAsset.map(x=>x.amount+' '+x.asset).join(' + ')]]:[]),['扣费后所得',q.net+' '+q.feeAsset],
    ...(q.maxSellQuantity?[['最多卖出',q.maxSellQuantity+' '+symbol]]:[]),
    ['冻结流水','#'+q.holdMovement],...(q.returnMovement?[['结束解冻',q.returned+' '+(side==='buy'?'USDT':symbol)+' · #'+q.returnMovement]]:[])]
}
export function balanceSizeFields(s) {
  return [['原委托比例',s.percent+'%'],['受理时可用',s.available+' '+s.asset],
    ...(s.borrowable!=='0'?[['受理时可借',s.borrowable+' '+s.asset]]:[]),
    ['授权上限',s.limit+' '+s.asset],['比例使用量',s.used+' '+s.asset],
    ...(s.borrowed!=='0'?[['其中借款',s.borrowed+' '+s.asset]]:[])]
}
export function quoteOrderDetails(q,row) {
  if(!q)return '—'
  return el('details',{},el('summary',{},q.requested+' USDT'),
    el('dl',{class:'sol-custody-balances'},...quoteOrderFields(q,row.symbol,row.side).flatMap(([k,v])=>[el('dt',{},k),el('dd',{},v)])))
}
function receiptRows(r) {
  const head=el('strong',{},r.symbol+'/USDT · '+(r.side==='buy'?'买入':'卖出')+' · 成交 #'+r.fill)
  const info=note(beijingTime(r.atMs)+' · 委托 '+r.order)
  if(r.evidence==='legacyUnlinked')return [head,info,note('原账本缺少逐笔关联编号，未能核实这笔历史成交的交割流水。')]
  const i=r.incoming,o=r.outgoing
  const cash=(n,a)=>n+' '+a
  const fields=[['成交实扣',cash(o.spent,o.asset)],['使用冻结额',cash(o.fromHeld,o.asset)],['成交价差解冻',cash(o.released,o.asset)],
    ['成交应收',cash(i.gross,i.asset)],[r.bnbDiscount?'交割时所得币扣费':'成交手续费',cash(i.fee,i.asset)],['扣费后所得',cash(i.net,i.asset)]]
  fields.push(...bnbFeeFields(r.bnbDiscount))
  if(r.proceeds)fields.push(['为后续卖单锁定',cash(r.proceeds.locked,i.asset)],['原余额支付手续费',cash(r.proceeds.feeFromBalance,i.asset)])
  for(const p of r.repayments)fields.push([p.source==='fill'?'成交所得还款':'价差解冻还款',cash(p.amount,p.asset)+' · 本金 '+p.principal+' · 利息 '+p.interest+' · 流水 #'+p.movement])
  if(r.repaymentComplete) {
    fields.push([r.bnbDiscount?.refundMovement?'交割时到账可用':'本次实际到账可用',cash(i.available,i.asset)])
    if(i.afterRefundAvailable!==undefined)fields.push(['含返还累计到账可用',cash(i.afterRefundAvailable,i.asset)])
    fields.push(['价差还款后可用',cash(o.available,o.asset)])
  }
  else fields.push(['历史逐仓还款','仅列出可核实的还款，最终可用额无法确定'])
  if(r.balanceSizing)fields.push(...balanceSizeFields(r.balanceSizing))
  if(r.quoteOrder)fields.push(...quoteOrderFields(r.quoteOrder,r.symbol,r.side).map(([k,v])=>['整笔 · '+k,v]))
  const initial=new Set(r.movements.map(m=>m.seq))
  const postings=[...r.movements,...(r.bnbMovements || []).filter(m=>!initial.has(m.seq))]
  return [head,info,r.evidence==='feeJournal'?note('已通过历史手续费凭证核实交割流水'):null,
    el('dl',{class:'sol-custody-balances'},...fields.flatMap(([k,v])=>[el('dt',{},k),el('dd',{},v)])),
    table(postings,[['seq','流水'],['kind','业务'],['asset','资产'],['freeDelta','可用变动'],['heldDelta','冻结变动']])]
}
export function spotDelivery(order,fill,ticket) {
  const {modal,body}=windowFor('现货交割流水')
  async function read() {
    body.replaceChildren(note('正在读取交割流水…'))
    try {
      const params=new URLSearchParams({order,fill,...(ticket?{ticket}:{scope:'platform'})})
      const r=await api('/spot/settlements/receipt?'+params)
      if(modal.open && r.order===order && r.fill===fill)body.replaceChildren(...receiptRows(r).filter(Boolean))
    } catch(e){if(modal.open)body.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
}
export function caseDeliveries(ticket,order) {
  const {modal,body}=windowFor('工单关联成交')
  const pages=[]
  async function read(){
    body.replaceChildren(note('正在读取委托成交…'))
    try{
      const p=new URLSearchParams({order,ticket})
      if(pages.length)p.set('before',pages.at(-1))
      const r=await api('/spot/settlements/fills?'+p)
      if(!modal.open || r.ticket!==ticket || r.order!==order)return
      body.replaceChildren(note('委托 '+order),...r.items.map(fill=>button('查看成交 #'+fill,()=>spotDelivery(order,fill,ticket),'btn small')),
        ...(!r.items.length?[note('这笔委托尚无成交')]:[]),el('div',{class:'toolbar'},
          pages.length?button('上一页',()=>{pages.pop();read()},'btn small'):null,
          r.next?button('下一页',()=>{pages.push(r.next);read()},'btn small'):null))
    }catch(e){if(modal.open)body.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
}
export function auditDeliveries() {
  const {modal,body}=windowFor('现货交割对账')
  async function read(){
    body.replaceChildren(note('正在核对双方交割、手续费关联和逐仓还款…'))
    try {
      const [r,q,peg,condition,trail]=await Promise.all([api('/spot/settlements/audit'),api('/orders/quote-market/audit'),api('/orders/spot-peg/audit'),api('/spot/conditions/pegs/audit'),api('/spot/conditions/trailing/audit')])
      if(modal.open)body.replaceChildren(el('strong',{},'交割差异 '+r.mismatches+' 项'),
        note('新交割 '+r.receipts+' 笔 · 自动还款 '+r.repayments+' 笔 · 核对至成交 #'+r.asOfFill),
        note('历史交割已核实 '+r.historicalVerified+' 笔 · 历史缺少关联编号 '+r.historicalUnlinked+' 笔'),
        note('现货跟踪 '+trail.legs+' 个委托侧 · 回调触线 '+trail.crossings+' 次 · 差异 '+trail.mismatches+' 项'),
        note('条件盘口 '+condition.legs+' 个委托侧 · 已取价 '+condition.samples+' 次 · 差异 '+condition.mismatches+' 项'),
        note('现货盘口限价 '+peg.orders+' 笔 · 差异 '+peg.mismatches+' 项'),
        note('按金额市价委托 '+q.orders+' 笔 · 差异 '+q.mismatches+' 项'),...q.issues.map(x=>note(x.check+' · '+x.id)),
        ...r.issues.map(x=>note(x.check+' · #'+x.id)))
    }catch(e){if(modal.open)body.replaceChildren(note(e.message),button('重新核对',read,'btn small'))}
  }
  read()
}
