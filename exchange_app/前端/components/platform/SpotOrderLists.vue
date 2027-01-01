<template>
  <view class="order-lists">
    <view class="section-head"
      ><text class="h3">组合委托记录</text
      ><button class="text-btn" :disabled="busy" @click="read">刷新</button></view
    >
    <text v-if="error || actionError || editIssue" class="small down block" role="alert">{{
      error || actionError || editIssue
    }}</text>
    <view v-if="pending" class="actions"
      ><button class="chip" @click="lookup">查询撤销回执</button
      ><button v-if="unseen" class="chip" @click="retry">原编号重试</button></view
    >
    <view v-for="r in items" :key="r.id" class="list-record">
      <view class="row-between"
        ><text class="strong">{{ walletName(r.wallet) }} · {{ r.symbol }}/USDT</text
        ><text class="badge">{{ names[r.state] || r.state }}</text></view
      >
      <text class="tiny muted block" selectable>主单 {{ r.id }}</text>
      <text class="small block"
        >限价{{ r.working.side === 'buy' ? '买入' : '卖出' }} {{ r.working.quantity }} ·
        {{ r.working.price }} USDT · {{ r.working.timeInForce }}</text
      >
      <text class="small block">主单成交 {{ r.working.filled }} / {{ r.working.quantity }} {{ r.symbol }}</text>
      <text class="small block"
        >后续{{ r.side === 'buy' ? '买回' : '卖出' }} ·
        {{ r.sizing === 'proceeds' ? (r.takeProfit && r.stopLoss ? '锁定成交所得 · OPOCO' : '锁定成交所得 · OPO') : r.sizing === 'net' ? '按实际净得' : r.specified + ' ' + r.symbol
        }}{{ r.actual !== null ? ' · 启用时核算 ' + r.actual + ' ' + r.symbol : '' }}</text
      >
      <view v-if="r.proceeds" class="proceeds">
        <text v-if="r.activation==='waiting'">已为后续卖单锁定 {{ r.proceeds.held }} {{ r.symbol }}</text>
        <text v-else>转入后续委托 {{ r.proceeds.assigned }} · 退回可用 {{ r.proceeds.returned }} {{ r.symbol }}</text>
        <text v-if="r.proceeds.releaseMovement" class="tiny muted" selectable>结转流水 #{{r.proceeds.releaseMovement}}</text>
      </view>
      <text
        v-for="k in ['takeProfit', 'stopLoss'].filter((k) => effective(r, k))"
        :key="k"
        class="tiny block"
        >{{ describe(k, effective(r, k)) }}</text
      >
      <text v-if="r.plan" class="tiny muted block"
        >后续条件第 {{ r.planRevision }} 版 · 有效委托数量 {{ r.effectiveQuantity }} {{ r.symbol }}</text
      >
      <text v-if="r.pendingMargin" class="small block">后续{{ marginEffects[r.pendingMargin.sideEffectType] }}{{r.pendingMargin.maxBorrow!=null?' · 借款上限 '+r.pendingMargin.maxBorrow+' '+(r.working.side==='buy'?r.symbol:'USDT'):''}}</text>
      <text v-if="r.activationFill" class="tiny muted block"
        >主单最后一笔 #{{ r.activationFill.seq }} · {{ r.activationFill.price }} USDT ·
        {{ when(r.activationFill.at / 1000) }}</text
      >
      <text v-if="r.winner" class="small block"
        >已触发{{ r.winner === 'stopLoss' ? '止损' : '止盈'
        }}{{ r.child ? ' · 后续成交 ' + r.child.filled + ' ' + r.symbol : '' }}</text
      >
      <text v-if="r.reason" class="small block">{{ r.reason }}</text>
      <view class="actions"
        ><button class="chip" @click="fills = r.id">主单成交明细</button>
        <button v-if="r.reductionTerms || r.listRevision && r.listRevision!=='0'" class="chip list-resize-entry" @click="resizeId=r.id">{{ r.state==='waiting'?'调整组合数量':'数量调整记录' }}</button>
        <button v-if="r.activationFill" class="chip" @click="livePage('fillChart', { order: r.id, fill: r.activationFill.seq })">
          主单全成 K 线
        </button>
        <button v-if="r.child" class="chip" @click="fills = r.child.id">后续成交明细</button>
        <button v-if="r.plan && r.winner" class="chip" @click="livePage('conditionChart', { order: r.plan })">
          后续触发 K 线
        </button>
        <button v-if="r.plan" class="chip" @click="versions = r.id">后续版本记录</button>
        <button v-if="editable && r.state === 'armed'" class="chip" @click="edit(r)">修改后续条件</button>
        <button v-if="r.plan && ['armed', 'working'].includes(r.state)" class="chip" @click="reduceId = r.plan">
          后续条件减量
        </button>
        <button v-if="r.canCancel" class="chip" :disabled="sending || !!pending" @click="confirm = r">
          撤销组合余量
        </button></view
      >
    </view>
    <text v-if="!items.length && !busy && !error" class="small muted">暂无组合委托</text>
    <view v-if="next || trail.length" class="actions"
      ><button v-if="trail.length" class="chip" @click="back">上一页</button
      ><button v-if="next" class="chip" @click="forward">下一页</button></view
    >
    <Sheet v-if="resizeRow" title="组合委托数量" @close="resizeId=''">
      <SpotListReduction :key="resizeRow.id" :row="resizeRow" :owner="owner" :frozen="!!profile?.user.frozen" @changed="changed" />
    </Sheet>
    <Sheet v-if="versions" title="后续条件版本" @close="versions = ''"
      ><SpotConditionHistory :owner="owner" :list-id="versions" @changed="changed"
    /></Sheet>
    <Sheet v-if="reduceId" title="条件委托减量" @close="reduceId = ''"
      ><ConditionReduction :id="reduceId" :owner="owner" :frozen="!!profile?.user.frozen" @changed="changed"
    /></Sheet>
    <Sheet v-if="fills" title="逐笔成交" @close="fills = ''"><OrderFills :order-id="fills" /></Sheet>
    <Sheet v-if="confirm" title="撤销组合余量" @close="confirm = null"
      ><text class="block" selectable>主单 {{ confirm.id }}</text>
      <text class="small block"
        >{{
          confirm.state === 'waiting' ? '撤销尚未成交的主单及其待启用条件。' : '撤销后续条件和仍在挂单的余量。'
        }}已成交部分保留。</text
      >
      <text v-if="confirm.activation==='waiting' && confirm.proceeds" class="small block">当前已锁定 {{ confirm.proceeds.held }} {{ confirm.symbol }}。撤单确认时已买到的币将退回现货可用余额。</text>
      <button class="btn primary" :disabled="sending" @click="cancel">确认撤销组合余量</button>
    </Sheet>
  </view>
</template>
<script setup>
import {marginEffects} from '../../utils/marginCredit.js'
import { ref, toRef, computed, watch } from 'vue'
import { token, request, when, walletName, profile, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
import { useChartVisibility } from '../chart/navigation.js'
import { describe, conditionStates, validProceedsList } from '../../utils/spotConditions.js'
import OrderFills from '../chart/OrderFills.vue'
import Sheet from '../Sheet.vue'
import SpotConditionHistory from './SpotConditionHistory.vue'
import ConditionReduction from './ConditionReduction.vue'
import SpotListReduction from './SpotListReduction.vue'
import { validListTerms } from '../../utils/spotListReductions.js'
const p = defineProps({ owner: String, symbol: String, wallet: String, orderId: String, editable: Boolean })
const emit = defineEmits(['changed', 'edit'])
const names = {
  ...conditionStates,
  waiting: '等待主单全成',
  cancelled: '已撤销',
  rejected: '后续未启用',
  queued: '条件已触发'
}
const confirm = ref(null),
  fills = ref(''),
  versions = ref(''),
  reduceId = ref(''),
  resizeId = ref(''),
  editIssue = ref(''),
  visible = useChartVisibility()
const path = computed(() =>
  visible.value && p.owner
    ? '/spot/order-lists?wallet=' +
      (p.wallet || 'all') +
      (p.symbol ? '&symbol=' + encodeURIComponent(p.symbol) : '') +
      (p.orderId ? '&id=' + encodeURIComponent(p.orderId) : '')
    : ''
)
const { items, next, trail, error, busy, back, forward, read } = useExitPages(path, {
  request,
  token,
  interval: 4500,
  validate: (r) =>
    r.owner === p.owner &&
    Array.isArray(r.items) &&
    r.items.every((x) => x.owner === p.owner && validProceedsList(x) && validListTerms(x) && (!p.orderId || x.id === p.orderId) &&
      (!p.symbol || x.symbol === p.symbol) && (!p.wallet || p.wallet === 'all' || x.wallet === (p.wallet === 'margin' ? 'margin:'+x.symbol : p.wallet)))
})
const resizeRow = computed(() => items.value.find(x => x.id===resizeId.value))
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
  computed(() => 'cancel-list/' + (p.wallet || 'all') + '/' + (p.symbol || 'all')),
  () => {
    confirm.value = null
    changed()
  }
)
function changed() {
  read()
  emit('changed')
}
function effective(r, key) {
  return r.plan ? (key === 'takeProfit' ? r.effectiveTake : r.effectiveStop) : r[key]
}
async function edit(r) {
  const session = token.value,
    owner = p.owner,
    scope = path.value
  editIssue.value = ''
  try {
    const x = await request('/spot/conditions?id=' + encodeURIComponent(r.plan))
    if (session !== token.value || p.owner !== owner || scope !== path.value) return
    const plan = x.items?.[0]
    if (x.owner !== owner || plan?.owner !== owner || plan.id !== r.plan || plan.state !== 'armed')
      throw Error('条件已变更，请刷新记录')
    emit('edit', plan)
  } catch (e) {
    if (session === token.value && owner === p.owner && scope === path.value) editIssue.value = e.message
  }
}
function cancel() {
  const r = confirm.value
  if (!r || r.owner !== p.owner) return
  confirm.value = null
  submit({ kind: 'cancel_spot_list', id: r.id, expected: r.state, expectedPlan: r.plan, ...(r.listRevision && r.listRevision!=='0' ? {listRevision:r.listRevision} : {}) })
}
watch([() => p.owner, token, path], () => {
  confirm.value = null
  fills.value = ''
  reduceId.value = ''
  resizeId.value = ''
  versions.value = ''
  editIssue.value = ''
})
</script>
<style scoped>
.order-lists {
  min-width: 0;
  overflow-wrap: anywhere;
}
.list-record {
  padding: 12px 0;
  border-bottom: 1px solid #e5e7eb;
}
.list-record .block {
  margin: 4px 0;
}
.proceeds {
  display: grid;
  gap: 3px;
  margin: 6px 0;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  margin-top: 8px;
}
</style>
