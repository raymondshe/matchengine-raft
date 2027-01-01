import {api,session} from './api.js'
import {el,button,table,note,date} from './ui.js'

const wallets={spot:'现货',...Object.fromEntries(['ETH','BTC','BNB','SOL'].map(s=>['margin:'+s,s+' 逐仓'])),futures:'U 本位合约'}
const categories={all:'全部委托',orders:'普通委托',conditions:'条件单'}
const kinds={order:'普通委托',spot_condition:'现货或逐仓条件',conditional_open:'条件开仓', entry_exit:'开仓止盈止损',fixed:'固定止盈止损',trailing:'跟踪止损'}
const sides={all:'双向',buy:'买入',sell:'卖出'}
const identifier=v=>v?el('details',{class:'record-id'},el('summary',{},v.slice(0,8)),el('code',{},v)):'—'
const scope=s=>[wallets[s.wallet],s.symbol==='all'?'全部交易对':s.symbol+'/USDT',sides[s.side],categories[s.category]].join(' · ')
export const cancelColumns=[['createdMs','执行时间',v=>date(v/1000)],['owner','客户账户'],['scope','撤单范围',scope],['reviewed','核对数量'],['id','批次编号']]
export function showCancelBatch(b){
  const dlg=el('dialog',{class:'order-cancel-detail','aria-label':'批量撤单回执'}),body=el('div',{class:'stack'}),owner=session(),trail=[]
  let ver=0
  dlg.append(el('div',{class:'panel-head'},el('h2',{},'批量撤单回执'),button('关闭',()=>dlg.close(),'btn small')),body)
  document.body.append(dlg);dlg.addEventListener('close',()=>{ver++;dlg.remove()},{once:true});dlg.showModal()
  const base='/orders/cancel-all/'+encodeURIComponent(b.id)
  async function load(){
    const v=++ver
    try{
      const after=trail.at(-1),r=await api(base+'?scope=platform&limit=20'+(after?'&before='+encodeURIComponent(after):''))
      if(!dlg.open||session()!==owner||v!==ver)return
      if(r.batch.id!==b.id||r.batch.owner!==b.owner)throw Error('批次回执不匹配')
      const check=el('div',{})
      body.replaceChildren(note(scope(r.batch.scope)),note('核对 '+r.batch.reviewed+' 笔，实际撤销 '+r.result.orders+' 笔普通委托和 '+r.result.conditions+' 组条件单'),
        table(r.result.assets,[['asset','资产'],['released','实际解冻'],['repaid','自动还款'],['available','返还可用']]),
        table(r.items,[['kind','类型',v=>kinds[v]],['symbol','交易对'],['side','方向',v=>sides[v]],['quantity','撤销余量',v=>v??'全部可平'],
          ['filled','原委托已成交'],['released','委托解冻'],['asset','资产'],
          ['proceedsReturn','成交所得退回',p=>p?p.amount+' '+p.asset+' · #'+p.movement:'—'],['id','原始编号',identifier],['loanReceipt','还款流水',identifier]]),
        el('div',{class:'toolbar'},trail.length?button('上一页',()=>{trail.pop();load()},'btn small'):null,
          r.next?button('下一页',()=>{trail.push(r.next);load()},'btn small'):null,
          button('核对撤单账本',async()=>{try{const a=await api(base+'/audit');if(dlg.open&&session()===owner&&v===ver&&a.id===b.id)check.textContent=a.mismatches+' 项差异'}catch(e){if(v===ver)check.textContent=e.message}},'btn small')),check)
    }catch(e){if(dlg.open&&v===ver&&session()===owner)body.replaceChildren(note(e.message),button('重试',load,'btn small'))}
  }
  load()
}
