<template>
  <view class="order-inbox">
    <view class="section-head"><text class="h3">订单动态</text><AccountFeedStatus /></view>
    <view class="actions"
      ><button
        v-for="s in ['all', 'unread']"
        :key="s"
        class="chip"
        :class="{ on: scope === s }"
        @click="scope = s"
      >
        {{ s === 'all' ? '全部订单' : '未读聊天' }}
      </button></view
    >
    <view v-for="o in items" :key="o.id" class="inbox-item" @click="$emit('chat', o)">
      <view class="row-between"
        ><text class="strong">{{ o.peer }}</text
        ><text class="tiny muted">{{ stamp(o.atMs) }}</text></view
      >
      <view class="row-between small"
        ><text>{{ o.role === 'buyer' ? '买入' : '卖出' }} {{ o.quantity }} USDT · ¥{{ o.fiat }}</text
        ><text>{{ stateName(o.state) }}</text></view
      >
      <text v-if="o.kind === 'chat' && o.lastMessage" class="preview"
        >{{ o.lastMessage.automatic ? '商家自动回复 · ' : o.lastMessage.mine ? '我：' : '' }}{{ o.lastMessage.preview }}</text
      >
      <text v-else class="small muted">{{ kinds[o.kind] }}</text>
      <view class="actions"
        ><button class="chip inbox-chat" @click.stop="$emit('chat', o)">
          {{ o.unread ? '查看未读消息' : '订单聊天' }}</button
        ><button class="text-btn" @click.stop="$emit('receipt', o.id)">查看订单回执</button></view
      >
    </view>
    <text v-if="error" class="warning-text">{{ error }}</text>
    <button v-if="error" class="chip" :disabled="busy" @click="read">重试</button>
    <text v-if="!items.length && !busy && !error" class="small muted">{{
      scope === 'unread' ? '没有未读订单聊天' : '暂无订单动态'
    }}</text>
    <view v-if="next || trail.length" class="row-between"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import { computed, ref } from 'vue'
import AccountFeedStatus from './AccountFeedStatus.vue'
import { request, stateName, token } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { validInbox } from '../../utils/c2cActivity.js'
import { chartDate } from '../../utils/chart.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, revision: String, initial: String })
defineEmits(['receipt', 'chat'])
const visible = useChartVisibility(),
  scope = ref(p.initial === 'unread' ? 'unread' : 'all')
const kinds = {
  order: '订单状态已更新',
  cancel: '取消申请有更新',
  review: '订单复核有更新',
  chat: '订单聊天'
}
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'MM-DD HH:mm') + ' 北京时间'
const { items, next, trail, busy, error, back, forward, read } = useExitPages(
  computed(() => (visible.value && p.owner ? '/c2c/inbox?scope=' + scope.value : '')),
  {
    token,
    request,
    revision: () => p.revision,
    interval: 7000,
    validate: (r) => validInbox(r, p.owner, scope.value)
  }
)
</script>
<style scoped>
.order-inbox,
.inbox-item {
  display: grid;
  gap: 8px;
}
.inbox-item {
  padding: 12px 0;
  border-bottom: 1px solid var(--line);
}
.preview {
  font-size: 14px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.inbox-item .strong {
  min-width: 0;
  overflow-wrap: anywhere;
}
.order-inbox .actions {
  justify-content: flex-start;
}
</style>
