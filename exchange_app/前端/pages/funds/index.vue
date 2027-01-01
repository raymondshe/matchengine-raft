<template>
  <PageFrame v-if="practice" title="资金管理" active="assets">
    <view class="panel form-panel">
      <view class="tabs">
        <button
          v-for="(n, id) in names"
          :key="id"
          :class="['tab', { on: mode === id }]"
          @click="switchMode(id)"
        >
          {{ n }}
        </button>
      </view>
      <view class="form-row">
        <text class="label">币种</text>
        <AssetPicker v-model="asset" :options="assets" />
      </view>
      <view v-if="mode !== 'deposit'" class="form-row">
        <text class="label">转出账户</text>
        <picker :range="wallets" range-key="name" @change="selectFrom(wallets[$event.detail.value].id)">
          <view class="pick">
            {{ accountNames[from] }}
            <Icon name="down" :size="14" />
          </view>
        </picker>
      </view>
      <view v-if="mode !== 'withdraw'" class="form-row">
        <text class="label">转入账户</text>
        <picker :range="targets" range-key="name" @change="to = targets[$event.detail.value].id">
          <view class="pick">
            {{ accountNames[to] }}
            <Icon name="down" :size="14" />
          </view>
        </picker>
      </view>
      <view class="form-row">
        <text class="label">{{ names[mode] }}数量</text>
        <view class="field">
          <input v-model="quantity" type="digit" placeholder="输入数量" />
          <text>{{ asset }}</text>
          <button v-if="mode !== 'deposit'" class="field-action" @click="quantity = maxAmount">
            全部
          </button>
        </view>
      </view>
      <text class="small muted">
        {{ mode === 'deposit' ? '到账账户当前余额' : '可用余额' }} {{ qty(available) }} {{ asset }}
      </text>
      <view class="summary-box section-gap">
        <view class="inline gap6">
          <Icon name="info" :size="15" />
          <text class="strong small">本机模拟账户</text>
        </view>
        <text class="form-tip block">{{ hints[mode] }}</text>
      </view>
      <button class="btn primary wide section-gap" @click="preview">预览{{ names[mode] }}</button>
    </view>
    <view class="panel pad section-gap">
      <view class="section-head">
        <text class="h3">最近资金流水</text>
        <button class="text-btn" @click="go('orders/index', { section: 'flows' })">
          查看全部
          <Icon name="right" :size="12" />
        </button>
      </view>
      <view v-for="r in recent" :key="r.id" class="list-row">
        <view>
          <text>{{ r.type }}</text>
          <text class="tiny muted block">{{ r.detail }} · {{ stamp(r.at) }}</text>
        </view>
        <text :class="['numeric', tone(r.amount)]">
          {{ r.amount > 0 ? '+' : '' }}{{ qty(r.amount) }} {{ r.asset }}
        </text>
      </view>
      <Empty v-if="!recent.length" title="暂无资金流水" icon="wallet" />
    </view>
    <Sheet v-if="review" :title="'确认模拟' + names[mode]" @close="review = false">
      <text class="metric numeric">
        {{ qty(quantity) }}
        <text class="h3 inline">{{ asset }}</text>
      </text>
      <view v-if="mode !== 'deposit'" class="list-row">
        <text class="muted">转出</text>
        <text>{{ accountNames[from] }}</text>
      </view>
      <view v-if="mode !== 'withdraw'" class="list-row">
        <text class="muted">转入</text>
        <text>{{ accountNames[to] }}</text>
      </view>
      <text class="form-tip block section-gap">{{ hints[mode] }}</text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="confirm">
        确认{{ names[mode] }}
      </button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { ref, computed, watch } from 'vue'
import { onLoad } from '@dcloudio/uni-app'
import Decimal from 'decimal.js'
import PageFrame from '../../components/PageFrame.vue'
import AssetPicker from '../../components/AssetPicker.vue'
import Icon from '../../components/Icon.vue'
import Sheet from '../../components/Sheet.vue'
import Empty from '../../components/Empty.vue'
import { account, action } from '../../services/account.js'
import { prices } from '../../services/market.js'
import { moveFunds } from '../../services/ledger.js'
import { accountNames } from '../../data/coins.js'
import { qty, stamp, tone, toast } from '../../utils/format.js'
import { go, usePracticePage } from '../../utils/navigation.js'
const practice = usePracticePage('funds/index')
const names = { deposit: '充币', withdraw: '提币', transfer: '划转' }
const hints = {
  deposit: '确认后将测试资产记入所选账户。',
  withdraw: '确认后从所选账户扣除测试资产，流水仅保存在本机。',
  transfer: '资金将在本机的两个模拟账户之间即时划转。'
}
const mode = ref('deposit'),
  asset = ref('USDT'),
  from = ref('spot'),
  to = ref('spot'),
  quantity = ref(''),
  review = ref(false),
  busy = ref(false)
const assets = computed(() => Object.keys(prices.value)),
  wallets = computed(() =>
    Object.entries(accountNames)
      .filter(([key]) => key !== 'futures' || asset.value === 'USDT')
      .map(([id, name]) => ({ id, name }))
  )
const targets = computed(() =>
  wallets.value.filter((r) => mode.value !== 'transfer' || r.id !== from.value)
)
const available = computed(
  () => account.value.wallets[mode.value === 'deposit' ? to.value : from.value]?.[asset.value] || 0
)
const maxAmount = computed(() =>
  new Decimal(available.value).toDecimalPlaces(8, Decimal.ROUND_DOWN).toFixed()
)
const recent = computed(() =>
  account.value.flows.filter((r) => ['模拟充币', '模拟提币', '划转'].includes(r.type)).slice(0, 5)
)
function fix() {
  if (!wallets.value.some((w) => w.id === from.value)) from.value = 'spot'
  if (!targets.value.some((w) => w.id === to.value)) to.value = targets.value[0].id
}
watch(asset, fix)
function selectFrom(v) {
  from.value = v
  fix()
}
function switchMode(v) {
  mode.value = v
  quantity.value = ''
  fix()
}
onLoad((o) => {
  if (names[o?.mode]) switchMode(o.mode)
  if (o?.to && targets.value.some((w) => w.id === o.to)) to.value = o.to
  if (o?.asset && assets.value.includes(o.asset)) asset.value = o.asset
  fix()
})
const payload = () => ({
  mode: mode.value,
  asset: asset.value,
  quantity: quantity.value,
  from: mode.value === 'deposit' ? null : from.value,
  to: mode.value === 'withdraw' ? null : to.value
})
function preview() {
  try {
    moveFunds(JSON.parse(JSON.stringify(account.value)), payload())
    review.value = true
  } catch (e) {
    toast(e.message)
  }
}
async function confirm() {
  if (busy.value || !review.value) return
  busy.value = true
  if (await action((b) => moveFunds(b, payload()), '模拟' + names[mode.value] + '成功')) {
    review.value = false
    quantity.value = ''
  }
  busy.value = false
}
</script>
