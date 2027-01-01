import {api,session} from './api.js'
import {el,button,dialog,note,table,beijingTime} from './ui.js'

const names={login:'受信设备登录',register:'注册',device:'授权更换设备',device_declined:'拒绝换机申请',
  mail_code_enable:'设置邮件防钓鱼码',mail_code_change:'更换邮件防钓鱼码',
  authenticator_enable:'绑定验证器',authenticator_remove:'解除验证器绑定',authenticator_reset:'用恢复凭据解除验证器',migrate:'绑定邮箱',password:'更改密码',forget:'移除设备信任',recover:'找回密码',disable:'紧急停用',restore:'恢复账户',disaster_recovery:'恢复系统后撤销设备信任'}
function notice(n){
  if(!n)return '—'
  if(n.state==='sent')return n.transport==='local-mailbox'?'已投本地调试信箱':'邮件服务已接收'
  return n.state==='sending'?'正在投递':n.attempts?'等待重试':'待投递'
}
export function deviceActivityDialog(user){
  const bound=session(), modal=el('dialog',{class:'insurance-dialog device-activity-dialog'}),requests=el('section'),history=el('section'),status=el('div',{role:'status'})
  let cursor=[],version=0,timer,requestVersion=0,confirmation=null
  const current=()=>modal.open && session()===bound
  const close=()=>modal.close()
  const limits=el('section',{class:'auth-limits'})
  const scopeNames={password_source:'密码核验 · 连接地址',password_account:'密码核验 · 账号',
    email_source:'验证邮件 · 连接地址',signup_source:'注册 · 连接地址',recovery_source:'密码找回 · 连接地址',
    protection_source:'紧急保护凭证 · 连接地址',protection_challenge:'紧急保护凭证 · 单次申请'}
  const limitsButton=user.role==='admin'?button('查看登录限额',async()=>{
    limitsButton.disabled=true
    try{
      const data=await api('/staff/auth/request-limits')
      if(!current())return
      limits.replaceChildren(el('h3',{},'当前五分钟登录限额'),
        note(beijingTime(data.startMs)+' 至 '+beijingTime(data.endMs)),
        table(data.items,[['scope','检查对象',v=>scopeNames[v]||v],['limit','每组上限'],['subjects','活跃分组'],
          ['admitted','已受理校验'],['exhausted','已达上限分组']]),
        note('同一次密码验证会分别计入连接地址和账号。已受理次数包含正确和错误的验证。'))
    }catch(e){if(current())limits.replaceChildren(note(e.message))}
    finally{if(current())limitsButton.disabled=false}
  },'btn small'):null
  const auditButton=user.role==='admin'?button('核对平台安全通知',async()=>{
    try{const r=await api('/staff/auth/device-activity/audit');if(current())status.replaceChildren(el('strong',{},'安全活动差异 '+r.mismatches+' 项'),
      note('已拒绝 '+r.declined+' 次换机申请 · 已交付邮件服务 '+r.sent+' 封 · 待投递 '+r.queued+' 封'))}
    catch(e){if(current())status.replaceChildren(note(e.message))}
  },'btn small'):null
  modal.append(el('div',{class:'panel-head'},el('h2',{},'我的登录活动'),button('关闭',close,'btn small')),
    el('div',{class:'toolbar'},button('刷新记录',()=>{cursor=[];read()},'btn small'),auditButton,limitsButton),status,limits,requests,history)
  document.body.append(modal);modal.showModal()
  modal.addEventListener('close',()=>{version++;requestVersion++;clearTimeout(timer);if(confirmation?.open)confirmation.close();removeEventListener('staff-logout',close);modal.remove()},{once:true})
  addEventListener('staff-logout',close)
  function decline(r){
    confirmation=dialog('拒绝这次换机申请',[],'确认拒绝',async()=>{
      if(!current())throw Error('工作台登录账户已变化')
      try{
        const v=await api('/auth/device-requests/'+encodeURIComponent(r.id)+'/decline','POST',{})
        if(!current())return
        if(v.owner!==user.id || v.request!==r.id || v.state!=='declined' || !/^[1-9]\d*$/.test(v.event))throw Error('处理回执与原换机申请不同')
        status.replaceChildren(note('已拒绝本次换机 · 安全记录 #'+v.event));cursor=[];read()
      }catch(e){if(current() && [404,409].includes(e.status)){status.replaceChildren(note(e.message));read();return}throw e}
    },note((r.label || '设备名称未记录')+' · '+(r.peerIp || 'IP 未记录')+' · '+beijingTime(r.requestedAtMs)+'。确认后本次验证码将失效。'))
  }
  async function pending(){
    const tag=++requestVersion;clearTimeout(timer)
    try{
      const page=await api('/auth/device-requests')
      if(!current()||tag!==requestVersion)return
      if(page.owner!==user.id)throw Error('换机申请与工作台账户不同')
      requests.replaceChildren(el('h3',{},'待验证的换机申请'),page.items.length?table(page.items,
        [['label','申请设备',v=>v||'名称未记录'],['peerIp','连接 IP'],['requestedAtMs','申请时间',beijingTime],['expiresAtMs','有效至',beijingTime]],
        r=>button('拒绝申请',()=>decline(r),'btn small')):note('当前没有待验证的换机申请'))
    }catch(e){if(current()&&tag===requestVersion)requests.replaceChildren(note(e.message))}
    finally{if(current()&&tag===requestVersion)timer=setTimeout(pending,5000)}
  }
  async function read(){
    const tag=++version
    try{
      const edge=cursor[cursor.length-1]
      const r=await api('/auth/security'+(edge?'?before='+encodeURIComponent(edge):''))
      if(!current()||tag!==version)return
      if(r.owner!==user.id)throw Error('安全记录与工作台账户不同')
      if(r.deviceActivity)pending()
      else requests.replaceChildren()
      history.replaceChildren(el('h3',{},'安全记录'),
        note('当前设备　'+r.label+' · '+(r.deviceSignature ? '浏览器设备密钥签名' : '安装凭据')+'。服务端记录连接 IP，经网关时显示网关地址。'),
        table(r.events,[['at_ms','时间',beijingTime],['action','操作',v=>names[v]||v],['label','操作设备',(v,row)=>v+(row.connection?.thisInstallation?' · 本机':'')],
          ['connection','连接 IP',v=>v?.ip||'未记录'],['request','原申请',v=>v?[(v.label||'名称未记录'),v.peerIp||'IP 未记录',beijingTime(v.requestedAtMs)].join(' · '):'—'],['notice','安全邮件',notice]]),
        el('div',{class:'toolbar'},cursor.length?button('上一页',()=>{cursor.pop();read()},'btn small'):null,el('span',{},'第 '+(cursor.length+1)+' 页'),
          r.next?button('下一页',()=>{cursor.push(r.next);read()},'btn small'):null))
    }catch(e){if(current()&&tag===version)history.replaceChildren(note(e.message))}
  }
  read()
}
