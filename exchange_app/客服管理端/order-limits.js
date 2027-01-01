import {act,api,session} from './api.js'
import {el,table,button,dialog,note,beijingTime} from './ui.js'

const markets={spot:'现货',margin:'逐仓杠杆',futures:'U 本位合约'}
const labels={orders:'活动委托',algo:'条件委托',lists:'组合委托'}
const dimensions=scope=>scope==='futures'?['orders','algo']:Object.keys(labels)
const option=([key,label])=>el('option',{value:key},label)

export function orderLimitsDesk(host){
  let active=true,version=0,auditVersion=0,owner='',past=[]
  const market=el('select',{'aria-label':'委托市场'},Object.entries(markets).map(option))
  const symbol=el('select',{'aria-label':'委托交易对'},['ETH','BTC','BNB','SOL'].map(s=>option([s,s+' / USDT'])))
  const customer=el('input',{'aria-label':'顾客 UID',placeholder:'顾客 UID',maxlength:64})
  const rules=el('section',{class:'panel'}),account=el('section',{class:'panel'}),history=el('section',{class:'panel'})
  const status=el('div',{role:'status'})
  const query=el('form',{class:'toolbar'},customer,el('button',{type:'submit',class:'btn small'},'查询账户名额'),
    button('清除',()=>{customer.value='';owner='';reset()},'btn small'))
  query.onsubmit=e=>{e.preventDefault();owner=customer.value.trim();reset()}
  host.append(el('div',{class:'toolbar'},market,symbol,button('刷新',reset,'btn small'),button('核对委托回执',reconcile,'btn small')),rules,
    el('h2',{},'顾客名额'),query,account,history,status)
  market.onchange=symbol.onchange=reset
  function reset(){past=[];status.replaceChildren();read()}
  function publish(rule){
    const bound=session(),keys=dimensions(rule.scope)
    dialog('调整 '+markets[rule.scope]+' '+rule.symbol+' / USDT 名额',[
      ...keys.map(k=>({key:k,label:labels[k]+'上限',type:'number',value:rule.maximum[k]})),
      {key:'reason',label:'调整原因',max:200,area:true}
    ],'发布规则',async values=>{
      if(!active || session()!==bound || market.value!==rule.scope || symbol.value!==rule.symbol)throw Error('市场或登录账户已切换，请重新核对')
      const maximum={orders:0,algo:0,lists:0}
      for(const k of keys){
        if(!/^(0|[1-9]\d{0,5})$/.test(values[k]))throw Error(labels[k]+'上限须为非负整数')
        maximum[k]=Number(values[k])
      }
      if(maximum.orders<1 || maximum.orders>100000 || maximum.algo>maximum.orders || maximum.lists>maximum.orders)throw Error('活动委托上限为 1 至 100000，条件及组合上限不能超过活动委托上限')
      try{await act({kind:'set_order_limits',scope:rule.scope,symbol:rule.symbol,expectedRevision:rule.revision,maximum,reason:values.reason})}
      catch(e){if(active && e.status===409){reset();throw Error('规则版本已变化。请关闭窗口，从最新版本重新调整')}throw e}
      if(active)reset()
    },note('每个顾客账户、每个交易对单独计数。下调后已有委托继续有效，超出新上限的项目须先释放名额才能增加委托。'))
  }
  async function reconcile(){
    const tag=++auditVersion
    status.replaceChildren(note('正在核对历史规则与委托受理回执…'))
    try{
      const r=await api('/orders/limits/audit')
      if(active && tag===auditVersion)status.replaceChildren(el('strong',{},'委托名额对账差异 '+r.mismatches+' 项'),
        note(r.versions+' 次规则调整 · '+r.admissions+' 笔受理回执'),
        ...(r.drawingOrders!==undefined?[note('画线取价委托 '+r.drawingOrders+' 笔 · 锚点回执差异 '+r.drawingDifferences+' 项')]:[]),
        ...(r.balanceOrders!==undefined?[note('资金比例委托 '+r.balanceOrders+' 笔 · 比例与资金流水差异 '+r.balanceDifferences+' 项')]:[]),...r.issues.map(x=>note(typeof x==='string'?x:[x.check,x.order||x.count].join(' · '))))
    }catch(e){if(active && tag===auditVersion)status.replaceChildren(note(e.message))}
  }
  async function read(){
    const tag=++version
    const q=new URLSearchParams({scope:market.value,symbol:symbol.value,limit:'15'})
    if(past.length)q.set('before',past[past.length-1])
    if(owner)q.set('owner',owner)
    rules.replaceChildren();account.replaceChildren(note('加载中…'));history.replaceChildren()
    try{
      const r=await api('/orders/limits/admin?'+q)
      if(!active || version!==tag)return
      const rule=r.rule,keys=dimensions(rule.scope),title=markets[rule.scope]+' · '+rule.symbol+' / USDT'
      rules.replaceChildren(el('div',{class:'panel-head'},el('h2',{},title),button('调整名额',()=>publish(rule),'btn small')),
        el('strong',{},keys.map(k=>labels[k]+' '+rule.maximum[k]).join('　')),note('当前规则版本 '+rule.revision))
      if(r.account)account.replaceChildren(el('h3',{},r.account.nick+' · '+r.account.id),
        table(keys.map(k=>({label:labels[k],used:r.account.used[k],free:r.account.available[k],max:rule.maximum[k]})),
          [['label','项目'],['used','已用'],['free','可用'],['max','上限']]))
      else account.replaceChildren(note('输入顾客 UID 可查询该市场当前占用和可用数量。'))
      history.replaceChildren(el('h2',{},'规则变更记录'),r.history.length?table(r.history,[
        ['atMs','发布时间',beijingTime],['revision','版本'],...keys.map(k=>[k,labels[k],(_,h)=>String(h.maximum[k])]),['reason','原因'],['actor','操作员']
      ]):note('此页没有规则变更记录。'),el('div',{class:'toolbar'},
        past.length?button('上一页',()=>{past.pop();read()},'btn small'):null,el('span',{},'第 '+(past.length+1)+' 页'),
        r.next?button('下一页',()=>{past.push(r.next);read()},'btn small'):null))
    }catch(e){if(active && tag===version)account.replaceChildren(note(e.message),button('重试',read,'btn small'))}
  }
  read()
  return ()=>{active=false;version++;auditVersion++}
}
