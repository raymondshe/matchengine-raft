<template>
  <view class="c2c-order-receipt">
    <view v-if="receipt" class="receipt-body">
      <view class="section-head"
        ><text class="h2">{{ receipt.quantity }} USDT</text
        ><text class="badge">{{ receipt.fastGuarantee ? (receipt.fastGuarantee.action==='fast_cancel'?'卖家取消':'买家放行') : stateName(receipt.state) }}</text></view
      >
      <text class="strong block principal-state">{{
        destinations[receipt.destination] || '历史本金结算'
      }}</text>
      <text class="tiny muted block" selectable>订单 {{ receipt.id }}</text>
      <button v-if="reviewLink && receipt.incoming?.active?.overpayment?.review" class="chip excess-review" @click="$emit('review',receipt)">
        {{ receipt.incoming.active.overpayment.reviewState==='closed' ? '查看差额处理结果' : '核对多付款退款' }} · ¥{{ receipt.incoming.active.overpayment.excess }}
      </button>
      <text v-if="receipt.takerAdmission" class="small muted block">受理时主动下单名额　{{receipt.takerAdmission.usedAfter}} / {{receipt.takerAdmission.limit}}</text>
      <text v-if="receipt.businessBooking" class="small muted block">接单营业版本 {{receipt.businessBooking.revision}}</text>
      <text v-if="receipt.adEdition" class="small muted block">成交广告第 {{ receipt.adEdition }} 版 · 付款时限 {{ receipt.paymentMinutes }} 分钟</text>
      <MerchantRemarks :remarks="receipt.remarks" />
      <view v-if="receipt.experienceAtOrder" class="offer-origin eligibility-receipt">
        <text class="strong small block">下单时的成交条件</text>
        <text class="small block">{{ limitsLabel(receipt.experienceAtOrder.limits) }}</text>
        <text class="tiny muted block">{{ receipt.experienceAtOrder.completed!==undefined ? '下单时本人已成交 '+receipt.experienceAtOrder.completed+' 单' : '接单时已核验对手符合条件' }}</text>
      </view>
      <view v-if="receipt.offerQuote" class="offer-origin">
        <text class="strong small block">自选广告报价</text>
        <text class="small block">原输入 {{ receipt.offerQuote.amount }} {{ receipt.offerQuote.unit }} · 商家已缴担保 {{ receipt.offerQuote.bond }} USDT</text>
        <text class="tiny muted block" selectable>报价 {{ receipt.offerQuote.id }} · {{ when(receipt.offerQuote.accepted / 1000) }} 确认</text>
      </view>
      <view v-if="receipt.express" class="list-row"><text>快捷{{ receipt.adSide === 'sell' ? '买入' : '卖出' }}</text>
        <view class="align-r"><text>{{ receipt.express.unit === 'CNY' ? num(receipt.express.amount) : receipt.express.amount }} {{ receipt.express.unit }}</text>
          <text class="tiny muted block">报价时商家担保 {{ receipt.express.bond }} USDT</text>
          <text class="tiny muted block">{{ expressReceivingLabel(receipt.express.receiving) }}</text></view></view>
      <view class="list-row"
        ><text>单价 / 总额</text><text>¥{{ num(receipt.price) }} / ¥{{ num(receipt.fiat) }}</text></view
      >
      <view class="list-row"
        ><text>支付方式</text><text>{{ receipt.method }}</text></view
      >
      <view class="list-row"
        ><text>买方 / 卖方</text><text>{{ receipt.buyer }} / {{ receipt.seller }}</text></view
      >
      <view v-if="receipt.counterparty" class="feedback-entry">
        <button class="chip" @click="$emit('feedback',{mode:'order',target:receipt.id})">订单评价</button>
        <button class="text-btn" @click="$emit('feedback',{mode:'public',target:receipt.counterparty.id})">查看对方交易评价</button>
      </view>
      <button v-if="receipt.counterparty" class="text-btn receipt-counterparty" @click="$emit('manage-block',receipt.counterparty.id)">管理与{{ receipt.counterparty.nick }}的交易</button>
      <text v-if="receipt.floatingPrice" class="small block floating-receipt">{{ floatLabel(receipt.floatingPrice) }} · {{ sourceLabel(receipt.floatingPrice.source) }} · {{ when(receipt.floatingPrice.asOf) }}</text>
      <text v-if="receipt.state==='pending'" class="small payment-remaining" role="status">{{payment.expired?'付款时限已到，已转账可从本单申请核查':payment.payable?'付款剩余 '+countdown(payment.remaining):'正在核对付款状态'}}</text>
      <OrderReceivingMethod v-if="receipt.receivingMethod && (canShowPayee || (!receipt.receivingMethod.account && !receipt.receivingMethod.hasQr && !receipt.receivingMethod.bank))" :receipt="receipt" :can-use="mayUseInstructions" />
      <text v-else-if="receipt.payinfo && canShowPayee" class="small block" selectable
        >本单收款信息 · {{ receipt.payinfo }}</text
      >
      <text v-if="receipt.legacy" class="tiny muted block"
        >历史订单 · 创建于 {{ when(receipt.created) }}，可查已有回执与本金流水。</text
      >
      <C2cReleaseWait v-if="receipt.releaseWait" :order="receipt" :loading="busy" :has-previous="!!releasePages.length" @refresh="read" @page="turnRelease" />
      <C2cIncoming v-if="receipt.incoming && (receipt.incoming.writable || receipt.incoming.revision)" :order="receipt" :has-previous="!!incomingPages.length"
        @refresh="read" @page="turnIncoming" @picking="filePicker=$event" />
      <view class="receipt-group">
        <text class="h3">订单进度</text>
        <view v-for="e in receipt.events" :key="e.seq" class="timeline-row">
          <text class="strong small">{{ eventNames[e.action] || stateName(e.state) }}</text>
          <text class="tiny muted block"
            >{{ timeMs(e.at) }}{{ e.actor ? ' · ' + roles[e.actor] : '' }}{{ e.review ? ' · 申诉 #'+e.review : '' }}</text
          >
          <text v-if="e.reference" class="small block" selectable
            >买方填写的付款流水号 {{ e.reference }}</text
          >
        </view>
        <text v-if="!receipt.events.length" class="small muted block">暂无逐步状态记录</text>
        <view v-if="receipt.nextEvent || pages.length" class="row-between">
          <button v-if="receipt.nextEvent" class="chip" :disabled="busy" @click="turnPage(true)">更早进度</button>
          <button v-if="pages.length" class="chip" :disabled="busy" @click="turnPage(false)">较新进度</button>
        </view>
      </view>
      <view v-if="receipt.cancellations?.length" class="receipt-group cancel-records">
        <text class="h3">订单取消记录</text>
        <view v-for="r in receipt.cancellations" :key="r.id" class="timeline-row">
          <text class="small strong">{{ cancelStates[r.state] }} · {{ reasonLabel(r.reason) }}</text>
          <text class="tiny muted block">#{{ r.id }} · {{ timeMs(r.openedMs) }}</text>
          <text class="tiny muted block">{{ r.endedMs?'处理时间 '+timeMs(r.endedMs):'确认截止 '+timeMs(r.dueMs) }}</text>
          <text v-if="r.chat" class="tiny muted block">买方未获回复的订单留言 #{{ r.chat }}</text>
          <text v-if="r.bucket" class="tiny muted block">计入主动买单的{{ r.bucket==='buyer'?'买方原因／到期':'卖方原因' }}次数</text>
          <text v-for="n in r.notices" :key="n.party + n.event" class="tiny muted block">
            {{ cancelNotices[n.event] }}邮件 · {{ noticeStatus(n) }}
          </text>
        </view>
        <view v-if="receipt.nextCancellation || cancelPages.length" class="row-between">
          <button v-if="receipt.nextCancellation" class="chip" :disabled="busy" @click="turnCancellation(true)">更早取消记录</button>
          <button v-if="cancelPages.length" class="chip" :disabled="busy" @click="turnCancellation(false)">较新取消记录</button>
        </view>
      </view>
      <view v-if="receipt.shortfall?.original" class="receipt-group">
        <text class="h3">少付款核对 · {{shortStates[receipt.shortfall.check.state]}}</text>
        <text v-if="receipt.shortfall.original.correctsFull" class="tiny muted block">卖方更正了先前的足额声明，原声明保留在到账记录中。</text>
        <text class="small block">首次实收 ¥{{receipt.shortfall.original.amount}} · 差额 ¥{{receipt.shortfall.outstanding}}</text>
        <text v-if="receipt.shortfall.sent" class="small block">买方登记补付 ¥{{receipt.shortfall.sent.amount}} · {{receipt.shortfall.sent.reference}}</text>
        <text v-if="receipt.shortfall.confirmed" class="small block">卖方核实补收 ¥{{receipt.shortfall.confirmed.amount}} · {{receipt.shortfall.confirmed.reference}}</text>
        <text class="tiny muted block">案件 #{{receipt.shortfall.review}} · 第 {{receipt.shortfall.check.revision}} 版</text>
      </view>
      <C2cFastRecord v-if="receipt.fastGuarantee" :item="receipt.fastGuarantee"/>
      <view v-if="receipt.fiatRefund || (!receipt.sandbox && receipt.state==='refunded')" class="receipt-group">
        <text class="h3">人民币退款核对</text>
        <C2cRefundRecord v-if="receipt.fiatRefund" :item="receipt.fiatRefund"/>
        <text v-else class="small muted">本单已退回托管 USDT，暂无双方核对的人民币退款凭证。</text>
      </view>
      <view v-if="receipt.payment" class="receipt-group">
        <text class="h3">联调通道回执</text>
        <text class="small block" selectable
          >付款 {{ receipt.payment.reference }} · {{ when(receipt.payment.at) }}</text
        >
        <text v-if="receipt.payment.refund" class="small block" selectable
          >原路退款 {{ receipt.payment.refund }} · {{ when(receipt.payment.refunded) }}</text
        >
      </view>
      <view class="receipt-group"
        ><text class="h3">本单 USDT 流水</text>
        <view v-for="m in receipt.movements" :key="m.seq" class="timeline-row">
          <text class="small strong">{{ roles[m.role] }} · {{ m.reason }}</text>
          <text class="small block">可用 {{ signed(m.free) }} · 冻结 {{ signed(m.held) }} USDT</text>
          <text class="tiny muted block">{{ when(m.at) }} · #{{ m.seq }}</text>
        </view>
        <text v-if="!receipt.movements.length" class="small muted block">{{
          receipt.adSide === 'sell' ? '本单占用卖出广告预先冻结的库存。' : '暂无独立本金流水'
        }}</text>
      </view>
    </view>
    <text v-if="error" class="down small block" role="alert">{{ error }}</text>
    <button class="chip" :disabled="busy" @click="read">{{ busy ? '读取中…' : '刷新订单回执' }}</button>
  </view>
</template>
<script setup>
import { validMerchantNote } from '../../utils/merchantAdNotes.js'
import MerchantRemarks from './MerchantRemarks.vue'
import {floatLabel,sourceLabel,publicFloat,sameFloat} from '../../utils/floatingPrice.js'
import { shortStates } from '../../utils/c2cShortfall.js'
import { selectedReceiptValid } from '../../utils/selectedOffer.js'
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { elapsed, useC2cTime, timedC2cRequest } from '../../services/c2cClock.js'
import { orderActivity, paymentWindow,countdown } from '../../utils/c2cActivity.js'
import { token, profile, stateName, when } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import { chartDate } from '../../utils/chart.js'
import { num } from '../../utils/format.js'
import { cancelStates, reasonLabel, cancelNotices } from '../../utils/c2cCancellation.js'
import { noticeStatus } from '../../utils/c2cReview.js'
import { eventNames, roles, destinations } from '../../utils/c2cReceipt.js'
import { expressReceivingLabel } from '../../utils/c2cExpress.js'
import C2cRefundRecord from './C2cRefundRecord.vue'
import C2cFastRecord from './C2cFastRecord.vue'
import C2cReleaseWait from './C2cReleaseWait.vue'
import {validReleaseWait} from '../../utils/c2cReleaseWait.js'
import {limitsLabel,validExperienceReceipt} from '../../utils/c2cExperience.js'
import C2cIncoming from './C2cIncoming.vue'
import OrderReceivingMethod from './OrderReceivingMethod.vue'
defineEmits(['manage-block','feedback','review'])
const p = defineProps({ id: String, owner: String, reviewLink:Boolean })
const receipt = shallowRef(null),
  error = ref(''),
  busy = ref(false),
  visible = useChartVisibility()
const time=useC2cTime(visible)
const required=computed(()=>orderActivity(profile.value?.accountStream?.c2cActivity,p.id))
const payment=computed(()=>paymentWindow(receipt.value,receipt.value?.clockSample,time.value,required.value))
const canShowPayee=computed(()=>payment.value.verified && (receipt.value?.state==='pending'?payment.value.payable:['paid','disputed'].includes(receipt.value?.state)))
function mayUseInstructions(){
  if(!visible.value || !token.value || profile.value?.user?.id!==p.owner)return false
  const r=receipt.value, w=paymentWindow(r,r?.clockSample,elapsed(),required.value)
  return w.verified && (r.state==='pending'?w.payable:['paid','disputed'].includes(r.state))
}
const signed = (v) => (v === '0' || v.startsWith('-') ? v : '+' + v)
const filePicker=ref(false)
const releasePages=ref([]), pages=ref([]), cancelPages=ref([]), incomingPages=ref([])
const timeMs = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS') + ' 北京时间'
let dirty=false
let generation = 0,
  timer
function clear() {
  generation++
  clearTimeout(timer)
  receipt.value = null
  error.value = ''
  busy.value = false
}
async function read() {
  if (!p.id || !p.owner || !visible.value || !token.value) return
  const v = ++generation
  dirty=false
  let retryable = true
  clearTimeout(timer)
  busy.value = true
  try {
    const cursor=pages.value[pages.value.length-1]
    const cancelCursor=cancelPages.value[cancelPages.value.length-1]
    const incoming=incomingPages.value[incomingPages.value.length-1]
    const release=releasePages.value[releasePages.value.length-1]
    const query=[release && 'releaseBefore='+encodeURIComponent(release),incoming && 'incomingBefore='+encodeURIComponent(incoming),cursor && 'before='+encodeURIComponent(cursor),cancelCursor && 'cancelBefore='+encodeURIComponent(cancelCursor)].filter(Boolean).join('&')
    const r = await timedC2cRequest('/c2c/orders/' + encodeURIComponent(p.id)+(query?'?'+query:''))
    if (v !== generation) return
    if (
      r.id !== p.id ||
      r.owner !== p.owner ||
      !['buyer', 'seller'].includes(r.role) ||
      (r.releaseWait!=null && !validReleaseWait(r.releaseWait,r.role,r.state)) ||
      !selectedReceiptValid(r) ||
      !validExperienceReceipt(r) ||
      !Array.isArray(r.events) ||
      !Array.isArray(r.movements)
    )
      throw Error('订单回执与当前账户不一致')
    if (!validMerchantNote(r.remarks)) throw Error('订单中的商家交易条款无效')
    if(r.floatingPrice) publicFloat(r.floatingPrice,r.price)
    if(r.offerQuote && !sameFloat(r.offerQuote.floatingPrice,r.floatingPrice))throw Error('订单浮动价格与原报价不符')
    receipt.value = r
    error.value = ''
  } catch (e) {
    if (v === generation) {
      error.value = e.message
      retryable = ![401, 403, 404].includes(e.status)
      if (!retryable) receipt.value = null
    }
  } finally {
    if (v === generation) {
      busy.value = false
      if(dirty && visible.value && !filePicker.value) timer=setTimeout(read,80)
      else if (retryable && (error.value || ['pending', 'paid', 'disputed'].includes(receipt.value?.state)))
        timer = setTimeout(read, 4500)
    }
  }
}
function turnIncoming(earlier){
  if(busy.value || (earlier?!receipt.value?.incoming?.next:!incomingPages.value.length))return
  incomingPages.value=earlier?[...incomingPages.value,receipt.value.incoming.next]:incomingPages.value.slice(0,-1)
  read()
}
function turnRelease(earlier){
  if(busy.value || (earlier?!receipt.value?.releaseWait?.next:!releasePages.value.length))return
  releasePages.value=earlier?[...releasePages.value,receipt.value.releaseWait.next]:releasePages.value.slice(0,-1)
  read()
}
function turnCancellation(earlier){
  if(busy.value || (earlier?!receipt.value?.nextCancellation:!cancelPages.value.length))return
  cancelPages.value=earlier?[...cancelPages.value,receipt.value.nextCancellation]:cancelPages.value.slice(0,-1)
  read()
}
function turnPage(earlier){
  if(busy.value || (earlier?!receipt.value?.nextEvent:!pages.value.length))return
  pages.value=earlier?[...pages.value,receipt.value.nextEvent]:pages.value.slice(0,-1)
  read()
}
watch(
  [() => p.id, () => p.owner, token],
  () => {
    filePicker.value=false;releasePages.value=[];incomingPages.value=[];cancelPages.value=[];pages.value=[]
    clear()
    read()
  },
  { immediate: true, flush: 'sync' }
)
watch(visible,shown=>{
  if(shown){read();return}
  if(filePicker.value){generation++;clearTimeout(timer);busy.value=false;if(receipt.value)receipt.value={...receipt.value,clockSample:null}}
  else clear()
},{flush:'sync'})
watch(required,()=>{
  if(!visible.value || filePicker.value)return
  if(busy.value)dirty=true
  else read()
})
onScopeDispose(clear)
</script>
<style scoped>
.receipt-body {
  display: grid;
  gap: 8px;
}
.c2c-order-receipt {
  min-width: 0;
  overflow-wrap: anywhere;
}
.principal-state {
  color: #324b41;
}
.receipt-group {
  border-top: 1px solid #e6e9ed;
  padding: 12px 0 4px;
}
.timeline-row {
  border-left: 2px solid #d5dce2;
  padding: 2px 0 4px 10px;
  margin-top: 9px;
}
.receipt-group .small,
.receipt-group .tiny {
  margin-top: 3px;
}
</style>
