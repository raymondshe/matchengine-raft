<template>
  <view class="amend-history">
    <view class="row-between"
      ><text class="strong">{{ order ? '此委托的改单记录' : '全部改单记录' }}</text
      ><button class="chip" :disabled="busy" @click="read">刷新</button></view
    >
    <text v-if="error" class="small down">{{ error }}</text>
    <AmendReceipt v-for="item of items" :key="item.revision" :item="item" />
    <text v-if="!items.length && !error" class="muted small">{{
      busy ? '正在读取…' : '暂无改单记录'
    }}</text>
    <view class="row-between" v-if="next || trail.length"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><text>第 {{ trail.length + 1 }} 页</text
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import { computed } from 'vue'
import AmendReceipt from '../chart/AmendReceipt.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { token, request, profile } from '../../services/platform.js'
import { validAmendment } from '../../utils/orderAmendments.js'
const props = defineProps({ order: String })
const visible = useChartVisibility()
const { items, trail, next, error, busy, read, forward, back } = useExitPages(
  computed(() =>
    visible.value && profile.value?.user?.id
      ? '/orders/amendments' + (props.order ? '?order=' + encodeURIComponent(props.order) : '')
      : null
  ),
  {
    token,
    request,
    validate: (r) =>
      r.owner === profile.value?.user?.id &&
      r.order === (props.order || null) &&
      r.items.every(validAmendment),
    interval: 6000
  }
)
</script>
<style scoped>
.amend-history > .row-between {
  margin: 10px 0;
}
.amend-history > .muted {
  display: block;
  margin: 15px 0;
}
</style>
