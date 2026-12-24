<template>
  <view class="offer-ticket">
    <view v-if="atCapacity" class="row-between small"><text>主动下单名额已满</text><button class="text-btn" @click="$emit('slots')">查看占用订单</button></view>
    <view class="row-between"
      ><text class="h3">{{ offer.nick }}</text
      ><text class="strong numeric">¥ {{ offer.price }} / USDT</text></view
    >
    <view class="pay-filter"
      ><button class="chip" :class="{ on: unit === 'USDT' }" :disabled="working" @click="setUnit('USDT')">
        按数量
      </button>
      <button class="chip" :class="{ on: unit === 'CNY' }" :disabled="working" @click="setUnit('CNY')">
        按金额
      </button></view
    >
    <text class="label">{{
      unit === 'CNY' ? (buy ? '支付金额' : '应收金额') : buy ? '买入数量' : '卖出数量'
    }}</text>
    <view class="field"
      ><input
        v-model="amount"
        class="offer-amount"
        type="digit"
        maxlength="18"
        :disabled="working"
        :placeholder="unit === 'CNY' ? '输入人民币金额' : '输入 USDT 数量'"
      /><text>{{ unit }}</text></view
    >
    <view v-if="offer.methods.length" class="pay-filter"
      ><button
        v-for="ch in offer.methods"
        :key="ch"
        class="chip"
        :class="{ on: channel === ch }"
        :disabled="working"
        @click="channel = ch"
      >
        {{ channelNames[ch] }}
      </button></view
    >
    <view v-if="!buy && !sandbox" class="form-row"
      ><text class="label">本单收款资料</text>
      <PayeePicker v-if="channel" v-model="payee" :owner="owner" :channel="channel" :disabled="working" />
      <view v-if="!payee" class="field"
        ><input
          v-model="payment"
          maxlength="360"
          :disabled="working"
          placeholder="填写此通道的收款账号或转账说明"
      /></view>
    </view>
    <view v-if="approved" class="offer-summary">
      <text class="h2 numeric">{{ approved.quantity }} USDT</text>
      <text v-if="approved.floatingPrice" class="small block floating-quote">{{ floatLabel(approved.floatingPrice) }} · {{ sourceLabel(approved.floatingPrice.source) }} · {{ when(approved.floatingPrice.asOf) }}</text>
      <MerchantRemarks :remarks="approved.remarks" />
      <text v-if="approved.orderLimits" class="small block">已满足条件 · {{ limitsLabel(approved.orderLimits) }}</text>
      <view class="list-row"
        ><text>{{ buy ? '应付总额' : '应收总额' }}</text
        ><text class="strong numeric">¥ {{ fiatText }}</text></view
      >
      <view class="list-row"
        ><text>商家已缴担保</text><text>{{ approved.bond }} USDT</text></view
      >
      <view class="list-row"
        ><text>广告第 {{ approved.edition }} 版</text
        ><text>{{ approved.paymentMinutes }} 分钟付款</text></view
      >
      <text class="tiny muted block" role="status">{{
        seconds ? '报价剩余 ' + seconds + ' 秒' : '报价已到期，请刷新'
      }}</text>
    </view>
    <text v-else-if="reading" class="small muted block" role="status">正在核对本条广告…</text>
    <text v-if="error || validation" class="small down block" role="alert">{{ error || validation }}</text>
    <button
      v-if="error || (approved && !seconds)"
      class="chip"
      :disabled="working || atCapacity || frozen"
      @click="schedule(0)"
    >
      刷新本条报价
    </button>
    <slot />
    <button
      class="btn primary wide section-gap"
      :disabled="!approved || !seconds || working || atCapacity || frozen || uncertain"
      @click="confirm"
    >
      确认下单
    </button>
  </view>
</template>
<script setup>
import MerchantRemarks from './MerchantRemarks.vue'
defineEmits(['slots'])
import {when} from '../../services/platform.js'
import {floatLabel,sourceLabel} from '../../utils/floatingPrice.js'
import { elapsed } from '../../services/c2cClock.js'
import { ref, shallowRef, computed, watch, onScopeDispose } from 'vue'
import Decimal from 'decimal.js'
import { p2pQuote, channelNames } from '../../utils/p2pQuote.js'
import { readSelectedOffer, takeOffer } from '../../utils/selectedOffer.js'
import { limitsLabel } from '../../utils/c2cExperience.js'
import { salePayment } from '../../utils/payees.js'
import { request, token } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import PayeePicker from './PayeePicker.vue'
const p = defineProps({
  offer: Object,
  initial: Object,
  owner: String,
  sandbox: Boolean,
  frozen: Boolean,
  atCapacity: Boolean,
  working: Boolean,
  uncertain: Boolean,
  submit: Function
})
const buy = computed(() => p.offer.side === 'sell')
const unit = ref(p.initial?.amount && p.initial?.unit === 'CNY' ? 'CNY' : 'USDT'),
  amount = ref(p.initial?.amount || '')
const channel = ref(
  p.offer.methods.includes(p.initial?.channel) ? p.initial.channel : p.offer.methods[0] || ''
)
const payment = ref(''),
  payee = shallowRef(null),
  approved = shallowRef(null),
  seconds = ref(0),
  reading = ref(false),
  error = ref('')
const visible = useChartVisibility()
let generation = 0,
  debounce,
  clock,
  end = 0,
  receiving = {}
const estimate = computed(() => p2pQuote(p.offer, amount.value, unit.value === 'CNY'))
const fiatText = computed(() => (approved.value ? new Decimal(approved.value.fiat).toFixed(2) : ''))
const validation = computed(() => estimate.value?.error || '')
function setUnit(next) {
  if (next !== unit.value) {
    amount.value = ''
    unit.value = next
  }
}
function clear() {
  generation++
  clearInterval(clock)
  clearTimeout(debounce)
  approved.value = null
  seconds.value = 0
  reading.value = false
  error.value = ''
  receiving = {}
}
function schedule(delay = 300) {
  clear()
  if (
    !p.owner ||
    !token.value ||
    !visible.value ||
    p.atCapacity ||
    p.frozen ||
    p.uncertain ||
    !estimate.value?.quantity ||
    validation.value
  )
    return
  let selected = {}
  if (!buy.value && !p.sandbox) {
    try {
      selected = salePayment(payee.value, payment.value)
    } catch (e) {
      error.value = e.message
      return
    }
  }
  const data = {
    ad: p.offer.id,
    side: buy.value ? 'buy' : 'sell',
    unit: unit.value,
    amount: new Decimal(amount.value).toFixed(),
    expectedPrice: p.offer.price,
    minBond: p.offer.bond_posted,
    channel: channel.value,
    ...selected
  }
  const v = generation
  reading.value = true
  debounce = setTimeout(async () => {
    const started = elapsed()
    try {
      const reply = await request('/c2c/market/quote', 'POST', data)
      if (v !== generation) return
      const q = readSelectedOffer(reply, p.owner, data, p.offer)
      end = started + Math.min(q.expires,q.floatingPrice ? (q.floatingPrice.asOf+180)*1000 : q.expires) - reply.serverTime
      const tick = () => {
        seconds.value = Math.max(0, Math.ceil((end - elapsed()) / 1000))
        if (!seconds.value) clearInterval(clock)
      }
      tick()
      if (!seconds.value) throw Error('本次广告报价已到期，请刷新')
      receiving = selected
      approved.value = q
      clock = setInterval(tick, 250)
    } catch (e) {
      if (v === generation) error.value = e.message
    } finally {
      if (v === generation) reading.value = false
    }
  }, delay)
}
async function confirm() {
  const q = approved.value,
    v = generation
  if (!q || elapsed() >= end || p.working || p.uncertain || p.frozen || p.atCapacity) return
  const done = await p.submit(takeOffer(q, receiving))
  if (!done && v === generation) {
    clear()
    error.value = '请查询原回执或刷新本条报价'
  }
}
watch(
  [channel, token, () => p.owner],
  () => {
    payment.value = ''
    payee.value = null
  },
  { flush: 'sync' }
)
watch(
  [
    unit,
    amount,
    channel,
    payment,
    payee,
    token,
    () => p.owner,
    () => p.offer.id,
    () => p.atCapacity,
    () => p.frozen,
    () => p.uncertain,
    visible
  ],
  () => schedule(),
  { immediate: true, flush: 'sync' }
)
onScopeDispose(clear)
</script>
<style scoped>
.offer-ticket {
  display: grid;
  gap: 10px;
}
.offer-ticket .field {
  display: flex;
  align-items: center;
}
.offer-ticket input {
  min-width: 0;
  flex: 1;
}
.pay-filter {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
.chip.on {
  background: #fff2c2;
  color: #785b00;
}
.offer-summary {
  border: 1px solid var(--line);
  border-radius: 12px;
  padding: 12px;
}
.offer-summary .tiny {
  margin-top: 6px;
}
</style>
