<template>
  <view class="panel pad authenticator-settings">
    <view class="section-head"><text class="h2">{{ enabled ? '解除验证器绑定' : '绑定验证器' }}</text>
      <button class="text-btn" :disabled="busy" @click="$emit('close')">返回</button></view>
    <template v-if="setup">
      <text class="small block">在验证器中扫描二维码，或在同一部手机上手动输入设置密钥。</text>
      <image class="factor-qr" mode="aspectFit" :src="'data:image/png;base64,'+setup.qr" aria-label="验证器绑定二维码" />
      <text class="label">设置密钥</text><text selectable class="factor-key">{{ setup.setupKey }}</text>
      <text class="label section-gap">离线恢复凭据</text><text selectable class="factor-key">{{ readableRecoveryKey(setup.recoveryKey) }}</text>
      <text class="small muted block">请单独保存。丢失验证器时，可凭此恢复凭据和绑定邮箱解除绑定。</text>
      <button class="text-btn receipt-check" :aria-pressed="saved" @click="saved=!saved">{{ saved ? '☑' : '□' }} 已保存恢复凭据</button>
    </template>
    <template v-else>
      <text class="small muted block">{{ enabled ? '解除后所有登录会话会退出，提币和 C2C 交易将暂停 48 小时。' : '绑定后，登录、换机、找回密码、提币确认和 C2C 放币均需验证器动态码。' }}</text>
      <text class="label section-gap">当前密码</text><view class="field"><input v-model="password" password autocomplete="current-password" maxlength="128" /></view>
      <text class="label section-gap">绑定邮箱 · {{ email }}</text>
      <view class="field"><input v-model="mailCode" type="text" inputmode="numeric" maxlength="8" placeholder="8 位邮箱验证码" />
        <button class="text-btn factor-mail" :disabled="busy || clock < nextSend" @click="send">{{ clock < nextSend ? (nextSend-clock)+' 秒' : '发送验证码' }}</button></view>
    </template>
    <template v-if="enabled || setup">
      <text class="label section-gap">验证器动态码</text>
      <view class="field"><input v-model="otp" class="authenticator-code" type="text" inputmode="numeric" maxlength="6" autocomplete="one-time-code" placeholder="6 位动态码" /></view>
    </template>
    <text v-if="error" class="small down block section-gap" role="alert">{{ error }}</text>
    <button class="btn primary wide section-gap factor-confirm" :disabled="busy || (setup && (!saved || !validAuthenticatorCode(otp)))" @click="submit">
      {{ busy ? '正在验证…' : enabled ? '验证并解除绑定' : setup ? '确认绑定' : '获取设置密钥' }}
    </button>
  </view>
</template>
<script setup>
import { onScopeDispose, ref, watch } from 'vue'
import { request, refresh, finishAuthenticatorRemoval, token } from '../../services/platform.js'
import { validAuthenticatorCode, validAuthenticatorSetup, readableRecoveryKey } from '../../../shared/security/authenticator.js'
const p=defineProps({owner:String,email:String,enabled:Boolean})
const emit=defineEmits(['close','changed'])
const password=ref(''),mailCode=ref(''),otp=ref(''),challenge=ref(''),setup=ref(null),
  saved=ref(false),error=ref(''),busy=ref(false),clock=ref(Math.floor(Date.now()/1000)),nextSend=ref(0)
let version=0
function erase(){
  version++;password.value='';mailCode.value='';otp.value='';challenge.value='';setup.value=null;saved.value=false;error.value='';nextSend.value=0;busy.value=false
}
watch([()=>p.owner,()=>p.enabled,token],erase,{flush:'sync'})
const timer=setInterval(()=>{
  clock.value=Math.floor(Date.now()/1000)
  if(setup.value && clock.value>=setup.value.expires){erase();error.value='绑定申请已过期，请重新验证邮箱并使用新密钥。'}
},1000)
onScopeDispose(()=>{clearInterval(timer);erase()})
async function send(){
  if(busy.value || clock.value<nextSend.value)return
  const v=version
  try{
    if(!password.value)throw Error('请输入当前密码')
    busy.value=true;error.value=''
    const r=await request('/auth/challenge','POST',{purpose:p.enabled?'authenticator_remove':'authenticator_enable',email:p.email,password:password.value})
    if(v===version){challenge.value=r.challenge;mailCode.value='';nextSend.value=clock.value+(r.resendAfter || 45)}
  }catch(e){if(v===version)error.value=e.message}
  finally{if(v===version)busy.value=false}
}
async function submit(){
  if(busy.value)return
  const v=version
  try{
    busy.value=true;error.value=''
    if(setup.value){
      if(!saved.value || !validAuthenticatorCode(otp.value))throw Error('请保存恢复凭据并输入六位动态码')
      const r=await request('/auth/authenticator/enable','POST',{enrollment:setup.value.enrollment,authenticatorCode:otp.value})
      if(v!==version)return
      if(r.owner!==p.owner || r.enabled!==true)throw Error('请重新核对绑定状态')
      erase();emit('changed');await refresh(false);return
    }
    if(!password.value || !challenge.value || !/^\d{8}$/.test(mailCode.value))throw Error('请输入密码并验证绑定邮箱')
    const body={email:p.email,password:password.value,challenge:challenge.value,code:mailCode.value}
    if(p.enabled){
      if(!validAuthenticatorCode(otp.value))throw Error('请输入六位动态码')
      await finishAuthenticatorRemoval('remove',{...body,authenticatorCode:otp.value});return
    }
    const r=await request('/auth/authenticator/setup','POST',body)
    if(v!==version)return
    if(!validAuthenticatorSetup(r,p.owner))throw Error('绑定资料无效，请重新获取')
    setup.value=r;password.value='';mailCode.value='';otp.value=''
  }catch(e){if(v===version)error.value=e.message}
  finally{if(v===version)busy.value=false}
}
</script>
<style scoped>
.factor-qr {display:block;width:174px;height:174px;margin:12px auto}
.factor-key {display:block;user-select:all;overflow-wrap:anywhere;font-family:monospace;font-size:14px;letter-spacing:.5px;margin:4px 0}
.receipt-check {padding:8px 0}
</style>
