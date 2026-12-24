<template>
  <view class="panel form-card">
    <view class="row-between form-title">
      <text class="h3">{{ derivative ? '合约下单' : '现货下单' }}</text>
      <text class="badge">模拟盘</text>
    </view>
    <view class="side-switch">
      <button :class="{ buying: side === 'buy' }" @click="changeSide('buy')">
        {{ derivative ? '买入 / 开多' : '买入' }}
      </button>
      <button :class="{ selling: side === 'sell' }" @click="changeSide('sell')">
        {{ derivative ? '卖出 / 开空' : '卖出' }}
      </button>
    </view>
    <view v-if="derivative" class="future-controls">
      <text class="chip">逐仓</text>
      <picker :range="leverageChoices" @change="setLeverage($event.detail.value)">
        <view class="chip">
          {{ leverage }}× 杠杆
          <Icon name="down" :size="11" />
        </view>
      </picker>
    </view>
    <picker :range="types" range-key="title" @change="setOrderType($event.detail.value)">
      <view class="pick type-pick">
        {{ terms[type] }}单
        <Icon name="down" :size="13" />
      </view>
    </picker>
    <view v-if="type === 'stop'" class="form-row">
      <text class="label">触发价</text>
      <view class="field">
        <input v-model="stop" type="digit" placeholder="触发价" />
        <text class="field-unit">{{ pair.quote }}</text>
      </view>
    </view>
    <view class="form-row">
      <text class="label">{{ type === 'market' ? '参考价格' : '委托价格' }}</text>
      <view v-if="type === 'market'" class="market-reference numeric">
        {{ price(last, pair.quote) }}
        <text class="field-unit">{{ pair.quote }}</text>
      </view>
      <view v-else class="field">
        <input
          class="price-input"
          aria-label="委托价格"
          v-model="limit"
          type="digit"
          placeholder="价格"
          @input="quick = 0"
        />
        <text class="field-unit">{{ pair.quote }}</text>
      </view>
    </view>
    <view class="form-row">
      <text class="label">{{ derivative ? '保证金' : '数量' }}</text>
      <view class="field">
        <input
          class="quantity-input"
          :aria-label="derivative ? '保证金' : '下单数量'"
          v-model="quantity"
          type="digit"
          :placeholder="derivative ? '输入保证金' : '输入数量'"
          @input="quick = 0"
        />
        <text class="field-unit">{{ derivative ? 'USDT' : pair.base }}</text>
      </view>
    </view>
    <view class="percents">
      <button
        v-for="n in [25, 50, 75, 100]"
        :key="n"
        :class="{ on: quick === n }"
        @click="setPercent(n)"
      >
        {{ n }}%
      </button>
    </view>
    <view class="form-metrics">
      <view>
        <text>可用</text>
        <text class="numeric">{{ qty(available) }} {{ spendAsset }}</text>
      </view>
      <view>
        <text>{{ derivative ? '仓位价值' : '委托金额' }}</text>
        <text class="numeric">{{ qty(total) }} {{ pair.quote }}</text>
      </view>
    </view>
    <button :class="['btn wide', side === 'buy' ? 'buy' : 'sell']" @click="previewOrder">
      {{ side === 'buy' ? (derivative ? '开多' : '买入') : derivative ? '开空' : '卖出' }}
      {{ pair.base }}
    </button>
    <text class="fee-note">{{ derivative ? '模拟手续费 0.04% · 逐仓' : '模拟手续费 0.10%' }}</text>
    <Sheet v-if="review" title="确认模拟委托" @close="review = null">
      <view class="inline gap8">
        <Coin :code="pair.base" />
        <text class="h2">{{ pair.base }} / {{ pair.quote }}</text>
      </view>
      <view class="list-row">
        <text class="muted">方向 / 类型</text>
        <text>
          {{ side === 'buy' ? (derivative ? '开多' : '买入') : derivative ? '开空' : '卖出' }} ·
          {{ terms[type] }}单
        </text>
      </view>
      <view class="list-row">
        <text class="muted">{{ derivative ? '保证金' : '数量' }}</text>
        <text>{{ quantity }} {{ derivative ? 'USDT' : pair.base }}</text>
      </view>
      <view class="list-row">
        <text class="muted">{{ type === 'market' ? '下单参考价' : '委托价' }}</text>
        <text>{{ price(review.price, pair.quote) }} {{ pair.quote }}</text>
      </view>
      <view v-if="type === 'stop'" class="list-row">
        <text class="muted">触发价</text>
        <text>{{ stop }}</text>
      </view>
      <view v-if="derivative" class="list-row">
        <text class="muted">杠杆</text>
        <text>{{ leverage }}×</text>
      </view>
      <text class="form-tip block section-gap">
        此委托在本机模拟账户执行。市价按确认时的参考行情成交。
      </text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="submit">确认委托</button>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import Decimal from 'decimal.js'
import { account, action } from '../services/account.js'
import { placeSpot, placeFuture } from '../services/ledger.js'
import { terms } from '../data/coins.js'
import { price, qty, toast } from '../utils/format.js'
import Coin from './Coin.vue'
import Sheet from './Sheet.vue'
import Icon from './Icon.vue'
const props = defineProps({ pair: Object, last: Number, derivative: Boolean, initialSide: String })
const side = ref('buy'),
  type = ref('limit'),
  limit = ref(''),
  stop = ref(''),
  quantity = ref(''),
  quick = ref(0),
  leverage = ref(3),
  review = ref(null),
  busy = ref(false)
const leverageChoices = [1, 2, 3, 5, 10, 20]
const types = computed(() =>
  (props.derivative ? ['limit', 'market'] : ['limit', 'market', 'stop']).map((key) => ({
    key,
    title: terms[key] + '单'
  }))
)
const spendAsset = computed(() =>
  props.derivative ? 'USDT' : side.value === 'buy' ? props.pair.quote : props.pair.base
)
const available = computed(
  () => account.value.wallets[props.derivative ? 'futures' : 'spot'][spendAsset.value] || 0
)
const atPrice = computed(() => (type.value === 'market' ? props.last : Number(limit.value) || 0))
const total = computed(() =>
  props.derivative
    ? (Number(quantity.value) || 0) * leverage.value
    : (Number(quantity.value) || 0) * atPrice.value
)
watch(
  [() => props.pair.symbol, () => props.derivative, () => props.initialSide],
  () => {
    side.value = props.initialSide === 'sell' ? 'sell' : 'buy'
    limit.value = String(props.last)
    stop.value = ''
    quantity.value = ''
    type.value = 'limit'
    quick.value = 0
    review.value = null
  },
  { immediate: true }
)
function changeSide(value) {
  side.value = value
  quantity.value = ''
  quick.value = 0
}
function setPrice(value) {
  type.value = 'limit'
  limit.value = String(value)
  quick.value = 0
}
defineExpose({ setPrice })
function setPercent(n) {
  quick.value = n
  let amount = new Decimal(available.value).mul(n).div(100)
  if (props.derivative)
    amount = amount.div(new Decimal(1).plus(new Decimal(leverage.value).mul('.0004')))
  else if (side.value === 'buy') {
    if (!atPrice.value) {
      toast('请先填写委托价格')
      return
    }
    amount = amount.div(atPrice.value)
  }
  quantity.value = amount.toDecimalPlaces(8, Decimal.ROUND_DOWN).toFixed()
}
function input() {
  return {
    side: side.value,
    type: type.value,
    limit: limit.value,
    stop: stop.value,
    quantity: quantity.value,
    margin: quantity.value,
    leverage: leverage.value
  }
}
function place(book) {
  return props.derivative
    ? placeFuture(book, props.pair.symbol, props.last, input())
    : placeSpot(book, { ...props.pair, price: props.last }, input())
}
function previewOrder() {
  try {
    place(JSON.parse(JSON.stringify(account.value)))
    review.value = { price: atPrice.value }
  } catch (err) {
    toast(err.message)
  }
}
async function submit() {
  if (busy.value || !review.value) return
  busy.value = true
  const ok = await action(place, (o) => (o.status === 'filled' ? '模拟委托已成交' : '模拟委托已挂单'))
  if (ok) {
    review.value = null
    quantity.value = ''
    quick.value = 0
  }
  busy.value = false
}

function setLeverage(index) {
  leverage.value = leverageChoices[index]
  quick.value = 0
}

function setOrderType(index) {
  type.value = types.value[index].key
  quick.value = 0
}
</script>
<style scoped>
.form-card {
  padding: 17px;
}
.form-title {
  margin-bottom: 13px;
}
.side-switch,
.future-controls,
.percents {
  display: flex;
  align-items: center;
  gap: 4px;
}
.side-switch {
  background: #f3f4f6;
  border-radius: 7px;
  padding: 3px;
}
.side-switch button {
  flex: 1;
  text-align: center;
  color: #78818c;
  padding: 6px 2px;
  font-weight: 650;
  font-size: 13px;
  border-radius: 5px;
}
.side-switch .buying {
  background: #e0f4eb;
  color: #087d5b;
}
.side-switch .selling {
  background: #fce6e9;
  color: #cb3e55;
}
.type-pick {
  min-height: 34px;
  margin-top: 12px;
  font-size: 12px;
  padding: 6px 9px;
}
.market-reference {
  display: flex;
  align-items: center;
  justify-content: space-between;
  background: var(--soft);
  border-radius: 7px;
  padding: 9px 11px;
  min-height: 39px;
  font-size: 14px;
}
.form-card .form-row {
  margin: 12px 0;
}
.form-card .field {
  min-height: 39px;
}
.percents {
  justify-content: space-between;
}
.percents button {
  flex: 1;
  text-align: center;
  border: 1px solid #e6e8eb;
  border-radius: 4px;
  color: #78818c;
  font-size: 10px;
  padding: 3px 0;
}
.percents button.on {
  color: var(--gold);
  border-color: #dfbd4e;
}
.form-metrics {
  margin: 14px 0;
  font-size: 11px;
}
.form-metrics > view {
  display: flex;
  justify-content: space-between;
  gap: 4px;
  margin: 4px 0;
}
.form-metrics > view > text:first-child {
  color: var(--muted);
}
.form-metrics .numeric {
  font-weight: 550;
}
.fee-note {
  display: block;
  text-align: center;
  font-size: 10px;
  color: #858d98;
  margin-top: 7px;
}
.future-controls {
  margin-top: 9px;
}
.future-controls .chip {
  padding: 3px 6px;
  font-size: 10px;
}
@media (max-width: 720px) {
  .form-card {
    padding: 11px;
  }
  .form-title .h3 {
    font-size: 14px;
  }
  .side-switch button {
    font-size: 12px;
  }
  .form-card .field {
    padding: 5px 8px;
  }
  .form-card .field input {
    font-size: 13px;
  }
  .form-metrics > view {
    flex-wrap: wrap;
  }
  .form-card .form-row {
    margin: 10px 0;
  }
  .fee-note {
    font-size: 9px;
  }
  .form-card .badge {
    font-size: 9px;
    padding: 2px 4px;
  }
}
</style>
