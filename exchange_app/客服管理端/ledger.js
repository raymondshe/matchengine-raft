import {api} from './api.js'
import {el,button,table,note,date} from './ui.js'

function windowFor(title,layout=''){
  const dialog=el('dialog',{class:('insurance-dialog '+layout).trim()})
  dialog.append(el('div',{class:'panel-head'},el('h2',{},title),button('关闭',()=>dialog.close(),'btn small')))
  dialog.addEventListener('close',()=>dialog.remove(),{once:true})
  document.body.append(dialog);dialog.showModal()
  return dialog
}
const wallets={launch_pool:'XLAN 奖励专户',xlan_pool:'持币空投专户',earn:'活期赚币',earn_budget:'活期奖励专户',convert_inventory:'闪兑库存',funding:'资金',spot:'现货',futures:'合约',margin:'全部逐仓',merchant_bond:'U 商保证金',withdrawal:'待结提币',
  withdrawal_fees:'提币手续费',lending:'借贷池',spot_fees:'现货手续费',perp_fees:'合约手续费'}
export const walletName=(s)=>wallets[s]||(s?.startsWith('margin:')?'逐仓 '+s.slice(7):s)
export function customerStatements(owner) {
  const dialog=windowFor('顾客账单导出记录')
  const content=el('div',{'aria-live':'polite'}), trail=[]
  const labels={generating:'生成中',ready:'可下载',expired:'已过期',failed:'生成失败'}
  let version=0
  dialog.append(note(owner),content)
  async function read(){
    const v=++version
    const cursor=trail[trail.length-1]
    content.replaceChildren(note('正在读取导出记录…'))
    try{
      const r=await api('/staff/accounts/'+encodeURIComponent(owner)+'/statements?limit=10'+(cursor?'&before='+encodeURIComponent(cursor):''))
      if(!dialog.open || v!==version || r.owner!==owner)return
      const controls=el('div',{class:'toolbar'},button('刷新',read,'btn small'))
      if(trail.length)controls.append(button('上一页',()=>{trail.pop();read()},'btn small'))
      if(r.next)controls.append(button('下一页',()=>{trail.push(r.next);read()},'btn small'))
      content.replaceChildren(note('本月已申请 '+r.used+' / '+r.monthlyLimit+' 份'),controls)
      for(const item of r.items){
        const t=item.terms
        content.append(el('details',{class:'statement-detail'},
          el('summary',{},(t.kind==='trades'?'成交明细':'资产流水')+' · '+t.startDate+' 至 '+t.endDate+' · '+(t.zone==='UTC'?'UTC':'北京时间')+' · '+labels[item.state]),
          note((t.account?walletName(t.account):'全部账户')+' · '+(t.asset||'全部')+' · '+item.rows+' 条'),
          note('申请时间 '+date(Math.floor(item.createdMs/1000))),
          item.expiresMs?note('下载到期 '+date(Math.floor(item.expiresMs/1000))):null,
          el('code',{},item.id)))
      }
      if(!r.items.length)content.append(note('暂无账单导出记录'))
    }catch(e){if(dialog.open && v===version)content.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  void read()
}
const channelName=(c)=>({alipay:'支付宝',wechat:'微信支付',bank:'银行卡'}[c] || c)
const yuan=(c)=>{
  const digits=c.replace(/^-/,'').padStart(3,'0')
  return (c.startsWith('-')?'-':'')+digits.slice(0,-2)+'.'+digits.slice(-2)
}
export function walletHistory(owner,initialWallet='',initialAsset=''){
  const dialog=windowFor('账户资金流水','ledger-dialog ledger-history')
  const choose=el('select',{'aria-label':'钱包和资产'}),content=el('div'),form=el('div',{class:'toolbar'},choose)
  dialog.append(note(owner),form,content)
  let wallet=initialWallet,asset=initialAsset,version=0,trail=[],cursor=''
  choose.onchange=()=>{const opt=choose.options[choose.selectedIndex];wallet=opt.dataset.wallet||'';asset=opt.dataset.asset||'';trail=[];cursor='';read()}
  async function read(){
    const id=++version
    content.replaceChildren(note('正在读取流水…'))
    try {
      const params=new URLSearchParams({owner,limit:'40'})
      if(wallet && asset){params.set('wallet',wallet);params.set('asset',asset)}
      if(cursor)params.set('before',cursor)
      const data=await api('/staff/ledger/history?'+params)
      if(!dialog.open || version!==id || data.owner!==owner)return
      choose.replaceChildren(el('option',{},'全部钱包与资产'))
      for(const p of data.pockets){
        const opt=el('option',{},walletName(p.wallet)+' · '+p.asset)
        opt.dataset.wallet=p.wallet;opt.dataset.asset=p.asset;opt.selected=p.wallet===wallet && p.asset===asset;choose.append(opt)
      }
      const pocket=data.pockets.find(p=>p.wallet===wallet && p.asset===asset)
      const summary=pocket?note('可用 '+pocket.free+' · 冻结 '+pocket.held+' '+asset):null
      content.replaceChildren(...(summary?[summary]:[]),table(data.items,[['seq','流水号'],['created','时间',date],['wallet','钱包',walletName],
        ['asset','资产'],['reason','原因'],['free_delta','可用变动'],['held_delta','冻结变动'],['free_after','变动后可用'],['held_after','变动后冻结'],['ref','业务编号']]),
        el('div',{class:'toolbar'},trail.length?button('上一页',()=>{cursor=trail.pop();read()},'btn small'):null,
          data.next?button('下一页',()=>{trail.push(cursor);cursor=data.next;read()},'btn small'):null))
    }catch(e){if(dialog.open && version===id)content.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
}
const auditGroups = [
  ['资金', [
    ['reserveRecords','笔业务冻结','reserveDifferences','项冻结差异'],
    ['transferBatches','批账户划转','transferLegs','笔划转明细'],
    ['walletPayments','笔站内收付','walletRefunds','笔为原单退款'], ['outboundRules','次转出保护变更','outboundEvents','条转出用量记录']
  ]],
  ['平台权益', [
    ['launchPools','期奖励池','launchEvents','条奖励池记录'], ['dropReceipts','条持币空投回执'],
    ['vipCredits','笔 VIP 返费'], ['inviteAwards','笔邀请结算'], ['earnEvents','条活期记录']
  ]],
  ['现货与逐仓', [
    ['icebergOrders','笔冰山委托','icebergRefills','次补量'], ['scaledBatches','批分批委托','scaledOrders','笔分档限价单'],
    ['spotGrids','个现货网格','gridOrders','笔网格委托'], ['twapPlans','个分时计划','twapOrders','笔分时子单'],
    ['marginExits','笔逐仓结算'], ['repayBatches','批多账户还款','repayLines','笔还款明细']
  ]],
  ['合约与风控', [
    ['fundingCovers','份资金费补足授权','fundingCoverDraws','次实际补足'],
    ['pnlTargets','份盈亏全平计划','pnlTriggered','次条件触发'],
    ['positionReductions','组同向减仓','reduceOrders','笔减仓子委托'], ['positionReversals','笔合约反手'],
    ['leverageAdjustments','笔杠杆调整','leverageBatches','次批量调杠杆'], ['guardEvents','条合约保护记录'], ['coolingPeriods','笔交易冷静期']
  ]]
]
function auditSummary(r){
  const stats=el('div',{class:'ledger-summary'})
  const expand=button('显示零记录项',()=>{
    const all=stats.classList.toggle('show-empty')
    expand.setAttribute('aria-expanded',String(all))
    expand.textContent=all?'收起零记录项':'显示零记录项'
  },'btn small')
  expand.setAttribute('aria-expanded','false')
  stats.append(el('div',{class:'ledger-status'},
    el('strong',{class:r.mismatches?'bad':'ledger-ok'},'对账差异 '+r.mismatches+' 项'),
    note(r.wallets+' 个钱包余额 · '+r.movements+' 条流水 · 已核对至 #'+r.throughMovement),expand))
  for(const [label,lines] of auditGroups){
    const any=(a,b)=>a==='reserveRecords'||r[a]>0||r[b]>0
    stats.append(el('div',{class:'ledger-group'+(lines.some(([a,,b])=>any(a,b))?'':' ledger-empty')},
      el('strong',{},label),el('div',{},lines.map(([a,title,b,suffix])=>
        el('span',{class:any(a,b)?'':'ledger-empty'},(r[a]??0)+' '+title+(b?' · '+(r[b]??0)+' '+suffix:''))))))
  }
  return stats
}
export function ledgerAudit(){
  const dialog=windowFor('平台资金总账核对','ledger-dialog ledger-audit'),content=el('div',{'aria-live':'polite'})
  dialog.append(content)
  async function read(){
    content.replaceChildren(note('正在核对钱包流水、入账充值与已结提币…'))
    try{
      const r=await api('/staff/ledger/audit')
      if(!dialog.open)return
      content.replaceChildren(auditSummary(r),
        table(r.assets,[['asset','资产'],['free','可用'],['held','冻结'],['deposits','入账充值'],['settledWithdrawals','已结提币'],
          ...(r.assets.some(a=>a.asset==='XLAN')?[['issued','站内发行'],['burned','抵扣销毁']]:[]),
          ...(r.environment==='c2c-sandbox'?[['sandboxGrants','联调发放']]:[]),['expected','应有余额'],['difference','差额']]))
      if(r.sandboxCash?.length)content.append(el('h3',{},'联调支付余额（元）'),table(r.sandboxCash,[['channel','通道',channelName],
        ['expectedCents','应有余额',yuan],['actualCents','账面余额',yuan],['differenceCents','差额',yuan]]))
      if(r.issues.length)content.append(note('显示前 '+r.issues.length+' 项差异'),table(r.issues,[['issue','差异'],['owner','账户'],['wallet','钱包或通道',s=>walletName(channelName(s))],
        ['asset','资产'],['reference','流水或业务编号']],x=>x.owner && x.asset!=='CNY'?[button('查看账户流水',()=>walletHistory(x.owner,x.wallet,x.asset),'btn small')]:[]))
    }catch(e){if(dialog.open)content.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
}
