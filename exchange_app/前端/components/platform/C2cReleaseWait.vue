<template>
  <view class="release-followup">
    <view class="row-between"><text class="strong">卖方核收进度</text><text class="small">{{ wait.active?'待核实到账':'本轮已结束' }}</text></view>
    <text v-if="wait.startedMs" class="small block">{{ wait.resumed?'恢复待核收':'进入待核收' }} · {{ stamp(wait.startedMs) }}</text>
    <text v-else class="small muted block">历史待核收订单，原付款时间未留存。</text>
    <text v-if="wait.active && wait.startedMs && now>=wait.startedMs" class="small muted block">本轮已等待 {{ releaseDuration(now-wait.startedMs) }}</text>
    <template v-if="order.role==='buyer' && wait.active">
      <button class="chip remind-seller" :disabled="busy || now<wait.nextAtMs || !!pending.length" @click="remind">提醒卖方核收</button>
      <text v-if="now<wait.nextAtMs" class="tiny muted block">{{ stamp(wait.nextAtMs) }} 后可提醒</text>
    </template>
    <C2cPending v-if="order.role==='buyer' && (pending.length || localError)" :items="pending" :error="localError" :busy="busy" :retryable="ops.canRetry"
      @check="check" @retry="retry" @abandon="abandon" />
    <view v-for="n in wait.items" :key="n.seq" class="notice-row">
      <text class="small">{{ releaseEvents[n.event] }}</text><text class="tiny muted">{{ stamp(n.atMs) }}</text>
      <text v-if="n.delivery" class="tiny muted">{{ noticeStatus(n.delivery) }}</text>
    </view>
    <view v-if="wait.next || hasPrevious" class="actions">
      <button v-if="wait.next" class="chip" :disabled="loading" @click="$emit('page',true)">更早核收通知</button>
      <button v-if="hasPrevious" class="chip" :disabled="loading" @click="$emit('page',false)">较新核收通知</button>
    </view>
  </view>
</template>
<script setup>
import { computed, inject, ref, watch, onScopeDispose } from 'vue'
import { token } from '../../services/platform.js'
import { chartDate } from '../../utils/chart.js'
import { noticeStatus } from '../../utils/c2cReview.js'
import { releaseEvents,releaseDuration } from '../../utils/c2cReleaseWait.js'
import { orderOperationsKey,usePlatformC2cOperations } from '../../services/platformC2cOperations.js'
import { useChartVisibility } from '../chart/navigation.js'
import C2cPending from './C2cPending.vue'
const p=defineProps({order:Object,loading:Boolean,hasPrevious:Boolean})
const emit=defineEmits(['page','refresh'])
const wait=computed(()=>p.order.releaseWait)
const owner=computed(()=>p.order.owner)
const ops=inject(orderOperationsKey,null) || usePlatformC2cOperations(owner)
const pending=computed(()=>ops.entries.value.filter(e=>e.action==='release_remind' && e.target===p.order.id))
const busy=ops.busy
const localError=ref('')
const now=ref(0),visible=useChartVisibility()
const clock=()=>typeof performance!=='undefined' && typeof performance.now==='function' ? performance.now() : Date.now()
let timer, received
watch(wait,()=>{received=clock()},{immediate:true,flush:'sync'})
watch([wait,visible],([w,shown])=>{
  clearInterval(timer)
  const tick=()=>{now.value=w.serverTime+Math.max(0,Math.floor(clock()-received))}
  tick()
  if(shown && w.active) timer=setInterval(tick,1000)
},{immediate:true})
watch([owner,token,()=>p.order.id],()=>{localError.value=''})
onScopeDispose(()=>clearInterval(timer))
const stamp=t=>chartDate(t,'Asia/Shanghai','MM-DD HH:mm:ss')+' 北京时间'
async function act(fn) {
  const session=token.value,id=p.order.id
  localError.value=''
  await fn()
  if(session===token.value && id===p.order.id){localError.value=ops.error.value;emit('refresh')}
}
function remind(){
  if(!wait.value.active || now.value<wait.value.nextAtMs || busy.value)return
  act(()=>ops.submit({kind:'c2c_release_remind',id:p.order.id,period:wait.value.period,previousReminder:wait.value.previousReminder}))
}
const check=e=>act(()=>ops.check(e)), retry=e=>act(()=>ops.retry(e)), abandon=e=>act(()=>ops.check(e,true))
</script>
<style scoped>
.release-followup { display:grid; gap:6px; padding:12px; border:1px solid var(--line); border-radius:8px; background:white; }
.remind-seller { margin:0; justify-self:start; }
.notice-row { display:flex; flex-wrap:wrap; justify-content:space-between; gap:3px 8px; border-top:1px solid var(--line); padding-top:6px; }
</style>
