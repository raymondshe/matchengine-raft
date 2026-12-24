<template>
  <view v-if="entries.length || notice" class="panel pad trade-recovery">
    <text class="h3">委托请求回报</text>
    <text v-if="notice" class="small block" role="status">{{ notice }}</text>
    <view v-for="e in entries" :key="e.nonce" class="recovery-item">
      <text class="strong block">{{ description(e.body) }}</text>
      <text class="tiny muted block" selectable>原操作编号 {{ e.nonce }}</text>
      <text v-if="e.body.chartPrice" class="tiny muted block">
        K 线取价 · {{ priceOriginLabel(e.body.chartPrice, e.zone) }}
      </text>
      <text v-if="e.body.goodTillDate" class="tiny muted block">
        到期 {{ chartClockLabel(e.body.goodTillDate, e.zone, 'YYYY-MM-DD HH:mm:ss') }} {{ zoneName(e.zone) }}
      </text>
      <text v-if="e.body.contract" class="tiny muted block" selectable>平仓仓位 {{ e.body.contract }}</text>
      <text v-if="e.body.entryExit" class="tiny muted block">含开仓止盈止损</text>
      <text v-if="e.body.followUp" class="tiny muted block">含成交后止盈止损</text>
      <text v-if="checked[e.nonce]" class="small block" role="status">尚无已提交回报</text>
      <text v-if="remaining(e)" class="tiny muted block">可在 {{ remaining(e) }} 秒后按原编号重试</text>
      <view class="recovery-actions">
        <button class="chip" :disabled="busy" @click="inspect(e)">查询原回报</button>
        <button
          v-if="checked[e.nonce]"
          class="chip"
          :disabled="busy || remaining(e) > 0 || (frozen && !['cancel_order','cancel_perp_conditional'].includes(e.body.kind))"
          @click="retry(e)"
        >
          按原编号重试
        </button>
        <button v-if="checked[e.nonce]" class="text-btn" :disabled="busy" @click="inspect(e, true)">
          结束未提交请求
        </button>
      </view>
    </view>
  </view>
</template>
<script setup>
import {spotPegLabel} from '../../utils/spotPeg.js'
import { ref, computed, watch, onScopeDispose } from 'vue'
import {
  command,
  token,
  tradeRequestRevision,
  pendingTradingRequests,
  reconcileTrading
} from '../../services/platform.js'
import { priceOriginLabel } from '../../utils/orderTicket.js'
import { chartClockLabel, zoneName } from '../../utils/chart.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, frozen: Boolean })
const emit = defineEmits(['resolved'])
const checked = ref({}),
  notice = ref(''),
  busy = ref(false),
  now = ref(Date.now()),
  visible = useChartVisibility()
let generation = 0,
  timer
const entries = computed(() => {
  tradeRequestRevision.value
  return pendingTradingRequests(p.owner)
})
function description(b) {
  if (b.kind === 'cancel_perp_conditional') return '撤回条件开仓 ' + b.id
  if (b.kind === 'perp_conditional') return b.symbol+' '+(b.side==='buy'?'条件开多':'条件开空')+' '+b.quantity+' · '+(b.workingType==='mark'?'标记价':'成交价')+(b.direction==='above'?' ≥ ':' ≤ ')+b.triggerPrice
  if (b.kind === 'cancel_order') return '撤回委托 ' + b.id
  const wallet = b.venue === 'perp' ? '合约' : b.wallet === 'margin' ? '逐仓' : '现货'
  const price = b.pegPriceType ? spotPegLabel(b) : b.priceMatch || b.price
  return (
    wallet +
    ' ' +
    (b.intent === 'close' ? '平仓 · ' : '') +
    (b.side === 'buy' ? '买入 ' : '卖出 ') +
    b.quantity +
    ' ' +
    b.symbol +
    (price ? ' · ' + (b.type === 'market' ? '保护价 ' : '委托价 ') + price : '') +
    (b.icebergQty?' · 冰山展示 '+b.icebergQty:'') +
    (b.timeInForce ? ' · ' + b.timeInForce : '')
  )
}
function remaining(e) {
  return Math.max(0, Math.ceil(((e.retryAt || 0) - now.value) / 1000))
}
function resolved(e, r) {
  checked.value = { ...checked.value, [e.nonce]: r.status === 'missing' }
  if (r.status === 'missing') return
  notice.value =
    r.status === 'abandoned'
      ? '原请求已结束'
      : (['cancel_order','cancel_perp_conditional'].includes(e.body.kind) ? '已找到撤单回报' : '已找到原委托') +
        ' · ' +
        (r.item?.id || e.body.id)
  emit('resolved', { entry: e, ...r })
}
async function inspect(e, end = false) {
  if (busy.value || p.owner !== e.owner || !visible.value) return
  const v = generation
  busy.value = true
  notice.value = ''
  try {
    const r = await reconcileTrading(e, end)
    if (v === generation) resolved(e, r)
  } catch (err) {
    if (v === generation) notice.value = err.message
  } finally {
    if (v === generation) busy.value = false
  }
}
async function retry(e) {
  if (busy.value || !checked.value[e.nonce] || remaining(e) > 0 || p.owner !== e.owner) return
  const v = generation
  busy.value = true
  notice.value = ''
  try {
    const item = await command(e.body, e.nonce)
    if (v === generation) resolved(e, { status: 'posted', item })
  } catch (err) {
    if (v === generation) {
      checked.value[e.nonce] = false
      notice.value = err.message
    }
  } finally {
    if (v === generation) busy.value = false
  }
}
watch(
  [() => p.owner, token, visible],
  async ([id, session, active]) => {
    const v = ++generation
    checked.value = {}
    notice.value = ''
    busy.value = false
    if (!id || !session || !active) return
    // A reload only reads receipts. Every new execution needs a user tap.
    for (const e of entries.value) {
      if (v !== generation) break
      await inspect(e)
    }
  },
  { immediate: true }
)
watch(
  [entries, visible],
  () => {
    clearInterval(timer)
    now.value = Date.now()
    if (visible.value && entries.value.some((e) => remaining(e) > 0))
      timer = setInterval(() => {
        now.value = Date.now()
        if (!entries.value.some((e) => remaining(e) > 0)) clearInterval(timer)
      }, 250)
  },
  { immediate: true }
)
onScopeDispose(() => {
  generation++
  clearInterval(timer)
})
</script>
<style scoped>
.trade-recovery {
  display: grid;
  gap: 8px;
}
.recovery-item {
  border-top: 1px solid var(--line);
  padding-top: 9px;
  overflow-wrap: anywhere;
}
.recovery-item text {
  margin-bottom: 4px;
}
.recovery-actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  margin-top: 8px;
}
</style>
