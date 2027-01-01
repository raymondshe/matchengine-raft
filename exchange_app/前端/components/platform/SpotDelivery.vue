<template>
  <view class="delivery">
    <button class="text-btn toggle" :aria-expanded="opened" @click="opened=!opened">{{ opened?'收起交割明细':'查看交割流水' }}</button>
    <view v-if="opened" class="delivery-body">
      <text v-if="error" class="down small">{{ error }}</text>
      <button v-if="error" class="chip" @click="attempt++">重新读取交割</button>
      <text v-else-if="!receipt" class="small muted">正在核对交割流水…</text>
      <template v-else>
        <text class="strong">{{ receipt.symbol }}/USDT · {{ receipt.side==='buy'?'买入':'卖出' }}交割</text>
        <text class="tiny muted" selectable>成交 #{{ receipt.fill }} · {{ chartDate(receipt.atMs,zone,receipt.precision==='ms'?'YYYY-MM-DD HH:mm:ss.SSS':'YYYY-MM-DD HH:mm:ss') }} {{ zoneOffsetLabel(receipt.atMs, zone) }}</text>
        <text v-if="receipt.evidence==='legacyUnlinked'" class="small">这笔历史成交保留了成交价和数量。原账本缺少关联编号，无法逐笔核实交割流水。</text>
        <template v-else>
          <text class="tiny muted" v-if="receipt.evidence==='feeJournal'">已通过历史手续费凭证核实交割流水</text>
          <view class="delivery-amount"><text>成交实扣</text><text>{{ receipt.outgoing.spent }} {{ receipt.outgoing.asset }}</text></view>
          <view class="delivery-amount"><text>本次使用冻结额</text><text>{{ receipt.outgoing.fromHeld }} {{ receipt.outgoing.asset }}</text></view>
          <view class="delivery-amount" v-if="receipt.outgoing.released!=='0'"><text>成交价差解冻</text><text>{{receipt.outgoing.released}} {{receipt.outgoing.asset}}</text></view>
          <QuoteMarketInfo v-if="receipt.quoteOrder" :item="receipt.quoteOrder" :symbol="receipt.symbol" :side="receipt.side" :zone="zone"/>
          <view class="delivery-amount"><text>成交应收</text><text>{{receipt.incoming.gross}} {{receipt.incoming.asset}}</text></view>
          <view class="delivery-amount"><text>{{receipt.bnbDiscount?'交割时所得币扣费':'成交手续费'}}</text><text>{{receipt.incoming.fee}} {{receipt.incoming.asset}}</text></view>
          <view class="delivery-amount"><text>扣费后所得</text><text>{{receipt.incoming.net}} {{receipt.incoming.asset}}</text></view>
          <view v-if="receipt.proceeds" class="delivery-amount"><text>为后续委托锁定</text><text>{{receipt.proceeds.locked}} {{receipt.symbol}}</text></view>
          <text v-if="receipt.proceeds && receipt.proceeds.feeFromBalance!=='0'" class="tiny muted">原可用余额支付手续费 {{receipt.proceeds.feeFromBalance}} {{receipt.symbol}}</text>
          <view v-if="receipt.bnbDiscount" class="loan"><text class="strong">BNB 手续费抵扣</text>
            <text class="small block">{{bnbFeeNote(receipt.bnbDiscount)}}</text>
            <text v-if="receipt.bnbDiscount.rateBasis==='USDT' && receipt.bnbDiscount.bnbRate!=='0' && receipt.bnbDiscount.assetRate!=='0'" class="tiny muted block">折算参考 · 1 {{receipt.bnbDiscount.standardAsset}} = {{receipt.bnbDiscount.assetRate}} USDT · 1 BNB = {{receipt.bnbDiscount.bnbRate}} USDT</text>
            <text v-for="m in receipt.bnbMovements" :key="m.seq" class="tiny muted block" selectable>{{m.wallet==='spot'?'现货':'逐仓'}} · {{m.kind}} {{m.freeDelta}} {{m.asset}} · 流水 #{{m.seq}}</text>
          </view>
          <view v-for="p in receipt.repayments" :key="p.event" class="loan">
            <text>{{p.source==='fill'?'成交所得还款':'价差解冻还款'}} {{p.amount}} {{p.asset}}</text>
            <text class="tiny muted">本金 {{p.principal}} · 利息 {{p.interest}} · 流水 #{{p.movement}}</text>
          </view>
          <text v-if="!receipt.repaymentComplete" class="tiny muted">历史逐仓记录仅列出可核实的还款，本次最终可用额无法确定。</text>
          <template v-else>
            <view class="delivery-amount settled"><text>{{receipt.bnbDiscount?.refundMovement?'交割时到账可用':'本次实际到账可用'}}</text><text>{{receipt.incoming.available}} {{receipt.incoming.asset}}</text></view>
            <view v-if="receipt.incoming.afterRefundAvailable!==undefined" class="delivery-amount settled"><text>含返还累计到账可用</text><text>{{receipt.incoming.afterRefundAvailable}} {{receipt.incoming.asset}}</text></view>
            <view v-if="receipt.outgoing.repaid!=='0'" class="delivery-amount"><text>价差还款后可用</text><text>{{receipt.outgoing.available}} {{receipt.outgoing.asset}}</text></view>
          </template>
          <view v-for="m in receipt.movements" :key="m.seq" class="posting">
            <text class="small strong" selectable>{{m.kind}} · #{{m.seq}}</text>
            <text class="tiny">可用　{{m.balance.freeBefore}} → {{m.balance.freeAfter}} {{m.asset}}</text>
            <text class="tiny">冻结　{{m.balance.heldBefore}} → {{m.balance.heldAfter}} {{m.asset}}</text>
          </view>
        </template>
        <text class="tiny muted" selectable>委托 {{ receipt.order }}</text>
        <button v-if="movement" class="text-btn" @click="livePage('fillChart',{order:receipt.order,fill:receipt.fill,zone:chartZoneParam(zone)})">回看这笔成交 K 线</button>
        <button v-if="movement" class="text-btn" @click="contactReceipt({type:'order',id:receipt.order})">咨询这笔委托</button>
      </template>
    </view>
  </view>
</template>
<script setup>
import {bnbFeeNote} from '../../utils/tradeFees.js'
import QuoteMarketInfo from './QuoteMarketInfo.vue'
import { ref,watch } from 'vue'
import { profile,request,token,contactReceipt,livePage } from '../../services/platform.js'
import { zoneOffsetLabel, chartDate,chartZoneParam,preferredChartZone,chartPreferenceKey } from '../../utils/chart.js'
import { validDelivery } from '../../utils/spotDelivery.js'
const p=defineProps({order:String,fill:String,movement:String,zone:{type:String,default:()=>preferredChartZone(uni.getStorageSync(chartPreferenceKey))}})
const opened=ref(false),receipt=ref(null),error=ref(''),attempt=ref(0)
watch([opened,attempt,token,()=>profile.value?.user?.id,()=>p.order,()=>p.fill,()=>p.movement],async (current,previous,cleanup)=>{
  let active=true,timer
  cleanup(()=>{active=false;clearTimeout(timer)})
  if(current.some((value,i)=>i!==1 && value!==previous?.[i]))receipt.value=null
  error.value=''
  if (!opened.value || !token.value || !profile.value?.user?.id) return
  const expected={owner:profile.value.user.id,order:p.order,fill:p.fill,movement:p.movement}
  const search=p.movement?'movement='+encodeURIComponent(p.movement):'order='+encodeURIComponent(p.order)+'&fill='+encodeURIComponent(p.fill)
  try {
    const r=await request('/spot/settlements/receipt?'+search)
    if(!active)return
    if(!validDelivery(r,expected))throw Error('交割回执与本笔资金变动不符')
    receipt.value=r
    if(r.bnbDiscount?.state==='pending')timer=setTimeout(()=>{if(active)attempt.value++},3000)
  } catch(e){if(active)error.value=e.message || '交割流水读取失败'}
},{flush:'sync'})
</script>
<style scoped>
.delivery { display:block; width:100%; min-width:0; }
.toggle { margin:3px 0 0; font-size:12px; }
.delivery-body { display:grid; gap:7px; padding:12px; margin:7px 0; border:1px solid #e3e7ea; border-radius:8px; background:#fff; font-size:12px; font-variant-numeric:tabular-nums; overflow-wrap:anywhere; }
.delivery-amount { display:flex; justify-content:space-between; gap:10px; }
.delivery-amount > :last-child { text-align:right; }
.posting,.loan { display:grid; gap:3px; padding:7px 0 0; border-top:1px solid #edf0f2; }
.settled { font-weight:650; border-top:1px solid #dde2e4; padding-top:7px; }
.delivery-body button { margin:0; justify-self:start; }
</style>
