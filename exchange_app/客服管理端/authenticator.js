import { api, session, setToken } from './api.js'
import { el, button, note, feedback } from './ui.js'
import { validAuthenticatorCode, validAuthenticatorSetup, readableRecoveryKey, revokeAuthenticator } from '/shared/security/authenticator.js'

export function authenticatorDialog(user,onLogout) {
  const owner=session(), modal=el('dialog',{class:'password-dialog','aria-label':'验证器'}),
    body=el('div',{class:'stack'}), status=el('div',{role:'status',class:'bad'}),
    pw=el('input',{type:'password',autocomplete:'current-password',maxlength:128}),
    mail=el('input',{inputmode:'numeric',maxlength:8,autocomplete:'one-time-code'}),
    code=el('input',{inputmode:'numeric',maxlength:6,autocomplete:'one-time-code'}),
    saved=el('input',{type:'checkbox'}), field=(title,node)=>el('label',{class:'field'},title,node)
  let enabled=false, setup=null, challenge='', busy=false, retry=0
  const current=()=>modal.open && session()===owner, close=()=>modal.close()
  const send=button('发送验证码',()=>run(async()=>{
    if(!pw.value)throw Error('请输入当前密码')
    const r=await api('/auth/challenge','POST',{email:user.login,password:pw.value,purpose:enabled?'authenticator_remove':'authenticator_enable'})
    if(current()){challenge=r.challenge;retry=Date.now()+r.resendAfter*1000;mail.value='';status.textContent='验证码已发送到绑定邮箱。'}
  }))
  const submit=button('获取设置密钥',()=>run(async()=>{
    if(setup){
      if(!saved.checked || !validAuthenticatorCode(code.value))throw Error('请保存恢复凭据并输入六位动态码')
      const r=await api('/auth/authenticator/enable','POST',{enrollment:setup.enrollment,authenticatorCode:code.value})
      if(!current())return
      if(r.owner!==user.id || r.enabled!==true)throw Error('请重新查询绑定状态')
      close();feedback('验证器已绑定');return
    }
    if(!pw.value || !challenge || !/^\d{8}$/.test(mail.value))throw Error('请核对当前密码和本次邮箱验证码')
    const input={email:user.login,password:pw.value,code:mail.value,challenge}
    if(enabled){
      if(!validAuthenticatorCode(code.value))throw Error('请输入六位动态码')
      const r=await revokeAuthenticator('remove',{...input,authenticatorCode:code.value},(path,body)=>api(path,'POST',body))
      if(!current())return
      if(r.owner!==user.id || r.enabled!==false)throw Error('请重新查询验证器状态')
      close();await setToken('');onLogout();feedback('验证器已解除，请重新登录');return
    }
    const r=await api('/auth/authenticator/setup','POST',input)
    if(!current())return
    if(!validAuthenticatorSetup(r,user.id))throw Error('绑定资料无效，请重新获取')
    setup=r;pw.value=mail.value=code.value='';saved.checked=false;render()
  }),'btn primary')
  function tick(){
    if(!current())return
    if(setup && setup.expires*1000<=Date.now()){setup=null;challenge='';code.value='';render();status.textContent='绑定申请已过期，请重新验证邮箱。'}
    const left=Math.max(0,Math.ceil((retry-Date.now())/1000))
    send.disabled=busy||left>0;send.textContent=left?left+' 秒后重发':'发送验证码';submit.disabled=busy
  }
  async function run(action){
    if(busy||!current())return
    try{busy=true;status.textContent='';tick();await action()}
    catch(e){if(current())status.textContent=e.message}
    finally{busy=false;tick()}
  }
  function render(){
    const contents=setup?[
      note('扫描二维码，或在验证器中手动输入设置密钥。'),el('img',{class:'authenticator-qr',alt:'验证器绑定二维码',src:'data:image/png;base64,'+setup.qr}),
      field('设置密钥',el('code',{},setup.setupKey)),field('离线恢复凭据',el('code',{},readableRecoveryKey(setup.recoveryKey))),
      el('label',{},saved,' 已单独保存恢复凭据')
    ]:[note(enabled?'解除后所有登录会话将退出，提币和 C2C 交易暂停 48 小时。':'验证器使用每 30 秒刷新的六位动态码。'),
      field('当前密码',pw),field('绑定邮箱 '+user.login,mail),send]
    submit.textContent=enabled?'验证并解除绑定':setup?'确认绑定':'获取设置密钥'
    body.replaceChildren(...contents,...(setup||enabled?[field('验证器动态码',code)]:[]),status,el('div',{class:'row'},button('返回',close),submit));tick()
  }
  const timer=setInterval(tick,500)
  modal.addEventListener('close',()=>{clearInterval(timer);removeEventListener('staff-logout',close);setup=null;pw.value=mail.value=code.value='';modal.replaceChildren();modal.remove()},{once:true})
  addEventListener('staff-logout',close)
  modal.append(el('h2',{},'验证器'),body);body.append(status,button('返回',close));document.body.append(modal);modal.showModal()
  run(async()=>{const r=await api('/auth/security');if(current()){if(r.owner!==user.id || !r.authenticator)throw Error('无法读取当前账户验证器状态');enabled=r.authenticator.enabled;render()}})
}
