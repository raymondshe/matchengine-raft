<template>
  <view v-if="event" class="stack prevention-chart">
    <view class="panel pad">
      <text class="strong">{{ event.symbol }}/USDT · {{ preventionNames[event.mode] }}</text>
      <text class="block"
        >防护相遇价 {{ event.price }} USDT · 相遇 {{ event.overlap }} {{ event.symbol }}</text
      >
      <text class="block small"
        >新单保护到期 {{ event.taker.prevented }} · 原挂单保护到期 {{ event.maker.prevented }}
        {{ event.symbol }}</text
      >
      <text class="block small muted prevention-stamp"
        >{{ chartDate(event.createdMs, zone, 'YYYY-MM-DD HH:mm:ss.SSS') }}
        {{ zoneOffsetLabel(event.createdMs, zone) }} · 保护记录 #{{ event.seq }}</text
      >
      <text class="block small muted">当期有实际成交时，图上标出防护相遇价。此事件成交量为 0。</text>
    </view>
    <ChartPanel
      :key="event.id"
      :symbol="point.symbol"
      :venue="event.venue"
      :initial-reference="point"
      @zone-change="zone = $event"
    />
  </view>
  <view v-else class="panel pad"
    ><text>{{ error || (busy ? '正在读取保护回执…' : '暂无可查看的保护回执') }}</text
    ><button v-if="error" class="chip" @click="read">重试</button></view
  >
</template>
<script setup>
import { computed, ref } from 'vue'
import ChartPanel from '../ChartPanel.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { request, token, profile } from '../../services/platform.js'
import { zoneOffsetLabel, chartDate, bucketStart, chartPreferenceKey, preferredChartZone } from '../../utils/chart.js'
import { preventionNames, validPrevention } from '../../utils/selfTrade.js'
const p = defineProps({ id: String }),
  visible = useChartVisibility(),
  zone = ref(preferredChartZone(uni.getStorageSync(chartPreferenceKey)))
const path = computed(() =>
  visible.value && p.id ? '/orders/prevented-matches?id=' + encodeURIComponent(p.id) : ''
)
const { items, busy, error, read } = useExitPages(path, {
  request,
  token,
  validate: (r) =>
    r.owner === profile.value?.user?.id &&
    r.scope === 'mine' &&
    r.items.length === 1 &&
    r.items[0].id === p.id &&
    validPrevention(r.items[0], r.owner)
})
const event = computed(() => items.value[0])
const point = computed(
  () =>
    event.value && {
      source: 'venue-' + event.value.venue,
      symbol: event.value.symbol + 'USDT',
      eventTime: event.value.createdMs,
      openTime: bucketStart(event.value.createdMs, '1m'),
      interval: '1m',
      field: 'cursor',
      price: event.value.price,
      label: '防护相遇价',
      eventKind: 'prevention'
    }
)
</script>
