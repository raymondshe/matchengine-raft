<template>
  <view class="funding-panel">
    <button class="funding-open" aria-label="查看资金费率详情" @click="opened = true">
      <view
        ><text class="tiny muted block">预估资金费率</text
        ><text class="numeric strong">{{ displayRate }}</text></view
      >
      <view class="align-r"
        ><text class="tiny muted block">距下次结算</text><text class="numeric">{{ countdown }} ›</text></view
      >
    </button>
    <text v-if="problem || quality !== 'sampled'" class="tiny muted block" role="status">{{
      problem || fundingQuality[quality]
    }}</text>
    <view class="row-between cover-row"><InsuranceFund :symbol="symbol" />
      <button v-if="owner" class="text-btn small open-cover" @click="livePage('fundingCover',{symbol})">资金费补足 ›</button>
    </view>
    <Sheet v-if="opened" :title="symbol + ' / USDT 资金费率'" @close="close">
      <view class="funding-details">
        <view class="tabs funding-tabs">
          <button v-for="t in tabs" :key="t.id" :class="['tab', { on: tab === t.id }]" @click="choose(t.id)">
            {{ t.label }}
          </button>
        </view>
        <template v-if="samplesEnd">
          <view class="row-between"
            ><text class="strong">有效盘口采样</text
            ><button class="text-btn" @click="samplesEnd = 0">返回费率</button></view
          >
          <text class="tiny muted">结算时点 {{ when(samplesEnd / 1000) }}</text>
          <text v-if="sampleError" class="small down" role="alert">{{ sampleError }}</text>
          <view v-for="s in samples" :key="s.atMs" class="funding-row">
            <text class="strong numeric">{{ signedFunding(s.premiumPercent) }}%</text>
            <text class="small"
              >{{ chartDate(s.atMs, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS') }} · 北京时间</text
            >
            <text class="tiny muted"
              >参考价 {{ s.index }} · 标记采样
              {{ chartDate(s.markedMs, 'Asia/Shanghai', 'HH:mm:ss.SSS') }}</text
            >
            <text class="tiny muted">冲击买价 {{ s.bid }} · 冲击卖价 {{ s.ask }}</text>
            <DualPrice v-if="dual && s.markedMs" :symbol="symbol" :at="s.markedMs" :index="s.index" />
          </view>
          <text v-if="!samples.length && !sampleError" class="small muted">{{
            sampleBusy ? '读取中…' : '本周期暂无有效采样'
          }}</text>
          <view class="row-between">
            <button v-if="sampleTrail.length" class="chip" :disabled="sampleBusy" @click="sampleBack">
              上一页采样
            </button>
            <button class="text-btn" :disabled="sampleBusy" @click="readSamples">刷新采样</button>
            <button v-if="sampleNext" class="chip" :disabled="sampleBusy" @click="sampleForward">
              下一页采样
            </button>
          </view>
        </template>
        <template v-else-if="tab === 'current'">
          <view class="row-between"
            ><text class="strong">本期预估</text><text class="h2 numeric">{{ displayRate }}</text></view
          >
          <text v-if="problem" class="small down" role="alert">{{ problem }}</text>
          <template v-if="quote">
            <text class="small">{{ fundingQuality[quality] }} · {{ direction }}</text>
            <view class="funding-kv"
              ><text>下次结算</text><text>{{ when(quote.endsMs / 1000) }}</text></view
            >
            <view class="funding-kv"
              ><text>有效采样</text><text>{{ quote.samples }} / {{ quote.slots }}</text></view
            >
            <view class="funding-kv"
              ><text>冲击买价 / 卖价</text><text>{{ quote.bid || '—' }} / {{ quote.ask || '—' }}</text></view
            >
            <view class="funding-kv"
              ><text>指数参考价</text><text>{{ quote.index || '—' }} USDT</text></view
            >
            <view class="funding-kv"
              ><text>加权溢价</text
              ><text>{{
                quote.premiumPercent == null ? '—' : signedFunding(quote.premiumPercent) + '%'
              }}</text></view
            >
            <text class="tiny muted"
              >按本站合约双边各 {{ quote.impact }} USDT 盘口取价。每 8 小时结算，需至少
              {{ quote.required }} 次有效采样和有效的期末标记价。</text
            >
            <button class="chip" @click="samplesEnd = quote.endsMs">查看本期采样</button>
          </template>
          <button class="text-btn" @click="refresh">刷新费率</button>
        </template>
        <template v-else-if="tab === 'periods'">
          <text v-if="periodError" class="small down" role="alert">{{ periodError }}</text>
          <view v-for="r in periods" :key="r.seq" class="funding-row">
            <view class="row-between"
              ><text class="strong">{{ fundingStates[r.state] }}</text
              ><text class="numeric">{{
                r.ratePercent == null ? '—' : signedFunding(r.ratePercent) + '%'
              }}</text></view
            >
            <text class="small"
              >{{ when(r.endsMs / 1000)
              }}{{ r.throughMs > r.endsMs ? ' 至 ' + when(r.throughMs / 1000) : '' }}</text
            >
            <text class="tiny muted"
              >{{ r.samples }} 次有效采样{{ r.mark ? ' · 标记价 ' + r.mark : '' }}</text
            >
            <text v-if="r.state === 'settled'" class="tiny muted"
              >{{ r.contracts }} 笔配对仓位 · 实际划付 {{ r.paid }} USDT</text
            >
            <DualPrice v-if="dual && r.markedMs && r.mark && r.state==='settled'" :symbol="symbol" :at="r.markedMs" :mark="r.mark" />
            <button v-if="r.samples" class="text-btn" @click="samplesEnd = r.endsMs">查看本期采样</button>
          </view>
          <text v-if="!periods.length && !periodError" class="small muted">{{
            periodBusy ? '读取中…' : '暂无已结束的资金费周期'
          }}</text>
          <view class="row-between">
            <button v-if="periodTrail.length" class="chip" :disabled="periodBusy" @click="periodBack">
              上一页费率
            </button>
            <button class="text-btn" :disabled="periodBusy" @click="readPeriods">刷新历史</button>
            <button v-if="periodNext" class="chip" :disabled="periodBusy" @click="periodForward">
              下一页费率
            </button>
          </view>
        </template>
        <FundingPayments v-else :owner="owner" :symbol="symbol" />
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import Sheet from '../Sheet.vue'
import InsuranceFund from './InsuranceFund.vue'
import FundingPayments from './FundingPayments.vue'
import DualPrice from './DualPrice.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { request, token, when, livePage } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { chartDate } from '../../utils/chart.js'
import {
  fundingCountdown,
  fundingQuality,
  fundingStates,
  signedFunding,
  validFundingQuote
} from '../../utils/perpFunding.js'
const p = defineProps({ symbol: String, owner: String, dual: Boolean })
const publicTabs = [
  { id: 'current', label: '当前费率' },
  { id: 'periods', label: '历史费率' }
]
const tabs = computed(() => (p.owner ? [...publicTabs, { id: 'mine', label: '我的资金费' }] : publicTabs))
const visible = useChartVisibility()
const quote = shallowRef(null),
  opened = ref(false),
  tab = ref('current'),
  samplesEnd = ref(0),
  problem = ref('')
const localNow = ref(Date.now())
let version = 0,
  timer,
  clock,
  offset = 0
const serverNow = computed(() => localNow.value + offset)
const quality = computed(() => {
  const q = quote.value
  if (!q) return 'waiting'
  if (serverNow.value >= q.endsMs) return 'settling'
  return q.quality === 'sampled' && serverNow.value - q.slotMs > 15000 ? 'stale' : q.quality
})
const countdown = computed(() => fundingCountdown(quote.value?.endsMs, serverNow.value))
const displayRate = computed(() =>
  quality.value === 'sampled' && quote.value?.ratePercent != null
    ? signedFunding(quote.value.ratePercent) + '%'
    : '—'
)
const direction = computed(() => {
  if (displayRate.value === '—') return '费率待定'
  return Number(quote.value.ratePercent) > 0
    ? '多仓付给空仓'
    : Number(quote.value.ratePercent) < 0
      ? '空仓付给多仓'
      : '本期预估为零'
})
function choose(id) {
  tab.value = id
  samplesEnd.value = 0
}
function close() {
  opened.value = false
  choose('current')
}
async function refresh() {
  clearTimeout(timer)
  if (!visible.value || !p.symbol) return
  const v = ++version,
    symbol = p.symbol
  try {
    const r = await request('/funding?symbol=' + encodeURIComponent(symbol))
    if (v !== version) return
    if (!validFundingQuote(r, symbol)) throw Error('资金费数据与所选合约不一致')
    const now = Date.now()
    offset = r.serverMs - now
    localNow.value = now
    quote.value = r
    problem.value = ''
  } catch (e) {
    if (v === version) {
      quote.value = null
      problem.value = e.message
    }
  } finally {
    if (v === version) timer = setTimeout(refresh, 5000)
  }
}
watch(
  [visible, () => p.symbol, () => p.owner, token],
  () => {
    version++
    clearTimeout(timer)
    clearInterval(clock)
    close()
    quote.value = null
    problem.value = ''
    if (visible.value) {
      refresh()
      clock = setInterval(() => {
        localNow.value = Date.now()
      }, 1000)
    }
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  version++
  clearTimeout(timer)
  clearInterval(clock)
})
const histPath = computed(() =>
  opened.value && visible.value && tab.value === 'periods'
    ? '/funding/periods?symbol=' + encodeURIComponent(p.symbol)
    : ''
)
const {
  items: periods,
  error: periodError,
  busy: periodBusy,
  trail: periodTrail,
  next: periodNext,
  forward: periodForward,
  back: periodBack,
  read: readPeriods
} = useExitPages(histPath, {
  token,
  request,
  requiresAuth: false,
  validate: (r) =>
    r.symbol === p.symbol &&
    r.items.every(
      (v) => v.symbol === p.symbol && Object.prototype.hasOwnProperty.call(fundingStates, v.state)
    )
})
const obsPath = computed(() =>
  opened.value && visible.value && samplesEnd.value
    ? '/funding/observations?symbol=' + encodeURIComponent(p.symbol) + '&end=' + samplesEnd.value
    : ''
)
const {
  items: samples,
  error: sampleError,
  busy: sampleBusy,
  trail: sampleTrail,
  next: sampleNext,
  forward: sampleForward,
  back: sampleBack,
  read: readSamples
} = useExitPages(obsPath, {
  token,
  request,
  requiresAuth: false,
  validate: (r) =>
    r.symbol === p.symbol &&
    r.endsMs === samplesEnd.value &&
    r.items.every(
      (s) =>
        s.atMs < r.endsMs &&
        s.atMs >= r.endsMs - 28800000 &&
        Number.isSafeInteger(s.markedMs) &&
        s.markedMs <= s.atMs &&
        s.atMs - s.markedMs <= 90000 &&
        typeof s.premiumPercent === 'string'
    )
})
</script>
<style scoped>
.cover-row {gap:5px;flex-wrap:wrap}
.cover-row .open-cover{font-size:12px}
.funding-panel {
  margin-top: 8px;
  border-top: 1px solid #eceef0;
  padding-top: 6px;
}
.funding-open,
.funding-kv {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.funding-open {
  width: 100%;
  text-align: left;
  padding: 4px 0;
  line-height: 1.5;
}
.funding-details,
.funding-row {
  display: grid;
  gap: 9px;
}
.funding-tabs {
  flex-wrap: wrap;
}
.funding-row {
  border-top: 1px solid #eceef0;
  padding-top: 10px;
}
.funding-kv {
  font-size: 13px;
}
.funding-kv text:first-child {
  color: #69717e;
}
.funding-kv text:last-child {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
</style>
