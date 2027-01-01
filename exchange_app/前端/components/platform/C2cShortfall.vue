<template>
  <view v-if="valid" class="shortfall-panel">
    <view class="row-between"
      ><text class="strong">人民币少付款核对</text
      ><text v-if="info.check" class="small">{{ shortStates[stage] }}</text></view
    >
    <text class="small"
      >订单应收 ¥{{ info.fiat }}{{ info.original ? ' · 首次实收 ¥' + info.original.amount : ''
      }}{{ info.outstanding ? ' · 差额 ¥' + info.outstanding : '' }}</text
    >
    <text v-if="info.original?.correctsFull" class="tiny muted"
      >卖方提出更正先前同一笔流水的足额声明，两次记录均已保留。</text
    >
    <text v-if="info.sent" class="small"
      >买方登记补付 ¥{{ info.sent.amount }} · {{ info.sent.reference }}</text
    >
    <text v-if="info.confirmed" class="small"
      >卖方核实补收 ¥{{ info.confirmed.amount }} · {{ info.confirmed.reference }}</text
    >
    <text v-if="party==='buyer' && stage==='contested' && info.sent" class="tiny muted">请核对已补付的同一笔账单，按实际流水更正登记。</text>
    <text v-if="info.latest?.reason" class="small" selectable>{{ info.latest.reason }}</text>
    <text v-if="info.refundActive" class="tiny muted">本案正在核对原路退款。</text>
    <text v-if="info.restricted && stage === 'accepted'" class="tiny muted"
      >账户受限，补付资料已收起，请联系本案客服。</text
    >
    <template v-if="!action">
      <view class="case-options">
        <button v-for="k in actions" :key="k" class="chip" :disabled="busy" @click="begin(k)">
          {{ shortActions[k] }}
        </button>
        <button
          v-if="
            party === 'buyer' && stage === 'accepted' && info.open && !info.refundActive && !info.restricted
          "
          class="chip short-payee"
          @click="payment"
        >
          {{ payee ? '收起原收款方式' : '查看原订单收款方式' }}
        </button>
        <button v-if="info.check" class="chip" @click="showHistory ? closeHistory() : history()">
          {{ showHistory ? '收起记录' : '补款核对历史' }}
        </button>
      </view>
      <view v-if="payee" class="short-payee-card">
        <text class="strong">向原订单收款账户补付 ¥{{ payee.amount }}</text>
        <text class="small" selectable>{{ channelNames[payee.channel] }} · {{ payee.instructions }}</text>
        <text v-if="payee.payee?.account" class="small" selectable
          >{{ payee.payee.bank }} {{ payee.payee.account }}</text
        >
        <image
          v-if="payee.qr"
          class="short-code"
          mode="aspectFit"
          :src="'data:image/png;base64,' + payee.qr.base64"
        />
        <text class="tiny muted">已补付的款项可直接登记流水。</text>
      </view>
      <view v-if="showHistory" class="short-history">
        <view v-for="e in entries" :key="e.event" class="small"
          ><text>{{ shortStates[e.state] }} · 第 {{ e.revision }} 版</text>
          <text v-if="e.amount" class="block" selectable>¥{{ e.amount }} · {{ e.reference }}</text
          ><text v-if="e.reason" class="block">{{ e.reason }}</text></view
        >
        <button v-if="next" class="chip" :disabled="reading" @click="history(next)">更早记录</button>
      </view>
    </template>
    <view v-else class="short-form">
      <text class="strong small">{{ shortActions[action] }}</text>
      <template v-if="reasonAction">
        <textarea v-model="form.reason" class="field" maxlength="500" placeholder="填写核验说明" />
      </template>
      <template v-else>
        <template v-if="action !== 'accept'">
          <text class="tiny muted"
            >{{
              action === 'report' ? '首次实际收款' : action === 'sent' ? '实际补付' : '实际补收'
            }}（元）</text
          >
          <input v-model="form.amount" type="digit" class="field short-amount" placeholder="账单实际金额" />
          <input
            v-model="form.reference"
            class="field short-reference"
            maxlength="96"
            placeholder="本人支付账户的实际流水号"
          />
          <input
            v-model="form.time"
            class="field short-time"
            maxlength="19"
            placeholder="北京时间 YYYY-MM-DD HH:mm:ss"
          />
          <button
            class="chip"
            @click="form.time = chartDate(Date.now(), 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')"
          >
            填入当前时间
          </button>
          <text class="tiny muted">选用本人的{{ action === 'sent' ? '汇出' : '入账' }}凭证</text>
          <view class="case-options"
            ><button
              v-for="(e, i) in evidence"
              :key="e.id"
              :class="['chip', { on: form.evidence === e.id }]"
              @click="form.evidence = e.id"
            >
              凭证 {{ i + 1 }}
            </button>
            <button v-if="evidence.length < 6" class="chip" :disabled="busy" @click="$emit('upload')">
              上传本次凭证
            </button></view
          >
        </template>
        <button
          v-if="action === 'report' && info.priorFull"
          :class="['chip', { on: form.correctsFull }]"
          @click="form.correctsFull = !form.correctsFull"
        >
          {{ form.correctsFull ? '已确认' : '确认' }}更正原足额声明
        </button>
        <button
          v-if="action === 'confirm'"
          :class="['chip', { on: form.checkedDifference }]"
          @click="form.checkedDifference = !form.checkedDifference"
        >
          {{ form.checkedDifference ? '已核实' : '核实' }}双方流水号差异
        </button>
        <button
          :class="['chip', 'short-verified', { on: form.checked }]"
          @click="form.checked = !form.checked"
        >
          {{ form.checked ? '已核对' : '点击核对'
          }}{{ action === 'accept' ? '首次实收和本次差额' : '原订单通道与本人账单' }}
        </button>
      </template>
      <view class="case-options"
        ><button class="btn small short-submit" :disabled="busy || sending" @click="send">
          {{ sending ? '提交中' : '提交' + shortActions[action] }}</button
        ><button class="chip" :disabled="sending" @click="action = ''">返回</button></view
      >
    </view>
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
  </view>
</template>
<script setup>
import { ref, computed, watch, onBeforeUnmount } from 'vue'
import { chartDate } from '../../utils/chart.js'
import { channelNames } from '../../utils/p2pQuote.js'
import {
  shortStates,
  shortActions,
  shortCommand,
  validShortfall,
  shortPayment,
} from '../../utils/c2cShortfall.js'
import { request, token } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({
  info: Object,
  orderId: String,
  reviewId: String,
  party: String,
  owner: String,
  evidence: { type: Array, default: () => [] },
  busy: Boolean,
  submit: Function,
})
const emit = defineEmits(['changed', 'upload'])
const valid = computed(() => validShortfall(p.info, p.orderId, p.reviewId)),
  stage = computed(() => p.info?.check?.state || 'none')
const action = ref(''),
  form = ref({}),
  error = ref(''),
  payee = ref(null),
  showHistory = ref(false),
  entries = ref([]),
  next = ref(null),
  reading = ref(false),
  sending = ref(false)
const visible = useChartVisibility()
const actions = computed(() => {
  if (!p.info?.open || p.info.refundActive || p.info.alreadySettled) return []
  if (p.party === 'seller') {
    if (
      ['none', 'withdrawn', 'dismissed'].includes(stage.value) &&
      (!p.info.priorFull || p.info.phase === 'after_sale')
    )
      return ['report']
    if (stage.value === 'reported') return ['withdraw']
    if (stage.value === 'sent') return ['confirm', 'contest']
    if (stage.value === 'contested' && p.info.sent) return ['confirm']
  }
  if (p.party === 'buyer') {
    if (stage.value === 'reported') return p.info.restricted ? ['contest'] : ['accept', 'contest']
    if (stage.value === 'accepted') return ['sent', 'contest']
    if (stage.value === 'contested') return p.info.sent ? ['sent'] : p.info.restricted ? [] : ['accept']
  }
  return []
})
const reasonAction = computed(() => ['contest', 'withdraw'].includes(action.value))
let generation = 0,
  timer
function closeHistory() {
  showHistory.value = false
  entries.value = []
  next.value = null
}
function reset() {
  generation++
  clearTimeout(timer)
  payee.value = null
  closeHistory()
  reading.value = false
  sending.value = false
  action.value = ''
  form.value = {}
  error.value = ''
}
watch(
  () =>
    [
      token.value,
      p.owner,
      p.info?.order,
      p.info?.review,
      p.info?.check?.revision,
      p.info?.restricted,
      p.info?.refundActive,
      p.info?.open,
      visible.value,
    ].join('|'),
  reset,
  { flush: 'sync' },
)
onBeforeUnmount(reset)
function begin(k) {
  payee.value = null
  clearTimeout(timer)
  action.value = k
  error.value = ''
  form.value = {
    amount: k === 'report' ? '' : p.info.outstanding,
    reference: '',
    time: '',
    evidence: '',
    checked: false,
    correctsFull: false,
    checkedDifference: false,
    reason: '',
  }
}
async function send() {
  if (sending.value) return
  const gen = generation
  try {
    error.value = ''
    const body = shortCommand(p.info, action.value, form.value)
    sending.value = true
    if (await p.submit(body)) {
      if (gen === generation) {
        action.value = ''
        form.value = {}
      }
      emit('changed')
    }
  } catch (e) {
    if (gen === generation) error.value = e.message
  } finally {
    if (gen === generation) sending.value = false
  }
}
async function payment() {
  clearTimeout(timer)
  if (payee.value) {
    payee.value = null
    return
  }
  const gen = generation
  try {
    const q = await request(
      '/c2c/reviews/' + p.info.review + '/shortfall/payment?revision=' + p.info.check.revision,
    )
    if (gen !== generation || !visible.value) return
    if (!shortPayment(q, p.info, p.owner)) throw Error('补付指引与当前账户或案件不符')
    payee.value = q
    timer = setTimeout(() => {
      payee.value = null
    }, 15000)
  } catch (e) {
    if (gen === generation) error.value = e.message
  }
}
async function history(before) {
  if (reading.value) return
  const gen = generation
  reading.value = true
  try {
    const h = await request(
      '/c2c/reviews/' + p.info.review + '/shortfall/history' + (before ? '?before=' + before : ''),
    )
    if (gen !== generation) return
    if (
      h.owner !== p.owner ||
      h.order !== p.info.order ||
      h.review !== p.info.review ||
      !Array.isArray(h.items)
    )
      throw Error('补款历史与当前案件不符')
    entries.value = before ? [...entries.value, ...h.items] : h.items
    next.value = h.next
    showHistory.value = true
  } catch (e) {
    if (gen === generation) error.value = e.message
  } finally {
    if (gen === generation) reading.value = false
  }
}
</script>
<style scoped>
.shortfall-panel,
.short-form,
.short-history,
.short-payee-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.shortfall-panel {
  background: #fff;
  border: 1px solid #e4e7eb;
  border-radius: 12px;
  padding: 12px;
  color: #232a32;
}
.case-options {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.short-code {
  width: 190px;
  height: 190px;
}
.short-form .field {
  box-sizing: border-box;
  min-height: 40px;
  padding: 8px;
}
.short-payee-card,
.short-history {
  border-top: 1px solid #e4e7eb;
  padding-top: 8px;
}
.short-form textarea {
  width: 100%;
  height: 70px;
}
</style>
