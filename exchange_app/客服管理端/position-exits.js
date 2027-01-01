import {reviewBlock} from './exit-review.js'
import { api, session } from './api.js'
import { bookPricing, button, el, id, note, table } from './ui.js'

const names = {armed:'待触发',triggered:'已触发',expired:'已失效',replaced:'已替换',cancelled:'已撤销'}
function phase(state, plan) {
  if (plan.trailing && state === 'armed') return plan.trailing.activatedMs == null ? '待激活' : '跟踪中'
  return names[state]
}
const stamp = ms => ms == null ? '—' : new Date(ms).toISOString().replace('T',' ').replace('Z',' UTC')
export const exitColumns = [
  ['createdMs','设置时间',stamp], ['symbol','合约'], ['owner','账户',id],
  ['side','持仓方向', s => s === 'long' ? '多仓' : '空仓'],
  ['strategy','平仓条件', (s,p) => p.ladder ? '分档止盈止损 · 第 '+p.tier+' 档' : s === 'trailing' ? '跟踪止损' : '固定止盈止损'],
  ['state','状态',phase], ['observedPrice','实际触发价'],
  ['order','成交数量',o => o?.filled ?? '—']
]
export function showExit(plan) {
  const viewer = session(), modal = el('dialog',{class:'position-exit-detail','aria-label':'合约条件单执行记录'})
  const pairs = [
    ['条件单号',plan.id], ['账户',plan.owner], ['仓位',plan.contract],
    ['行情依据',plan.workingType === 'contract' ? '本站合约成交价' : '本站标记价'],
    ['数量方式',plan.quantity ? '固定数量' : '触发时全部可平'],
    ['本仓数量上限',plan.coverage && plan.state==='armed' ? plan.coverage.cap+' '+plan.symbol : plan.quantity ? plan.quantity+' '+plan.symbol : '按仓位可平量']
  ]
  if(plan.ladder)pairs.push(['分档组号',plan.ladder],['分档顺序','第 '+plan.tier+' 档'])
  if(plan.exitProtection) {
    const rule=plan.exitProtection
    pairs.push(['价差保护阈值',rule.bps/100+'% · 规则 '+rule.revision])
    for(const s of rule.samples) {
      const event=(s.leg==='takeProfit'?'止盈':'止损')+(s.qualified?'放行':'首次暂缓')
      pairs.push([event+' · 标记价',s.markPrice+' USDT · '+stamp(s.markMs)],[event+' · 成交价',s.tradePrice+' USDT · #'+s.fillSeq+' · '+stamp(s.tradeMs)])
    }
  }
  if(plan.coverage) {
    const g=plan.coverage
    pairs.push(['原保护授权',g.root],['本段授权 / 已接续',g.granted+' / '+g.delegated+' '+plan.symbol])
    if(g.parent)pairs.push(['来源条件单',g.parent],['换手前仓位 / 换手量',g.sourceSize+' / '+g.moved+' '+plan.symbol])
    if(g.inheritedExtreme)pairs.push(['接续时跟踪极值',g.inheritedExtreme+' USDT'])
  }
  const t = plan.trailing
  if (t) {
    pairs.push(['回调率', t.callbackRate+'%'],['指定激活价',t.activationPrice ?? '立即激活'],
      ['设置时行情',t.referencePrice+' · '+stamp(t.referenceMs)])
    if (t.activatedMs != null) pairs.push(['实际激活',t.activatedPrice+' · '+stamp(t.activatedMs)],
      [plan.side === 'long' ? '跟踪高点' : '跟踪低点',t.extreme],['回调触发线',t.stopPrice])
  } else {
    for (const [key,label] of [['takeProfit','止盈'],['stopLoss','止损']]) {
      const leg = plan[key]
      const estimate = plan.triggerEstimates?.[key]
      if (estimate) {
        const goal = estimate.mode === 'roi' ? '目标收益率 '+estimate.target+'%' : '目标净盈亏 '+estimate.target+' USDT'
        pairs.push([label+'设单试算',goal+' · '+estimate.quantity+' '+plan.symbol+' · 预估净盈亏 '+estimate.net+' USDT，已扣预计平仓费 '+estimate.exitFee+' USDT'])
      }
      if (leg) pairs.push([label,leg.trigger+' 触发 · '+(leg.execution === 'limit' ? (leg.priceMatch ? bookPricing(leg.priceMatch) : '限价 '+leg.price)+' '+leg.timeInForce : '保护市价')])
    }
  }
  if (plan.observedMs != null) pairs.push(['实际触发行情',plan.observedPrice+' · '+stamp(plan.observedMs)])
  if (plan.observedSeq) pairs.push(['触发成交序号',plan.observedSeq])
  if (plan.reason) pairs.push(['处理说明',plan.reason])
  const order = plan.order, fills = el('div',{class:'stack'})
  if (order?.initialPricing) {
    const q=order.initialPricing
    pairs.push(['触发时盘口',bookPricing(q.priceMatch)+' · '+q.price+' USDT · #'+q.bookRevision],['取价档位',q.levels.join(' / ')],['取价时刻',stamp(q.atMs)])
  }
  if (order) pairs.push(['只减仓委托',order.id],['委托价 / 保护价',order.price],
    ['已成交 / 委托量',order.filled+' / '+order.quantity+' '+plan.symbol],['余量',order.remaining+' '+plan.symbol],
    ['委托状态',({filled:'全部成交',open:'挂单中',cancelled:order.filled==='0'?'已撤销':'部分成交，余量已撤'})[order.state]||order.state])
  modal.append(el('div',{class:'panel-head'},el('h2',{},'合约条件单执行记录'),button('关闭',()=>modal.close(),'btn small')),
    el('p',{},plan.symbol+'/USDT · '+phase(plan.state,plan)),
    el('dl',{},pairs.map(([name,value])=>el('div',{},el('dt',{},name),el('dd',{},value)))),fills)
  if(plan.ladder)modal.append(ladderHistory(plan,modal,viewer))
  if(plan.coverage)modal.append(coverageHistory(plan,modal,viewer))
  document.body.append(modal)
  modal.addEventListener('close',()=>modal.remove(),{once:true})
  modal.showModal()
  const cursors = []
  let revision = 0
  async function read() {
    const version = ++revision
    const current = () => modal.open && session() === viewer && version === revision
    fills.replaceChildren(note('正在读取成交明细…'))
    try {
      const before = cursors.at(-1)
      const page = await api('/positions/exits/fills?scope=platform&plan='+encodeURIComponent(plan.id)+'&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if (!current()) return
      if (page.owner !== plan.owner || page.plan !== plan.id || page.order !== order.id) throw Error('成交回报与条件单不一致')
      fills.replaceChildren(reviewBlock(page.closeSettlement,plan),table(page.items,[['seq','成交序号'],['atMs','成交时间',stamp],['price','成交价'],['quantity','数量 '+plan.symbol],['amount','成交额 USDT']]),
        el('div',{class:'toolbar'},cursors.length ? button('上一页',()=>{cursors.pop();read()},'btn small') : null,
          note('第 '+(cursors.length+1)+' 页'),page.next ? button('下一页',()=>{cursors.push(page.next);read()},'btn small') : null))
    } catch(e) {
      if (current()) fills.replaceChildren(el('p',{class:'bad',role:'alert'},e.message),button('重试',read,'btn small'))
    }
  }
  if (order && order.filled !== '0') read()
}

export async function auditExitCoverage() {
  const original=session(),modal=el('dialog',{class:'position-exit-detail','aria-label':'换手保护对账'})
  const content=el('div',{role:'status'},'正在核对授权和接续数量…')
  modal.append(el('div',{class:'panel-head'},el('h2',{},'换手保护对账'),button('关闭',()=>modal.close(),'btn small')),content)
  document.body.append(modal);modal.addEventListener('close',()=>modal.remove(),{once:true});modal.showModal()
  try {
    const r=await api('/staff/positions/exit-coverage/audit')
    if(modal.open && session()===original)content.replaceChildren(
      el('strong',{},'账本差异 '+r.mismatches+' 项'),
      table([['按目标设单',r.targetPlans ?? 0],['目标试算差异',r.targetDifferences ?? 0],['分档保护组数',r.ladders],['原始档位数',r.levels],['分档核对差异',r.ladderDifferences],['顾客原始授权',r.roots],['换手接续记录',r.transfers],['仍待触发',r.active],['授权校验差异',r.approvalDifferences],['数量及成交核对差异',r.allocationDifferences],['价差保护核对差异',r.priceProtectionDifferences ?? 0]].map(([name,value])=>({name,value})),[['name','核对项目'],['value','数量']]))
  } catch(e) {if(modal.open && session()===original)content.replaceChildren(note(e.message))}
}

function coverageHistory(plan,modal,viewer) {
  const root=plan.coverage.root, host=el('div',{class:'stack coverage-family'}), trail=[]
  let version=0
  async function read() {
    const current=++version, before=trail.at(-1)
    try {
      const r=await api('/positions/exits?scope=platform&strategy=all&family='+encodeURIComponent(root)+'&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if(!modal.open || session()!==viewer || current!==version)return
      if(r.scope!=='platform'||r.family!==root||!r.items.every(x=>x.owner===plan.owner&&x.coverage?.root===root))throw Error('换手记录与本笔授权不一致')
      host.replaceChildren(el('h3',{},'同一授权的仓位'),table(r.items,[
        ['contract','仓位编号',id],['coverage','保护来源',g=>g.parent?'对手换手':'原授权'],['coverage','本段授权',g=>g.granted],
        ['coverage','已接续',g=>g.delegated],['state','状态',phase],['order','实际平仓量',o=>o?.filled??'—']
      ]),el('div',{class:'row'},trail.length?button('上一页',()=>{trail.pop();read()}):null,r.next?button('下一页',()=>{trail.push(r.next);read()}):null))
    }catch(e){if(modal.open&&session()===viewer&&current===version)host.replaceChildren(note(e.message),button('重试',read))}
  }
  host.append(button('查看整组保护',read,'btn small'));return host
}

export function showEntryLeg(plan, attempt) {
  const viewer=session(), trail=[]
  const modal=el('dialog',{'aria-label':'开仓保护逐仓执行'}), body=el('div',{class:'stack'})
  modal.append(el('div',{class:'panel-head'},el('h2',{},'开仓保护逐仓执行'),button('关闭',()=>modal.close(),'btn small')),
    note(plan.symbol+'/USDT · '+(attempt.leg==='takeProfit'?'止盈':'止损')+'触发 '+attempt.price+' · '+stamp(attempt.atMs)),
    note('主单 '+plan.id+' · 实际成交 '+attempt.filled+' '+plan.symbol),body)
  const close=()=>modal.close()
  modal.addEventListener('close',()=>{removeEventListener('staff-logout',close);modal.remove()},{once:true})
  document.body.append(modal);addEventListener('staff-logout',close);modal.showModal()
  let version=0
  async function read(){
    const current=++version, after=trail.at(-1)
    try{
      const page=await api('/positions/entry-exits?scope=platform&limit=20&id='+encodeURIComponent(plan.id)+'&leg='+attempt.leg+(after?'&before='+encodeURIComponent(after):''))
      if(!modal.open||session()!==viewer||current!==version)return
      if(page.scope!=='platform'||!Array.isArray(page.items))throw Error('逐仓记录读取失败')
      body.replaceChildren(table(page.items,[['contract','仓位编号',id],['quantity','目标数量'],['filled','实际成交'],['order','平仓委托编号',id],['reason','执行说明']]),
        el('div',{class:'toolbar'},trail.length?button('上一页',()=>{trail.pop();read()},'btn small'):null,note('第 '+(trail.length+1)+' 页'),page.next?button('下一页',()=>{trail.push(page.next);read()},'btn small'):null))
    }catch(e){if(modal.open&&session()===viewer&&current===version)body.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
}
function ladderHistory(plan,modal,viewer) {
  const host=el('div',{class:'stack ladder-history'}), trail=[]
  let version=0
  async function read() {
    const n=++version,before=trail.at(-1)
    try{
      const r=await api('/positions/exits?scope=platform&strategy=fixed&ladder='+encodeURIComponent(plan.ladder)+'&limit=20'+(before?'&before='+encodeURIComponent(before):''))
      if(!modal.open || session()!==viewer || n!==version)return
      if(r.scope!=='platform'||r.ladder!==plan.ladder||!r.items.every(x=>x.owner===plan.owner&&x.ladder===plan.ladder&&x.symbol===plan.symbol&&x.side===plan.side))throw Error('记录与本组分档不一致')
      const rows=[...r.items].sort((a,b)=>a.tier-b.tier||a.createdMs-b.createdMs)
      host.replaceChildren(el('h3',{},'本组各档与接续仓位'),table(rows,[
        ['tier','档位'],['contract','仓位编号',id],['takeProfit','止盈价',x=>x?.trigger??'—'],['stopLoss','止损价',x=>x?.trigger??'—'],
        ['quantity','授权量',(q,p)=>p.state==='armed'&&p.coverage?p.coverage.cap:q],['state','状态',phase],['order','已成交',o=>o?.filled??'—'],
        ['order','挂单量',o=>o?.state==='open'?o.remaining:'—']
      ],row=>button('明细',()=>{modal.close();showExit(row)},'btn small')),el('div',{class:'row'},
        trail.length?button('上一页',()=>{trail.pop();read()}):null,
        r.next?button('下一页',()=>{trail.push(r.next);read()}):null))
    } catch(e){if(modal.open&&session()===viewer&&n===version)host.replaceChildren(note(e.message),button('重试',read))}
  }
  host.append(button('查看本组分档',read,'btn small'))
  return host
}
