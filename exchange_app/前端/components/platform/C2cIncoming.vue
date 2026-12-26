<template>
  <view class="incoming receipt-group">
    <view class="row-between">
      <text class="h3">卖方到账核对</text>
      <text v-if="record.active" class="badge">{{
        record.active.usedForRelease ? '已用于放币' : '卖方已登记'
      }}</text>
    </view>
    <text v-if="record.buyerReference" class="small block" selectable
      >买方填写的流水号　{{ record.buyerReference }}</text
    >
    <view v-for="r in record.history" :key="r.revision" class="entry">
      <text class="small strong block"
        >第 {{ r.revision }} 版 · {{ channelNames[r.channel] }}　¥{{ num(r.amount) }}</text
      >
      <text class="small block"
        >到账 {{ when(r.received) }} · {{ r.source === 'statement' ? '卖方选自账单' : '卖方手工登记' }}</text
      >
      <text v-if="r.reference" class="small block" selectable>收款流水号　{{ r.reference }}</text>
      <text v-if="r.overpayment" class="small block excess-summary">订单 ¥{{ r.overpayment.orderFiat }} · 多付 ¥{{ r.overpayment.excess }}{{ r.overpayment.review ? ' · 售后 #' + r.overpayment.review + (r.overpayment.bondPaid ? ' 已用 USDT 保证金赔付' : r.overpayment.reviewState === 'closed' ? ' 已核对退款' : ' 待核对') : '' }}</text>
      <text class="tiny muted block"
        >{{ comparisons[r.comparison]
        }}{{ r.payeeRevision ? ' · 成交时收款方式第 ' + r.payeeRevision + ' 版' : '' }}</text
      >
      <text v-if="r.voided" class="tiny down block"
        >已撤回 · {{ incomingReasons[r.reason] }} · {{ when(r.voided / 1000) }}</text
      >
    </view>
    <view v-if="record.next || hasPrevious" class="actions">
      <button v-if="record.next" class="chip" @click="$emit('page', true)">更早到账记录</button>
      <button v-if="hasPrevious" class="chip" @click="$emit('page', false)">较新到账记录</button>
    </view>
    <view v-if="record.writable && !editing && !record.active">
      <text v-if="record.revision" class="small down block">原到账记录已撤回，重新核对后可继续放币。</text>
      <button class="btn outline edit-incoming" @click="start">登记本人账户入账</button>
    </view>
    <view v-if="record.writable && record.active && !editing">
      <button class="chip void-incoming" @click="start">撤回这条记录</button>
    </view>
    <view v-if="editing && record.writable" class="form">
      <template v-if="record.active">
        <text class="label">撤回原因</text>
        <view class="actions"
          ><button
            v-for="(label, k) in incomingReasons"
            :key="k"
            :class="['chip', { on: reason === k }]"
            @click="reason = k"
          >
            {{ label }}
          </button></view
        >
        <text class="tiny muted">撤回会使本单已有的放币授权失效。已冲正的流水号将停用。</text>
      </template>
      <template v-else>
        <text class="small"
          >本单应付 ¥{{ num(order.fiat) }}，请在{{ channelNames[record.channel] }}收款账户打开交易明细核实实收金额。</text
        >
        <view class="actions" aria-label="本笔到账情况">
          <button class="chip" :class="{on:!overpaid}" :aria-pressed="!overpaid" @click="setOverpaid(false)">刚好足额</button>
          <button class="chip excess-mode" :class="{on:overpaid}" :aria-pressed="overpaid" @click="setOverpaid(true)">本笔多付</button>
        </view>
        <view class="actions"
          ><button
            v-for="(label, k) in modes"
            :key="k"
            :class="['chip', { on: mode === k }]"
            @click="switchMode(k)"
          >
            {{ label }}
          </button></view
        >
        <template v-if="mode === 'statement'">
          <text class="tiny muted" selectable
            >CSV 列名为 {{ statementColumns.join('，') }}。币种填
            CNY，收支填收入，状态填已到账，时间使用北京时间并精确到秒。</text
          >
          <!-- #ifdef H5 -->
          <button class="chip pick-statement" @click="pickFile">选择 UTF-8 CSV 文件</button>
          <!-- #endif -->
          <!-- #ifdef APP-PLUS -->
          <button v-if="androidDevice" class="chip pick-statement" :disabled="picking" @click="pickAndroid">
            选择设备上的 CSV 文件
          </button>
          <!-- #endif -->
          <textarea
            v-model="csv"
            class="statement-text"
            :maxlength="statementLimit"
            placeholder="粘贴 CSV 账单，第一行为列名"
            @input="forgetPreview"
          />
          <button class="chip preview-statement" :disabled="!csv.trim()" @click="preview">筛选本单入账</button>
          <text v-if="scan" class="tiny muted"
            >匹配 {{ scan.items.length }} 笔，已排除 {{ scan.omitted }} 行。仅提交选中的一笔。</text
          >
          <button
            v-for="r in visibleRows"
            :key="r.reference"
            :class="['candidate', { on: chosen === r }]"
            @click="select(r)"
          >
            <text class="strong">{{ r.reference }}</text
            ><text class="tiny block">{{ r.time }} · ¥{{ num(r.amount) }}</text>
          </button>
          <button v-if="scan && shown < scan.items.length" class="chip" @click="shown += 8">
            更多匹配明细
          </button>
        </template>
        <template v-else>
          <text class="label">收款流水号</text
          ><view class="field"
            ><input v-model="refText" maxlength="96" placeholder="本人账户交易明细中的流水号"
          /></view>
          <text class="label">实收金额（CNY）</text
          ><view class="field"><input v-model="amount" type="digit" placeholder="输入账单中的实收金额" /></view>
          <text class="label">实际到账时间（北京时间）</text
          ><view class="field"><input v-model="stamp" maxlength="19" placeholder="YYYY-MM-DD HH:mm:ss" /></view>
        </template>
        <button
          v-if="different"
          :class="['ack', { on: checkedDifference }]"
          @click="checkedDifference = !checkedDifference"
        >
          {{ checkedDifference ? '☑' : '□' }}　双方流水号不同，我已另行核对本笔转账
        </button>
        <button v-if="overpaid && excess" :class="['ack', 'confirm-excess', {on:checkedExcess}]" :aria-pressed="checkedExcess" @click="checkedExcess=!checkedExcess">
          {{ checkedExcess ? '☑' : '□' }}　实收 ¥{{ entry.amount }}，多付 ¥{{ excess.excess }}。按原数量放币后，需原路退回此差额。
        </button>
        <button :class="['ack', { on: checked }]" @click="checked = !checked">
          {{ checked ? '☑' : '□' }}　已核实本单收款账户实际到账
        </button>
      </template>
      <text v-if="issue" class="down small block" role="alert">{{ issue }}</text>
      <view class="actions">
        <button
          class="btn primary save-incoming"
          :disabled="busy || (record.active ? !reason : !canSave)"
          @click="save"
        >
          {{ busy ? '提交中…' : record.active ? '确认撤回' : '保存到账记录' }}
        </button>
        <button class="chip" :disabled="busy" @click="reset">返回</button>
      </view>
    </view>
    <text v-if="message" class="small block" role="status">{{ message }}</text>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { command, token } from '../../services/platform.js'
import { num } from '../../utils/format.js'
import { chartDate } from '../../utils/chart.js'
// #ifdef APP-PLUS
import { androidStatementFile } from '../../services/c2cStatementFile.js'
// #endif
import { channelNames } from '../../utils/p2pQuote.js'
import {
  comparisons,
  incomingReasons,
  incomingCents,
  excessTerms,
  incomingReference,
  incomingTime,
  statementColumns,
  statementLimit,
  previewStatement
} from '../../utils/c2cIncoming.js'
const p = defineProps({ order: Object, hasPrevious: Boolean })
const emit = defineEmits(['refresh', 'page', 'picking'])
// #ifdef APP-PLUS
const androidDevice = uni.getSystemInfoSync().platform === 'android',
  picking = ref(false)
async function pickAndroid() {
  if (picking.value) return
  const mine = generation
  picking.value = true
  emit('picking', true)
  try {
    const text = await androidStatementFile()
    if (text !== null && mine === generation && mode.value === 'statement') {
      csv.value = text
      preview()
    }
  } catch (e) {
    if (mine === generation) issue.value = e.message
  } finally {
    picking.value = false
    emit('picking', false)
  }
}
// #endif
const when = (t) => chartDate(t * 1000, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss') + ' 北京时间'
const record = computed(() => p.order.incoming)
const editing = ref(false),
  mode = ref('manual'),
  overpaid = ref(false), checkedExcess = ref(false),
  checked = ref(false),
  checkedDifference = ref(false),
  reason = ref('')
const refText = ref(''),
  amount = ref(''),
  stamp = ref(''),
  csv = ref(''),
  scan = shallowRef(null),
  chosen = shallowRef(null),
  shown = ref(8)
const issue = ref(''),
  message = ref(''),
  busy = ref(false),
  modes = { manual: '手工录入', statement: '从账单选择' }
const visibleRows = computed(() => scan.value?.items.slice(0, shown.value) || [])
const entry = computed(() =>
  mode.value === 'statement'
    ? chosen.value
    : { reference: incomingReference(refText.value), amount: amount.value, received: incomingTime(stamp.value) }
)
const different = computed(
  () =>
    !!(
      record.value.buyerReference &&
      entry.value?.reference &&
      incomingReference(record.value.buyerReference) !== entry.value.reference
    )
)
const excess = computed(() => excessTerms(p.order.fiat, entry.value?.amount))
const canSave = computed(
  () =>
    entry.value?.reference &&
    (overpaid.value ? excess.value && checkedExcess.value : incomingCents(entry.value.amount) !== null && incomingCents(entry.value.amount) === incomingCents(p.order.fiat)) &&
    entry.value.received >= p.order.created && entry.value.received <= Date.now()/1000 &&
    checked.value &&
    (!different.value || checkedDifference.value)
)
let generation = 0
function forgetPreview() {
  scan.value = null
  chosen.value = null
  shown.value = 8
  checked.value = false
  checkedExcess.value = false
  checkedDifference.value = false
  issue.value = ''
}
function setOverpaid(value) {
  if (overpaid.value === value) return
  overpaid.value=value
  forgetPreview()
  if (mode.value==='statement' && csv.value.trim()) preview()
}
function switchMode(k) {
  if (mode.value === k) return
  mode.value = k
  forgetPreview()
  csv.value = ''
}
function reset() {
  generation++
  editing.value = false
  busy.value = false
  mode.value = 'manual'
  overpaid.value = false
  refText.value = ''
  amount.value = ''
  stamp.value = ''
  csv.value = ''
  reason.value = ''
  message.value = ''
  forgetPreview()
}
function start() {
  reset()
  editing.value = true
}
function preview() {
  forgetPreview()
  try {
    scan.value = previewStatement(csv.value, { ...p.order, channel: record.value.channel, overpaid:overpaid.value })
  } catch (e) {
    issue.value = e.message
  }
}
function select(r) {
  chosen.value = r
  checkedExcess.value = false
  checked.value = false
  checkedDifference.value = false
}
watch(
  [refText, amount, stamp],
  () => {
    checked.value = false
    checkedExcess.value = false
    checkedDifference.value = false
  },
  { flush: 'sync' }
)
// #ifdef H5
function pickFile() {
  const mine = generation,
    input = document.createElement('input')
  input.type = 'file'
  input.accept = '.csv,text/csv'
  input.onchange = async () => {
    const file = input.files?.[0]
    if (!file || mine !== generation) return
    try {
      forgetPreview()
      csv.value = ''
      if (file.size > statementLimit) throw Error('账单最多 256 KB')
      const content = await file.text()
      if (mine !== generation || mode.value !== 'statement') return
      csv.value = content
      preview()
    } catch (e) {
      if (mine === generation) issue.value = e.message
    }
  }
  input.click()
}
// #endif
async function save() {
  if (busy.value || !record.value.writable || (!record.value.active && !canSave.value)) return
  const current = record.value,
    mine = generation
  const body = { id: p.order.id, revision: current.revision }
  if (current.active) Object.assign(body, { kind: 'c2c_void_incoming', reason: reason.value })
  else
    Object.assign(body, {
      kind: 'c2c_record_incoming',
      channel: current.channel,
      reference: entry.value.reference,
      amount: entry.value.amount,
      received: entry.value.received,
      source: mode.value,
      ...(overpaid.value ? {overpayment:excess.value} : {}),
      checked: checked.value,
      checkedDifference: checkedDifference.value
    })
  busy.value = true
  issue.value = ''
  try {
    const receipt = await command(body)
    if (mine !== generation) return
    if (
      receipt.id !== p.order.id ||
      receipt.revision !== (current.active ? current.revision : current.revision + 1) ||
      (body.overpayment && (receipt.overpayment?.orderFiat !== body.overpayment.orderFiat || receipt.overpayment?.excess !== body.overpayment.excess))
    )
      throw Error('到账记录版本已变更，请刷新回执')
    reset()
    message.value = current.active ? '到账记录已撤回' : '到账记录已保存'
    emit('refresh')
  } catch (e) {
    if (mine === generation) {
      issue.value = e.message
      if (!e.status || e.status === 409 || e.status >= 500) emit('refresh')
    }
  } finally {
    if (mine === generation) busy.value = false
  }
}
watch(
  [
    () => p.order.id,
    () => p.order.owner,
    token,
    () => record.value.revision,
    () => record.value.active?.revision,
    () => record.value.writable
  ],
  reset,
  { flush: 'sync' }
)
onScopeDispose(reset)
</script>
<style scoped>
.incoming {
  border-top: 1px solid #e6e9ed;
  padding: 12px 0 4px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.entry,
.form {
  display: grid;
  gap: 7px;
  margin: 9px 0;
}
.entry {
  border-left: 2px solid #ccd4de;
  padding-left: 9px;
}
.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.edit-incoming,
.void-incoming {
  margin-top: 8px;
}
.field input {
  width: 100%;
}
.statement-text {
  box-sizing: border-box;
  width: 100%;
  height: 80px;
  padding: 8px;
  border: 1px solid #d6d9df;
  border-radius: 6px;
  font-size: 13px;
}
.ack,
.candidate {
  padding: 8px;
  text-align: left;
  background: #fafbfc;
  border: 1px solid #d5dae0;
  border-radius: 6px;
  line-height: 1.5;
  font-size: 13px;
}
.on {
  color: #121820;
  border-color: #515e70;
  background: #edf0f3;
}
</style>
