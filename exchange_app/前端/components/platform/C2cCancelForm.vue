<template>
  <view class="cancel-form">
    <text class="h3">{{ order.quantity }} USDT · ¥{{ num(order.fiat) }}</text>
    <text v-if="error" class="down small" role="alert">{{ error }}</text>
    <template v-if="quote">
      <text class="label">取消原因</text>
      <view class="choices"><button v-for="(label,code) in cancelReasons" :key="code" :class="['chip',{on:reason===code}]" @click="choose(code)">{{ label }}</button></view>
      <text v-if="outcome" class="small">{{ description }}</text>
      <text v-if="quote.taker" class="tiny muted">今日主动买单累计因买方取消或到期 {{ quote.quota.buyer }} 次，因卖方原因结单 {{ quote.quota.seller }} 次。任一类满 {{ quote.quota.limit }} 次，须等到北京时间 08:00 的下一次重置才能再主动下单。</text>
      <button class="chip unpaid-check" :class="{on:unpaid}" :aria-pressed="unpaid" @click="unpaid=!unpaid">{{ unpaid ? '✓ ' : '' }}我确认本单尚未付款</button>
      <button class="btn primary wide" :disabled="working || loading || !outcome || !unpaid || expired" @click="confirm">{{ outcome==='waiting'?'提交卖方确认':'确认取消订单' }}</button>
      <text v-if="expired" class="small down">付款期限已到，请刷新订单。</text>
    </template>
    <button class="text-btn" :disabled="working || loading" @click="read">{{ loading?'正在核对…':'刷新取消条件' }}</button>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { request, token } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import { cancelReasons, validCancelQuote, cancelOutcome } from '../../utils/c2cCancellation.js'
import { num } from '../../utils/format.js'
const p=defineProps({order:Object, owner:String, working:Boolean})
const emit=defineEmits(['confirm'])
const quote=shallowRef(null), reason=ref(''), unpaid=ref(false), error=ref(''), loading=ref(false), expired=ref(false)
const visible=useChartVisibility()
const outcome=computed(()=>cancelOutcome(reason.value,quote.value))
const description=computed(()=>outcome.value==='waiting'
  ? 'USDT 继续托管。卖方有 '+quote.value.responseMs/60000+' 分钟核对，卖方同意或到期未回应后取消。'
  : outcome.value==='unanswered'?'订单聊天中，买方留言已满 15 分钟，卖方仍未回复。确认后按卖方原因取消。':'确认后取消订单，托管款退回卖方资金账户或卖出广告库存。')
let version=0,timer
function choose(code){if(reason.value!==code){reason.value=code;unpaid.value=false}}
async function read(){
  const n=++version;clearTimeout(timer);quote.value=null;error.value='';unpaid.value=false;expired.value=false;loading.value=false
  if(!visible.value||!token.value||!p.owner||!p.order?.id)return
  loading.value=true
  try{
    const r=await request('/c2c/orders/'+encodeURIComponent(p.order.id)+'/cancel-quote')
    if(n!==version)return
    if(!validCancelQuote(r,p.owner,p.order))throw Error('取消条件与当前账户或订单不符')
    quote.value=r;timer=setTimeout(()=>{expired.value=true},Math.max(0,r.deadline-r.serverTime))
  }catch(e){if(n===version)error.value=e.message}finally{if(n===version)loading.value=false}
}
function confirm(){
  if(quote.value && unpaid.value && outcome.value && !expired.value && !p.working)
    emit('confirm',{cancelReason:reason.value,expectedOutcome:outcome.value,unpaid:true})
}
watch([visible,token,()=>p.owner,()=>p.order?.id],read,{immediate:true,flush:'sync'})
onScopeDispose(()=>{version++;clearTimeout(timer)})
</script>
<style scoped>
.cancel-form{display:grid;gap:12px}.choices{display:flex;gap:6px;flex-wrap:wrap}.cancel-form .on{background:#fff1bd;color:#654a15}
.unpaid-check,.cancel-form .text-btn{justify-self:start}
</style>
