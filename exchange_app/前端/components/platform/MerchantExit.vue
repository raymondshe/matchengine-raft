<template>
  <view v-if="canRequest || last || pending.length || message" class="merchant-exit">
    <view v-if="last" class="exit-receipt">
      <view class="row-between"><text class="strong">最近退保记录</text><text class="small">{{ exitLabel(last) }}</text></view>
      <view class="row-between"><text>申请时保证金</text><text>{{ last.bondAtRequest }} USDT</text></view>
      <view class="row-between"><text>已退广告库存</text><text>{{ last.inventoryReleased }} USDT</text></view>
      <view v-if="last.status==='done'" class="row-between"><text>实退保证金</text><text class="strong">{{ last.returned }} USDT</text></view>
      <view v-else class="row-between"><text>仍锁定保证金</text><text>{{ bond.posted }} USDT</text></view>
      <text class="small muted block">已处理 {{ last.closedAds }} 条广告 · {{ when(last.requestedMs/1000) }}</text>
      <text v-if="last.earliestRefundMs>last.requestedMs" class="small block">最早退款 {{ refundTime(last.earliestRefundMs) }} 北京时间</text>
      <text v-if="last.hold" class="small block">{{ last.hold==='window' ? '到期后自动核对退款。' : exitHolds[last.hold]+'，处理完成后自动核算退款。' }}</text>
      <text class="tiny muted block" selectable>退保单号 {{ last.reference }}</text>
    </view>
    <view v-if="canRequest && (bond.openOrders || bond.openAfterSales || bond.reserved!=='0')" class="small muted block">
      <text v-if="bond.openOrders">待结订单 {{ bond.openOrders }} 笔。</text><text v-if="bond.openAfterSales">待结售后 {{ bond.openAfterSales }} 笔。</text>
      <text v-if="bond.reserved!=='0'">待复核赔付 {{ bond.reserved }} USDT。</text>结清后可申请退保。
    </view>
    <view v-for="op in pending" :key="op" class="summary-box">
      <text class="small block">退保提交结果待核对</text>
      <button class="text-btn" :disabled="busy" @click="recover(op,false)">查询原退保申请</button>
      <button class="text-btn" :disabled="busy" @click="recover(op,true)">结束未提交申请</button>
    </view>
    <text v-if="message" class="small block" role="status">{{ message }}</text>
    <view class="actions">
      <button v-if="canRequest" class="btn outline" :disabled="blocked" @click="openForm">{{ applicant?'撤回申请':'退出 U 商' }}</button>
      <button v-if="last" class="text-btn" @click="mode='history'">退保记录</button>
    </view>
    <Sheet v-if="mode==='request'" :title="applicant?'撤回商家申请':'退出 U 商'" @close="close">
      <view class="exit-form">
        <view class="row-between"><text>已锁定保证金</text><text class="strong">{{ confirmation?.posted }} USDT</text></view>
        <text class="screen-note">提交后立即停止接单。广告库存逐笔退回资金账户，保证金在下架完成并核对账户和售后状态后结算。</text>
        <text v-if="confirmation?.refundHoldSeconds && confirmation.posted!=='0'" class="screen-note">保证金自申请起保留 {{ holdDuration(confirmation.refundHoldSeconds) }}，用于处理在此期间收到的售后。</text>
        <text class="label">退出原因</text>
        <view class="field"><textarea v-model="reason" maxlength="240" aria-label="退出原因" placeholder="填写本次退出的原因" :disabled="busy" /></view>
        <text v-if="error" class="small warning-text" role="alert">{{ error }}</text>
        <button class="btn primary wide" :disabled="blocked || !reason.trim()" @click="submit">{{ applicant?'确认撤回':'确认退出并退回保证金' }}</button>
      </view>
    </Sheet>
    <Sheet v-if="mode==='history'" title="退保记录" @close="close">
      <view v-for="entry in items" :key="entry.reference" class="exit-receipt">
        <view class="row-between"><text class="strong">{{ exitLabel(entry) }}</text><text>{{ when(entry.requestedMs/1000) }}</text></view>
        <text class="small block">申请时 {{ entry.bondAtRequest }} USDT · 已退库存 {{ entry.inventoryReleased }} USDT</text>
        <text class="small block">{{ entry.status==='done' ? '实退保证金 '+entry.returned+' USDT' : exitHolds[entry.hold] || '广告清算中' }} · 已处理 {{ entry.closedAds }} 条</text>
        <text v-if="entry.reason" class="small muted block">申请原因 {{ entry.reason }}</text>
        <text v-if="entry.earliestRefundMs>entry.requestedMs" class="small muted block">最早退款 {{ refundTime(entry.earliestRefundMs) }} 北京时间</text>
        <text v-if="entry.finishedMs" class="small muted block">完成于 {{ when(entry.finishedMs/1000) }}</text>
        <text class="tiny muted block" selectable>{{ entry.reference }}</text>
      </view>
      <text v-if="historyError || !items.length" class="small block">{{ historyError || (reading?'正在读取…':'暂无退保记录') }}</text>
      <view class="actions"><button v-if="trail.length" class="chip" @click="back">上一页</button><button v-if="next" class="chip" @click="forward">下一页</button>
        <button class="text-btn" @click="read">刷新记录</button></view>
    </Sheet>
  </view>
</template>
<script setup>
import {computed,ref,shallowRef,watch,onScopeDispose} from 'vue'
import Sheet from '../Sheet.vue'
import {useChartVisibility} from '../chart/navigation.js'
import {useExitPages} from '../../services/exitPages.js'
import {request,token,newKey,when,platformApiOrigin} from '../../services/platform.js'
import {exitBody,exitHolds,exitLabel,holdDuration,latestExit,validExit} from '../../utils/merchantExit.js'
import {chartDate} from '../../utils/chart.js'
const p=defineProps({owner:String,merchant:String,bond:Object,frozen:Boolean})
const emit=defineEmits(['updated'])
const mode=ref(''),reason=ref(''),error=ref(''),message=ref(''),busy=ref(false),pending=shallowRef([])
const confirmation=shallowRef(null)
const visible=useChartVisibility(),received=shallowRef(null)
const last=computed(()=>latestExit(p.bond?.exit,received.value))
const applicant=computed(()=>p.merchant==='pending')
const canRequest=computed(()=>(applicant.value || p.merchant==='approved') && (!last.value || last.value.status==='done'))
const blocked=computed(()=>busy.value || !!pending.value.length || p.frozen || p.bond?.adCleanupPending ||
  p.bond?.openOrders>0 || p.bond?.openAfterSales>0 || p.bond?.reserved!=='0')
const historyPath=computed(()=>visible.value && p.owner && mode.value==='history' ? '/c2c/merchant/exits' : '')
const {items,trail,next,busy:reading,error:historyError,read,forward,back}=useExitPages(historyPath,{
  token,request,interval:4500,validate:r=>r.owner===p.owner && r.items.every(v=>validExit(v,p.owner))
})
let generation=0
const prefix=()=> 'exchange.c2c.exit.v1.'+platformApiOrigin+'.'+p.owner+'.'
function loadPending(){
  if(!p.owner || !token.value){pending.value=[];return}
  const key=prefix()
  pending.value=(uni.getStorageInfoSync().keys || []).filter(k=>k.startsWith(key)).map(k=>k.slice(key.length))
}
function close(){if(!busy.value){mode.value='';reason.value='';error.value='';confirmation.value=null}}
const refundTime=ms=>chartDate(ms,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss')
function openForm(){close();confirmation.value={posted:p.bond.posted,exit:p.bond.exit,refundHoldSeconds:p.bond.refundHoldSeconds};message.value='';mode.value='request'}
function accepted(entry){received.value=entry;message.value='';emit('updated')}
async function submit(){
  if(blocked.value)return
  let body
  try {body=exitBody(confirmation.value,reason.value)}catch(e){error.value=e.message;return}
  const epoch=generation,nonce=newKey(),key=prefix()+nonce
  busy.value=true;error.value=''
  try{
    uni.setStorageSync(key,true);loadPending()
    const entry=await request('/command','POST',body,nonce)
    if(epoch!==generation)return
    if(!validExit(entry,p.owner))throw Error('退保回执与账户不符')
    uni.removeStorageSync(key);busy.value=false;close();accepted(entry)
  }catch(e){
    if(e.status>=400 && e.status<500)uni.removeStorageSync(key)
    if(epoch!==generation)return
    if(!e.status || e.status>=500){busy.value=false;close();message.value='提交结果待核对，可查询原退保申请。'}
    else if(e.status===409){busy.value=false;close();message.value=e.message+'，请重新打开退保确认页。';emit('updated')}
    else{error.value=e.message;emit('updated')}
  }finally{if(epoch===generation){busy.value=false;loadPending()}}
}
async function recover(nonce,end){
  if(busy.value)return
  const epoch=generation,key=prefix()+nonce
  busy.value=true
  try{
    const r=await request('/c2c/merchant/exits/receipt','POST',{end},nonce)
    if(epoch!==generation)return
    if(r.owner!==p.owner || r.nonce!==nonce)throw Error('退保回执与当前账户不符')
    if(r.status==='unknown'){message.value='服务尚未确认，可稍后查询或结束未提交申请。';return}
    if(r.status==='posted' && validExit(r.entry,p.owner))accepted(r.entry)
    else if(r.status==='ended')message.value='已结束未提交的退保申请'
    else throw Error('退保回执无效')
    uni.removeStorageSync(key);loadPending()
  }catch(e){if(epoch===generation)message.value=e.message}
  finally{if(epoch===generation)busy.value=false}
}
watch([()=>p.owner,token,visible],()=>{generation++;busy.value=false;close();received.value=null;message.value='';loadPending()},{immediate:true,flush:'sync'})
onScopeDispose(()=>{generation++})
</script>
<style scoped>
.merchant-exit { display:grid; gap:10px; margin:12px 0; }
.exit-form,.exit-receipt { display:grid; gap:8px; min-width:0; }
.exit-receipt { padding:12px; border:1px solid var(--line); border-radius:9px; margin:6px 0; }
.exit-form textarea { width:100%; min-height:64px; height:72px; font-size:14px; padding:8px 0; }
.actions { display:flex; flex-wrap:wrap; align-items:center; gap:8px; }
</style>
