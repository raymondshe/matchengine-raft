<template>
  <view class="refund-panel">
    <text class="h3">{{ info.excessBond?.paid ? '多付款处理结果' : '人民币原路退款' }}</text>
    <C2cRefundRecord v-if="info.latest" :item="info.latest" />
    <text v-else-if="!info.excessBond?.paid" class="small muted"
      >{{ channelNames[info.channel] }} · 订单 ¥{{ num(info.orderFiat) }} · 暂无退款登记</text
    >
    <text v-if="info.excessDue" class="small strong excess-due">本笔实收 ¥{{ info.original.amount }}，订单 ¥{{ info.orderFiat }}，{{ info.excessBond?.paid ? '已按买方确认的方案赔付差额' : '应原路退买方' }} ¥{{ info.excessDue }}。</text>
    <text v-if="info.open && !info.excessDue" class="tiny muted"
      >卖方原路汇出后登记，买方在原付款账户核实实收。客服依据双方凭证处理托管 USDT。</text
    >
    <view v-if="info.open && !action" class="refund-options">
      <button v-if="canReport" class="chip" @click="begin('report')">登记原路退款</button>
      <button v-if="party === 'buyer' && pending" class="chip" @click="begin('confirm')">核对退款到账</button>
      <button v-if="party === 'buyer' && state === 'reported'" class="chip" @click="begin('contest')">
        对退款提出异议
      </button>
      <button v-if="party === 'seller' && pending" class="chip" @click="begin('withdraw')">撤回本版登记</button>
    </view>
    <view v-if="action" class="refund-form">
      <template v-if="action === 'report' || action === 'confirm'">
        <template v-if="action === 'report'">
          <text class="small strong">{{
            form.basis==='combined'?'核对两笔实收合计退款':form.basis==='additional'?'单独一笔多付款':info.purpose === 'excess' ? '已成交订单的多付款' : '填写实际收到的原付款'
          }}</text>
          <text v-if="form.basis === 'additional'" class="tiny muted"
            >请填写另外一笔重复付款的实际流水和金额。</text
          >
          <text v-if="info.paired" class="tiny muted">案件 #{{info.paired.review}} · 首次 ¥{{info.paired.original}} 与补款 ¥{{info.paired.supplement}} 已核收</text>
          <text class="small">{{form.basis==='combined'?'首次收款流水号':'原收款流水号'}}</text
          ><view class="field"
            ><input v-model="form.paidReference" maxlength="96" placeholder="本笔原收款流水号"
          /></view>
          <text class="small">{{form.basis==='combined'?'两笔合计实收人民币':'本笔实收人民币'}}</text
          ><view class="field"><input v-model="form.paidAmount" type="digit" placeholder="原付款实收金额" /></view>
          <text class="small">退款汇出流水号</text
          ><view class="field"
            ><input v-model="form.sentReference" maxlength="96" placeholder="卖方退款汇出流水号"
          /></view>
        </template>
        <template v-else
          ><text class="small">买方退款入账流水号</text
          ><view class="field"
            ><input v-model="form.receivedReference" maxlength="96" placeholder="原付款账户的入账流水号" /></view
        ></template>
        <text class="small">{{ action === 'report' ? '实际退回' : '实际收到' }}的人民币</text
        ><view class="field"><input v-model="form.amount" type="digit" placeholder="实际退款金额" /></view>
        <text class="small">{{ action === 'report' ? '汇出' : '到账' }}时间（北京）</text
        ><view class="field"><input v-model="form.time" maxlength="19" placeholder="YYYY-MM-DD HH:mm:ss" /></view>
        <text class="small">选择本人的{{ action === 'report' ? '汇出' : '入账' }}凭证</text>
        <view class="refund-options">
          <button
            v-for="(image, i) in evidence"
            :key="image.id"
            class="chip"
            :class="{ on: form.evidence === image.id }"
            @click="form.evidence = image.id"
          >
            凭证 {{ i + 1 }}{{ form.evidence === image.id ? ' ✓' : '' }}
          </button>
          <button v-if="evidence.length < 6" class="chip" :disabled="busy" @click="emit('upload')">
            上传本案凭证
          </button>
        </view>
        <button class="chip" :class="{ on: form.checked }" @click="form.checked = !form.checked">
          {{ form.checked ? '☑' : '☐' }} {{ action === 'report' ? '已退回原付款账户' : '已在原付款账户核实到账' }}
        </button>
      </template>
      <template v-else
        ><text class="small">{{ action === 'contest' ? '异议说明' : '撤回原因' }}</text
        ><view class="field">
          <textarea
            v-model="form.reason"
            maxlength="500"
            auto-height
            placeholder="填写与本笔退款相关的事实"
          /></view
      ></template>
      <view class="refund-options"
        ><button class="btn primary" :disabled="busy" @click="send">{{ labels[action] }}</button
        ><button class="chip" :disabled="busy" @click="action = ''">收起</button></view
      >
    </view>
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
    <button v-if="info.expected.revision > 1 && !showHistory" class="chip" @click="history()">查看退款历史</button>
    <view v-if="showHistory" class="refund-history">
      <C2cRefundRecord v-for="row in rows" :key="row.revision" :item="row" />
      <view class="refund-options"
        ><button v-if="next" class="chip" :disabled="loading" @click="history(next)">更早退款凭证</button
        ><button class="chip" @click="clearHistory">收起历史</button></view
      >
    </view>
    <slot />
  </view>
</template>
<script setup>
import { num } from '../../utils/format.js'
import { computed, ref, watch, onBeforeUnmount } from 'vue'
import { request } from '../../services/platform.js'
import { channelNames } from '../../utils/p2pQuote.js'
import { refundCommand } from '../../utils/c2cRefund.js'
import C2cRefundRecord from './C2cRefundRecord.vue'
const p = defineProps({
  info: Object,
  shortfall: Object,
  party: String,
  owner: String,
  evidence: Array,
  busy: Boolean,
  submit: Function,
})
const emit = defineEmits(['changed', 'upload'])
const state = computed(() => p.info.expected.state),
  pending = computed(() => ['reported', 'contested'].includes(state.value))
const shortActive=computed(()=>['reported','accepted','sent','contested','confirmed'].includes(p.shortfall?.check?.state))
const originalOnly=computed(()=>shortActive.value && !p.shortfall.sent && p.shortfall.phase==='escrow')
const canReport = computed(() => p.party === 'seller' && !p.info.excessBond?.accepted && ['none', 'withdrawn', 'dismissed'].includes(state.value) &&
  (!shortActive.value || originalOnly.value || !!p.info.paired))
const labels = {
  report: '提交退款登记',
  confirm: '确认已收到退款',
  contest: '提交退款异议',
  withdraw: '确认撤回登记',
}
const action = ref(''),
  form = ref({}),
  error = ref(''),
  showHistory = ref(false),
  rows = ref([]),
  next = ref(null),
  loading = ref(false)
let generation = 0
function clearHistory() {
  generation++
  showHistory.value = false
  loading.value = false
  rows.value = []
  next.value = null
}
watch(
  () => [p.info.order, p.info.review, p.info.expected.revision, p.info.expected.state, p.shortfall?.check?.revision,p.info.paired?.revision,p.info.excessBond?.accepted,p.owner].join('|'),
  () => {
    action.value = ''
    form.value = {}
    error.value = ''
    clearHistory()
  },
)
onBeforeUnmount(() => {
  generation++
})
function basis(kind) {
  form.value.basis = kind
  const original = kind === 'original' && (originalOnly.value?p.shortfall.original:p.info.original)
  form.value.paidReference = original?.reference || ''
  form.value.paidAmount = original?.amount || ''
  if (originalOnly.value)form.value.amount=original.amount
  if (kind==='original' && p.info.excessDue && action.value==='report') form.value.amount=p.info.excessDue
  if(kind==='combined'){
    form.value.paidReference=p.info.paired.firstReference
    form.value.paidAmount=p.info.orderFiat
    form.value.amount=p.info.orderFiat
  }
}
function begin(kind) {
  action.value = kind
  error.value = ''
  form.value = {
    checked: false,
    evidence: '',
    amount: '',
    time: '',
    sentReference: '',
    receivedReference: '',
    reason: '',
  }
  basis(kind==='report' && p.info.paired ? (p.info.paired.refundBasis ?? (p.info.purpose==='excess'?'additional':'combined')) :
    kind === 'report' && p.info.purpose === 'excess' && p.info.original && !p.info.excessDue ? 'additional' : 'original')
}
async function send() {
  try {
    error.value = ''
    const info=originalOnly.value?{...p.info,original:{...p.shortfall.original,received:p.shortfall.original.happened}}:p.info
    const body = refundCommand(info, action.value, form.value)
    if (await p.submit(body)) {
      action.value = ''
      form.value = {}
      emit('changed')
    }
  } catch (e) {
    error.value = e.message
  }
}
async function history(before = null) {
  if (loading.value) return
  const gen = ++generation
  loading.value = true
  error.value = ''
  try {
    const data = await request(
      '/c2c/reviews/' + p.info.review + '/refunds?limit=10' + (before ? '&before=' + before : ''),
    )
    if (gen !== generation) return
    if (data.owner !== p.owner || data.order !== p.info.order || data.review !== p.info.review)
      throw Error('退款历史与当前订单不一致')
    rows.value = before ? [...rows.value, ...data.items] : data.items
    next.value = data.next
    showHistory.value = true
  } catch (e) {
    if (gen === generation) error.value = e.message
  } finally {
    if (gen === generation) loading.value = false
  }
}
</script>
<style scoped>
.refund-panel,
.refund-form,
.refund-history {
  display: grid;
  gap: 8px;
  min-width: 0;
}
.refund-panel {
  border-top: 1px solid #e8eaed;
  padding-top: 12px;
}
.refund-options {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.refund-panel .chip {
  justify-self: start;
}
.refund-panel .on {
  background: #fff2be;
}
.refund-form input,
.refund-form textarea {
  width: 100%;
  font-size: 14px;
}
</style>
