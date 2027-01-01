<template>
  <view class="panel pad device-requests">
    <view class="section-head"><text class="h3">待验证的换机申请</text><button class="text-btn" :disabled="loading || submitting" @click="read">刷新申请</button></view>
    <text v-if="error" class="warning-text block" role="alert">{{ error }}</text>
    <text v-if="checked && !error && !items.length" class="small muted block">当前没有待验证的换机申请</text>
    <text v-if="!checked && loading" class="small muted block">正在读取换机申请…</text>
    <view v-for="r in items" :key="r.id" class="list-row device-request-row">
      <view><text class="strong block">{{ r.label || '设备名称未记录' }}</text>
        <text class="small muted block" selectable>连接 IP　{{ r.peerIp || '未记录' }}</text>
        <text class="tiny muted block">申请于 {{ date(r.requestedAtMs) }} · 有效至 {{ date(r.expiresAtMs) }}</text></view>
      <button class="chip decline-device" :disabled="submitting" @click="review(r)">拒绝申请</button>
    </view>
    <text v-if="result" class="small block" role="status">{{ result }}</text>
    <Sheet v-if="selected" title="拒绝这次换机申请" @close="close">
      <view class="stack device-request-review"><text class="strong">{{ selected.label || '设备名称未记录' }}</text>
        <text class="small block" selectable>申请连接 IP　{{ selected.peerIp || '未记录' }}</text>
        <text class="small block">申请时间　{{ date(selected.requestedAtMs) }} 北京时间</text>
        <text class="small muted block">确认后，这一次申请的邮箱验证码立即失效。当前设备继续登录。</text>
        <text v-if="failure" class="warning-text block" role="alert">{{ failure }}</text>
        <button class="btn primary wide" :disabled="submitting" @click="decline">{{ submitting?'正在处理…':failure?'再次核对拒绝结果':'确认拒绝本次换机' }}</button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import {ref,shallowRef,watch,onScopeDispose} from 'vue'
import Sheet from '../Sheet.vue'
import {useChartVisibility} from '../chart/navigation.js'
import {request,token} from '../../services/platform.js'
import {chartDate} from '../../utils/chart.js'
import {deviceRequestPage,validDeviceDecline} from '../../utils/deviceActivity.js'
const p=defineProps({owner:String}),emit=defineEmits(['changed']),visible=useChartVisibility()
const items=shallowRef([]),selected=shallowRef(null),loading=ref(false),submitting=ref(false),checked=ref(false)
const error=ref(''),failure=ref(''),result=ref('')
const date=t=>chartDate(t,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss')
let scope=0,version=0,timer
async function read(){
  const v=++version
  clearTimeout(timer)
  if(!p.owner || !token.value || !visible.value)return
  loading.value=true
  try{
    const response=await request('/auth/device-requests')
    if(v!==version)return
    items.value=deviceRequestPage(response,p.owner);checked.value=true;error.value=''
  }catch(e){if(v===version){items.value=[];error.value=e.message}}
  finally{if(v===version){loading.value=false;timer=setTimeout(read,5000)}}
}
function review(item){failure.value='';result.value='';selected.value=item}
function close(){if(!submitting.value)selected.value=null}
async function decline(){
  const item=selected.value, tag=scope, owner=p.owner
  if(!item || submitting.value)return
  submitting.value=true;failure.value=''
  try{
    const receipt=await request('/auth/device-requests/'+item.id+'/decline','POST',{})
    if(tag!==scope)return
    if(!validDeviceDecline(receipt,owner,item))throw Error('换机处理回执与原申请不同，请重新核对')
    selected.value=null;result.value='已拒绝本次换机 · 安全记录 #'+receipt.event
    emit('changed');read()
  }catch(e){
    if(tag!==scope)return
    if([404,409].includes(e.status)){selected.value=null;result.value=e.message;emit('changed');read()}
    else failure.value=e.message
  }finally{if(tag===scope)submitting.value=false}
}
watch([()=>p.owner,token,visible],()=>{
  scope++;version++;clearTimeout(timer);items.value=[];selected.value=null;checked.value=false;loading.value=false;submitting.value=false
  result.value='';error.value='';failure.value='';read()
},{immediate:true,flush:'sync'})
onScopeDispose(()=>{scope++;version++;clearTimeout(timer)})
</script>
<style scoped>
.device-request-row{gap:12px;align-items:flex-start}.device-request-row>view{min-width:0;overflow-wrap:anywhere}.decline-device{flex:none}
</style>
