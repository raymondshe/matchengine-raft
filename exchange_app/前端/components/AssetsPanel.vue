<template>
  <view class="page">
    <view class="page-head">
      <text class="h1">资产总览</text>
      <button class="text-btn" @click="go('orders/index', { section: 'flows' })">
        <Icon name="orders" :size="16" />
        资金流水
      </button>
    </view>
    <view class="split">
      <view class="stack">
        <view class="panel pad">
          <view class="inline gap6">
            <text class="label">总资产估值</text>
            <button class="icon-btn" aria-label="切换余额可见性" @click="toggleHidden">
              <Icon :name="account.hidden ? 'eyeoff' : 'eye'" :size="16" />
            </button>
          </view>
          <view class="inline gap8">
            <text class="metric numeric">{{ mask(netValue) }}</text>
            <text class="strong">USDT</text>
          </view>
          <view class="small muted section-gap">
            持仓 24h 变动
            <text :class="tone(dailyChange)">
              {{ account.hidden ? '••••' : signed(dailyChange) + ' USDT' }}
            </text>
          </view>
          <view class="actions section-gap">
            <button
              v-for="(s, i) in ['deposit', 'withdraw', 'transfer', 'convert']"
              :key="s"
              :class="['btn', i === 0 ? 'primary' : 'outline']"
              @click="openService(s)"
            >
              {{ ['充币', '提币', '划转', '闪兑'][i] }}
            </button>
          </view>
        </view>
        <view class="panel pad">
          <view class="section-head">
            <text class="h2">我的资产</text>
            <text class="tiny muted">估值单位 USDT</text>
          </view>
          <view class="tabs">
            <button
              v-for="(n, id) in names"
              :key="id"
              :class="['tab', { on: wallet === id }]"
              @click="wallet = id"
            >
              {{ n }}
            </button>
          </view>
          <view class="asset-filters">
            <view class="searchbox">
              <Icon name="search" :size="15" />
              <input v-model="query" placeholder="搜索资产" />
            </view>
            <button class="small muted" @click="hideSmall = !hideSmall">
              {{ hideSmall ? '☑' : '□' }} 隐藏小额资产
            </button>
          </view>
          <view class="balance-line label">
            <text>币种</text>
            <text>数量</text>
            <text>估值</text>
          </view>
          <button v-for="r in rows" :key="r.asset" class="balance-line asset-line" @click="selected = r">
            <view class="row gap8">
              <Coin :code="r.asset" :size="30" />
              <view class="align-l">
                <text class="strong">{{ r.asset }}</text>
                <text class="tiny muted block">{{ coins[r.asset]?.name }}</text>
              </view>
            </view>
            <text class="numeric">{{ mask(r.total, true) }}</text>
            <text class="numeric">{{ mask(r.value) }}</text>
          </button>
          <Empty v-if="!rows.length" title="暂无匹配的资产" icon="wallet" />
        </view>
      </view>
      <view class="panel pad">
        <view class="section-head"><text class="h2">账户分布</text></view>
        <view class="distribution">
          <view
            v-for="(n, id, i) in walletNames"
            :key="id"
            :style="{
              width: (netValue ? (totals[id] / netValue) * 100 : 0) + '%',
              background: colors[i]
            }"
          />
        </view>
        <button v-for="(n, id, i) in walletNames" :key="id" class="list-row" @click="wallet = id">
          <view class="inline gap8">
            <view class="dot" :style="{ background: colors[i] }" />
            {{ n }}
          </view>
          <view class="align-r">
            <text class="numeric strong">{{ mask(totals[id]) }}</text>
            <text class="tiny muted block">
              {{ account.hidden ? '••' : num(netValue ? (totals[id] / netValue) * 100 : 0, 1) + '%' }}
            </text>
          </view>
        </button>
      </view>
    </view>
    <Sheet v-if="selected" :title="selected.asset + ' 资产明细'" @close="selected = null">
      <view
        v-for="r in holdings.filter((h) => h.asset === selected.asset)"
        :key="r.wallet"
        class="list-row"
      >
        <view>
          <text class="strong">{{ walletNames[r.wallet] }}</text>
          <text class="small muted block">
            可用 {{ mask(r.free, true) }} · 占用 {{ mask(r.held, true) }}
            <text v-if="r.debt">· 负债 {{ mask(r.debt, true) }}</text>
          </text>
        </view>
        <text class="numeric">{{ mask(r.total, true) }}</text>
      </view>
      <button class="btn primary wide section-gap" @click="tradeAsset(selected.asset)">前往交易</button>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref } from 'vue'
import Icon from './Icon.vue'
import Coin from './Coin.vue'
import Sheet from './Sheet.vue'
import Empty from './Empty.vue'
import { account, holdings, netValue, dailyChange, toggleHidden } from '../services/account.js'
import { coins } from '../data/coins.js'
import { num, qty, signed, tone } from '../utils/format.js'
import { go, main, openService } from '../utils/navigation.js'
const walletNames = { spot: '现货', funding: '资金', futures: '合约', margin: '杠杆', earn: '赚币' },
  names = { all: '总览', ...walletNames },
  colors = ['#eac139', '#83a4df', '#63b99a', '#ad8bd2', '#c98c56']
const wallet = ref('all'),
  query = ref(''),
  hideSmall = ref(false),
  selected = ref(null)
const mask = (v, quantity = false) => (account.value.hidden ? '••••' : quantity ? qty(v) : num(v))
const totals = computed(() =>
  Object.fromEntries(
    Object.keys(walletNames).map((id) => [
      id,
      holdings.value.filter((r) => r.wallet === id).reduce((s, r) => s + r.value, 0)
    ])
  )
)
const rows = computed(() => {
  const cache = {}
  for (const row of holdings.value) {
    if (wallet.value !== 'all' && row.wallet !== wallet.value) continue
    const v = cache[row.asset] || { asset: row.asset, total: 0, value: 0 }
    v.total += row.total
    v.value += row.value
    cache[row.asset] = v
  }
  const q = query.value.trim().toLowerCase()
  return Object.values(cache)
    .filter(
      (r) =>
        (!hideSmall.value || r.value >= 1) &&
        (!q || (r.asset + ' ' + coins[r.asset]?.name).toLowerCase().includes(q))
    )
    .sort((a, b) => b.value - a.value)
})
function tradeAsset(asset) {
  selected.value = null
  main('trade', { symbol: asset === 'USDT' ? 'BTCUSDT' : asset + 'USDT' })
}
</script>
<style scoped>
.asset-filters {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin: 18px 0;
}
.asset-filters .searchbox {
  min-height: 32px;
  padding: 5px 9px;
  width: 155px;
}
.asset-filters input {
  font-size: 12px;
}
.balance-line {
  display: grid;
  grid-template-columns: 1.2fr 1fr 1fr;
  gap: 6px;
  align-items: center;
  text-align: right;
  width: 100%;
}
.balance-line > :first-child {
  text-align: left;
}
.balance-line.label {
  font-size: 11px;
  padding: 7px 0;
}
.asset-line {
  border-top: 1px solid var(--line);
  padding: 12px 0;
}
.distribution {
  display: flex;
  height: 9px;
  border-radius: 5px;
  overflow: hidden;
  margin: 16px 0;
}
.distribution view {
  height: 100%;
}
</style>
