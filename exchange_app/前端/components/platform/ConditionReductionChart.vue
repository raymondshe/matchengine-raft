<template>
  <view v-if="r && point" class="stack reduction-chart-page">
    <view class="panel pad">
      <view class="section-head"
        ><text class="h3">{{ r.symbol }}/USDT · {{ walletName(r.wallet) }}</text
        ><text class="badge">减量回执</text></view
      >
      <text class="strong block">剩余 {{ r.oldRemaining }} → {{ r.remaining }} {{ r.symbol }}</text>
      <text class="small block"
        >解冻 {{ r.released }} {{ r.asset }} · 保留冻结 {{ r.reserved }} {{ r.asset }}</text
      >
      <text class="small block">减量受理 {{ stamp(r.atMs) }}</text>
      <text class="small block"
        >当时最近一笔成交 {{ r.marketPrice }} USDT · #{{ r.marketSeq }} · {{ stamp(r.marketAt) }}</text
      >
      <text class="tiny muted block" selectable>流水 {{ r.reference }}</text>
    </view>
    <ChartPanel
      :key="r.reference"
      :symbol="point.symbol"
      venue="spot"
      :initial-reference="point"
      @zone-change="zone = $event"
    />
  </view>
  <view v-else class="panel pad"
    ><text>{{ error || (busy ? '正在读取减量回执…' : '没有可查询的减量回执') }}</text
    ><button v-if="error" class="chip" @click="read">重试</button></view
  >
</template>
<script setup>
import { computed, ref } from 'vue'
import ChartPanel from '../ChartPanel.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { profile, request, token, walletName } from '../../services/platform.js'
import { chartClockLabel, zoneName } from '../../utils/chart.js'
import { validReduction, reductionPoint } from '../../utils/conditionReductions.js'
const p = defineProps({ id: String, revision: String })
const visible = useChartVisibility(),
  zone = ref('Asia/Shanghai'),
  owner = computed(() => profile.value?.user?.id)
const path = computed(() =>
  visible.value && owner.value && p.id && /^[1-9]\d*$/.test(p.revision)
    ? '/spot/conditions/' + encodeURIComponent(p.id) + '/reductions?revision=' + p.revision
    : ''
)
const { items, busy, error, read } = useExitPages(path, {
  token,
  request,
  validate: (page) =>
    page.scope === 'mine' &&
    page.plan === p.id &&
    page.owner === owner.value &&
    page.items.every(
      (r) => validReduction(r) && r.id === p.id && r.owner === owner.value && r.revision === p.revision
    )
})
const r = computed(() => items.value[0])
const point = computed(() => reductionPoint(r.value))
const stamp = (t) => chartClockLabel(t, zone.value, 'YYYY-MM-DD HH:mm:ss.SSS') + ' ' + zoneName(zone.value)
</script>
<style scoped>
.reduction-chart-page .block {
  margin-top: 6px;
  overflow-wrap: anywhere;
}
</style>
