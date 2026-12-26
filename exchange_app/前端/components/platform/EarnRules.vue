<template>
  <Sheet title="自动复投授权记录" @close="emit('close')">
    <view class="authorizations">
      <text class="muted small"
        >仅限本期自动发放的奖励。下方为历史授权及各次累计投入，当前状态以持仓页为准。</text
      >
      <view v-for="r in rows" :key="r.id" class="record">
        <view class="pair"
          ><text class="strong">{{ r.asset }} · {{ r.enabled ? '开启自动复投' : '关闭自动复投' }}</text
          ><text class="muted tiny">{{ when(r.created) }}</text></view
        >
        <view v-if="r.enabled" class="pair"
          ><text>已投入 / 上限</text><text>{{ r.used }} / {{ r.limit }} {{ r.asset }}</text></view
        >
        <text class="block muted">本期截止 {{ when(r.ends) }}</text>
        <text class="block muted tiny" selectable>产品 {{ r.product }}</text>
        <text class="block muted tiny" selectable>授权记录 {{ r.id }}</text>
      </view>
      <text v-if="error" class="down">{{ error }}</text>
      <text v-if="busy">正在读取…</text>
      <text v-else-if="!rows.length && !error">暂无授权记录</text>
      <button v-if="next || error" class="text-btn" :disabled="busy" @click="load(next)">
        {{ error ? '重试' : '加载更多' }}
      </button>
    </view>
  </Sheet>
</template>
<script setup>
import { ref, onScopeDispose, watch } from 'vue'
import Sheet from '../Sheet.vue'
import { request, token, profile } from '../../services/platform.js'
import { rollModel } from '../../utils/earn.js'
const props = defineProps({ owner: String, when: Function })
const emit = defineEmits(['close'])
const busy = ref(false),
  error = ref(''),
  rows = ref([]),
  next = ref(null)
let active = true
watch([token, () => profile.value?.user?.id], () => {
  active = false
  rows.value = []
  emit('close')
})
onScopeDispose(() => {
  active = false
})
async function load(before) {
  if (!active || busy.value || props.owner !== profile.value?.user?.id) return
  busy.value = true
  error.value = ''
  try {
    const r = await request('/earn/auto' + (before ? '?before=' + before : ''))
    if (!active) return
    if (!rollModel.history(r, 'mine', props.owner, null, null, before))
      throw Error('授权记录与当前账户不一致')
    rows.value = before ? [...rows.value, ...r.items] : r.items
    next.value = r.next
  } catch (e) {
    if (active) error.value = e.message || '读取授权失败'
  } finally {
    busy.value = false
  }
}
load()
</script>
<style scoped>
.authorizations {
  font-size: 12px;
  line-height: 1.7;
  overflow-wrap: anywhere;
}
.record {
  border-top: 1px solid #e9edf1;
  padding: 10px 0;
  margin-top: 6px;
}
.pair {
  display: flex;
  justify-content: space-between;
  align-items: baseline;
  gap: 6px;
}
.pair > text:last-child {
  text-align: right;
  min-width: 0;
}
</style>
