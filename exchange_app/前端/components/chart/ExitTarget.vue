<template>
  <view class="target">
    <view class="row head">
      <text class="strong">{{ label }}目标</text>
      <text
        >{{ draft.sizeMode === 'fixed' ? '固定' : '可平' }}
        {{ draft.sizeMode === 'fixed' ? draft.quantity || '—' : info.selected.closeable }} {{ symbol }}</text
      >
    </view>
    <view class="switches">
      <button
        v-for="m in ['net', 'roi']"
        :key="m"
        :class="['mode-' + m, { chosen: mode === m }]"
        @click="mode = m"
      >
        {{ m === 'net' ? '净盈亏 · USDT' : '收益率 · %' }}
      </button>
    </view>
    <view class="row amount">
      <button class="sign" :class="negative ? 'down' : 'up'" @click="negative = !negative">
        {{ negative ? '亏损 −' : '盈利 +' }}
      </button>
      <input
        class="target-value"
        :aria-label="label + '目标数值'"
        v-model="value"
        type="digit"
        placeholder="输入数值"
      />
      <text>{{ mode === 'net' ? 'USDT' : '%' }}</text>
    </view>
    <view class="row hint">
      <button
        class="flat zero"
        @click="zeroTarget"
      >
        填 0 试算平衡价
      </button>
      <text>{{ mode === 'roi' ? '按所选数量分摊的保证金计算' : '按本次平仓计算' }}</text>
    </view>
    <view v-if="terms" class="estimate">
      <view class="row"
        ><text>触发价 · USDT</text><text class="price">{{ terms.trigger }}</text></view
      >
      <view class="row"
        ><text>预估净盈亏</text
        ><text :class="terms.net.startsWith('-') ? 'down' : 'up'">{{ terms.net }} USDT</text></view
      >
      <view class="row"
        ><text>吃单费 {{ feePercent(terms.takerPpm) }}</text
        ><text>{{ terms.exitFee }} USDT</text></view
      >
      <view v-if="terms.roi !== null" class="row"
        ><text>预估收益率</text><text>{{ roiText(terms.roi) }}</text></view
      >
    </view>
    <text class="target-explain"
      >假设按触发价一次成交，已扣预计平仓费。未计开仓费、资金费和折扣。保护市价可能滑点或未成交。</text
    >
    <text v-if="error || issue" class="target-error down">{{ error || issue }}</text>
    <view class="switches">
      <button class="cancel-target" @click="emit('cancel')">取消</button>
      <button v-if="terms && !issue" class="use-target" @click="use">填入触发价</button>
      <button v-else class="preview-target" :disabled="busy || !fresh || info.frozen" @click="preview">
        {{ busy ? '试算中…' : '试算触发价' }}
      </button>
    </view>
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import { checkedTarget, targetIssue, targetRequest } from '../../utils/exitTargets.js'
import { feePercent } from '../../utils/tradeFees.js'
import { roiText } from '../../utils/perpCalculator.js'
import { request, token } from '../../services/platform.js'

const p = defineProps({
  leg: String,
  label: String,
  symbol: String,
  owner: String,
  info: Object,
  draft: Object,
  fresh: Boolean
})
const emit = defineEmits(['cancel', 'apply'])
const initial = p.draft[p.leg].estimate?.terms || p.draft[p.leg].priorTarget
const mode = ref(initial?.mode || 'net'),
  negative = ref(initial ? initial.target.startsWith('-') : p.leg === 'stopLoss'),
  value = ref(initial?.target.replace(/^-/, '') || '')
const error = ref(''),
  result = ref(null),
  busy = ref(false)
const terms = computed(() => result.value?.terms)
const issue = computed(() => (result.value ? targetIssue(result.value, p.draft, p.info, p.leg) : ''))
let serial = 0
watch(
  () =>
    [
      mode.value,
      value.value,
      negative.value,
      p.draft.sizeMode,
      p.draft.quantity,
      p.draft.workingType,
      p.draft.contract,
      p.owner,
      p.symbol,
      p.leg,
      token.value
    ].join('|'),
  () => {
    serial++
    result.value = null
    error.value = ''
    busy.value = false
  },
  { flush: 'sync' }
)
onScopeDispose(() => {
  serial++
})
function zeroTarget() {
  value.value = '0'
  negative.value = false
}
async function preview() {
  if (busy.value) return
  const n = ++serial
  busy.value = true
  error.value = ''
  result.value = null
  try {
    const s = targetRequest(p.draft, p.info, p.symbol, p.leg, mode.value, value.value, negative.value)
    const r = await request('/positions/calculator', 'POST', s)
    if (n === serial) result.value = checkedTarget(r, s, p.owner, p.draft, p.info)
  } catch (e) {
    if (n === serial) error.value = e.message
  } finally {
    if (n === serial) busy.value = false
  }
}
function use() {
  if (!p.fresh || p.info.frozen) {
    error.value = '请刷新持仓后重新试算'
    return
  }
  if (!issue.value && result.value) emit('apply', result.value)
}
</script>
<style scoped>
.target {
  background: #f7f8fa;
  padding: 10px;
  border-radius: 6px;
  margin: 6px 0 10px;
  color: #536475;
  font-size: 12px;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
.row,
.switches {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 6px;
}
.row > text:last-child {
  text-align: right;
  min-width: 0;
}
.head .strong {
  color: #26353f;
  font-size: 13px;
}
.head > text:first-child,
.amount > text {
  flex-shrink: 0;
}
.switches {
  margin-top: 8px;
}
.target button {
  margin: 0;
  padding: 0 6px;
  min-height: 30px;
  line-height: 1.35;
  border-radius: 5px;
  font-size: 12px;
  display: flex;
  align-items: center;
  justify-content: center;
}
.switches button {
  flex: 1;
  color: #52616b;
  background: #fff;
  border: 1px solid #e1e5e9;
}
.switches .chosen {
  background: #fff6d8;
  border-color: #ead38e;
  color: #775911;
}
.switches .preview-target,
.switches .use-target {
  background: #fcd535;
  color: #202832;
  border-color: #fcd535;
  font-weight: 600;
  flex: 1.6;
}
.amount {
  margin-top: 8px;
  border: 1px solid #dce1e5;
  border-radius: 5px;
  background: white;
  padding: 2px 7px 2px 3px;
}
.amount input {
  flex: 1;
  min-width: 0;
  text-align: right;
  font-size: 14px;
  color: #182633;
}
.amount button {
  flex-shrink: 0;
  background: #f5f6f8;
}
.hint {
  font-size: 11px;
  line-height: 1.35;
}
.target .zero {
  color: #916800;
  background: transparent;
  padding: 0;
  flex-shrink: 0;
  font-size: 11px;
}
.estimate {
  background: white;
  border-radius: 5px;
  padding: 6px 8px;
  margin-bottom: 6px;
  line-height: 1.8;
}
.price {
  font-size: 16px;
  color: #1d2c35;
  font-weight: 600;
}
.target-explain,
.target-error {
  display: block;
  font-size: 11px;
}
.target-error {
  margin-top: 5px;
  font-size: 12px;
}
</style>
