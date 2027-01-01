<template>
  <view class="settings">
    <view class="panel pad">
      <view class="fee-head">
        <view><text class="h2 block">使用 BNB 支付手续费</text><text class="small muted">现货及逐仓交易 · 费率优惠 25%</text></view>
        <button class="fee-switch" :class="{on:setting?.enabled}" role="switch" :aria-checked="!!setting?.enabled"
          :aria-label="setting?.enabled?'关闭 BNB 抵扣':'开启 BNB 抵扣'" :disabled="busy || !setting" @click="toggle(false)"><view /></button>
      </view>
      <view class="list-row"><view><text class="block">现货可用 BNB</text><button class="text-btn bnb-small" @click="livePage('small')">小额兑换为 BNB ›</button></view><text class="numeric strong">{{ setting?.availableBnb ?? '—' }}</text></view>
      <text class="small muted block">按每笔成交时的设置结算。现货直接扣 BNB。逐仓先收原币，再从现货扣 BNB 并将原手续费退回逐仓账户，结算期限为 48 小时。</text>
      <text class="small muted block note">按成交前 90 秒内最多 12 次已接收的市场报价均价折算。余额不足或缺少有效行情时按原币收取。</text>
    </view>
    <view v-if="setting?.futures" class="panel pad futures-setting">
      <view class="fee-head"><view><text class="h2 block">U 本位合约手续费</text><text class="small muted">使用合约 BNB 享 10% 优惠</text></view>
        <button class="fee-switch" :class="{on:setting.futures.enabled}" role="switch" aria-label="合约 BNB 手续费抵扣" :aria-checked="String(setting.futures.enabled)" :disabled="busy" @click="toggle(true)"><view /></button></view>
      <view class="list-row"><text>合约可用 BNB</text><text class="numeric strong">{{setting.futures.availableBnb}}</text></view>
      <view class="section-head"><text class="small muted">BNB 仅用于成交手续费。余额不足时按 USDT 收费。</text>
        <button class="text-btn" @click="livePage('funds',{mode:'transfer',from:'spot',to:'futures',asset:'BNB'})">划转 BNB</button></view>
    </view>
    <view class="panel pad">
      <view class="section-head"><text class="h2">抵扣记录</text><button class="text-btn small" @click="livePage('feeCosts')">手续费账单 ›</button><button class="text-btn" :disabled="busy" @click="read()">刷新</button></view>
      <text v-if="error" class="small down block">{{ error }}</text>
      <text v-if="!rows.length && !error" class="small muted">{{ busy?'正在读取…':'暂无开启抵扣后的收费成交' }}</text>
      <view v-for="r in rows" :key="r.id" class="fee-row">
        <view class="section-head"><text class="strong">{{r.symbol}}/USDT · {{accountSide(r.side,r.intent,r.wallet)}}</text>
          <text class="small" :class="{up:r.discount.state==='applied'}">{{states[r.discount.state]}}</text></view>
        <text class="small block">{{bnbFeeNote(r.discount)}}</text>
        <text class="tiny muted">{{stamp(r.discount.atMs)}} · {{r.wallet==='futures'?'U 本位合约':r.wallet==='spot'?'现货':'逐仓'}} · 成交 #{{r.fill}}</text>
        <FuturesFeeReceipt v-if="r.wallet==='futures'" :order="r.order" :fill="r.fill"/>
        <SpotDelivery v-else :order="r.order" :fill="r.fill" />
      </view>
      <button v-if="next" class="text-btn" :disabled="busy" @click="read(next)">查看更早记录</button>
    </view>
  </view>
</template>
<script setup>
import {onBeforeUnmount,ref,watch} from 'vue'
import {command,profile,refresh,request,token,livePage} from '../../services/platform.js'
import {bnbFeeNote,validBnbDiscount} from '../../utils/tradeFees.js'
import {stamp} from '../../utils/format.js'
import {accountSide} from '../../utils/accountChart.js'
import SpotDelivery from './SpotDelivery.vue'
import FuturesFeeReceipt from './FuturesFeeReceipt.vue'

const states={applied:'已抵扣',pending:'待结算',standard:'原币支付'}
const rows=ref([]),next=ref(null),setting=ref(null),error=ref(''),busy=ref(false)
let epoch=0, timer
onBeforeUnmount(()=>{epoch++;clearTimeout(timer)})
function checkPage(r,owner) {
  if(r.owner!==owner || typeof r.enabled!=='boolean' || typeof r.revision!=='string' || !Array.isArray(r.items) ||
      !r.items.every(i=>/^[1-9]\d*$/.test(i.id) && i.order && i.fill && validBnbDiscount(i.discount)))throw Error('手续费凭证核对失败，请刷新')
}
function followPending(turn,owner) {
  clearTimeout(timer)
  const row=rows.value.find(i=>i.discount.state==='pending')
  if(!row || turn!==epoch)return
  timer=setTimeout(async()=>{
    try {
      const before=(BigInt(row.id)+1n).toString()
      const r=await request('/fees/bnb?before='+encodeURIComponent(before))
      if(turn!==epoch || owner!==profile.value?.user?.id)return
      checkPage(r,owner)
      const byId=new Map(r.items.map(i=>[i.id,i]))
      rows.value=rows.value.map(i=>byId.get(i.id) || i)
      setting.value=r
      followPending(turn,owner)
    }catch(e){if(turn===epoch)error.value=e.message || '抵扣记录更新失败，请刷新'}
  },3000)
}
async function read(before) {
  const turn=++epoch, owner=profile.value?.user?.id
  clearTimeout(timer)
  busy.value=true;error.value=''
  try {
    const r=await request('/fees/bnb'+(before?'?before='+encodeURIComponent(before):''))
    if(turn!==epoch || owner!==profile.value?.user?.id)return
    checkPage(r,owner)
    setting.value=r
    rows.value=before?[...rows.value,...r.items]:r.items
    next.value=r.next
    followPending(turn,owner)
  }catch(e){if(turn===epoch)error.value=e.message}
  finally{if(turn===epoch)busy.value=false}
}
async function toggle(futures) {
  if(!setting.value || busy.value)return
  const turn=++epoch, owner=profile.value?.user?.id
  clearTimeout(timer)
  busy.value=true; error.value=''
  try {
    const preference=futures?setting.value.futures:setting.value
    await command({kind:futures?'set_perp_bnb_fee':'set_bnb_fee',expected:preference.revision,enabled:!preference.enabled})
    if(turn!==epoch || owner!==profile.value?.user?.id)return
    await read()
    await refresh(false)
  }catch(e){if(turn===epoch)error.value=e.message}
  finally{if(turn===epoch)busy.value=false}
}
watch([token,()=>profile.value?.user?.id],()=>{epoch++;clearTimeout(timer);rows.value=[];setting.value=null;next.value=null;if(token.value && profile.value?.user?.id)read()}, {immediate:true})
</script>
<style scoped>
.settings{display:grid;gap:10px}.fee-head{display:flex;align-items:center;justify-content:space-between;gap:12px;margin-bottom:12px}
.fee-switch{width:40px;height:24px;min-width:40px;border:0;border-radius:14px;background:#9ba4af;padding:3px;margin:0}
.fee-switch:after{border:0}.fee-switch view{height:18px;width:18px;background:white;border-radius:50%}.fee-switch.on{background:#b88c05}.fee-switch.on view{margin-left:auto}
.fee-row{padding:11px 0;border-top:1px solid var(--line,#eaecef)}.fee-row .section-head{margin-bottom:4px}.note{margin-top:6px}
</style>
