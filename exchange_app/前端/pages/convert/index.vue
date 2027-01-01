<template>
  <PageFrame v-if="practice" title="闪兑" active="trade">
    <view class="panel form-panel">
      <view class="section-head">
        <text class="h2">兑换币种</text>
        <text class="badge">模拟盘</text>
      </view>
      <view class="tabs">
        <button
          v-for="(name, key) in modes"
          :key="key"
          :class="['tab', { on: mode === key }]"
          @click="mode = key"
        >
          {{ name }}
        </button>
      </view>
      <view class="form-row">
        <text class="label">支付</text>
        <AssetPicker v-model="from" :options="assets" />
      </view>
      <view class="field">
        <input v-model="quantity" type="digit" placeholder="输入数量" />
        <button class="field-action" @click="setAll">全部</button>
      </view>
      <view class="row-between section-gap">
        <text class="small muted">可用 {{ qty(available) }} {{ from }}</text>
        <button class="icon-btn" aria-label="交换币种" @click="swap"><Icon name="swap" /></button>
      </view>
      <view class="form-row">
        <text class="label">获得</text>
        <AssetPicker v-model="to" :options="assets" />
      </view>
      <view class="summary-box">
        <text class="label">预计获得</text>
        <text class="h2 numeric">{{ estimate ? qty(estimate) : '0' }} {{ to }}</text>
      </view>
      <view v-if="mode === 'limit'" class="form-row">
        <text class="label">目标汇率（1 {{ from }} 可获得的 {{ to }} 数量）</text>
        <view class="field"><input v-model="target" type="digit" placeholder="输入目标汇率" /></view>
      </view>
      <view v-if="mode === 'recurring'" class="form-row">
        <text class="label">执行周期</text>
        <view class="tabs">
          <button
            v-for="(name, key) in periods"
            :key="key"
            :class="['chip', { on: interval === key }]"
            @click="interval = key"
          >
            {{ name }}
          </button>
        </view>
      </view>
      <text class="form-tip block section-gap">{{ tips[mode] }}</text>
      <button
        class="btn primary wide section-gap"
        @click="mode === 'instant' ? preview() : previewPlan()"
      >
        {{ mode === 'instant' ? '获取报价' : '预览' + modes[mode] }}
      </button>
    </view>
    <view v-if="account.strategies.length" class="panel pad section-gap">
      <text class="h3">我的兑换计划</text>
      <view v-for="p in account.strategies" :key="p.id" class="list-row">
        <view>
          <text class="strong">{{ modes[p.mode] }} · {{ p.from }} → {{ p.to }}</text>
          <text class="small muted block">
            {{ qty(p.quantity) }} {{ p.from }} · {{ states[p.status] }}
          </text>
          <text class="tiny muted block">
            {{
              p.mode === 'limit'
                ? '目标汇率 ' + p.target
                : periods[p.interval] + ' · 下期 ' + stamp(p.due)
            }}
          </text>
        </view>
        <button v-if="p.status === 'insufficient'" class="chip" @click="resume(p.id)">恢复</button>
        <button
          v-if="['active', 'insufficient'].includes(p.status)"
          class="chip"
          @click="cancelPlan(p.id)"
        >
          取消计划
        </button>
      </view>
    </view>
    <Sheet v-if="planReview" :title="'确认' + modes[mode]" @close="planReview = false">
      <text class="h3">{{ qty(quantity) }} {{ from }} → {{ to }}</text>
      <text class="screen-note block section-gap">
        {{ mode === 'limit' ? '目标汇率 ' + target : periods[interval] + '执行一次' }}。{{ tips[mode] }}
      </text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="savePlan">确认计划</button>
    </Sheet>
    <Sheet v-if="quote" title="确认兑换" @close="quote = null">
      <text class="label">预计到账</text>
      <text class="metric numeric block">{{ qty(quote.received) }} {{ quote.to }}</text>
      <view class="list-row">
        <text>支付</text>
        <text>{{ qty(quote.quantity) }} {{ quote.from }}</text>
      </view>
      <view class="list-row">
        <text>兑换率</text>
        <text>1 {{ quote.from }} ≈ {{ qty(quote.rate) }} {{ quote.to }}</text>
      </view>
      <text class="form-tip block section-gap">
        模拟报价{{ seconds > 0 ? '将在 ' + seconds + ' 秒后失效' : '已过期' }}
      </text>
      <button
        class="btn primary wide section-gap"
        :disabled="busy"
        @click="seconds > 0 ? confirm() : preview()"
      >
        {{ seconds > 0 ? '确认兑换' : '刷新报价' }}
      </button>
    </Sheet>
  </PageFrame>
</template>
<script setup>
import { usePracticePage } from '../../utils/navigation.js'
import { ref, computed, onMounted, onBeforeUnmount } from 'vue'
import Decimal from 'decimal.js'
import PageFrame from '../../components/PageFrame.vue'
import Sheet from '../../components/Sheet.vue'
import Icon from '../../components/Icon.vue'
import AssetPicker from '../../components/AssetPicker.vue'
import { account, action } from '../../services/account.js'
import { prices } from '../../services/market.js'
import {
  convertQuote,
  convert,
  createConversionPlan,
  cancelConversionPlan,
  resumeConversionPlan
} from '../../services/ledger.js'
import { qty, toast, stamp } from '../../utils/format.js'
const practice = usePracticePage('convert/index')
const from = ref('USDT'),
  to = ref('BTC'),
  quantity = ref(''),
  quote = ref(null),
  now = ref(Date.now()),
  busy = ref(false)
const modes = { instant: '即时', limit: '限价', recurring: '定投' },
  periods = { day: '每天', week: '每周', month: '每月' }
const tips = {
  instant: '使用现货账户余额，模拟报价有效期为 15 秒。',
  limit: '创建后冻结支付币种，收到满足目标汇率的新行情时模拟成交。',
  recurring: '首期从一个周期后开始。客户端在前台收到行情时执行，余额不足会暂停，错过的周期合并为一期。'
}
const states = {
  active: '进行中',
  filled: '已成交',
  cancelled: '已取消',
  insufficient: '余额不足，已暂停'
}
const mode = ref('instant'),
  target = ref(''),
  interval = ref('week'),
  planReview = ref(false)
function buildPlan(b) {
  return createConversionPlan(
    b,
    {
      mode: mode.value,
      from: from.value,
      to: to.value,
      quantity: quantity.value,
      target: target.value,
      interval: interval.value
    },
    prices.value
  )
}
function previewPlan() {
  try {
    buildPlan(JSON.parse(JSON.stringify(account.value)))
    planReview.value = true
  } catch (e) {
    toast(e.message)
  }
}
async function savePlan() {
  if (busy.value || !planReview.value) return
  busy.value = true
  if (await action(buildPlan, '兑换计划已保存')) {
    planReview.value = false
    quantity.value = ''
  }
  busy.value = false
}
const resume = (id) => action((b) => resumeConversionPlan(b, id), '定投计划已恢复')
const cancelPlan = (id) => action((b) => cancelConversionPlan(b, id), '兑换计划已取消')
const assets = computed(() => Object.keys(prices.value)),
  available = computed(() => account.value.wallets.spot[from.value] || 0),
  estimate = computed(() =>
    from.value === to.value
      ? 0
      : ((Number(quantity.value) || 0) * prices.value[from.value]) / prices.value[to.value]
  )
const seconds = computed(() =>
  quote.value ? Math.max(0, Math.ceil((quote.value.expires - now.value) / 1000)) : 0
)
let timer
onMounted(() => {
  if (!practice.value) return
  timer = setInterval(() => {
    if (quote.value) now.value = Date.now()
  }, 250)
})
onBeforeUnmount(() => clearInterval(timer))
function swap() {
  ;[from.value, to.value] = [to.value, from.value]
  quantity.value = ''
}
function setAll() {
  quantity.value = new Decimal(available.value).toDecimalPlaces(8, Decimal.ROUND_DOWN).toFixed()
}
function preview() {
  try {
    const q = convertQuote(from.value, to.value, quantity.value, prices.value)
    if (q.quantity > available.value) throw new Error('可用余额不足')
    now.value = Date.now()
    quote.value = q
  } catch (e) {
    toast(e.message)
  }
}
async function confirm() {
  if (busy.value || !quote.value) return
  busy.value = true
  const q = quote.value
  if (await action((b) => convert(b, q), '兑换成功，已记入现货账户')) {
    quote.value = null
    quantity.value = ''
  }
  busy.value = false
}
</script>
