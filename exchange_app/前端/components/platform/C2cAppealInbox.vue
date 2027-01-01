<template>
  <view class="appeal-inbox">
    <view v-for="r in items" :key="r.seq" class="list-row">
      <view
        ><text class="strong">{{ r.party === 'buyer' ? '买入' : '卖出' }} {{ r.quantity }} USDT</text>
        <text class="small block">{{ reviewIssues[r.issue] }}</text>
        <text class="tiny muted block">#{{ r.seq }} · {{ r.refundProgress === 'reported' ? '等待核实退款' : r.refundProgress==='contested' ? '退款到账有异议' : reviewProgress(r) }}</text></view
      >
      <button
        class="chip"
        @click="
          $emit('open', {
            id: r.order,
            state: r.orderState,
            buyer: r.party === 'buyer' ? owner : '',
            deadline: r.orderDeadline,
            quantity: r.quantity,
            fiat: r.fiat,
            review_id: r.seq
          })
        "
      >
        查看并回应
      </button>
    </view>
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
    <text v-else-if="!items.length" class="small muted">{{ busy ? '正在读取…' : '暂无待回应的申诉或退款' }}</text>
    <view class="row-between">
      <button v-if="trail.length" class="chip" :disabled="busy" @click="back">上一页</button>
      <button class="text-btn" :disabled="busy" @click="read">刷新待办</button>
      <button v-if="next" class="chip" :disabled="busy" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { token, request } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { reviewProgress, reviewIssues } from '../../utils/c2cReview.js'
const p = defineProps({ owner: String }),
  visible = useChartVisibility()
defineEmits(['open'])
const { items, busy, error, trail, next, back, forward, read } = useExitPages(
  computed(() => (p.owner && visible.value ? '/c2c/reviews?mine=attention' : '')),
  {
    token,
    request,
    interval: 4500,
    validate: (r) =>
      r.owner === p.owner &&
      r.items.every(
        (x) =>
          ['buyer', 'seller'].includes(x.party) &&
          x.state === 'open' &&
          (['reply', 'agreement'].includes(x.appeal?.stage) || ['reported','contested'].includes(x.refundProgress))
      )
  }
)
</script>
