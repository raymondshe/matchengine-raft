<template>
  <PageFrame v-if="practice" title="C2C 交易" active="trade" wide>
    <view class="split">
      <view class="panel pad">
        <view class="section-head">
          <text class="h2">自选区</text>
          <text class="badge">本机模拟市场</text>
        </view>
        <view class="row-between">
          <view class="tabs">
            <button :class="['tab', { on: side === 'buy' }]" @click="side = 'buy'">买入</button>
            <button :class="['tab', { on: side === 'sell' }]" @click="side = 'sell'">卖出</button>
          </view>
          <text class="small muted">USDT / CNY</text>
        </view>
        <view class="form-row">
          <picker :range="channels" @change="channel = channels[$event.detail.value]">
            <view class="chip">
              {{ channel }}
              <Icon name="down" :size="12" />
            </view>
          </picker>
        </view>
        <view v-for="offer in offers" :key="offer.name" class="offer">
          <view class="row-between">
            <view class="inline gap8">
              <view class="dealer">{{ offer.name.slice(-1) }}</view>
              <text class="strong">{{ offer.name }}</text>
            </view>
            <text class="tiny muted">{{ offer.method }}</text>
          </view>
          <view class="row-between section-gap">
            <view>
              <text class="label">模拟单价</text>
              <text class="h2 numeric">¥ {{ num(offer.rate, 2) }}</text>
              <text class="small muted">限额 ¥100 – ¥20,000</text>
            </view>
            <button :class="['btn', side === 'buy' ? 'buy' : 'sell']" @click="select(offer)">
              {{ side === 'buy' ? '买入' : '卖出' }} USDT
            </button>
          </view>
        </view>
      </view>
      <view class="stack">
        <view class="panel pad">
          <text class="h3">演练余额</text>
          <view class="list-row">
            <text>模拟法币</text>
            <text>{{ num(account.fiat) }} CNY</text>
          </view>
          <view class="list-row">
            <text>资金账户</text>
            <text>{{ qty(account.wallets.funding.USDT || 0) }} USDT</text>
          </view>
          <text class="form-tip">法币余额仅用于本机 C2C 演练。本页各步骤均由本机确认。</text>
        </view>
        <view class="panel pad">
          <text class="h3">我的 C2C 订单</text>
          <view v-for="o in account.p2p" :key="o.id" class="p2p-order">
            <view class="row-between">
              <text class="strong">
                {{ o.side === 'buy' ? '买入' : '卖出' }} {{ qty(o.units) }} USDT
              </text>
              <text class="small gold">{{ statuses[o.status] }}</text>
            </view>
            <text class="small muted block">{{ o.id }} · ¥{{ num(o.cash) }} · {{ stamp(o.at) }}</text>
            <view v-if="o.status === 'pending'" class="actions">
              <button class="chip" :disabled="busy" @click="change(o, 'cancelled')">取消订单</button>
              <button class="btn primary" :disabled="busy" @click="change(o, 'paid')">
                {{ o.side === 'buy' ? '模拟已付款' : '模拟买家已付款' }}
              </button>
            </view>
            <button
              v-if="o.status === 'paid'"
              class="btn outline section-gap"
              :disabled="busy"
              @click="change(o, 'filled')"
            >
              {{ o.side === 'buy' ? '模拟商家放币' : '确认模拟收款并放币' }}
            </button>
          </view>
          <Empty v-if="!account.p2p.length" title="暂无 C2C 订单" />
        </view>
      </view>
    </view>
    <Sheet
      v-if="selected"
      :title="side === 'buy' ? '模拟买入 USDT' : '模拟卖出 USDT'"
      @close="selected = null"
    >
      <view class="list-row">
        <text>{{ selected.name }}</text>
        <text>¥ {{ num(selected.rate) }} / USDT</text>
      </view>
      <view class="form-row">
        <text class="label">按金额下单</text>
        <view class="field">
          <input v-model="cash" type="digit" placeholder="100 – 20,000" />
          <text>CNY</text>
        </view>
      </view>
      <view class="list-row">
        <text>数量</text>
        <text>{{ qty((Number(cash) || 0) / selected.rate) }} USDT</text>
      </view>
      <text class="form-tip block section-gap">
        下单后冻结对应的模拟余额。待付款订单在 15 分钟后过期。
      </text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="order">创建模拟订单</button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { usePracticePage } from '../../utils/navigation.js'
import { ref, computed } from 'vue'
import PageFrame from '../../components/PageFrame.vue'
import Icon from '../../components/Icon.vue'
import Empty from '../../components/Empty.vue'
import Sheet from '../../components/Sheet.vue'
import { account, action } from '../../services/account.js'
import { createP2P, finishP2P } from '../../services/ledger.js'
import { num, qty, stamp } from '../../utils/format.js'
const practice = usePracticePage('p2p/index')
const side = ref('buy'),
  channel = ref('全部方式'),
  selected = ref(null),
  cash = ref(''),
  busy = ref(false)
const channels = ['全部方式', '模拟银行转账', '模拟电子钱包']
const statuses = {
  pending: '待付款',
  paid: '待放币',
  filled: '已完成',
  cancelled: '已取消',
  expired: '已过期'
}
const offers = computed(() =>
  [
    { name: '练习商家 A', method: channels[1], rate: side.value === 'buy' ? 7.12 : 7.09 },
    { name: '练习商家 B', method: channels[2], rate: side.value === 'buy' ? 7.14 : 7.08 }
  ].filter((s) => channel.value === '全部方式' || s.method === channel.value)
)
function select(offer) {
  selected.value = offer
  cash.value = ''
}
async function order() {
  if (busy.value || !selected.value) return
  busy.value = true
  const s = selected.value
  if (
    await action(
      (b) =>
        createP2P(b, {
          side: side.value,
          fiat: cash.value,
          rate: s.rate,
          channel: s.method,
          merchant: s.name
        }),
      '模拟订单已创建'
    )
  )
    selected.value = null
  busy.value = false
}
async function change(o, next) {
  if (busy.value) return
  busy.value = true
  await action(
    (b) => finishP2P(b, o.id, next),
    (s) => statuses[s]
  )
  busy.value = false
}
</script>
<style scoped>
.offer {
  border-top: 1px solid var(--line);
  padding: 17px 0;
}
.offer:last-child {
  padding-bottom: 0;
}
.dealer {
  width: 28px;
  height: 28px;
  display: grid;
  place-items: center;
  border-radius: 50%;
  background: #fff4ce;
  color: #93711a;
  font-weight: 700;
}
.p2p-order {
  border-bottom: 1px solid var(--line);
  padding: 14px 0;
}
.p2p-order .actions {
  margin-top: 10px;
}
.p2p-order .btn {
  font-size: 12px;
  min-height: 30px;
}
</style>
