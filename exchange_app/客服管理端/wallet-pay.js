import {api} from './api.js'
import {el, table, button, beijingTime, note} from './ui.js'
import {ledgerAudit, walletHistory} from './ledger.js'

const shortId = key => el('span',{title:key},key.slice(0,6)+'…'+key.slice(-5))
function posted(seconds){
  const full=beijingTime(seconds*1000)
  const [day,time]=full.split(' ')
  return el('span',{class:'list-cell',title:full},day,el('small',{},time))
}
const amount = (_,r) => r.amount+' '+r.asset

export function walletPayDesk(host) {
  let active=true, revision=0, query={}, cursors=[], dialog
  const uid=el('input',{'aria-label':'收付方 UID',placeholder:'付款或收款 UID',maxlength:64})
  const id=el('input',{'aria-label':'收付单号',placeholder:'完整收付单号',maxlength:36})
  const by=el('select',{'aria-label':'收付筛选方式'},el('option',{value:'id'},'收付单号'),el('option',{value:'original'},'查原单下的退款'))
  const form=el('form',{class:'toolbar pay-filters',onsubmit:e=>{e.preventDefault();search()}},
    uid,by,id,el('button',{type:'submit',class:'btn small primary'},'查询'),
    button('重置',()=>{uid.value='';id.value='';by.value='id';search()},'btn small'))
  const records=el('section',{class:'panel pay-records','aria-live':'polite'})
  host.append(el('section',{class:'panel'},
    el('div',{class:'panel-head'},el('h2',{},'资金账户收付'),button('核对资金总账',ledgerAudit,'btn small')),
    note('收付单号可查双方流水。选择「查原单下的退款」并输入原单号，可查看每次退款和累计金额。'),form),records)
  function search(){
    query={}
    if(uid.value.trim())query.owner=uid.value.trim()
    if(id.value.trim())query[by.value]=id.value.trim()
    else if(by.value==='original'){
      revision++
      records.replaceChildren(note('请填写完整的原单号'))
      return
    }
    cursors=[]
    read()
  }
  function detail(r){
    const modal=el('dialog',{class:'insurance-dialog pay-facts'})
    dialog=modal
    const fields=[
      ['收付单号',r.id],['到账时间',beijingTime(r.created*1000)],['付款 UID',r.sender],
      ['扣款流水','#'+r.debit+'　−'+amount(null,r)],['收款 UID',r.recipient],
      ['入账流水','#'+r.credit+'　+'+amount(null,r)],['手续费',r.fee+' '+r.asset],
      ['付款验证',r.authenticator?'交易邮件和验证器':'交易邮件'],
      ['付款设备版本',String(r.generation)],['地址策略版本',String(r.policyRevision)]
    ]
    if(r.refund)fields.splice(1,0,['原单号',r.refund.original],['原收款',r.refund.total+' '+r.asset],
      ['此前已退',r.refund.prior+' '+r.asset],['本笔后累计已退',r.refund.cumulative+' '+r.asset],
      ['本笔后可退',r.refund.remaining+' '+r.asset])
    if(r.returned)fields.splice(1,0,['累计已退',r.returned+' / '+amount(null,r)])
    function linked(mode,key){
      modal.close()
      by.value=mode;id.value=key
      search()
    }
    modal.append(el('div',{class:'panel-head'},el('h2',{},r.refund?'原单退款凭证':'站内收付凭证'),button('关闭',()=>modal.close(),'btn small')),
      el('dl',{class:'tron-receipt-facts'},fields.map(([k,v])=>[el('dt',{},k),el('dd',{},v)])),
      el('div',{class:'toolbar'},
        r.refund?button('查看原单',()=>linked('id',r.refund.original),'btn small primary'):null,
        r.returned?button('查看退款记录',()=>linked('original',r.id),'btn small primary'):null,
        button('付款账户流水',()=>walletHistory(r.sender,'funding',r.asset),'btn small'),
        button('收款账户流水',()=>walletHistory(r.recipient,'funding',r.asset),'btn small')))
    modal.addEventListener('close',()=>{modal.remove();if(dialog===modal)dialog=null},{once:true})
    document.body.append(modal)
    modal.showModal()
  }
  async function read(){
    const version=++revision
    const params=new URLSearchParams({...query,limit:20})
    if(cursors.length)params.set('before',cursors.at(-1))
    records.replaceChildren(note('正在读取双方流水…'))
    try {
      const data=await api('/staff/wallets/pay?'+params)
      if(!active || revision!==version)return
      records.replaceChildren(el('div',{class:'panel-head'},el('h2',{},query.original?'原单退款记录':'已到账记录'),
        el('div',{class:'toolbar'},
          cursors.length?button('上一页',()=>{cursors.pop();read()},'btn small'):null,
          '第 '+(cursors.length+1)+' 页',
          data.next?button('下一页',()=>{cursors.push(data.next);read()},'btn small'):null)),
        table(data.items,[['created','到账时间（北京）',posted],['id','收付单号',shortId],
          ['asset','类型',(_,r)=>r.refund?'原单退款':r.returned?(r.returned===r.amount?'已全退':'部分退款'):'普通收付'],
          ['sender','付款 UID',shortId],['recipient','收款 UID',shortId],['amount','数量',amount],
          ['debit','扣款 / 入账流水',(n,r)=>'#'+n+' / #'+r.credit]],
          r=>button('查看凭证',()=>detail(r),'btn small')))
    }catch(e){
      if(active && revision===version)records.replaceChildren(note(e.message),button('重试',read,'btn small'))
    }
  }
  read()
  return ()=>{active=false;revision++;dialog?.close()}
}
