<template>
  <view class="stack">
    <view v-if="event" class="panel pad">
      <text class="strong">{{ event.symbol }} · {{ alertSources[event.source] }}</text>
      <text class="block small">{{ event.guard ? guardStates[event.guard.state]+' · '+(event.guard.amount==='0'?'未追加':'追加 '+event.guard.amount+' USDT') : event.marginCall ? callLabel(event.marginCall.severity)+' · 资产负债比 '+event.marginCall.ratio+'×' : alertConditionText(event) }}</text>
      <text class="block numeric"
        >触发价 {{ event.price }} {{ unit }} ·
        {{ chartDate(event.atMs, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS') }} UTC+8</text
      >
      <view v-if="event.guard" class="row-between"><text class="small muted">仓位权益 {{event.guard.equity}} USDT</text><button class="text-btn" @click="contactReceipt({type:'position_guard',id:event.guard.id})">咨询此回执</button></view>
      <view v-if="event.marginCall" class="row-between"><button class="text-btn" @click="livePage('margin',{symbol:event.marginCall.symbol})">查看当前逐仓</button><button class="text-btn" @click="contactReceipt({type:'margin_call',id:event.marginCall.id})">咨询此通知</button></view>
    </view>
    <ChartPanel
      v-if="origin"
      :key="event.seq"
      :symbol="event.symbol"
      :unit="unit"
      :venue="venue"
      :derivative="event.source === 'mark'"
      :initial-alert="origin"
    />
    <view v-else class="panel pad"
      ><text>{{ error || '正在定位触发时的 K 线…' }}</text
      ><button v-if="error" class="chip" @click="read">重试</button></view
    >
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import ChartPanel from '../ChartPanel.vue'
import { token, profile, request, livePage, contactReceipt } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import { nextBucket, chartDate } from '../../utils/chart.js'
import { alertQuoteUnit, alertSources, alertConditionText, validAlertEvent } from '../../utils/priceAlerts.js'
import {validMarginCall,callLabel} from '../../utils/marginCalls.js'
import {guardStates,validGuardEvent,uuid} from '../../utils/positionGuard.js'
const p = defineProps({ seq: String, marginCall:Boolean, guard:Boolean }),
  visible = useChartVisibility(),
  event = shallowRef(null),
  origin = shallowRef(null),
  error = ref('')
const unit = computed(() => alertQuoteUnit(event.value?.symbol)),
  venue = computed(() =>
    ['venue-mark', 'venue-index', 'venue-perp', 'mark'].includes(event.value?.source)
      ? 'perp'
      : ['venue-spot','venue-margin-mark'].includes(event.value?.source)
        ? 'spot'
        : ''
  )
let version = 0
async function read() {
  const v = ++version
  origin.value = null
  event.value = null
  error.value = ''
  if (!visible.value || !token.value) return
  try {
    let e
    if(p.guard){
      if(!uuid(p.seq))throw Error('合约保护编号无效')
      const r=await request('/positions/guard/history?id='+encodeURIComponent(p.seq))
      if(v!==version)return
      const n=r.items?.[0],owner=profile.value?.user?.id
      if(r.owner!==owner || r.scope!=='mine' || !validGuardEvent(n,owner) || n.id!==p.seq)throw Error('合约保护记录与账户不一致')
      e={seq:n.seq,source:'venue-mark',symbol:n.symbol+'USDT',interval:'1m',price:n.mark,atMs:n.markAt,guard:n}
    }else if(p.marginCall){
      if(!/^[a-f0-9-]{36}$/i.test(p.seq))throw Error('风险通知编号无效')
      const r=await request('/margin/calls?id='+encodeURIComponent(p.seq))
      if(v!==version)return
      const n=r.items?.[0],owner=profile.value?.user?.id
      if(r.owner!==owner || r.scope!=='mine' || !validMarginCall(n,owner) || n.id!==p.seq)throw Error('风险通知与账户不一致')
      e={seq:n.seq,source:'venue-margin-mark',symbol:n.symbol+'USDT',interval:'1m',price:n.markPrice,atMs:n.markTime,marginCall:n}
    }else{
      if (!/^\d+$/.test(p.seq)) throw Error('触发记录编号无效')
      const r = await request('/price-alerts/event?seq=' + p.seq)
      if (v !== version) return
      e = r.item
      if (r.owner !== profile.value?.user.id || !validAlertEvent(e) || e.seq !== p.seq) throw Error('提醒记录与账户不一致')
    }
    event.value = e
    const rows = await request(
      '/klines?source=' +
        encodeURIComponent(e.source) +
        '&symbol=' +
        encodeURIComponent(e.symbol) +
        '&interval=' +
        encodeURIComponent(e.interval) +
        '&endTime=' +
        e.atMs +
        '&limit=1'
    )
    if (v !== version) return
    const open = rows?.[0]?.[0]
    if (!Number.isSafeInteger(open) || open > e.atMs || nextBucket(open, e.interval) <= e.atMs)
      throw Error('此来源尚无覆盖触发时刻的 K 线')
    origin.value = {
      source: e.source,
      symbol: e.symbol,
      interval: e.interval,
      openTime: open,
      price: e.price,
      ...(p.marginCall || p.guard ? {eventKind:'margin-call',eventTime:e.atMs,label:'触线标记价'} : {label:'触发价'})
    }
  } catch (e) {
    if (v === version) error.value = e.message
  }
}
watch([visible, token, () => p.seq, () => p.marginCall, () => p.guard], read, { immediate: true })
onScopeDispose(() => {
  version++
})
</script>
