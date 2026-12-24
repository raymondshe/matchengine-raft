<template>
  <view class="pricing-snapshot">
    <text class="strong">{{ heading }} · {{ quote.pegPriceType ? spotPegLabel(quote) : priceMatchLabel(quote.priceMatch) }}</text>
    <text>{{ quote.bookSide==='buy'?'买盘':'卖盘' }}第 {{ quote.level }} 档 {{ pricingPrice(quote) }} USDT</text>
    <text class="tiny muted">{{ chartDate(quote.atMs,zone,'YYYY-MM-DD HH:mm:ss.SSS') }} {{ zoneOffsetLabel(quote.atMs, zone) }} · 盘口 #{{ quote.bookRevision }}</text>
    <view class="snapshot-actions">
      <button v-if="quote.level>1" class="text-btn" :aria-expanded="expanded" @click="expanded=!expanded">{{ expanded?'收起档位':'查看取价档位' }}</button>
      <button v-if="interactive && currentRank!==1" class="text-btn" @click="$emit('select-rank',1)">查看最优档</button>
      <button v-if="interactive && currentRank!==quote.level" class="text-btn" @click="$emit('select-rank',quote.level)">回到委托价</button>
      <button v-if="orderId" class="text-btn bbo-replay" @click="livePage('pricingChart', { order: orderId, revision, zone: chartZoneParam(zone) })">回看盘口取价 K 线</button>
    </view>
    <view v-if="interactive" class="level-inspection">
      <text class="strong">图中价位 · {{ quote.bookSide==='buy'?'买盘':'卖盘' }}第 {{ currentRank }} 档　{{ shownPrice }} USDT</text>
      <text class="tiny muted">距最优档 {{ difference }} USDT（{{ changeBps }} 基点）</text>
    </view>
    <view v-if="expanded" class="snapshot-levels">
      <view v-for="(price,index) in quote.levels.slice(0,shown)" :key="price"><text class="muted">{{ index+1 }} 档</text><button v-if="interactive" class="pick-level" :class="{on:currentRank===index+1}" :aria-pressed="currentRank===index+1"
        :aria-label="'图中查看第 '+(index+1)+' 档'" @click="$emit('select-rank',index+1)">{{ price }}{{currentRank===index+1?' · 已选':''}}</button>
        <text v-else>{{ price }}</text></view>
    </view>
    <button v-if="expanded && shown<quote.levels.length" class="text-btn" @click="shown+=20">再看 20 档</button>
  </view>
</template>
<script setup>
import { computed,ref,watch } from 'vue'
import Decimal from 'decimal.js'
import { zoneOffsetLabel, chartDate, chartPreferenceKey, chartZoneParam, preferredChartZone } from '../../utils/chart.js'
import {spotPegLabel,pricingPrice} from '../../utils/spotPeg.js'
import { priceMatchLabel } from '../../utils/priceMatch.js'
import { livePage } from '../../services/platform.js'
const p=defineProps({quote:{type:Object,required:true},heading:{type:String,default:'盘口定价'},zone:{type:String,default:() => preferredChartZone(uni.getStorageSync(chartPreferenceKey))},orderId:String,revision:String,interactive:Boolean,rank:Number})
defineEmits(['select-rank'])
const currentRank=computed(()=>p.rank || p.quote.level),shownPrice=computed(()=>p.quote.levels[currentRank.value-1])
const distance=computed(()=>new Decimal(shownPrice.value).minus(p.quote.levels[0]))
const difference=computed(()=>distance.value.toFixed())
const changeBps=computed(()=>distance.value.times(10000).div(p.quote.levels[0]).toDecimalPlaces(6).toFixed())
const expanded=ref(false), shown=ref(20)
watch(()=>[p.interactive,p.quote.source,p.quote.symbol,p.quote.side,p.quote.bookRevision,p.quote.atMs,p.quote.level].join('/'),()=>{
  expanded.value=!!p.interactive && p.quote.level>1 && p.quote.level<=5
  shown.value=20
},{immediate:true})
</script>
<style scoped>
.pricing-snapshot { display:flex; flex-direction:column; gap:4px; padding:8px 0; font-size:13px; color:#28343d; font-variant-numeric:tabular-nums; }
.snapshot-actions { display:flex; align-items:center; flex-wrap:wrap; gap:12px; }
.snapshot-actions button { margin:0; }
.snapshot-levels { display:grid; grid-template-columns:repeat(auto-fit,minmax(120px,1fr)); gap:4px 16px; }
.snapshot-levels>view { display:flex; justify-content:space-between; border-bottom:1px solid #e9ecef; padding:4px 0; }
.level-inspection {display:flex;flex-direction:column;gap:2px;margin-top:4px}
.pick-level {margin:0;padding:3px 6px;line-height:1.3;border:1px solid #dce2e7;border-radius:4px;font-size:12px;background:#fff;color:#425463}
.pick-level::after {border:0}.pick-level.on {border-color:#65519a;color:#58418e}
</style>
