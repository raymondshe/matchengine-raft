<template>
  <view class="limit-launch">
    <button class="opener" :disabled="!ready" @click="open">
      <text>杠杆上限</text><text class="strong">{{ ready ? rule.factor + '×' : '待核对' }} ›</text>
    </button>
    <text class="tiny muted">年化 6%</text>
    <Sheet v-if="dialog === 'edit'" title="逐仓杠杆上限" @close="close">
      <view class="limit-body">
        <view class="spread"
          ><text class="strong">{{ symbol }} / USDT</text>
          <button class="text-btn small limit-log" @click="history">调整记录 ›</button></view
        >
        <view class="spread small"
          ><text class="muted">实际杠杆</text> <text class="numeric">{{ multiple }}</text></view
        >
        <view class="steps">
          <button
            v-for="(n, i) in factors"
            :key="n"
            :class="['step', 'step-' + i, { on: choice === n }]"
            :aria-pressed="choice === n"
            :aria-label="n + ' 倍'"
            :disabled="frozen || (rule.cooling && Number(n) > Number(rule.factor))"
            @click="choice = n"
          >
            {{ n }}×
          </button>
        </view>
        <view v-if="draft" class="limit-grid">
          <text class="muted">可借币种</text><text class="muted">当前 {{ rule.factor }}×</text
          ><text class="muted">选定 {{ choice }}×</text>
          <template v-for="(asset, i) in ['USDT', symbol]" :key="asset">
            <text class="strong">{{ asset }}</text
            ><text class="numeric">{{ fresh ? account.assets[asset].maxBorrow : '—' }}</text>
            <text class="numeric strong">{{ fresh ? (i ? draft.base : draft.quote) : '—' }}</text>
          </template>
        </view>
        <text v-if="note" class="notice small">{{ note }}</text>
        <text class="small muted"
          >两种币共用额度。新增借款或带债划出后，总资产 ÷
          净资产不得超过所选倍数。自动借款也受限。调低上限不会自动还款或卖币。</text
        >
        <text class="tiny muted">实际杠杆会随成交、价格和利息变化。强平线和自动补仓设置保持不变。</text>
        <text v-if="issue" class="small down">{{ issue }}</text>
        <button class="btn primary wide limit-review" :disabled="!canSave" @click="review">核对调整</button>
      </view>
    </Sheet>
    <Sheet v-if="dialog === 'review'" title="确认杠杆上限" @close="close">
      <view class="limit-body" v-if="reviewed">
        <view class="spread"
          ><text>{{ symbol }} / USDT 逐仓</text
          ><text class="strong">{{ reviewed.prior }}× → {{ reviewed.factor }}×</text></view
        >
        <view class="spread small"
          ><text>实际杠杆</text><text class="numeric">{{ multiple }}</text></view
        >
        <view v-if="draft && fresh" class="spread small"
          ><text>调整后可借</text
          ><text class="numeric">{{ draft.quote }} USDT 或 {{ draft.base }} {{ symbol }}</text></view
        >
        <text class="notice small">{{
          Number(reviewed.factor) > Number(reviewed.prior)
            ? '调高上限允许新增更多负债，可能增加亏损和强平风险。'
            : '调低后，超限期间不可新增借款或带债划出。可继续还款和转入保证金。'
        }}</text>
        <text class="small muted"
          >保存即生效。已有负债继续计息，已挂单保留。后续需要新增借款的订单按生效时的上限核对，可借数量以实际提交为准。</text
        >
        <text v-if="issue" class="small down">{{ issue }}</text>
        <view class="limit-actions">
          <button class="btn" :disabled="busy" @click="dialog = 'edit'">返回</button>
          <button class="btn primary limit-save" :disabled="!canSave" @click="submit">
            {{ busy ? '核对中…' : '确认调整' }}
          </button>
        </view>
      </view>
    </Sheet>
    <Sheet v-if="dialog === 'history'" title="杠杆调整记录" @close="close">
      <view class="limit-body">
        <view class="spread"
          ><text class="strong">{{ symbol }} / USDT</text
          ><button class="text-btn small" @click="open">返回设置</button></view
        >
        <text v-if="!items.length && !error" class="small muted">{{
          busy ? '正在查询…' : '尚未调整，沿用 3 倍上限。'
        }}</text>
        <view v-for="r in items" :key="r.id" class="limit-record">
          <view class="spread"
            ><text class="strong">{{ r.previous }}× → {{ r.factor }}×</text>
            <text class="tiny muted">{{ stamp(r.changedMs) }}</text></view
          >
          <view class="spread small"
            ><text class="muted"
              >#{{ r.revision }}{{ rule.revision === r.revision ? ' · 当前生效' : '' }}</text
            >
            <button
              class="text-btn small limit-help"
              @click="contactReceipt({ type: 'margin_limit', id: r.id })"
            >
              咨询客服 ›
            </button></view
          >
        </view>
        <text v-if="error" class="small down">{{ error }}</text>
        <button v-if="next || error" class="text-btn limit-more" :disabled="busy" @click="more">
          {{ error ? '重新读取' : '更早记录' }}
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch, onBeforeUnmount } from 'vue'
import {
  command,
  request,
  refresh,
  contactReceipt,
  token,
  pendingCommand,
  forgetCommand
} from '../../services/platform.js'
import { stamp, toast } from '../../utils/format.js'
import { validLimits, limitDraft, confirmedLimit, limitGap } from '../../utils/marginLimits.js'
import { factors, validLimitHistory } from '../../../shared/security/margin-limits.js'
import Sheet from '../Sheet.vue'
const props = defineProps({ owner: String, symbol: String, account: Object, fresh: Boolean, frozen: Boolean })
const emit = defineEmits(['sync'])
const dialog = ref(''),
  choice = ref(''),
  version = ref(''),
  busy = ref(false),
  error = ref(''),
  reviewed = ref(null)
const rule = computed(() => props.account?.leverageLimit)
const ready = computed(() => validLimits(props.account, props.symbol))
const draft = computed(() => ready.value && limitDraft(props.account, choice.value))
const gap = computed(() =>
  props.fresh && draft.value?.within === false ? limitGap(props.account, choice.value) : null
)
const multiple = computed(() =>
  !props.fresh ? '行情待更新' : rule.value?.current ? rule.value.current + '×' : '—'
)
const issue = computed(() =>
  !ready.value
    ? '账户数据待核对'
    : version.value !== rule.value.revision
      ? '设置已更新，请退出后重新核对。'
      : error.value
)
const canSave = computed(
  () =>
    !!draft.value?.changed &&
    !draft.value.blocked &&
    !props.frozen &&
    !busy.value &&
    version.value === rule.value.revision
)
const note = computed(() => {
  if (props.frozen) return '账户受限，暂不能调整。'
  if (rule.value?.cooling) return '借款冷静期内只能调低上限，当前不可借款。'
  if (!props.fresh) return '参考价待更新。当前可保存上限，借款需等待新行情。'
  if (choice.value === '1') return '1 倍暂停新增借款。有负债时须还清才能划出。'
  if (draft.value?.within === false) {
    const g = gap.value
    const choices = []
    if (g?.deposit) choices.push('划入 ' + g.deposit + ' USDT')
    if (g?.repay) choices.push('用逐仓余额偿还 ' + g.repay.amount + ' ' + g.repay.coin)
    return (
      '当前已超过所选上限。' +
      (choices.length
        ? '按当前参考价估算，' + choices.join('，或') + ' 可回到上限内。'
        : '可还款或补充保证金后重新核对。')
    )
  }
  return ''
})
const items = ref([]),
  next = ref(null)
let generation = 0
function reset() {
  generation++
  busy.value = false
  error.value = ''
  dialog.value = ''
  items.value = []
  next.value = null
  reviewed.value = null
}
watch([() => props.owner, () => props.symbol, token], reset, { flush: 'sync' })
onBeforeUnmount(reset)
function close() {
  if (!busy.value || dialog.value === 'history') reset()
}
function open() {
  if (!ready.value) return
  reset()
  version.value = rule.value.revision
  choice.value = rule.value.factor
  dialog.value = 'edit'
}
function review() {
  if (!canSave.value) return
  error.value = ''
  reviewed.value = draft.value
  dialog.value = 'review'
}
async function submit() {
  if (!canSave.value || dialog.value !== 'review') return
  const pick = reviewed.value,
    owner = props.owner,
    turn = ++generation
  if (pick.factor !== choice.value || pick.expected !== rule.value.revision) return
  busy.value = true
  error.value = ''
  let reconciled = false
  try {
    const r = await command(pick.command)
    if (turn !== generation) return
    if (!confirmedLimit(r, owner, pick)) throw Error('回执不匹配')
  } catch (e) {
    if (turn !== generation) return
    try {
      const p = await request('/margin/limits?symbol=' + pick.symbol)
      if (turn !== generation) return
      if (
        !validLimitHistory(p, owner, pick.symbol) ||
        !confirmedLimit({ owner, marginLimit: p.items[0] }, owner, pick)
      )
        throw e
      const pending = pendingCommand(pick.command)
      if (pending) forgetCommand(pending.key, pending.nonce)
      reconciled = true
    } catch {
      if (turn === generation) {
        busy.value = false
        error.value = e.status >= 400 && e.status < 500 ? e.message : '未能核实结果，请查调整记录。'
        dialog.value = 'edit'
        emit('sync')
      }
      return
    }
  }
  if (turn !== generation) return
  emit('sync')
  await refresh().catch(() => {})
  if (turn !== generation) return
  reset()
  toast(reconciled ? '已从调整记录核实' : '杠杆上限已保存')
}
function history() {
  reset()
  dialog.value = 'history'
  more()
}
async function more() {
  if (busy.value) return
  const turn = ++generation,
    before = next.value
  busy.value = true
  error.value = ''
  try {
    const p = await request('/margin/limits?symbol=' + props.symbol + (before ? '&before=' + before : ''))
    if (turn !== generation) return
    if (
      !validLimitHistory(p, props.owner, props.symbol, before) ||
      (before && items.value[items.value.length - 1]?.previous !== p.items[0]?.factor)
    )
      throw Error('调整记录与当前账户不符')
    items.value = [...items.value, ...p.items]
    next.value = p.next
  } catch (e) {
    if (turn === generation) error.value = e.message
  } finally {
    if (turn === generation) busy.value = false
  }
}
</script>
<style scoped>
.limit-launch,
.opener,
.spread {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
}
.opener {
  margin: 0;
  padding: 5px 8px;
  color: #24282e;
  background: #f3f5f7;
  border-radius: 5px;
  font-size: 13px;
  line-height: 21px;
}
.opener::after,
.step::after {
  border: 0;
}
.spread {
  justify-content: space-between;
}
.limit-body {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 13px;
  line-height: 1.6;
  color: #20252c;
}
.steps,
.limit-actions {
  display: grid;
  gap: 6px;
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.limit-actions {
  grid-template-columns: 1fr 2fr;
}
.step {
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
  border: 1px solid transparent;
  background: #f3f5f7;
  margin: 0;
  padding: 0;
  font-size: 15px;
  line-height: 36px;
  border-radius: 5px;
  color: #4e5969;
}
.step.on {
  border-color: #efb60e;
  color: #191b1f;
  background: #fff9df;
  font-weight: 650;
}
.step[disabled] {
  opacity: 0.5;
}
.limit-grid {
  display: grid;
  grid-template-columns: 1fr 1.6fr 1.6fr;
  gap: 9px 6px;
  align-items: center;
  font-size: 13px;
  overflow-wrap: anywhere;
}
.limit-grid > text:not(:nth-child(3n + 1)) {
  text-align: right;
}
.notice {
  background: #fff8df;
  border-radius: 6px;
  padding: 9px 11px;
}
.limit-record {
  border-bottom: 1px solid #eceef0;
  padding: 6px 0;
}
.limit-body button {
  margin: 0;
}
</style>
