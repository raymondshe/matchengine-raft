const pricingLabel = p => p ? '浮动 '+(p.basisPoints/100).toFixed(2)+'% · 参考价 ¥'+p.rate : '固定价'
import {api,session} from './api.js'
import {el,button,empty,note,table,date} from './ui.js'
const states={online:'在线',paused:'已暂停',closed:'已关闭'}
const actions={legacy:'旧广告接续',publish:'发布',edit:'编辑',pause:'暂停',resume:'重新上线',close:'关闭',restriction:'账户管控关闭',exit:'退保关闭'}
export function orderLimitLabel(l) {
  if (!l || (l.min===0 && l.max===null)) return '不限成交单数'
  if (l.max===0) return '新手专享 · 已成交 0 单'
  if (l.max===null) return '至少 '+l.min+' 单'
  return l.min===l.max ? '已成交 '+l.min+' 单' : l.min+'–'+l.max+' 单'
}

export const merchantExitStates={closing:'正在下架广告',held:'保证金待复核',done:'退保完成'}
const exitHolds={account:'账户受限',after_sale:'售后复核中',claim:'赔付复核中',window:'售后保障期内'}
function exitReceipt(entry){
  const field=(label,value,wide=false)=>el('div',{class:wide?'wide':null},el('dt',{},label),el('dd',{},value))
  const funds=value=>value==null?'待结算':value+' USDT'
  return el('article',{class:'merchant-exit-record'},
    el('header',{},el('strong',{},entry.hold==='window'?exitHolds.window:merchantExitStates[entry.status]),el('span',{class:'muted small'},'申请于 '+date(entry.requestedMs/1000))),
    el('dl',{},
      field('申请时保证金',funds(entry.bondAtRequest)),field('实退保证金',funds(entry.returned)),
      field('已关闭广告',entry.closedAds+' 条'),field('退回广告库存',funds(entry.inventoryReleased)),
      field('最早退款时间',entry.earliestRefundMs>entry.requestedMs?date(entry.earliestRefundMs/1000):'核对通过后'),
      field(entry.finishedMs?'完成时间':'待处理事项',entry.finishedMs?date(entry.finishedMs/1000):exitHolds[entry.hold]||'广告下架中'),
      field('退出原因',entry.reason||'—',true),field('退保及账本关联号',entry.reference,true)))
}
export function merchantListings(merchant,view='ads') {
  const title={ads:'商家广告',exits:'退保记录',business:'营业记录'}[view]
  const owner=session(), modal=el('dialog',{class:'merchant-ads-dialog','aria-label':title})
  const body=el('div',{class:'stack'})
  let state='all',pages=[],detail='',versionPages=[],generation=0
  const close=()=>modal.close()
  modal.append(el('div',{class:'panel-head'},el('h2',{},merchant.nick+' · '+title),button('关闭',close,'btn small')),body)
  modal.addEventListener('close',()=>{generation++;removeEventListener('staff-logout',close);modal.remove()},{once:true})
  addEventListener('staff-logout',close)
  document.body.append(modal);modal.showModal();read()
  function pager(trail,next){
    return el('div',{class:'row'},trail.length?button('上一页',()=>{trail.pop();read()}):null,
      next?button('下一页',()=>{trail.push(next);read()}):null)
  }
  async function read(){
    const epoch=++generation
    body.replaceChildren(note('正在读取'+title+'…'))
    const detailView=!!detail,trail=detailView?versionPages:pages,anchor=trail[trail.length-1]
    const url=view==='business'?'/c2c/merchant/business?owner='+encodeURIComponent(merchant.id)+'&limit=20':
      view==='exits'?'/c2c/merchant/exits?owner='+encodeURIComponent(merchant.id)+'&limit=20':
      detailView?'/c2c/merchant/ads/'+encodeURIComponent(detail)+'?limit=20':
      '/c2c/merchant/ads?owner='+encodeURIComponent(merchant.id)+'&state='+state+'&limit=20'
    try{
      const r=await api(url+(anchor?'&before='+encodeURIComponent(anchor):''))
      if(!modal.open || session()!==owner || generation!==epoch)return
      if(r.owner!==merchant.id)throw Error('记录与当前商家不一致')
      if(view==='business'){
        const mode={open:'营业中',break:'休息中',closed:'已打烊'}
        const changes={open:'开门营业',close:'立即打烊',break:'休息一小时',resume:'提前恢复营业',schedule:'设置营业时间',break_end:'休息到期打烊',hours_end:'营业时段结束'}
        const stamp=v=>v?date(v/1000):'—'
        const localStamp=(ms,offset,schedule)=>ms && Number.isInteger(offset)?new Date(ms+offset*60000).toISOString().slice(0,16).replace('T',' ')+' '+(schedule?.zone||'Asia/Shanghai'):stamp(ms)
        const minute=m=>String(Math.floor(m/60)).padStart(2,'0')+':'+String(m%60).padStart(2,'0')
        const week=['周一','周二','周三','周四','周五','周六','周日']
        const hours=s=>s?s.zone+' · '+s.days.map((d,i)=>week[i]+' '+(d?minute(d[0])+'–'+minute(d[1])+(d[1]<d[0]?' 次日':''):'休息')).join('，'):'手动营业'
        body.replaceChildren(el('div',{class:'row'},el('strong',{},mode[r.mode]),button('刷新记录',read)),
          note('营业版本 '+r.revision+' · 在线广告 '+r.onlineAds+' 条 · 出售库存 '+r.inventoryUSDT+' USDT'+(r.processing?' · 正在下架':'')),
          note(hours(r.schedule)),...(r.dueMs?[note('本次截止 '+localStamp(r.dueMs,r.dueOffsetMinutes,r.schedule))]:[]),
          r.items.length?table(r.items,[['revision','版本'],['action','操作',v=>changes[v]],['atMs','生效时间',(v,e)=>localStamp(v,e.atOffsetMinutes,e.schedule)],['dueMs','原定截止',(v,e)=>localStamp(v,e.dueOffsetMinutes,e.schedule)],
            ['schedule','当时营业安排',hours],['pausedAds','实际暂停广告'],['releasedUSDT','退回库存 USDT']]):empty('当前没有营业变更记录'),pager(trail,r.next))
      }else if(view==='exits'){
        body.replaceChildren(el('div',{class:'row'},button('刷新记录',read)),
          ...(r.items.length?r.items.map(exitReceipt):[empty('当前没有退保记录')]),pager(trail,r.next))
      }else if(detailView){
        body.replaceChildren(button('返回广告列表',()=>{detail='';read()}),note('广告编号 '+r.current.listing+' · '+states[r.current.status]),
          table(r.history,[['revision','版本'],['action','操作',v=>actions[v]||v],['price','单价 CNY'],['floatingPrice','定价',pricingLabel],['before','原可用 USDT'],
            ['quantity','变更后 USDT'],['holdDelta','冻结变动 USDT'],['reference','账本关联号'],['minimum','单笔下限'],['maximum','单笔上限'],['orderLimits','交易对手条件',orderLimitLabel],['paymentMinutes','付款分钟'],['at','时间',v=>date(v/1000)]]),
          ...r.history.filter(e=>e.remarks).map(e=>el('details',{},el('summary',{},'第 '+e.revision+' 版交易条款'),note(e.remarks))),pager(trail,r.next))
      }else{
        body.replaceChildren(el('div',{class:'toolbar'},...Object.entries({all:'全部',...states}).map(([key,name])=>
          button(name,()=>{state=key;pages=[];read()},key===state?'btn active':'btn'))),
          table(r.items,[['side','商家方向',v=>v==='sell'?'出售':'收购'],['status','状态',(v,a)=>a.cleanupPending && v!=='closed'?'下架处理中':states[v]],['price','单价 CNY'],['floatingPrice','定价',pricingLabel],
            ['quantity','可用或计划 USDT'],['method','支付通道'],['orderLimits','交易对手条件',orderLimitLabel],['paymentMinutes','付款分钟'],['revision','版本']],
            a=>[button('变更记录',()=>{detail=a.id;versionPages=[];read()},'btn small')]),pager(trail,r.next))
      }
    }catch(e){if(epoch===generation && modal.open)body.replaceChildren(note(e.message),button('重试',read))}
  }
}
