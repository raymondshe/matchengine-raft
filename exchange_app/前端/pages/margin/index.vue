<template>
  <PageFrame v-if="practice" title="逐仓杠杆" active="trade" wide>
    <view class="split">
      <view class="panel pad">
        <view class="section-head">
          <picker :range="bases" @change="setBase($event.detail.value)">
            <view class="inline gap8">
              <Coin :code="base" />
              <text class="h2">{{ base }} / USDT</text>
              <Icon name="down" :size="14" />
            </view>
          </picker>
          <text class="badge">逐仓 3× · 模拟</text>
        </view>
        <view class="row-between">
          <text class="label">现货参考价</text>
          <text class="numeric strong">{{ price(last) }} USDT</text>
        </view>
        <view class="divider" />
        <view class="tabs">
          <button
            v-for="(label, key) in operations"
            :key="key"
            :class="['tab', { on: op === key }]"
            @click="setOperation(key)"
          >
            {{ label }}
          </button>
        </view>
        <view class="form-row">
          <text class="label">{{ operations[op] }}数量</text>
          <view class="field">
            <input v-model="quantity" type="digit" placeholder="输入数量" />
            <text>{{ unit }}</text>
          </view>
        </view>
        <view class="summary-box">
          <text class="form-tip">{{ hints[op] }}</text>
        </view>
        <button class="btn primary wide section-gap" @click="preview">预览{{ operations[op] }}</button>
      </view>
      <view class="panel pad">
        <text class="h3">逐仓账户</text>
        <view v-for="m in metrics" :key="m[0]" class="list-row small">
          <text class="muted">{{ m[0] }}</text>
          <text class="numeric">{{ m[1] }}</text>
        </view>
        <text class="form-tip">
          本机逐仓以 USDT 借款，按模拟年利率 6% 累计计息。资产与负债比降至 1.10
          时，前台行情更新将触发模拟清算。
        </text>
      </view>
    </view>
    <view class="panel pad section-gap">
      <text class="h3">逐仓记录</text>
      <view v-for="r in records" :key="r.id" class="list-row">
        <view>
          {{ r.type }}
          <text class="tiny muted block">{{ stamp(r.at) }} · {{ r.detail }}</text>
        </view>
        <text>{{ qty(r.amount) }} {{ r.asset }}</text>
      </view>
      <Empty v-if="!records.length" title="暂无逐仓记录" />
    </view>
    <Sheet v-if="review" :title="'确认' + operations[op]" @close="review = false">
      <view class="list-row">
        <text>交易对</text>
        <text>{{ base }} / USDT</text>
      </view>
      <view class="list-row">
        <text>数量</text>
        <text>{{ quantity }} {{ unit }}</text>
      </view>
      <text class="form-tip block section-gap">{{ hints[op] }}</text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="confirm">
        确认{{ operations[op] }}
      </button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { usePracticePage } from '../../utils/navigation.js'
import { ref, computed, onMounted, onBeforeUnmount } from 'vue'
import PageFrame from '../../components/PageFrame.vue'
import Coin from '../../components/Coin.vue'
import Icon from '../../components/Icon.vue'
import Sheet from '../../components/Sheet.vue'
import Empty from '../../components/Empty.vue'
import { account, action } from '../../services/account.js'
import { quotes } from '../../services/market.js'
import { marginAction, marginDebt } from '../../services/ledger.js'
import { price, qty, num, stamp, toast } from '../../utils/format.js'
const practice = usePracticePage('margin/index')
const bases = ['BTC', 'ETH', 'BNB', 'SOL'],
  base = ref('BTC'),
  op = ref('deposit'),
  quantity = ref(''),
  busy = ref(false),
  review = ref(false),
  now = ref(Date.now())
const operations = {
  deposit: '转入',
  borrow: '借款',
  buy: '买入',
  sell: '卖出',
  repay: '还款',
  withdraw: '转出'
}
const hints = {
  deposit: '从现货账户转入 USDT 作为本交易对的逐仓保证金。',
  withdraw: '从本逐仓账户转回现货，转出后资产与负债比须至少为 1.50。',
  borrow: '按本账户净资产计算最多可借额度，借入后开始模拟计息。',
  repay: '使用本逐仓账户的 USDT 归还本息，最高归还全部负债。',
  buy: '按确认时的参考价格模拟买入，收取 0.10% 模拟手续费。',
  sell: '按确认时的参考价格模拟卖出，收取 0.10% 模拟手续费。'
}
const last = computed(() => quotes.value[base.value + 'USDT'].price),
  unit = computed(() => (['buy', 'sell'].includes(op.value) ? base.value : 'USDT'))
const m = computed(() => account.value.margin[base.value] || { cash: 0, units: 0, debt: 0 }),
  debt = computed(() => marginDebt(m.value, now.value))
const equity = computed(() => m.value.cash + m.value.units * last.value - debt.value)
const metrics = computed(() => [
  ['现货可划入', qty(account.value.wallets.spot.USDT || 0) + ' USDT'],
  ['逐仓可用', qty(m.value.cash) + ' USDT'],
  [base.value + ' 持仓', qty(m.value.units)],
  ['负债（含息）', qty(debt.value) + ' USDT'],
  ['剩余可借', num(Math.max(0, equity.value * 2 - debt.value)) + ' USDT'],
  ['净资产', num(equity.value) + ' USDT'],
  ['保证金水平', debt.value ? num((equity.value + debt.value) / debt.value) + '×' : '—']
])
const records = computed(() =>
  account.value.flows.filter((r) => r.account === 'margin' && r.detail.startsWith(base.value + '/'))
)
let timer
onMounted(() => {
  if (!practice.value) return
  timer = setInterval(() => (now.value = Date.now()), 1000)
})
onBeforeUnmount(() => clearInterval(timer))
function run(b) {
  marginAction(b, base.value, op.value, quantity.value, last.value)
}
function preview() {
  try {
    run(JSON.parse(JSON.stringify(account.value)))
    review.value = true
  } catch (err) {
    toast(err.message)
  }
}
async function confirm() {
  if (busy.value || !review.value) return
  busy.value = true
  if (await action(run, '逐仓' + operations[op.value] + '成功')) {
    review.value = false
    quantity.value = ''
  }
  busy.value = false
}

function setBase(index) {
  base.value = bases[index]
  quantity.value = ''
}

function setOperation(key) {
  op.value = key
  quantity.value = ''
}
</script>
