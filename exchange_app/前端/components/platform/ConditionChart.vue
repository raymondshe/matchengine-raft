<template>
  <view v-if="row && point" class="stack condition-chart">
    <view class="panel pad">
      <view class="section-head"
        ><text class="h3">{{ row.symbol }}/USDT · {{ walletName(row.wallet) }}</text
        ><text class="small">{{ conditionStates[row.state] }}</text></view
      >
      <view class="tabs"
        ><button
          v-for="v in choices"
          :key="v.key"
          :class="['tab', { on: selected === v.key }]"
          @click="select(v.key)"
        >
          {{ v.label }}
        </button></view
      >
      <view v-if="error" class="small down" role="status">{{error}} <button class="text-btn" @click="read">重试</button></view>
      <text v-if="row.state==='armed' && row.trailing" class="small muted block">{{trailPoints.length?'正在跟踪本站成交':'等待首笔符合条件的本站成交'}}</text>
      <PricingSnapshot v-if="selected==='pricing'" :quote="sample.quote" :zone="zone" :rank="rank" interactive @select-rank="rank=$event"/>
      <text v-if="sample?.reason" class="small block">触发盘口 · {{sample.reason}}</text>
      <text class="strong block">{{ point.label }} {{ point.price }} USDT</text>
      <text class="small muted block condition-stamp"
        >{{ eventStamp }} · 本站现货成交 #{{
          point.fill || (selected==='pricing'?sample.fill:selected==='reference'?row.referenceSeq:row.observedSeq)
        }}</text
      >
      <text v-if="row.winner" class="small block">{{ describe(row.winner, row[row.winner]) }}</text>
      <button v-if="row.winner==='stopLoss' && row.takeProfit?.execution==='maker' && row.takeProfit.pegPriceType && row.makerId"
        class="text-btn" @click="livePage('pricingChart',{order:row.makerId,revision:'0'})">查看止盈挂单入簿盘口</button>
    </view>
    <ChartPanel :key="row.id + selected + (selected==='pricing' ? sample.fill+sample.leg : '')" :symbol="point.symbol" venue="spot" :initial-reference="point" @zone-change="zone = $event" />
  </view>
  <view v-else class="panel pad"
    ><text>{{ error || (busy ? '正在读取条件委托…' : '没有可查询的条件委托') }}</text
    ><button v-if="error" class="chip" @click="read">重试</button></view
  >
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { zoneOffsetLabel, chartDate, preferredChartZone, chartPreferenceKey } from '../../utils/chart.js'
import { request, token, profile, walletName, livePage } from '../../services/platform.js'
import { conditionPoint, conditionStates, describe } from '../../utils/spotConditions.js'
import PricingSnapshot from '../chart/PricingSnapshot.vue'
import {trailChartPoints} from '../../utils/spotTrailing.js'
import {conditionSample} from '../../utils/spotPeg.js'
import {pricingReference} from '../../utils/priceMatch.js'
import ChartPanel from '../ChartPanel.vue'
const p = defineProps({ id: String, initialMode:String }),
  visible = useChartVisibility()
const { items, error, busy, read } = useExitPages(
  computed(() => (visible.value && p.id ? '/spot/conditions?id=' + encodeURIComponent(p.id) : '')),
  {
    token,
    request,
    interval:page=>page?.items?.some(r=>r.state==='armed' && r.trailing) ? 3000 : 0,
    validate: (r) =>
      r.owner === profile.value?.user?.id && r.items.every((x) => x.id === p.id && x.owner === r.owner)
  }
)
const zone = ref(preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
const row = computed(() => items.value[0]),
  trailPoints=computed(()=>trailChartPoints(row.value)),
  selected = ref('reference'),rank=ref(undefined),sample=computed(()=>conditionSample(row.value))
let chosenByUser=false
function select(key){
  chosenByUser=true
  selected.value=key
}
const eventStamp = computed(() => {
  const time = point.value?.eventTime
  if (!Number.isSafeInteger(time)) return ''
  return chartDate(time, zone.value, 'YYYY-MM-DD HH:mm:ss.SSS') + (' ' + zoneOffsetLabel(time, zone.value))
})
const choices = computed(() => {
  const list = [{ key: 'reference', label: '设单参考' }]
  if (row.value?.observedSeq) {
    list.push({ key: 'observed', label: '实际触发' })
    if (row.value[row.value.winner]?.trigger && !row.value[row.value.winner]?.trailingDelta) list.push({ key: 'threshold', label: '设定触发价' })
  }
  if(sample.value?.quote)list.push({key:'pricing',label:'盘口委托价'})
  return [...list,...trailPoints.value]
})
watch(row,(r,previous)=>{
  if(previous?.id!==r?.id){chosenByUser=false;rank.value=undefined}
  if(!r){selected.value='reference';return}
  if(previous?.id===r.id){
    const oldQuote=conditionSample(previous)
    if(oldQuote?.leg!==sample.value?.leg || oldQuote?.fill!==sample.value?.fill)rank.value=undefined
    const awaitingFirstPoint=!chosenByUser && selected.value==='reference' && p.initialMode==='trailing' && trailPoints.value.length
    if(!awaitingFirstPoint && choices.value.some(choice=>choice.key===selected.value))return
  }
  if(p.initialMode==='trailing' && trailPoints.value.length){
    const leg=r.winner || (r.stopLoss?'stopLoss':'takeProfit')
    selected.value=(trailPoints.value.find(x=>x.key===leg+'-line') || trailPoints.value[0]).key
  }else if(p.initialMode==='pricing' && sample.value?.quote){
    selected.value='pricing'
  }else{
    selected.value=r.observedSeq?'observed':'reference'
  }
},{immediate:true})
const point = computed(() => {
  if (!row.value) return null
  const trail=trailPoints.value.find(t=>t.key===selected.value)
  if(trail)return trail.point
  if(selected.value==='pricing' && sample.value?.quote){
    const r=row.value,s=sample.value,ref=pricingReference(s.quote,r.symbol,r.side,rank.value)
    if(!ref)return null
    const maker=r[s.leg].execution==='maker'
    const start=maker?r.referenceAt:r.createdAt
    return Number.isSafeInteger(start) && start<=ref.eventTime?{...ref,windowStart:start,windowLabel:maker?'参考成交至入簿':'设单至盘口取价'}:ref
  }
  const p = conditionPoint(row.value, selected.value !== 'reference')
  if (p && selected.value === 'threshold') {
    p.price = row.value[row.value.winner].trigger
    p.label = '设定触发价'
  }
  return p
})
</script>
<style scoped>
.condition-chart .tabs {
  margin: 8px 0;
}
.condition-chart .block {
  margin: 5px 0;
}
</style>
