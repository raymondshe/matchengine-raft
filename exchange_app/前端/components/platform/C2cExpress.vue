<template>
  <view class="express-form">
    <view class="express-sides" aria-label="快捷交易方向">
      <button v-for="s in ['buy','sell']" :key="s" :class="['express-side', { selected: side === s }]"
        :disabled="working" @click="side = s">{{ s === 'buy' ? '买入 USDT' : '卖出 USDT' }}</button>
    </view>
    <view class="form-row">
      <text class="label">{{ unit === 'CNY' ? (side === 'buy' ? '我要支付' : '我要收取') : (side === 'buy' ? '我要买入' : '我要卖出') }}</text>
      <view class="field express-amount">
        <input v-model="amount" type="digit" maxlength="17" aria-label="快捷交易金额" placeholder="0.00" :disabled="working" @confirm="preview" />
        <button class="text-btn" :disabled="working" @click="unit = unit === 'CNY' ? 'USDT' : 'CNY'">{{ unit }} ⇄</button>
      </view>
    </view>
    <view class="form-row">
      <text class="label">{{ side === 'buy' ? '付款方式' : '收款方式' }}</text>
      <view class="pay-rails">
        <button v-for="(n, k) in channelNames" :key="k" :class="['chip', { on: channel === k }]" :disabled="working" @click="channel = k">{{ n }}</button>
      </view>
    </view>
    <view v-if="owner && side === 'sell' && !sandbox" class="form-row">
      <text class="label">本单收款信息</text>
      <PayeePicker :key="pickerVersion" v-model="selectedPayee" :owner="owner" :channel="channel" :disabled="working" />
      <view v-if="!selectedPayee" class="field"><input v-model="payment" maxlength="360" :disabled="working"
        placeholder="填写所选通道的收款账号或转账说明" /></view>
    </view>
    <text v-if="error && !offer" class="warning-text small block" role="alert">{{ error }}</text>
    <button class="btn primary wide" :disabled="working || reading || atCapacity || frozen" @click="preview">{{ reading ? '正在匹配商家…' : owner ? '获取快捷报价' : '登录获取报价' }}</button>
    <Sheet v-if="login && !owner" title="登录快捷交易" @close="login = false"><AuthBox /></Sheet>
    <Sheet v-if="offer" :title="side === 'buy' ? '确认快捷买入' : '确认快捷卖出'" @close="close">
      <view class="express-review">
        <text class="h2 numeric">{{ offer.quantity }} USDT</text>
        <view class="list-row"><text>{{ side === 'buy' ? '实付金额' : '应收金额' }}</text><text class="strong numeric">¥{{ num(offer.fiat) }}</text></view>
        <view class="list-row"><text>成交单价</text><text>¥{{ num(offer.price) }} / USDT</text></view>
        <view class="list-row"><text>U 商</text><text>{{ offer.nick }}</text></view>
        <view class="list-row"><text>商家已缴担保</text><text>{{ offer.bond }} USDT</text></view>
        <view class="list-row"><text>付款时限</text><text>{{ offer.paymentMinutes || 15 }} 分钟</text></view>
        <view class="list-row"><text>交易通道</text><text>{{ channelNames[offer.channel] }}</text></view>
        <text v-if="offer.floatingPrice" class="small block floating-quote">{{ floatLabel(offer.floatingPrice) }} · {{ sourceLabel(offer.floatingPrice.source) }} · {{ when(offer.floatingPrice.asOf) }}</text>
        <MerchantRemarks :remarks="offer.remarks" />
        <text v-if="offer.orderLimits" class="small block">已满足条件 · {{ limitsLabel(offer.orderLimits) }}</text>
        <view class="list-row"><text>收款资料</text><text class="align-r">{{ expressReceivingLabel(offer.receiving) }}</text></view>
    <view v-if="atCapacity" class="row-between small"><text>主动下单名额已满</text><button class="text-btn" @click="$emit('slots')">查看占用订单</button></view>
        <slot name="recovery" :ad="offer.ad" />
        <text v-if="error" class="warning-text small block" role="alert">{{ error }}</text>
        <text class="tiny muted block">{{ seconds ? '报价有效期剩余 ' + seconds + ' 秒' : '报价已到期' }}</text>
        <button v-if="seconds && !needsNew" class="btn primary wide" :disabled="working || atCapacity || frozen || uncertain" @click="place">
          {{ side === 'buy' ? '确认买入' : '确认卖出' }}
        </button>
        <button v-else class="btn outline wide" :disabled="working || reading || uncertain || atCapacity || frozen" @click="preview">重新获取报价</button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import MerchantRemarks from './MerchantRemarks.vue'
import { elapsed } from '../../services/c2cClock.js'
import { ref, shallowRef, computed, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import AuthBox from './AuthBox.vue'
import PayeePicker from './PayeePicker.vue'
import { useChartVisibility } from '../chart/navigation.js'
import {floatLabel,sourceLabel} from '../../utils/floatingPrice.js'
import { request, token, when } from '../../services/platform.js'
import { channelNames } from '../../utils/p2pQuote.js'
import { num } from '../../utils/format.js'
import { expressPayment, expressRequest, readProtectedExpressQuote, publicExpressReceiving, expressReceivingLabel } from '../../utils/c2cExpress.js'
import { limitsLabel } from '../../utils/c2cExperience.js'
const p = defineProps({ owner: String, frozen: Boolean, atCapacity:Boolean, sandbox: Boolean, submit: Function, working: Boolean, pending: Array })
const emit = defineEmits(['clear-error','slots'])
const side = ref('buy'), unit = ref('CNY'), amount = ref(''), channel = ref('alipay'), payment = ref('')
const offer = shallowRef(null), reading = ref(false), login = ref(false), error = ref(''), needsNew = ref(false)
const selectedPayee=shallowRef(null), issuedPayment=shallowRef(null), pickerVersion=ref(0)
const seconds = ref(0), visible = useChartVisibility()
const uncertain = computed(() => offer.value && p.pending?.some(e => e.action === 'create' && e.target === offer.value.ad))
let generation = 0, timer
function reset() {
  generation++
  clearInterval(timer)
  reading.value = false
  offer.value = null
  issuedPayment.value = null
  error.value = ''
  seconds.value = 0
  needsNew.value = false
}
function close() {
  if (!p.working) reset()
}
async function preview() {
  if (p.working || reading.value || p.atCapacity || p.frozen) return
  if (!p.owner) { login.value = true; return }
  reset()
  emit('clear-error')
  const version = generation, uid = p.owner
  reading.value = true
  try {
    const receiving = expressPayment(side.value, p.sandbox, selectedPayee.value, payment.value)
    const input = {...expressRequest(side.value, unit.value, amount.value, channel.value), ...receiving}
    const started = elapsed()
    const reply = await request('/c2c/express/quote', 'POST', input)
    if (version !== generation || uid !== p.owner) return
    const q = readProtectedExpressQuote(reply, uid, input, p.sandbox)
    const end = started + Math.min(q.expires,q.floatingPrice ? (q.floatingPrice.asOf+180)*1000 : q.expires) - reply.serverTime
    const tick = () => { seconds.value = Math.max(0, Math.ceil((end - elapsed()) / 1000)) }
    tick()
    if (!seconds.value) throw Error('报价已到期，请重新获取')
    issuedPayment.value = receiving
    offer.value = q
    timer = setInterval(tick, 250)
  } catch (e) {
    if (version === generation) {
      error.value = e.message
      if (e.status === 409 && selectedPayee.value) pickerVersion.value++
    }
  } finally {
    if (version === generation) reading.value = false
  }
}
async function place() {
  const q = offer.value, version = generation
  if (!q || p.working || p.atCapacity || p.frozen || !seconds.value || needsNew.value || uncertain.value) return
  error.value = ''
  const ok = await p.submit({ kind: 'p2p_order', ad: q.ad, channel: q.channel, expectedPrice: q.price, quantity: q.quantity,
    ...(q.remarks ? {remarks:q.remarks}:{}), ...(q.floatingPrice ? {floatingPrice:q.floatingPrice}:{}), expressQuote: q.proof, expressReceiving: publicExpressReceiving({...q.receiving, quoteId:q.id}), ...issuedPayment.value })
  if (!ok && version === generation) {
    needsNew.value = true
    if (selectedPayee.value) pickerVersion.value++
  }
}
watch([unit, amount, payment, selectedPayee], reset, {flush:'sync'})
watch([() => p.owner, () => p.sandbox, token, side, channel, visible], () => {
  reset()
  payment.value = ''
  selectedPayee.value = null
  if (p.owner) login.value = false
}, {flush:'sync'})
onScopeDispose(() => { generation++; clearInterval(timer) })
</script>
<style scoped>
.express-form { display: grid; gap: 14px; margin-top: 14px; }
.express-form .form-row { margin: 0; }
.express-sides { display: flex; gap: 4px; background: #f5f6f8; padding: 4px; border-radius: 9px; }
.express-side { flex: 1; padding: 9px; border-radius: 6px; color: var(--muted); font-weight: 600; }
.express-side.selected { background: #fff; color: var(--text); box-shadow: 0 1px 3px #18202b16; }
.express-amount input { min-width: 0; font-size: 22px; font-variant-numeric: tabular-nums; }
.express-amount .text-btn { flex: none; }
.pay-rails { display: flex; flex-wrap: wrap; gap: 7px; }
.pay-rails .on { color: #735508; background: #fff1c0; }
.express-review .h2 { margin: 0 0 9px; }
.express-review .btn, .express-review > .tiny { margin-top: 12px; }
</style>
