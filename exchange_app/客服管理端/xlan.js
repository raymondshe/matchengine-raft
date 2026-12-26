import {feeCostsDialog} from './fee-costs.js'
import {api} from './api.js'
import {el, table, button, beijingTime, note} from './ui.js'

import {holdingModel, holdingName, validHoldingLevels, validHoldingRule} from '../shared/security/xlan-holding.js'
const states={earned:'已累积',spent:'已抵扣',price:'缺少行情',dust:'低于精度',cap:'达到上限',bnb:'BNB 优先'}
export const xlanState=s=>states[s] || s
export const xlanLimit = key => ({holding:'持币保护',daily:'每日抵扣上限',reserve:'保留可用余额',balance:'可用余额不足'})[key] || '未受限'
const modes={auto:'自动抵扣',earn:'只累积',off:'关闭'}
const metric=(title,value)=>el('div',{class:'metric'},el('small',{},title),el('strong',{class:'metric-value'},value))
const market=r=>r.wallet==='futures'?'永续'+(r.intent==='close'?'平仓':'开仓'):r.wallet==='spot'?'现货':'逐仓杠杆'
const label=(n,r)=>n+' '+r.feeAsset
export function xlanDesk(host,openDrops){
  let active=true,version=0,trail=[],terms={},dialog=null
  const holdings=holdingModel()
  let changesTrail=[]
  const changes=el('div',{class:'xlan-changes'})
  const cards=el('div',{class:'metrics xlan-overview'})
  const owner=el('input',{'aria-label':'账户 UID',placeholder:'账户 UID',maxlength:128})
  const ref=el('input',{'aria-label':'凭证或委托编号',placeholder:'完整凭证或委托编号',maxlength:128})
  const records=el('section',{class:'panel xlan-records'}),status=el('div',{role:'status'}),result=el('div',{role:'status',class:'xlan-result'})
  const audit=button('核对发行和手续费',reconcile,'btn small')
  const form=el('form',{class:'toolbar xlan-filters',onsubmit:e=>{e.preventDefault();search()}},owner,ref,
    el('button',{type:'submit',class:'btn small'},'查询'),button('清空',()=>{owner.value='';ref.value='';search()},'btn small'))
  host.append(cards,el('section',{class:'panel'},el('div',{class:'panel-head'},el('h2',{},'星澜币 XLAN'),audit),
    note('用于站内手续费抵扣和持币空投。发放上限按累计发行量计算，已销毁额度不再发放。'),button('管理持币空投',openDrops,'btn small'),button('顾客手续费账单',()=>feeCostsDialog(owner.value.trim()),'btn small'),status,result),form,changes,records)
  function search(){
    terms={}
    if(owner.value.trim())terms.owner=owner.value.trim()
    if(ref.value.trim())terms.reference=ref.value.trim()
    trail=[]
    changesTrail=[]
    read()
  }
  function details(r){
    const modal=el('dialog',{class:'insurance-dialog xlan-detail'})
    dialog=modal
    const fields=[['账户 UID',r.owner],['凭证编号',r.id],['委托编号',r.order],['成交',r.symbol+'/USDT · #'+r.fill+' · '+market(r)],
      ['结算设置',r.mode==='auto'?'自动抵扣':'只累积'],['结算结果',xlanState(r.state)],['原币扣费',label(r.paid,r)],
      ['每单位折算',r.rate==='0'?'—':r.rate+' USDT'],['参考行情时间',r.through?beijingTime(r.through):'—'],
      ['平台币变动',r.delta+' XLAN'],['结算后持有总量',r.balanceAfter+' XLAN'],['资金账户返还',label(r.refund,r)],['成交时间',beijingTime(r.created*1000)]]
    if(r.budget){
      const b=r.budget
      fields.push(['规则版本','#'+r.rulesRevision+' · '+xlanLimit(r.limitedBy)],
        ['可用余额 / 保留',b.freeBefore+' / '+b.reserve+' XLAN'],['抵扣前可用额度',b.spendable+' XLAN'],
        ['当日累计变化',b.usedBefore+' → '+b.usedAfter+' XLAN'],['每日上限（北京时间）',b.dailyLimit===null?'不限':b.dailyLimit+' XLAN'])
      if(b.holding) {
        const h=b.holding
        fields.push(['持币保护',holdingName(h.rule)],['当笔门槛',h.floor+' XLAN'],
          ['奖励池锁定 / 实际保留',h.locked+' / '+h.keepFree+' XLAN'])
      }
    }
    modal.append(el('div',{class:'panel-head'},el('h2',{},'星澜币结算凭证'),button('关闭',()=>modal.close(),'btn small')),
      el('dl',{class:'tron-receipt-facts'},fields.map(([k,v])=>[el('dt',{},k),el('dd',{},v)])),button('本单手续费账单',()=>feeCostsDialog(r.owner,r.order),'btn small'))
    document.body.append(modal)
    modal.addEventListener('close',()=>{modal.remove();if(dialog===modal)dialog=null},{once:true})
    modal.showModal()
  }
  async function reconcile(){
    audit.disabled=true
    result.replaceChildren(note('正在复核成交原始扣费、历史设置、折算行情及资金流水…'))
    try {
      const [fees,wallets]=await Promise.all([api('/fees/audit'),api('/staff/ledger/audit')])
      if(!active)return
      const p=fees.xlan
      if(!p)throw Error('此账本缺少星澜币记录')
      const ok=!fees.mismatches && !wallets.mismatches
      result.replaceChildren(el('strong',{class:ok?'good':'bad'},ok?'核对通过':'账本存在差异'),
        note('平台币 '+p.entries+' 条 · 平台币差异 '+p.mismatches+' 项 · 全部手续费差异 '+fees.mismatches+' 项 · 资金差异 '+wallets.mismatches+' 项'),
        note('累计返还　'+(p.refunds.map(x=>x.amount+' '+x.asset).join('　')||'0')),
        ...fees.issues.map(t=>note(t.issue+' · '+t.id)),
        ...(wallets.mismatches?[note('可在运营总览的资金总账查看钱包差异。')]:[]))
    }catch(e){if(active)result.replaceChildren(note(e.message))}
    finally{if(active)audit.disabled=false}
  }
  async function read(openChanges=false){
    const generation=++version
    const q=new URLSearchParams(terms)
    if(trail.length)q.set('before',trail.at(-1))
    if(changesTrail.length)q.set('changesBefore',changesTrail.at(-1))
    changes.replaceChildren()
    records.replaceChildren(note('正在查询权益明细…'))
    try{
      const r=await api('/fees/xlan/admin'+(q.toString()?'?'+q.toString():''))
      if(!active || generation!==version)return
      if(('holdingLevels' in r && !validHoldingLevels(r.holdingLevels)) ||
          r.items.some(x=>!holdings.receipt(x)) ||
          r.changes?.items.some(x=>!validHoldingRule(x.holdingRule)))
        throw Error('持币保护与结算凭证不符，请刷新并核对总账')
      if(terms.owner && r.changes){
        const panel=el('details',{class:'panel xlan-settings'},el('summary',{},'抵扣设置记录 · '+terms.owner),
          note('仅供核对。三个市场共用每日上限，每天北京时间 00:00 重置。'),
          table(r.changes.items,[['createdMs','设置时间',beijingTime],['revision','版本',x=>'#'+x],
            ['scopes','现货',x=>modes[x.spot]],['scopes','逐仓',x=>modes[x.margin]],['scopes','永续',x=>modes[x.perp]],
            ['holdingRule','持币保护',holdingName],['reserve','保留 XLAN'],['dailyLimit','每日上限 XLAN',x=>x??'不限']]),
          el('div',{class:'toolbar'},changesTrail.length?button('较新记录',()=>{changesTrail.pop();read(true)},'btn small'):null,
            r.changes.next?button('更早记录',()=>{changesTrail.push(r.changes.next);read(true)},'btn small'):null))
        panel.open=openChanges===true
        changes.append(panel)
      }
      const s=r.supply
      cards.replaceChildren(metric('累计发行 / XLAN',s.issued),metric('累计销毁 / XLAN',s.burned),
        metric('当前流通 / XLAN',s.circulating),metric('持有账户',r.holders))
      status.replaceChildren(note('累计发行上限 '+Number(s.cap).toLocaleString('zh-CN')+' XLAN · 钱包合计 '+(r.total??r.available)+' XLAN · 奖励池冻结 '+(r.locked??'0')+' XLAN'),
        ...((r.total??r.available)===s.circulating?[]:[el('strong',{class:'bad'},'钱包合计与流通量不符，请核对总账')]))
      records.replaceChildren(el('div',{class:'panel-head'},el('h2',{},'权益明细'),
        el('div',{class:'toolbar'},trail.length?button('上一页',()=>{trail.pop();read()},'btn small'):null,
          '第 '+(trail.length+1)+' 页', r.next?button('下一页',()=>{trail.push(r.next);read()},'btn small'):null)),
        table(r.items,[['created','时间',t=>beijingTime(t*1000)],['owner','账户 UID',id=>id.slice(0,8)+'…'],
          ['symbol','市场',(s,x)=>s+' · '+market(x)],['paid','扣费',label],['delta','XLAN 变动'],['refund','返还',label],
          ['state','结果',xlanState]],r=>button('查看凭证',()=>details(r),'btn small')))
    }catch(e){if(active && generation===version)records.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
  return ()=>{active=false;version++;dialog?.close()}
}
