<template>
  <view class="exit-status">
    <view class="exit-head"
      ><text class="strong">{{ plan.symbol }}/USDT · {{ plan.side === 'long' ? '多仓' : '空仓' }} · {{ plan.trailing ? '跟踪止损' : '止盈止损' }}</text
      ><text class="exit-state" :class="{ armed: plan.state === 'armed' }">{{
        exitStateText(plan)
      }}</text></view
    >
    <button v-if="plan.ladder && !insideLadder" class="text-btn small open-ladder" @click="livePage('exitLadder',{order:plan.ladder,symbol:plan.symbol,section:'group'})">分档止盈止损 · 第 {{ plan.tier }} 档 · 查看整组 ›</button>
    <text class="muted block small"
      >{{ exitSource(plan.workingType) }} ·
      {{ plan.quantity ? '最多 ' + fmt(plan.state === 'armed' ? (plan.coverage?.cap ?? plan.quantity) : plan.quantity) + ' ' + plan.symbol : '全部可平' }}</text
    >
    <text v-if="plan.selfTradePreventionMode" class="muted block small">自成交保护 · {{ preventionNames[plan.selfTradePreventionMode] }}</text>
    <ExitCoverage v-if="plan.coverage" :plan="plan" :zone="zone" :viewable="viewable" @changed="$emit('changed')" @view-lot="$emit('view-lot',$event)" />
    <view v-if="plan.trailing" class="exit-trailing">
      <view class="exit-row"><text>激活条件</text><text>{{ plan.trailing.activationPrice ? fmt(plan.trailing.activationPrice)+' USDT' : '立即激活' }} · 回调 {{ plan.trailing.callbackRate }}%</text></view>
      <view class="exit-row"><text>设置时参考价</text><text>{{ fmt(plan.trailing.referencePrice) }} USDT</text></view>
      <template v-if="plan.trailing.activatedMs != null">
        <view class="exit-row"><text>实际激活价</text><text>{{ fmt(plan.trailing.activatedPrice) }} USDT</text></view>
        <text class="block tiny muted">{{ date(plan.trailing.activatedMs) }}</text>
        <view class="exit-row"><text>{{ plan.side === 'long' ? '跟踪高点' : '跟踪低点' }}</text><text>{{ fmt(plan.trailing.extreme) }} USDT</text></view>
        <view class="exit-row"><text>回调触发线</text><text class="strong">{{ fmt(plan.trailing.stopPrice) }} USDT</text></view>
      </template>
    </view>
    <view v-for="[key, label] in exitLegs" :key="key">
      <view v-if="plan[key]" class="exit-row"
        ><text
          >{{ label }} {{ aboveReference(plan.side, key) ? '≥' : '≤' }}
          {{ fmt(plan[key].trigger) }}</text
        ><text>{{
          exitExecutionLabel(plan[key])
        }}</text></view
      >
      <text v-if="plan.triggerEstimates?.[key]" class="block tiny muted target-history">设单试算 · {{targetText(plan.triggerEstimates[key])}} · {{plan.triggerEstimates[key].quantity}} {{plan.symbol}} 预估净盈亏 {{plan.triggerEstimates[key].net}} USDT，已扣预计平仓费 {{plan.triggerEstimates[key].exitFee}} USDT</text>
    </view>
    <ExitPriceProtection v-if="plan.exitProtection" :rule="plan.exitProtection"/>
    <text class="block tiny muted">设置于 {{ date(plan.createdMs) }}</text>
    <text v-if="plan.leg" class="block exit-observation"
      >{{ {takeProfit:'止盈',stopLoss:'止损',trailingStop:'跟踪止损'}[plan.leg] }}触发 · {{ fmt(plan.observedPrice) }} USDT ·
      {{ date(plan.observedMs) }}</text
    >
    <text v-if="plan.observedSeq" class="block tiny muted">触发成交序号 {{ plan.observedSeq }}</text>
    <button v-if="chartSamples.length" class="text-btn exit-chart-link" @click="openChart">{{ plan.exitProtection?.samples.length ? '回看价差 K 线' : plan.observedPrice ? '回看触发 K 线' : '回看跟踪 K 线' }}</button>
    <view v-if="plan.order" class="exit-child">
      <text class="strong">只减仓委托 · {{ childState }}</text>
      <PricingSnapshot v-if="plan.order.initialPricing" heading="触发时盘口" :quote="plan.order.initialPricing" :order-id="plan.order.id" revision="0" :zone="zone"/>
      <text>成交 {{ fmt(plan.order.filled) }} / {{ fmt(plan.order.quantity) }} {{ plan.symbol }}</text>
      <text v-if="plan.order.preventedQuantity && plan.order.preventedQuantity !== '0'">保护到期 {{ fmt(plan.order.preventedQuantity) }} {{ plan.symbol }}</text>
      <text class="tiny muted"
        >{{ plan.order.type === 'market' ? '保护价' : '委托价' }} {{ fmt(plan.order.price) }} USDT ·
        未成交 {{ fmt(plan.order.remaining) }}</text
      >
      <text class="tiny muted id">委托号 {{ plan.order.id }}</text>
      <button
        v-if="plan.order.filled !== '0'"
        class="show-exit-fills"
        :aria-expanded="showFills"
        @click="showFills = !showFills"
      >
        {{ showFills ? '收起成交' : '查看成交与复盘'
        }}<text v-if="plan.order.lastFillPrice"> · 最近 {{ fmt(plan.order.lastFillPrice) }} USDT</text>
      </button>
      <OrderFills v-if="showFills" :plan="plan" :zone="zone" />
    </view>
    <text v-if="plan.reason" class="block exit-reason">{{ plan.reason }}</text>
    <view v-if="target" class="exit-actions">
      <template v-if="confirm === target.id">
        <text class="small">{{
          plan.state === 'armed' ? (plan.ladder ? '只撤销本仓第 '+plan.tier+' 档条件？' : plan.coverage ? '撤销当前仓位的触发条件？' : '撤销本组全部触发条件？') : '撤回这笔委托的未成交余量？'
        }}</text>
        <button class="chip" :disabled="busy" @click="confirm = ''">返回</button>
        <button class="chip cancel-exit-confirm" :disabled="busy" @click="cancel">确认撤销</button>
      </template>
      <button v-else class="chip cancel-exit" @click="confirm = target.id">
        {{ plan.state === 'armed' ? '撤销条件' : '撤回委托' }}
      </button>
    </view>
    <text v-if="error" class="down block tiny">{{ error }}</text>
  </view>
</template>
<script setup>
import ExitPriceProtection from './ExitPriceProtection.vue'
import ExitCoverage from './ExitCoverage.vue'
import PricingSnapshot from './PricingSnapshot.vue'
import { targetText } from '../../utils/exitTargets.js'
import { exitExecutionLabel } from '../../utils/positionExits.js'
import { computed, ref, watch } from 'vue'
import OrderFills from './OrderFills.vue'
import { preventionNames } from '../../utils/selfTrade.js'
import { command, token, stateName, livePage } from '../../services/platform.js'
import { exitLegs, exitSource, exitStateText, aboveReference, exitChartSamples } from '../../utils/positionExits.js'
import { zoneOffsetLabel, chartDate, chartZoneParam } from '../../utils/chart.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
const p = defineProps({insideLadder:Boolean,
    plan: { type: Object, required: true },
    viewable:Boolean,
    zone: { type: String, default: 'Asia/Shanghai' }
  }),
  emit = defineEmits(['changed','view-lot'])
const date = (t) =>
  chartDate(t, p.zone, 'YYYY-MM-DD HH:mm:ss.SSS') + ' ' + (zoneOffsetLabel(t, p.zone))
const chartSamples = computed(() => exitChartSamples(p.plan))
function openChart() {
  if (chartSamples.value.length) livePage('exitChart', {order: p.plan.id, zone: chartZoneParam(p.zone)})
}
const childState = computed(() => {
  const order = p.plan.order
  if (order?.filled !== '0' && order?.remaining !== '0') {
    if (order?.state === 'cancelled') return '部分成交，余量已撤'
    if (order?.state === 'open') return '部分成交，余量挂单中'
  }
  return stateName(order?.state)
})
const confirm = ref(''),
  showFills = ref(false),
  busy = ref(false),
  error = ref('')
const target = computed(() =>
  p.plan.state === 'armed'
    ? { kind: 'cancel_position_exit', id: p.plan.id }
    : p.plan.order?.state === 'open'
      ? { kind: 'cancel_order', id: p.plan.order.id }
      : null
)
watch(
  [() => target.value?.id, token],
  () => {
    confirm.value = ''
    error.value = ''
  },
  { flush: 'sync' }
)
async function cancel() {
  const op = target.value,
    session = token.value
  if (!op || op.id !== confirm.value || busy.value) return
  busy.value = true
  try {
    await command(op)
    if (session === token.value) {
      confirm.value = ''
      emit('changed')
    }
  } catch (e) {
    if (session === token.value) {
      error.value = e.message
      emit('changed')
    }
  } finally {
    busy.value = false
  }
}
</script>
<style scoped>
.exit-status {
  padding: 11px 0;
  font-size: 12px;
  line-height: 1.55;
  font-variant-numeric: tabular-nums;
  color: #273740;
}
.show-exit-fills {
  text-align: left;
  font-size: 12px;
  color: #255f79;
  padding: 4px 0;
  width: 100%;
}
.exit-head,
.exit-row,
.exit-actions {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.exit-state {
  color: #61727f;
}
.armed {
  color: #126852;
}
.exit-row {
  padding: 3px 0;
}
.exit-row > :last-child {
  color: #536772;
}
.exit-child {
  background: #f5f7f8;
  padding: 8px 10px;
  margin-top: 5px;
  border-radius: 6px;
  display: grid;
  gap: 2px;
}
.id {
  overflow-wrap: anywhere;
}
.exit-reason,
.exit-observation {
  margin-top: 4px;
}
.exit-actions {
  justify-content: flex-end;
  flex-wrap: wrap;
  margin-top: 6px;
}
</style>
