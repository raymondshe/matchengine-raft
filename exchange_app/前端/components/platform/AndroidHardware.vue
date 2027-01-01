<template>
  <view class="panel pad hardware-panel">
    <view class="section-head"><text class="h2">Android 硬件签名</text><text class="small" :class="{up:binding.state==='verified'}">{{label}}</text></view>
    <template v-if="binding.keyHash">
      <view class="list-row"><text>设备安全级别</text><text>{{binding.level}}</text></view>
      <view class="list-row"><text>应用身份</text><text>{{binding.debug?'HBuilderX 调试签名':'平台发行签名'}}</text></view>
      <view class="list-row"><text>核验时的启动状态</text><text>已锁定并通过验证</text></view>
      <view v-if="binding.activated" class="list-row"><text>硬件绑定时间</text><text>{{date(binding.activated)}}</text></view>
      <view v-if="binding.statusChecked" class="list-row"><text>证书状态核对</text><text>{{date(binding.statusChecked)}}</text></view>
    </template>
    <text class="small muted block">{{message}}</text>
    <text v-if="error" class="small warning-text block">{{error}}</text>
    <template v-if="pending?.challenge">
      <view class="mail-code"><input v-model="code" type="number" maxlength="8" placeholder="8 位邮箱验证码" :disabled="busy" /><button class="text-btn" :disabled="busy" @click="send(false)">重发验证码</button></view>
      <button class="btn primary" :disabled="busy || !/^\d{8}$/.test(code)" @click="confirm">确认启用硬件签名</button>
      <button class="text-btn" :disabled="busy" @click="send(true)">重新生成证明</button>
    </template>
    <button v-else-if="binding.state!=='unconfigured'" class="btn outline hardware-start" :disabled="busy" @click="send(true)">{{busy?'正在核验…':binding.keyHash?'重新核验硬件密钥':'核验并启用'}}</button>
  </view>
</template>
<script setup>
import { computed, ref, watch, onBeforeUnmount } from 'vue'
import { request, profile, token, platformApiOrigin } from '../../services/platform.js'
import { acceptHardware, beginHardware, hardwareConfirmation, hardwareMail, hardwareOffer, pendingHardware } from '../../services/androidKeyStore.js'
import { chartDate } from '../../utils/chart.js'
const p=defineProps({owner:String,binding:Object}),emit=defineEmits(['changed'])
const pending=ref(null),busy=ref(false),error=ref(''),code=ref('')
const labels={available:'未启用',unconfigured:'待配置',verified:'已启用',revoked:'证书已撤销',expired:'证书已过期',policy:'签名配置已变化',unavailable:'待核对证书状态'}
const label=computed(()=>labels[p.binding.state] || '待核验')
const message=computed(()=>{
  if(p.binding.state==='unconfigured') return '此服务正在等待平台发行包名和签名证书。'
  if(p.binding.state==='unavailable') return '证书状态服务暂不可用，请稍后刷新。'
  if(p.binding.state==='verified') return '本机已启用双重签名。资金操作需要当前登录设备和已核验的硬件密钥共同签名。'
  if(p.binding.keyHash) return '请重新核验设备并通过邮箱确认，恢复硬件签名交易。'
  return '平台将核验此设备的证书、启动状态及应用签名。邮箱确认后，本机的账户请求将增加硬件签名。'
})
const date=t=>chartDate(Number(t)*1000,'Asia/Shanghai','YYYY-MM-DD HH:mm')
let epoch=0
function readLocal(){
  acceptHardware(platformApiOrigin,p.binding?.keyHash)
  pending.value=pendingHardware(platformApiOrigin,p.owner)
  if(pending.value?.expires<=Date.now()/1000)pending.value=null
}
watch([()=>p.owner,token],()=>{epoch++;code.value='';error.value='';busy.value=false;pending.value=null}, {immediate:true})
watch([()=>p.owner,()=>p.binding],()=>{try{readLocal()}catch(e){error.value=e.message}}, {immediate:true})
onBeforeUnmount(()=>{epoch++})
function live(turn,owner){return turn===epoch && owner===p.owner && owner===profile.value?.user?.id && !!token.value}
async function send(fresh){
  if(busy.value)return
  const turn=++epoch,owner=p.owner
  busy.value=true;error.value=''
  try{
    if(fresh || !pendingHardware(platformApiOrigin,owner)){
      const challenge=await request('/auth/android-attestation/challenge','POST',{})
      if(!live(turn,owner))return
      beginHardware(platformApiOrigin,owner,challenge)
      code.value='';readLocal()
    }
    const proof=hardwareOffer(platformApiOrigin,owner)
    const mail=await request('/auth/android-attestation/email','POST',proof)
    if(!live(turn,owner))return
    hardwareMail(platformApiOrigin,owner,proof.nonce,mail);readLocal()
  }catch(e){if(live(turn,owner))error.value=e.message || '硬件验证失败'}
  finally{if(live(turn,owner))busy.value=false}
}
async function confirm(){
  if(busy.value)return
  const turn=++epoch,owner=p.owner
  busy.value=true;error.value=''
  try{
    const r=await request('/auth/android-attestation/confirm','POST',hardwareConfirmation(platformApiOrigin,owner,code.value))
    if(!live(turn,owner))return
    if(r.keyHash!==pendingHardware(platformApiOrigin,owner)?.keyHash)throw Error('硬件签名回执与本机密钥不符')
    acceptHardware(platformApiOrigin,r.keyHash);pending.value=null;code.value='';emit('changed')
  }catch(e){if(live(turn,owner))error.value=e.message || '硬件绑定未完成'}
  finally{if(live(turn,owner))busy.value=false}
}
</script>
<style scoped>
.hardware-panel{display:grid;gap:7px}.hardware-panel .section-head{margin:0}.hardware-panel .list-row{padding:6px 0;min-height:0}.mail-code{display:flex;align-items:center;gap:8px}.mail-code input{flex:1;min-width:0;background:#f5f6f7;border-radius:5px;padding:9px}.hardware-start{justify-self:start}
</style>
