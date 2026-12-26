<template>
  <view class="condition-history">
    <view class="section-head"
      ><text class="h3">条件委托记录</text
      ><button class="text-btn" :disabled="busy" @click="read">刷新记录</button></view
    >
    <view class="tabs"
      ><button
        v-for="(label, key) in filters"
        :key="key"
        :class="['tab', { on: filter === key }]"
        @click="filter = key"
      >
        {{ label }}
      </button></view
    >
    <text v-if="error || actionError" class="small down block" role="alert">{{
      error || actionError
    }}</text>
    <view v-if="pending" class="receipt-check"
      ><text class="small">撤销回执</text
      ><button class="chip" :disabled="sending" @click="lookup">查询原回执</button>
      <button v-if="unseen" class="chip" :disabled="sending" @click="retry">原编号重试</button></view
    >
    <view v-for="r in items" :key="r.id" class="condition-record">
      <view class="row-between"
        ><text class="strong"
          >{{ r.takeProfit && r.stopLoss ? 'OCO' : r.takeProfit ? '止盈' : '止损' }} ·
          {{ r.side === 'buy' ? '买入' : '卖出' }} {{ r.quantity }} {{ r.symbol }}</text
        ><text class="small">{{ conditionStates[r.state] }}</text></view
      >
      <text class="tiny muted block">{{ walletName(r.wallet) }} · {{ when(r.createdAt / 1000) }}</text>
      <text v-if="r.selfTradePreventionMode" class="small muted block">自成交保护 · {{ preventionNames[r.selfTradePreventionMode] }}</text>
      <text v-if="r.preventedQuantity && r.preventedQuantity !== '0'" class="small block">同组条件已因保护减少 {{ r.preventedQuantity }} {{ r.symbol }}</text>
      <text v-if="r.takeProfit" class="small block">{{ describe('takeProfit', r.takeProfit) }}</text>
      <text v-if="r.stopLoss" class="small block">{{ describe('stopLoss', r.stopLoss) }}</text>
      <text v-if="r.observedSeq" class="small block"
        >{{ legNames[r.winner]
        }}{{ r.takeProfit?.execution === 'maker' && r.winner === 'takeProfit' ? '首次成交' : '已触发' }} ·
        {{ r.observedPrice }} USDT · 逐笔 #{{ r.observedSeq }}</text
      >
      <template v-for="k in ['takeProfit','stopLoss']" :key="k"><view v-if="checkedTrail(r,k)" class="small trail-progress">
        <text class="block">{{legNames[k]}} · {{ {waiting:'等待开始跟踪',tracking:'跟踪中',triggered:'回调已触发',ended:'跟踪已结束'}[r.trailing[k].status] }}</text>
        <text v-if="r.trailing[k].extreme" class="block">跟踪{{r.side==='sell'?'最高':'最低'}}价 {{r.trailing[k].extreme.price}} · 回调触发线 {{r.trailing[k].stopPrice}} USDT</text>
      </view></template>
      <PricingSnapshot v-if="conditionSample(r)?.quote" heading="实际盘口取价" :quote="r.executionPricing.quote" :order-id="r.order?.id" revision="0"/>
      <text v-if="r.executionPricing?.reason" class="small block">触发盘口 · {{r.executionPricing.reason}}</text>
      <text v-if="r.order" class="small block"
        >已成交 {{ r.order.filled }} {{ r.symbol }} · 余量 {{ r.order.remaining }}</text
      >
      <text v-if="active(r)" class="small muted block">当前冻结 {{ r.reserved }} {{ r.asset }}</text>
      <text v-if="r.order?.preventedQuantity && r.order.preventedQuantity !== '0'" class="small block">子单保护到期 {{ r.order.preventedQuantity }} {{ r.symbol }}</text>
      <text v-if="r.marginCredit" class="small block">{{ marginEffects[r.marginCredit.sideEffectType] }} · 本组借入 {{ r.marginCredit.borrowed }} {{ r.asset }} · 剩余本金 {{ r.marginCredit.openPrincipal }} {{ r.asset }}</text>
      <text v-if="r.reason" class="tiny muted block">{{ r.reason }}</text>
      <view class="record-actions">
        <button class="chip" @click="livePage('conditionChart', { order: r.id })">
          {{ r.observedSeq ? '查看触发 K 线' : '查看参考 K 线' }}
        </button>
        <button v-if="['stopLoss','takeProfit'].some(k=>checkedTrail(r,k))" class="chip" @click="livePage('conditionChart',{order:r.id,mode:'trailing'})">复盘跟踪轨迹</button>
        <button v-if="conditionSample(r)?.quote" class="chip condition-peg-chart" @click="livePage('conditionChart',{order:r.id,mode:'pricing'})">复盘条件盘口</button>
        <button v-if="r.marginCredit" class="chip condition-loans" @click="creditId=r.id">本组借还流水</button>
        <button v-if="r.order" class="chip" @click="receiptId = r.order.id">成交回报</button>
        <button v-if="r.reductionTerms || (r.sizeRevision && r.sizeRevision!=='0')" class="chip condition-size-entry" @click="reduceId=r.id">{{r.reductionTerms?'保留顺位减量':'减量记录'}}</button>
        <button
          v-if="editable && r.state === 'armed'"
          class="chip"
          :disabled="!!pending"
          @click="$emit('edit', r)"
        >
          修改条件
        </button>
        <button v-if="active(r)" class="chip" :disabled="!!pending" @click="confirm = r">
          撤销{{ r.state === 'working' ? '剩余委托' : '条件单' }}
        </button>
      </view>
    </view>
    <text v-if="!items.length && !busy && !error" class="small muted block">暂无条件委托</text>
    <view v-if="trail.length || next" class="row-between"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><text class="tiny muted">第 {{ trail.length + 1 }} 页</text
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
    <Sheet v-if="confirm" title="撤销条件委托" @close="confirm = null">
      <text class="block"
        >{{ walletName(confirm.wallet) }} · {{ confirm.side === 'buy' ? '买入' : '卖出' }}
        {{ confirm.quantity }} {{ confirm.symbol }}</text
      >
      <text class="small muted block">撤销尚未成交的余量，释放剩余冻结资产。</text>
      <button class="btn primary wide section-gap" :disabled="sending" @click="cancel">确认撤销</button>
    </Sheet>
    <Sheet v-if="receiptId" title="子单成交回报" @close="receiptId = ''"
      ><OrderFills :order-id="receiptId"
    /></Sheet>
    <Sheet v-if="creditPlan" title="条件委托借还流水" @close="creditId=''"><MarginConditionHistory :owner="owner" :plan="creditPlan" /></Sheet>
    <Sheet v-if="reduceId" title="条件委托减量" @close="reduceId=''"><ConditionReduction :id="reduceId" :owner="owner" :frozen="!!profile?.user.frozen" @changed="changed"/></Sheet>
  </view>
</template>
<script setup>
import {checkedTrail} from '../../utils/spotTrailing.js'
import {conditionSample} from '../../utils/spotPeg.js'
import { preventionNames } from '../../utils/selfTrade.js'
import { computed, ref, watch, toRef } from 'vue'
import PricingSnapshot from '../chart/PricingSnapshot.vue'
import OrderFills from '../chart/OrderFills.vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
import { request, token, profile, refresh, livePage, when, walletName } from '../../services/platform.js'
import {marginEffects} from '../../utils/marginCredit.js'
import MarginConditionHistory from './MarginConditionHistory.vue'
import ConditionReduction from './ConditionReduction.vue'
import { conditionStates, legNames, describe } from '../../utils/spotConditions.js'
const p = defineProps({
  owner: String,
  listId: String,
  conditionId: String,
  symbol: String,
  wallet: { type: String, default: 'all' },
  editable: Boolean,
  revision: Number
})
const emit = defineEmits(['edit', 'changed'])
const filters = { active: '委托中', closed: '已结束', all: '全部' },
  filter = ref(p.listId||p.conditionId?'all':'active'),
  confirm = ref(null),
  receiptId = ref('')
const creditId=ref(''), creditPlan=computed(()=>items.value.find(r=>r.id===creditId.value && r.owner===p.owner))
const reduceId=ref('')
const visible = useChartVisibility()
const scope = computed(() =>
  p.owner && visible.value ? '/spot/conditions?wallet=' + p.wallet + '&state=' + filter.value + (p.symbol ? '&symbol='+encodeURIComponent(p.symbol) : '') + (p.listId?'&list='+encodeURIComponent(p.listId):'') + (p.conditionId?'&id='+encodeURIComponent(p.conditionId):'') : ''
)
const { items, next, trail, busy, error, back, forward, read } = useExitPages(scope, {
  token,
  request,
  interval: 4500,
  revision: computed(() => p.revision),
  validate: (r) =>
    r.owner === p.owner &&
    r.scope === 'mine' &&
    r.items.every(
      (x) =>
        x.owner === p.owner && (!p.conditionId || x.id===p.conditionId) && (!p.symbol || x.symbol===p.symbol) &&
        x.state in conditionStates &&
        (p.wallet === 'all' || (p.wallet === 'margin' ? 'margin:'+x.symbol : 'spot') === x.wallet)
    )
})
const active = (r) => r.state === 'armed' || r.state === 'working'
const {
  pending,
  busy: sending,
  error: actionError,
  unseen,
  submit,
  lookup,
  retry
} = useConditionCommand(
  toRef(p, 'owner'),
  computed(() => 'cancel/' + p.wallet),
  (r) => {
    refresh(false)
    changed(r)
  }
)
function changed(receipt) {
  read()
  emit('changed', receipt)
}
watch([scope, token], () => {
  confirm.value = null
  receiptId.value = ''
})
function cancel() {
  const row = confirm.value
  confirm.value = null
  if (row) submit({ kind: 'cancel_spot_condition', id: row.id })
}
</script>
<style scoped>
.condition-record {
  padding: 12px 0;
  border-bottom: 1px solid #e9ecef;
}
.condition-record .block {
  margin-top: 5px;
}
.record-actions,
.receipt-check {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  margin-top: 9px;
}
.condition-history > .muted {
  margin: 12px 0;
}
</style>
