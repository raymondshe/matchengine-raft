<template>
  <view class="entry-history">
    <view class="row-between"
      ><text class="strong">开仓止盈止损</text
      ><button class="chip" :disabled="busy" @click="read">刷新</button></view
    >
    <text v-if="error" class="small down block">{{ error }}</text>
    <view v-for="p in items" :key="p.id" class="entry-record">
      <view class="row-between"
        ><text class="strong">{{ p.symbol }}/USDT · {{ p.side === 'long' ? '多仓' : '空仓' }}</text
        ><text class="small">{{ entryState(p.state) }}</text></view
      >
      <text class="small block">{{ exitSource(p.workingType) }} · 上限 {{ p.quantity }} {{ p.symbol }}</text>
      <text class="small block">止盈 {{ p.takeProfit || '—' }}　止损 {{ p.stopLoss || '—' }}</text>
      <ExitPriceProtection v-if="p.exitProtection" :rule="p.exitProtection"/>
      <text v-if="p.activation" class="tiny muted block"
        >首笔成交 #{{ p.activation.fillSeq }} · {{ p.activation.price }} USDT</text
      >
      <view v-for="a in p.attempts" :key="a.leg" class="entry-result">
        <text class="small block"
          >{{ legName(a.leg) }}触发 {{ a.price }} · 实际成交 {{ a.filled }} {{ p.symbol }}</text
        >
        <text v-if="a.reason" class="tiny muted block">{{ a.reason }}</text
        ><button class="text-btn small" @click="detail = { id: p.id, leg: a.leg }">查看逐仓执行</button>
      </view>
      <text v-if="p.reason" class="tiny muted block">{{ p.reason }}</text>
      <view class="entry-actions">
        <button v-if="p.activation" class="chip" @click="livePage('entryChart', { order: p.id })">
          K 线复盘
        </button>
        <button v-if="['armed', 'waiting'].includes(p.state)" class="chip" @click="confirm = p.id">
          撤销开仓保护
        </button>
      </view>
      <view v-if="confirm === p.id" class="entry-confirm"
        ><text class="small block">确认撤销本组尚未执行的止盈止损？主单和持仓仍按当前状态处理。</text>
        <button class="chip" :disabled="sending" @click="cancel(p.id)">确认撤销</button
        ><button class="chip" :disabled="sending" @click="confirm = ''">返回</button></view
      >
    </view>
    <text v-if="!items.length && !error" class="small muted">{{
      busy ? '读取中…' : '暂无开仓保护记录'
    }}</text>
    <view v-if="next || trail.length" class="row-between"
      ><button class="chip" :disabled="!trail.length || busy" @click="back">上一页</button
      ><button class="chip" :disabled="!next || busy" @click="forward">下一页</button></view
    >
    <Sheet v-if="detail" title="逐仓执行" @close="detail = null">
      <text v-if="lots.error.value" class="down small">{{ lots.error.value }}</text>
      <view v-for="l in lots.items.value" :key="l.contract" class="entry-record">
        <text class="tiny block" selectable>仓位 {{ l.contract }}</text>
        <text class="small block">目标 {{ l.quantity }} · 实际成交 {{ l.filled }}</text>
        <text v-if="l.reason" class="tiny muted block">{{ l.reason }}</text>
        <button v-if="l.order" class="text-btn small" @click="child = l.order">平仓委托回报</button>
      </view>
      <text v-if="!lots.items.value.length && !lots.error.value" class="tiny muted">{{
        lots.busy.value ? '读取中…' : '该次触发没有可平仓位'
      }}</text>
      <view v-if="lots.next.value || lots.trail.value.length" class="row-between"
        ><button class="chip" :disabled="!lots.trail.value.length" @click="lots.back">上一页</button
        ><button class="chip" :disabled="!lots.next.value" @click="lots.forward">下一页</button></view
      >
    </Sheet>
    <Sheet v-if="child" title="平仓委托回报" @close="child = ''"
      ><OrderFills :order-id="child" :owner="owner"
    /></Sheet>
  </view>
</template>
<script setup>
import ExitPriceProtection from '../chart/ExitPriceProtection.vue'
import { computed, ref, watch } from 'vue'
import { useChartVisibility } from '../chart/navigation.js'
import Sheet from '../Sheet.vue'
import OrderFills from '../chart/OrderFills.vue'
import { request, command, token, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { exitSource } from '../../utils/positionExits.js'
import { entryState, legName, validEntryProtection } from '../../utils/entryExits.js'
const props = defineProps({ owner: String, id: String })
const visible = useChartVisibility(),
  confirm = ref(''),
  sending = ref(false),
  detail = ref(null),
  child = ref('')
const path = computed(() =>
  visible.value && props.owner
    ? '/positions/entry-exits' + (props.id ? '?id=' + encodeURIComponent(props.id) : '')
    : ''
)
const { items, busy, error, read, next, trail, forward, back } = useExitPages(path, {
  token,
  request,
  interval: 5000,
  validate: (r) =>
    r.scope === 'mine' &&
    r.owner === props.owner &&
    r.items.every(
      (p) => validEntryProtection(p) && p.owner === props.owner && (!props.id || props.id === p.id)
    )
})
const lots = useExitPages(
  computed(() =>
    visible.value && detail.value
      ? '/positions/entry-exits?id=' + encodeURIComponent(detail.value.id) + '&leg=' + detail.value.leg
      : ''
  ),
  {
    token,
    request,
    validate: (r) =>
      r.scope === 'mine' &&
      r.owner === props.owner &&
      r.items.every((l) => typeof l.contract === 'string' && typeof l.filled === 'string')
  }
)
watch(
  [() => props.owner, () => props.id, token],
  () => {
    confirm.value = ''
    detail.value = null
    child.value = ''
  },
  { flush: 'sync' }
)
async function cancel(id) {
  if (confirm.value !== id || sending.value) return
  const owner = props.owner,
    session = token.value
  sending.value = true
  try {
    const r = await command({ kind: 'cancel_entry_exit', id })
    if (session !== token.value || owner !== props.owner) return
    if (r.id !== id || r.owner !== owner || r.state !== 'cancelled') throw Error('开仓保护撤销回报不匹配')
    confirm.value = ''
    await read()
  } catch (e) {
    if (session === token.value) uni.showToast({ title: e.message, icon: 'none' })
  } finally {
    sending.value = false
  }
}
</script>
<style scoped>
.entry-record {
  padding: 13px 0;
  border-bottom: 1px solid #e9ecef;
  display: grid;
  gap: 5px;
}
.entry-actions,
.entry-confirm {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.entry-result {
  padding-top: 5px;
}
.entry-actions .chip,
.entry-confirm .chip {
  margin: 0;
}
</style>
