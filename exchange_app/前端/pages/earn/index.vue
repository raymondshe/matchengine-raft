<template>
  <PageFrame v-if="practice" title="赚币" active="assets" wide>
    <view class="split">
      <view class="panel pad">
        <view class="section-head">
          <text class="h2">活期产品</text>
          <text class="badge">模拟盘</text>
        </view>
        <view v-for="(rate, asset) in rates" :key="asset" class="list-row">
          <view class="row gap8">
            <Coin :code="asset" />
            <view>
              <text class="strong">{{ asset }}</text>
              <text class="tiny muted block">随时赎回</text>
            </view>
          </view>
          <view class="align-r grow">
            <text class="up numeric strong">{{ num(rate * 100) }}%</text>
            <text class="tiny muted block">模拟参考年化</text>
          </view>
          <button class="btn outline" @click="choose(asset)">申购</button>
        </view>
      </view>
      <view class="panel pad">
        <view class="section-head"><text class="h2">我的持仓</text></view>
        <view v-for="p in account.savings" :key="p.id" class="list-row">
          <view>
            <text class="strong">{{ qty(p.quantity) }} {{ p.asset }}</text>
            <text class="tiny muted block">累计模拟收益 {{ qty(interest(p, now)) }}</text>
          </view>
          <button class="chip" @click="plan = p">赎回</button>
        </view>
        <Empty v-if="!account.savings.length" title="暂无赚币持仓" icon="earn" />
      </view>
    </view>
    <Sheet v-if="asset" :title="asset + ' 活期申购'" @close="asset = ''">
      <text class="small muted">可用 {{ qty(account.wallets.spot[asset] || 0) }} {{ asset }}</text>
      <view class="field section-gap">
        <input v-model="amount" type="digit" placeholder="输入申购数量" />
        <text>{{ asset }}</text>
      </view>
      <text class="form-tip block section-gap">
        按页面所列模拟年化和实际持有时间计息，赎回时回到现货账户。
      </text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="subscribe">确认申购</button>
    </Sheet>
    <Sheet v-if="plan" title="赎回活期持仓" @close="plan = null">
      <view class="list-row">
        <text>本金</text>
        <text>{{ qty(plan.quantity) }} {{ plan.asset }}</text>
      </view>
      <view class="list-row">
        <text>模拟收益</text>
        <text>{{ qty(interest(plan, now)) }} {{ plan.asset }}</text>
      </view>
      <button class="btn primary wide section-gap" :disabled="busy" @click="redeem">全部赎回</button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { usePracticePage } from '../../utils/navigation.js'
import { ref, onMounted, onBeforeUnmount } from 'vue'
import PageFrame from '../../components/PageFrame.vue'
import Sheet from '../../components/Sheet.vue'
import Coin from '../../components/Coin.vue'
import Empty from '../../components/Empty.vue'
import { account, action } from '../../services/account.js'
import { subscribeEarn, redeemEarn, interest } from '../../services/ledger.js'
import { rates } from '../../data/coins.js'
import { num, qty } from '../../utils/format.js'
const practice = usePracticePage('earn/index')
const asset = ref(''),
  amount = ref(''),
  plan = ref(null),
  busy = ref(false),
  now = ref(Date.now())
let timer
onMounted(() => {
  if (!practice.value) return
  timer = setInterval(() => (now.value = Date.now()), 1000)
})
onBeforeUnmount(() => clearInterval(timer))
function choose(s) {
  asset.value = s
  amount.value = ''
}
async function subscribe() {
  if (busy.value) return
  busy.value = true
  if (await action((b) => subscribeEarn(b, asset.value, amount.value), '已记入模拟赚币持仓'))
    asset.value = ''
  busy.value = false
}
async function redeem() {
  if (busy.value || !plan.value) return
  busy.value = true
  const id = plan.value.id
  if (await action((b) => redeemEarn(b, id), '本金及模拟收益已到账')) plan.value = null
  busy.value = false
}
</script>
