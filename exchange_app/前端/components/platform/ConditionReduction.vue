<template>
  <view class="condition-reduction">
    <view v-if="row">
      <view class="row-between"
        ><text class="strong">{{ row.symbol }}/USDT · {{ row.side === 'buy' ? '买入' : '卖出' }}</text
        ><text class="badge">{{ conditionStates[row.state] }}</text></view
      >
      <text class="small muted block"
        >{{ walletName(row.wallet) }} ·
        {{ row.takeProfit && row.stopLoss ? 'OCO 二选一' : row.takeProfit ? '止盈' : '止损' }}</text
      >
      <text v-for="key in legs" :key="key" class="small block">{{ describe(key, row[key]) }}</text>
    </view>
    <text v-if="readError || actionError || issue" class="small down block" role="alert">{{
      readError || actionError || issue
    }}</text>
    <view v-if="pending" class="summary-box">
      <text class="strong">本次减量结果待核对</text>
      <button class="chip" :disabled="busy" @click="lookup">查询原回执</button>
      <button v-if="unseen" class="chip" :disabled="busy" @click="retry">按原编号重试</button>
    </view>
    <template v-else-if="last">
      <text class="strong">减量已受理</text
      ><text class="block"
        >剩余 {{ last.remaining }} {{ last.symbol }} · 已解冻 {{ last.released }} {{ last.asset }}</text
      >
      <text class="small muted block" selectable>减量流水 {{ last.reference }}</text>
      <text v-if="last.marginReturn" class="small block">实际还款 {{ last.marginReturn.repaid }} · 退回可用 {{ last.marginReturn.available }} {{ last.asset }}</text>
      <text v-if="last.marginReturn?.receipt" class="tiny muted block" selectable>还款流水 {{ last.marginReturn.receipt }}</text>
      <button class="chip reduction-chart" @click="chart(last)">回看减量 K 线</button>
      <button v-if="row?.reductionTerms" class="chip" @click="another">继续减量</button>
    </template>
    <template v-else-if="row?.reductionTerms">
      <view class="list-row"
        ><text>当前剩余</text
        ><text class="numeric">{{ row.reductionTerms.remaining }} {{ row.symbol }}</text></view
      >
      <view class="list-row"
        ><text>当前冻结</text><text class="numeric">{{ row.reserved }} {{ row.asset }}</text></view
      >
      <template v-if="!review">
        <text class="label">修改后剩余数量 · {{ row.symbol }}</text>
        <view class="field"
          ><input
            v-model="quantity"
            class="reduce-quantity"
            type="digit"
            maxlength="32"
            placeholder="输入仍需执行的数量"
            @confirm="prepare"
        /></view>
        <button
          class="btn primary wide check-reduction"
          :disabled="busy || frozen || !!readError || !quantity"
          @click="prepare"
        >
          核对减量
        </button>
      </template>
      <view v-else class="reduction-review">
        <text class="strong"
          >剩余 {{ review.body.expected.remaining }} → {{ review.body.remaining }} {{ row.symbol }}</text
        >
        <text class="small block"
          >已成交 {{ review.body.expected.filled }} · 自成交保护已减 {{ review.body.expected.prevented }}
          {{ row.symbol }}</text
        >
        <text class="block"
          >解冻 {{ review.released }} {{ row.asset }}，保留冻结 {{ review.reserved }} {{ row.asset }}</text
        >
        <text class="small block"
          >挂单解冻 {{ review.orderReleased }} · 条件预留解冻 {{ review.conditionReleased }}
          {{ row.asset }}</text
        >
        <text v-if="review.creditReleased!=null" class="small block">其中解除借款冻结 {{ review.creditReleased }} {{ row.asset }} · {{ row.marginCredit.autoRepayAtCancel?'核对原组剩余本息后还款':'转回逐仓可用余额' }}</text>
        <text class="small muted block">{{ effect }}</text>
        <text v-if="stale" class="small down block">委托状态或余量已变，请重新核对。</text>
        <button v-if="stale" class="chip" :disabled="busy" @click="another">载入最新条件</button>
        <template v-else
          ><button
            class="btn primary wide confirm-reduction"
            :disabled="busy || frozen || !!readError"
            @click="submit(review.body)"
          >
            确认减量
          </button>
          <button class="text-btn" :disabled="busy" @click="review = null">返回编辑</button></template
        >
      </view>
    </template>
    <text v-else-if="row" class="small muted">这组条件已结束，可查阅历史回执。</text>
    <button v-if="readError" class="chip" @click="read">重新读取</button>
    <view v-if="(row?.sizeRevision && row.sizeRevision !== '0') || last" class="reduction-history">
      <button class="text-btn" @click="showHistory = !showHistory">
        {{ showHistory ? '收起减量记录' : '查看减量记录' }}
      </button>
      <template v-if="showHistory">
        <view v-for="r in history" :key="r.revision" class="history-row">
          <text class="small strong"
            >{{ when(r.atMs / 1000) }} · {{ r.oldRemaining }} → {{ r.remaining }} {{ r.symbol }}</text
          >
          <text class="small block"
            >解冻 {{ r.released }} {{ r.asset }} · {{ r.orderId ? '已有挂单保留顺位' : '等待触发' }}</text
          >
          <text v-if="r.marginReturn" class="small block">实际还款 {{ r.marginReturn.repaid }} · 退回可用 {{ r.marginReturn.available }} {{ r.asset }}</text>
          <button class="chip" @click="chart(r)">回看减量 K 线</button>
        </view>
        <text v-if="historyError" class="down small">{{ historyError }}</text>
        <button v-if="historyError" class="chip" @click="readHistory">重读减量记录</button>
        <view class="row-between"
          ><button v-if="trail.length" class="chip" @click="back">较新记录</button
          ><button v-if="next" class="chip" @click="forward">更早记录</button></view
        >
      </template>
    </view>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, toRef, watch } from 'vue'
import {
  request,
  token,
  profile,
  refresh,
  livePage,
  walletName,
  when,
  conditionReceipt
} from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
import { useChartVisibility } from '../chart/navigation.js'
import { conditionStates, describe } from '../../utils/spotConditions.js'
import { reductionPreview, validReduction, matchesReduction } from '../../utils/conditionReductions.js'
const p = defineProps({ id: String, owner: String, frozen: Boolean })
const emit = defineEmits(['changed'])
const visible = useChartVisibility(),
  quantity = ref(''),
  review = shallowRef(null),
  last = shallowRef(null),
  issue = ref(''),
  showHistory = ref(false)
const active = computed(() => visible.value && p.owner && p.owner === profile.value?.user?.id && p.id)
const path = computed(() => (active.value ? '/spot/conditions?id=' + encodeURIComponent(p.id) : ''))
const {
  items,
  error: readError,
  read
} = useExitPages(path, {
  token,
  request,
  interval: 4500,
  validate: (r) =>
    r.owner === p.owner && r.items.length === 1 && r.items[0].owner === p.owner && r.items[0].id === p.id
})
const row = computed(() => items.value[0])
const legs = computed(() => ['takeProfit', 'stopLoss'].filter((k) => row.value?.[k]))
const histPath = computed(() =>
  active.value && showHistory.value ? '/spot/conditions/' + encodeURIComponent(p.id) + '/reductions' : ''
)
const {
  items: history,
  error: historyError,
  trail,
  next,
  read: readHistory,
  back,
  forward
} = useExitPages(histPath, {
  token,
  request,
  validate: (r) =>
    r.scope === 'mine' &&
    r.owner === p.owner &&
    r.plan === p.id &&
    r.items.every((x) => x.owner === p.owner && x.id === p.id && validReduction(x))
})
const {
  pending,
  busy,
  error: actionError,
  unseen,
  submit,
  lookup,
  retry
} = useConditionCommand(
  toRef(p, 'owner'),
  computed(() => 'reduce/' + p.id),
  accepted,
  conditionReceipt,
  matchesReduction
)
const stale = computed(
  () =>
    review.value && JSON.stringify(row.value?.reductionTerms) !== JSON.stringify(review.value.body.expected)
)
const effect = computed(() =>
  row.value?.state === 'working'
    ? '只减少已触发子单的剩余数量，保留原挂单顺位。'
    : row.value?.order
      ? '两侧条件同步减量。原挂单保留订单号和同价顺位。'
      : '有效条件同时减量，沿用原触发价和提交顺序。'
)
function prepare() {
  issue.value = ''
  try {
    review.value = reductionPreview(row.value, quantity.value)
  } catch (e) {
    issue.value = e.message
  }
}
function another() {
  last.value = null
  review.value = null
  quantity.value = ''
  issue.value = ''
  actionError.value = ''
  read()
}
function accepted(r) {
  if (r.id !== p.id) return
  last.value = r
  review.value = null
  quantity.value = ''
  read()
  if (showHistory.value) readHistory()
  refresh(false).catch(() => {})
  emit('changed')
}
function chart(r) {
  livePage('conditionChart', { order: p.id, revision: r.revision })
}
watch(
  [() => p.id, () => p.owner, token],
  () => {
    last.value = null
    review.value = null
    quantity.value = ''
    issue.value = ''
    showHistory.value = false
  },
  { flush: 'sync' }
)
</script>
<style scoped>
.condition-reduction,
.reduction-review {
  display: grid;
  gap: 9px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.condition-reduction .block {
  margin-top: 5px;
}
.reduction-review,
.history-row {
  padding: 10px 0;
  border-top: 1px solid #e8ebef;
}
.condition-reduction .chip,
.reduction-history .text-btn {
  justify-self: start;
}
</style>
