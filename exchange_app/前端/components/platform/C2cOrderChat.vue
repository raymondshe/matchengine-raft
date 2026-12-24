<template>
  <view class="order-chat">
    <view class="row-between"
      ><text class="small strong">{{ peer }}</text
      ><text class="badge">{{ stateName(page?.state || order.state) }}</text></view
    >
    <text class="tiny muted" selectable>订单 {{ order.id }}</text>
    <view v-if="next || trail.length" class="row-between">
      <button class="chip" :disabled="busy || !next" @click="forward">更早消息</button>
      <button class="chip" :disabled="busy || !trail.length" @click="back">较新消息</button>
    </view>
    <scroll-view scroll-y class="conversation" :scroll-into-view="tail">
      <view v-for="m in items" :key="m.seq" :id="'m' + m.seq" :class="['bubble-row', { mine: m.mine }]">
        <text class="tiny muted">{{ m.mine ? '我' : m.nick }}{{ m.automatic ? ' · 商家自动回复' : '' }} · {{ when(Math.floor(m.atMs / 1000)) }}</text>
        <text selectable class="bubble">{{ m.body }}</text>
      </view>
      <text v-if="page && !items.length" class="small muted">暂无消息</text>
    </scroll-view>
    <text v-if="error || sendError" class="down small">{{ sendError || error }}</text>
    <view v-if="page?.writable" class="compose">
      <view class="field">
        <textarea v-model="draft" auto-height maxlength="1200" placeholder="给交易对方留言" />
      </view>
      <button class="btn primary" :disabled="posting || !draft.trim()" @click="send">发送</button>
    </view>
    <text v-else-if="page" class="small muted">订单已结束，可查看历史消息。</text>
  </view>
</template>
<script setup>
import { computed, ref, watch, nextTick, onScopeDispose } from 'vue'
import { orderActivity, compareRevision, validActivityRevision } from '../../utils/c2cActivity.js'
import { useChartVisibility } from '../chart/navigation.js'
import { request, command, token, profile, stateName, when } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
const p = defineProps({ order: { type: Object, required: true }, uid: String })
const visible = useChartVisibility()
const peer = computed(
  () => p.order.peer || (p.order.buyer === p.uid ? p.order.seller_name : p.order.buyer_name)
)
const { page, items, busy, error, next, trail, back, forward, read } = useExitPages(
  computed(() => (visible.value && p.uid ? '/c2c/messages?order=' + encodeURIComponent(p.order.id) : '')),
  {
    token,
    request,
    interval: 3200,
    revision: () => orderActivity(profile.value?.accountStream?.c2cActivity, p.order.id),
    validate: (r) =>
      r.owner === p.uid &&
      r.order === p.order.id &&
      typeof r.writable === 'boolean' &&
      r.items.every(
        (m) =>
          typeof m.body === 'string' &&
          typeof m.mine === 'boolean' &&
          m.seq !== '0' &&
          validActivityRevision(m.seq)
      )
  }
)
const tail = ref(''),
  draft = ref(''),
  posting = ref(false),
  sendError = ref('')
watch(
  () => items.value[items.value.length - 1]?.seq,
  async (seq) => {
    if (seq) {
      await nextTick()
      tail.value = 'm' + seq
    }
  }
)
let acknowledged = '0'
let active = true
onScopeDispose(() => {
  active = false
})
watch(
  [token, () => p.uid, () => p.order.id],
  () => {
    acknowledged = '0'
  },
  { flush: 'sync' }
)
watch([items, visible], async ([rows, shown]) => {
  const session = token.value,
    id = p.order.id,
    uid = p.uid
  if (!shown || !session || page.value?.owner !== uid || page.value?.order !== id) return
  const last = rows.filter((m) => !m.mine).pop()?.seq
  if (!last || compareRevision(last, acknowledged) <= 0) return
  await nextTick()
  if (
    !active ||
    !visible.value ||
    session !== token.value ||
    uid !== p.uid ||
    id !== p.order.id ||
    items.value !== rows ||
    compareRevision(last, acknowledged) <= 0
  )
    return
  const previous = acknowledged
  acknowledged = last
  try {
    const result = await request('/c2c/inbox/' + encodeURIComponent(id) + '/read', 'POST', { through: last })
    if (result.owner !== uid || result.order !== id) throw Error()
  } catch {
    if (token.value === session && p.order.id === id && acknowledged === last) acknowledged = previous
  }
})
watch(token, () => {
  draft.value = ''
  sendError.value = ''
})
async function send() {
  const body = draft.value.trim(),
    session = token.value
  if (!body || posting.value || !page.value?.writable) return
  posting.value = true
  sendError.value = ''
  try {
    await command({ kind: 'p2p_message', order: p.order.id, body })
    if (session !== token.value) return
    draft.value = ''
    trail.value = []
    await read()
  } catch (e) {
    if (session === token.value) sendError.value = e.message
  } finally {
    posting.value = false
  }
}
</script>
<style scoped>
.order-chat {
  display: grid;
  gap: 10px;
}
.conversation {
  height: 36vh;
  min-height: 156px;
}
.bubble-row {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 3px;
  margin: 10px 6px;
}
.bubble-row.mine {
  align-items: flex-end;
}
.bubble {
  padding: 8px 12px;
  background: #f1f4f5;
  border-radius: 8px;
  max-width: 84%;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.mine .bubble {
  background: #fff2bd;
}
.compose {
  display: flex;
  align-items: flex-end;
  gap: 8px;
}
.compose .field {
  flex: 1;
  min-width: 0;
}
.compose textarea {
  font-size: 14px;
  width: 100%;
  max-height: 84px;
}
</style>
