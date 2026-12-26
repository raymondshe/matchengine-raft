<template>
  <view class="status" :title="stamp(time)">
    <view :class="['dot', { live }]" />
    <text>{{ live ? '行情在线' : status==='partial' ? '部分行情延迟' : '行情快照' }}</text>
    <text v-if="withTime" class="numeric">{{ live ? clock(time) : stamp(time) }}</text>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { lastTick, marketStatus, quotes, statusForQuote } from '../services/market.js'
import { stamp, clock } from '../utils/format.js'
const props = defineProps({ withTime: Boolean, symbol:String })
const status = computed(()=>props.symbol ? statusForQuote(props.symbol) : marketStatus.value)
const live = computed(() => status.value === 'live')
const time = computed(()=>props.symbol ? quotes.value[props.symbol]?.at : lastTick.value)
</script>
