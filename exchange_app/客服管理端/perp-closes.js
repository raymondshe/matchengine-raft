import { api, session } from './api.js'
import { el, button, table, date, note, id, detailPanel } from './ui.js'

export const closeColumns = [
  ['atMs','成交时间',v=>date(v/1000)], ['fill','成交编号'], ['owner','账户',id], ['symbol','合约'],
  ['side','方向',v=>v==='long'?'平多':'平空'], ['quantity','成交量'], ['price','成交价'],
  ['realizedPnl','已实现盈亏'], ['margin','释放保证金'], ['fee','实扣手续费'], ['walletChange','可用余额变动']
]
export function closeDetail(r) {
  const {body}=detailPanel('逐笔平仓凭证')
  const rows = [
    ['结算编号',r.seq],['账户',r.owner],['委托编号',r.order],['成交编号',r.fill],['原仓位',r.contract],['已结算仓位',r.settledContract],
    ['仓位入场价',r.entry+' USDT'],['成交价',r.price+' USDT'],['成交量',r.quantity+' '+r.symbol],['成交角色',r.role==='maker'?'挂单':'吃单'],
    ['已实现盈亏',r.realizedPnl+' USDT'],['释放保证金',r.margin+' USDT'],['实扣手续费',r.bnbFee ? (r.fee==='0'?'':r.fee+' USDT + ')+r.bnbFee+' BNB' : r.fee+' USDT'],['费用减免',r.waived+' USDT'],
    ['保险基金到账',r.insurance+' USDT'],['可用余额变动',r.walletChange+' USDT'],['盈亏流水',r.pnlMovement||'无金额变动'],['返还流水',r.returnMovement||'无金额变动']
  ]
  body.append(el('dl',{},...rows.flatMap(([label,value])=>[el('dt',{},label),el('dd',{},value)])))
}
export async function auditCloses() {
  const {modal,body}=detailPanel('平仓成交对账')
  const account=session()
  body.append(note('正在核对平仓订单、成交及钱包流水…'))
  try {
    const r=await api('/positions/settlements/audit')
    if (!modal.open || account!==session()) return
    body.replaceChildren(el('strong',{role:'status',class:r.mismatches?'bad':''},'逐笔结算 '+r.receipts+' 条 · 对账差异 '+r.mismatches+' 项'),
      note('对账从成交 #'+r.afterFill+' 之后开始。'))
    if (r.issues.length) body.append(table(r.issues,[['fill','成交号'],['order','委托编号'],['check','差异类型']]))
  } catch(e) {
    if (modal.open && account===session()) body.replaceChildren(el('div',{class:'bad',role:'alert'},e.message))
  }
}
