<template>
  <view class="list-resize">
    <view class="row-between"><text class="strong">{{ row.symbol }}/USDT</text><text class="small muted">{{ walletName(row.wallet) }}</text></view>
    <text class="tiny muted block" selectable>主单 {{ row.id }}</text>
    <text v-if="issue || actionError || historyError" class="small down block" role="alert">{{issue || actionError || historyError}}</text>
    <view v-if="pending" class="actions">
      <button class="chip" :disabled="busy" @click="lookup">查询原回执</button>
      <button v-if="unseen" class="chip" :disabled="busy" @click="retry">原编号重试</button>
    </view>
    <template v-else-if="last">
      <text class="strong block">数量调整已受理</text>
      <text class="block">{{ label(last.leg) }} {{ prior(last) }} → {{ last.remaining }} {{ row.symbol }}</text>
      <text v-if="last.leg==='working'" class="small block">保留原排队顺位 · 解除冻结 {{ last.released }} {{ last.asset }}</text>
      <text v-if="last.leg==='working' && last.before.lockedProceeds!=null" class="small block">已锁定成交所得 {{ last.before.lockedProceeds }} {{ row.symbol }}</text>
      <text v-if="last.repayment" class="small block" selectable>还款 {{last.repaid}} · 退回可用 {{last.available}} {{last.asset}} · {{last.repayment}}</text>
      <text v-if="last.movement" class="tiny muted block" selectable>解冻流水 #{{ last.movement }}</text>
      <button v-if="row.reductionTerms" class="chip" @click="reset">继续调整</button>
    </template>
    <template v-else-if="row.reductionTerms">
      <view v-if="row.sizing==='fixed' && !review" class="actions" aria-label="调整对象">
        <button v-for="key in ['working','pending']" :key="key" class="chip" :class="{on:leg===key}" @click="choose(key)">{{ label(key) }}</button>
      </view>
      <view v-if="!review">
        <text class="label">修改后{{label(leg)}} · {{row.symbol}}</text>
        <view class="field"><input v-model="quantity" class="list-size-input" type="digit" maxlength="32" :placeholder="'当前 '+currentSize+' '+row.symbol" @confirm="prepare" /></view>
        <text class="small muted block">{{leg==='working'?'已成交 '+row.working.filled+' '+row.symbol+'，余量按原价、原顺位继续挂单。':'主单全成后按调整数量启用'+(row.takeProfit && row.stopLoss?'止盈和止损。':'后续条件。')}}</text>
        <button class="btn primary wide list-size-review" :disabled="frozen || busy || !quantity" @click="prepare">核对减量</button>
      </view>
      <view v-else>
        <text class="strong block">{{label(leg)}} {{review.old}} → {{review.body.remaining}} {{row.symbol}}</text>
        <text class="small block">主单限价 {{review.body.expected.price}} USDT · 已成交 {{review.body.expected.filled}} {{row.symbol}}</text>
        <text v-if="leg==='working'" class="small block">调整后主单总量 {{review.workingTotal}} {{row.symbol}} · 解除冻结 {{review.released}} {{review.asset}}</text>
        <text v-if="leg==='working' && review.body.expected.lockedProceeds!=null" class="small block">已锁定的 {{review.body.expected.lockedProceeds}} {{row.symbol}} 继续用于后续卖单。</text>
        <text v-if="leg==='working' && row.sizing==='fixed'" class="small block">后续条件仍按 {{row.specified}} {{row.symbol}} 启用。</text>
        <text v-if="leg==='working' && row.wallet!=='spot' && review.body.expected.repayOnCancel" class="small block">解冻款按原委托授权归还未偿本息。</text>
        <text v-if="leg==='pending'" class="small block">当前主单余量 {{review.body.expected.remaining}} {{row.symbol}}，本次调整没有资金划动。</text>
        <text v-if="stale" class="small down block">委托已经变化，请重新核对。</text>
        <view class="actions"><button class="chip" :disabled="busy" @click="reset">重新填写</button><button class="btn primary list-size-confirm" :disabled="frozen || busy || stale" @click="submit(review.body)">确认减量</button></view>
      </view>
    </template>
    <view v-else class="small muted block">{{ review ? '核对期间主单进度已变化。' : '' }}主单已成交 {{row.working.filled}} {{row.symbol}}{{row.actual!=null?'，全成时核算后续数量 '+row.actual+' '+row.symbol:'。'}}</view>
    <view v-if="recent.length || next || trail.length" class="history">
      <text class="strong">{{last?'此前调整':'数量调整记录'}}</text>
      <view v-for="x in recent" :key="x.revision" class="entry"><view class="row-between"><text>{{label(x.leg)}}</text><text>{{prior(x)}} → {{x.remaining}} {{row.symbol}}</text></view>
        <text class="tiny muted block">{{when(x.createdMs/1000)}}{{x.movement?' · 解冻 '+x.released+' '+x.asset+' · 流水 #'+x.movement:''}}</text>
        <text v-if="x.repayment" class="tiny muted block">还款 {{x.repaid}} · 退回可用 {{x.available}} {{x.asset}}</text>
      </view>
      <view v-if="next || trail.length" class="actions"><button v-if="trail.length" class="chip" @click="back">上一页</button><button v-if="next" class="chip" @click="forward">下一页</button></view>
    </view>
  </view>
</template>
<script setup>
import { computed, ref, toRef, watch } from 'vue'
import { useConditionCommand } from '../../services/conditionCommand.js'
import { useExitPages } from '../../services/exitPages.js'
import { conditionReceipt, request, token, walletName, when } from '../../services/platform.js'
import { listReductionPreview, validListReduction } from '../../utils/spotListReductions.js'
const p = defineProps({ row: Object, owner: String, frozen: Boolean })
const emit = defineEmits(['changed'])
const leg = ref('working'),
  quantity = ref(''),
  review = ref(null),
  last = ref(null),
  issue = ref('')
const currentSize = computed(() => (leg.value === 'working' ? p.row.working.remaining : p.row.specified))
const label = (k) => (k === 'working' ? '主单余量' : '后续数量')
const prior = (x) => (x.leg === 'working' ? x.before.remaining : x.before.pendingQuantity)
const path = computed(() =>
  p.owner && p.row.owner === p.owner
    ? '/spot/order-lists/' + encodeURIComponent(p.row.id) + '/reductions'
    : ''
)
const {
  items,
  next,
  trail,
  back,
  forward,
  read,
  error: historyError
} = useExitPages(path, {
  request,
  token,
  interval: 0,
  validate: (v) =>
    v.owner === p.owner &&
    v.id === p.row.id &&
    v.scope === 'mine' &&
    Array.isArray(v.items) &&
    v.items.every((x) => x.owner === p.owner && x.id === p.row.id && validListReduction(x))
})
const recent = computed(() =>
  last.value ? items.value.filter((x) => x.revision !== last.value.revision) : items.value
)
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
  computed(() => 'reduce-list/' + p.row.id),
  (item) => {
    last.value = item
    review.value = null
    read()
    emit('changed')
  },
  conditionReceipt,
  validListReduction
)
const stale = computed(
  () =>
    review.value &&
    Object.keys(review.value.body.expected).some(
      (k) => review.value.body.expected[k] !== p.row.reductionTerms?.[k]
    )
)
function reset() {
  quantity.value = ''
  review.value = null
  last.value = null
  issue.value = ''
}
function choose(value) {
  leg.value = value
  reset()
}
function prepare() {
  issue.value = ''
  try {
    review.value = listReductionPreview(p.row, leg.value, quantity.value)
  } catch (e) {
    issue.value = e.message
  }
}
watch([() => p.row.id, () => p.owner, token], () => choose('working'))
</script>
<style scoped>
.list-resize {
  min-width: 0;
  overflow-wrap: anywhere;
}
.list-resize .block {
  margin: 6px 0;
}
.actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin: 8px 0;
}
.label {
  display: block;
  margin: 12px 0 5px;
}
.history {
  border-top: 1px solid #e4e7eb;
  margin-top: 14px;
  padding-top: 10px;
}
.entry {
  padding: 7px 0;
  border-bottom: 1px solid #edf0f2;
}
.on {
  background: #fff6d9;
  color: #705600;
}
.list-size-review {
  margin-top: 8px;
}
</style>
