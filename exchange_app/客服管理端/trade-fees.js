import {feeCostsDialog} from './fee-costs.js'
import {openFeeBenefit} from './vip.js'
import {xlanState} from './xlan.js'
import {futuresFeeReceipt} from './futures-bnb-fees.js'
import {bnbFeeFields} from './fee-format.js'
import {api,act} from './api.js'
import {el,table,button,dialog,note,beijingTime} from './ui.js'

const pct=n=>String(n/10000)+'%'
function parsePercent(s){
  if(!/^(?:0|[1-9]\d{0,2})(?:\.\d{1,4})?$/.test(s))throw Error('请填写 0 至 100 的百分数，最多四位小数')
  const [whole,part='']=s.split('.')
  const ppm=Number(whole)*10000+Number(part.padEnd(4,'0'))
  if(ppm>1000000)throw Error('费率超过 100%')
  return ppm
}
export function tradeFeesDesk(host){
  let active=true,version=0,feesPast=[],flowPast=[]
  const venue=el('select',{'aria-label':'费率市场'},el('option',{value:'spot'},'现货与逐仓杠杆'),el('option',{value:'perp'},'U 本位合约'))
  const symbol=el('select',{'aria-label':'费率交易对'},...['ETH','BTC','BNB','SOL'].map(s=>el('option',{value:s},s+' / USDT')))
  const summary=el('div',{class:'panel'}),flows=el('div',{class:'panel'}),editions=el('div',{class:'panel'}),status=el('div',{role:'status'})
  host.append(el('div',{class:'toolbar'},venue,symbol,button('刷新费率与流水',reset,'btn small'),button('核对成交手续费',reconcile,'btn small'),button('顾客手续费账单',()=>feeCostsDialog(),'btn small')),status,summary,flows,editions)
  function reset(){feesPast=[];flowPast=[];status.replaceChildren();read()}
  venue.onchange=reset;symbol.onchange=reset
  function pages(history,next){
    return el('div',{class:'toolbar'},history.length?button('上一页',()=>{history.pop();read()},'btn small'):null,
      el('span',{},'第 '+(history.length+1)+' 页'),next?button('下一页',()=>{history.push(next);read()},'btn small'):null)
  }
  function publish(data){
    const label=symbol.value+' / USDT · '+(venue.value==='spot'?'现货与杠杆':'合约')
    dialog('发布 '+label+' 成交费率',[
      {key:'maker',label:'挂单费率（%），当前 '+pct(data.current.makerPpm),placeholder:'例如 0.05'},
      {key:'taker',label:'吃单费率（%），当前 '+pct(data.current.takerPpm),placeholder:'例如 0.1'}],
    '确认发布到新委托',async form=>{
      if(!active || venue.value!==data.venue || symbol.value!==data.symbol)throw Error('查看的市场已切换，请重新核对')
      await act({kind:'set_trade_fees',venue:data.venue,symbol:data.symbol,expected:data.current.revision,
        makerPpm:parsePercent(form.maker),takerPpm:parsePercent(form.taker)})
      reset()
    })
  }
  function details(r){
    const modal=el('dialog',{class:'insurance-dialog'})
    const fields=[['成交序号','#'+r.fill],['账户',r.uid],['委托',r.order],['方向',r.side==='buy'?'买入':'卖出'],['成交价',r.price+' USDT'],
      ['成交量',r.quantity+' '+symbol.value],['费率版本','#'+r.revision],['实际费率',pct(r.ppm)],['实收',r.paid+' '+r.asset],
      ['平仓减免',r.waived+' '+(r.bnbDiscount?.standardAsset || r.asset)],['初始记账编号',r.journal],...bnbFeeFields(r.bnbDiscount)]
    if(r.vip)fields.push(['VIP 等级','VIP '+r.vip.level],['资金账户返费',r.vip.amount===null?'等待 BNB 结算':r.vip.amount+' '+r.vip.asset],['VIP 返费编号',r.vip.id])
    if(r.xlan)fields.push(['星澜币凭证',r.xlan.id],['处理结果',xlanState(r.xlan.state)],['星澜币变动',r.xlan.delta+' XLAN'],['返还',r.xlan.refund+' '+r.asset])
    modal.append(el('div',{class:'panel-head'},el('h2',{},'成交手续费凭证'),button('关闭',()=>modal.close(),'btn small')),
      el('dl',{class:'sol-custody-balances'},...fields.flatMap(([k,v])=>[el('dt',{},k),el('dd',{},v)])))
    if(r.vip)modal.append(button('核对 VIP 返费',()=>openFeeBenefit(r,modal),'btn small vip-from-fee'))
    if(r.bnbDiscount?.wallet==='futures')modal.append(button('查看合约资金流水',()=>futuresFeeReceipt(r.order,r.fill),'btn small'))
    document.body.append(modal);modal.addEventListener('close',()=>modal.remove(),{once:true});modal.showModal()
  }
  async function reconcile(){
    const tag=version;status.replaceChildren(note('正在核对费率版本、成交、费用尾数与双边流水…'))
    try{
      const r=await api('/fees/audit')
      if(active && version===tag)status.replaceChildren(el('strong',{},'手续费对账差异 '+r.mismatches+' 项'),note(r.entries+' 条交易方凭证'),
        ...(r.orderLists?[note('成交后止盈止损 '+r.orderLists.lists+' 组 · 组合差异 '+r.orderLists.mismatches+' 项'),...r.orderLists.issues.map(x=>note(x.issue+' · '+x.id))]:[]),
        ...(r.vip?[note('VIP 计入 '+r.vip.entries+' 笔 · 已返费 '+r.vip.credits+' 笔')]:[]),
        ...(r.bnbDiscounts?[note('BNB 已抵扣 '+r.bnbDiscounts.applied+' 笔 · 待结算 '+r.bnbDiscounts.pending+' 笔 · 原币支付 '+r.bnbDiscounts.standard+' 笔')]:[]),
        ...r.issues.map(x=>note(x.issue+' · '+x.id)))
    }catch(e){if(active && version===tag)status.replaceChildren(note(e.message))}
  }
  async function read(){
    const tag=++version,query='?venue='+venue.value+'&symbol='+symbol.value
    try{
      const [data,ledger]=await Promise.all([api('/fees/admin'+query+(feesPast.length?'&before='+feesPast.at(-1):'')),
        api('/fees/entries'+query+(flowPast.length?'&before='+flowPast.at(-1):''))])
      if(!active || tag!==version)return
      summary.replaceChildren(el('div',{class:'panel-head'},el('h2',{},data.symbol+' / USDT 当前费率'),button('发布费率',()=>publish(data),'btn small')),
        el('strong',{},'挂单 '+pct(data.current.makerPpm)+' · 吃单 '+pct(data.current.takerPpm)),
        note('平台手续费余额　'+(data.balances.map(x=>x.amount+' '+x.asset).join('　')||'0')))
      flows.replaceChildren(el('h2',{},'逐笔成交手续费'),table(ledger.items,[['atMs','时间',beijingTime],['fill','成交序号'],
        ['role','角色',s=>s==='maker'?'挂单':'吃单'],['ppm','费率',pct],['paid','实收',(n,r)=>n+' '+r.asset],['waived','减免',(n,r)=>n+' '+r.asset]],
        r=>button('查看凭证',()=>details(r),'btn small')),pages(flowPast,ledger.next))
      editions.replaceChildren(el('h2',{},'费率发布记录'),table(data.history,[['atMs','发布时间',beijingTime],['revision','版本'],
        ['makerPpm','挂单',pct],['takerPpm','吃单',pct],['actor','操作员']]),pages(feesPast,data.next))
    }catch(e){if(active&&tag===version){summary.replaceChildren(note(e.message),button('重试',read,'btn small'));flows.replaceChildren();editions.replaceChildren()}}
  }
  read()
  return ()=>{active=false;version++}
}
