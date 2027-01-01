<template>
  <view class="futures-fee-receipt">
    <button class="text-btn" :aria-expanded="shown" :disabled="busy" @click="toggle">{{shown?'收起资金流水':'查看合约资金流水'}}</button>
    <view v-if="shown" class="fee-movements">
      <text v-if="busy" class="small muted">正在核对流水</text>
      <text v-else-if="error" class="small down">{{error}}</text>
      <template v-else-if="receipt">
        <text v-if="receipt.discount.bnbRate!=='0'" class="tiny muted">折算参考　1 BNB = {{receipt.discount.bnbRate}} USDT</text>
        <text v-if="!receipt.movements.length" class="small muted">本笔成交未产生手续费扣款</text>
        <view v-for="m in receipt.movements" :key="m.seq" class="movement">
          <view class="section-head"><text>{{m.kind}}</text><text class="numeric">{{m.freeDelta}} {{m.asset}}</text></view>
          <text class="tiny muted">流水 #{{m.seq}} · 可用 {{m.balance.freeBefore}} → {{m.balance.freeAfter}}</text>
        </view>
        <view class="section-head links"><button class="text-btn" @click="livePage('fillChart',{order,fill,zone:'Beijing'})">成交明细与 K 线</button>
          <button class="text-btn" @click="contactReceipt({type:'order',id:order})">咨询这笔委托</button></view>
      </template>
    </view>
  </view>
</template>
<script setup>
import {ref, watch, onBeforeUnmount} from 'vue'
import {profile, token, request, livePage, contactReceipt} from '../../services/platform.js'
import {validFuturesFeeReceipt} from '../../utils/tradeFees.js'
const props=defineProps({order:String,fill:String})
const shown=ref(false),busy=ref(false),receipt=ref(null),error=ref('')
let version=0
function reset(){version++;shown.value=false;busy.value=false;error.value='';receipt.value=null}
watch([()=>props.order,()=>props.fill,token,()=>profile.value?.user?.id],reset)
onBeforeUnmount(reset)
async function toggle(){
  if(shown.value){reset();return}
  const turn=++version, {order,fill}=props
  shown.value=true;busy.value=true;error.value=''
  try{
    const data=await request('/fees/bnb/futures/receipt?order='+encodeURIComponent(order)+'&fill='+encodeURIComponent(fill))
    if(turn!==version)return
    if(!validFuturesFeeReceipt(data,order,fill))throw Error('合约手续费与钱包流水不一致，请刷新')
    receipt.value=data
  } catch(e){if(turn===version)error.value=e.message}
  finally{if(turn===version)busy.value=false}
}
</script>
<style scoped>
.fee-movements{background:#f7f8fa;padding:8px 10px;border-radius:6px}.movement{padding:4px 0}.movement .section-head,.links{margin:0;gap:8px}.movement{font-size:12px}.links{margin-top:4px}
</style>
