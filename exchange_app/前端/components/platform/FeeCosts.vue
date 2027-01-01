<template>
  <view class="fee-costs">
    <view class="panel pad">
      <view class="line">
        <text class="h3">{{ f.order ? '本单手续费' : '成交手续费' }}</text>
        <button class="text-btn refresh-costs" :disabled="busy" @click="read()">刷新</button>
      </view>
      <view v-if="f.order" class="scope">
        <text selectable class="tiny muted">委托 {{ f.order }}</text>
        <button class="text-btn all-costs" @click="reset">查看全部成交 ›</button>
      </view>
      <template v-else>
        <view class="options periods">
          <button
            v-for="n in costPeriods"
            :key="n"
            :class="['days-' + n, { chosen: f.days === n }]"
            :aria-pressed="f.days === n"
            @click="set({ days: n })"
          >
            {{ n === 1 ? (f.end ? '单日' : '今日') : n + ' 天' }}
          </button>
        </view>
        <view class="range line">
          <text>{{ range }}</text>
          <picker
            mode="date"
            :value="f.end || today"
            :end="today"
            start="2009-01-03"
            @change="set({ end: $event.detail.value })"
            ><text class="date-end">截止日期 ▾</text></picker
          >
        </view>
        <view class="options markets">
          <button
            v-for="(name, k) in feeMarkets"
            :key="k"
            :class="['market-' + k, { chosen: f.market === k }]"
            :aria-pressed="f.market === k"
            @click="set({ market: k })"
          >
            {{ name }}
          </button>
        </view>
        <view class="selectors">
          <picker
            :range="markets"
            :value="feeSymbols.indexOf(f.symbol)"
            @change="set({ symbol: feeSymbols[$event.detail.value] })"
            ><view class="select">{{ markets[feeSymbols.indexOf(f.symbol)] }} ▾</view></picker
          >
          <picker
            :range="coins"
            :value="feeAssets.indexOf(f.asset)"
            @change="set({ asset: feeAssets[$event.detail.value] })"
            ><view class="select">{{ coins[feeAssets.indexOf(f.asset)] }} ▾</view></picker
          >
          <button class="text-btn reset-costs" @click="reset">重置</button>
        </view>
      </template>
    </view>
    <view v-if="error" class="panel pad">
      <text class="down">{{ error }}</text>
      <button class="text-btn block" @click="read()">重新读取账单</button>
    </view>
    <view v-else-if="!summary" class="panel pad muted">正在读取账单…</view>
    <template v-else>
      <view class="panel pad cost-summary">
        <view class="line"
          ><text class="h3">实际费用</text><text class="muted">{{ count }} 笔</text></view
        >
        <text v-if="!count" class="empty muted">没有符合条件的扣费或减免记录。</text>
        <template v-else>
          <view class="amounts table-head"
            ><text>币种</text><text>实付</text><text>返还</text><text>净支出</text></view
          >
          <view v-for="s in summary.currencies" :key="s.asset" class="asset-line">
            <button
              :class="['amounts', 'asset-' + s.asset]"
              :aria-expanded="show === s.asset"
              @click="show = show === s.asset ? '' : s.asset"
            >
              <text>{{ s.asset }} {{ show === s.asset ? '−' : '＋' }}</text
              ><text>{{ s.paid }}</text
              ><text class="up">{{ model.refund(s) }}</text
              ><text class="strong">{{ s.net }}</text>
            </button>
            <view v-if="show === s.asset" class="proof currency-proof">
              <view class="line"
                ><text>挂单净支出</text><text>{{ s.makerNet }} {{ s.asset }}</text></view
              >
              <view class="line"
                ><text>吃单净支出</text><text>{{ s.takerNet }} {{ s.asset }}</text></view
              >
              <view v-for="[k, name] in benefits" :key="k" class="line"
                ><text>{{ name }}</text
                ><text>{{ s[k] }} {{ s.asset }}</text></view
              >
              <view class="line"
                ><text>已减免 · 未扣款</text><text>{{ s.waived }} {{ s.asset }}</text></view
              >
            </view>
            <text v-if="s.pending > 0" class="pending block"
              >另有 {{ s.pending }} 笔待结算，暂扣 {{ s.provisional }} {{ s.asset }}，未计入净支出。</text
            >
          </view>
          <view class="line credits">
            <view
              ><text class="muted block">获得 XLAN</text
              ><text class="strong">{{ summary.earned }}</text></view
            >
            <view
              ><text class="muted block">抵扣销毁 XLAN</text
              ><text class="strong">{{ summary.spent }}</text></view
            >
            <button class="text-btn" @click="livePage('xlan')">平台币权益 ›</button>
          </view>
        </template>
        <text class="muted tiny">{{ feeNotes }}</text>
      </view>
      <view v-if="count" class="panel pad">
        <view class="line"
          ><text class="h3">逐笔费用</text><text class="muted">第 {{ trail.length + 1 }} 页</text></view
        >
        <view v-for="r in page.items" :key="r.fill + r.order" class="cost-item">
          <button
            class="cost-toggle"
            :aria-expanded="picked === r.order + r.fill"
            @click="picked = picked === r.order + r.fill ? '' : r.order + r.fill"
          >
            <view class="line"
              ><text class="strong">{{ r.symbol }}/USDT</text
              ><text :class="{ pending: r.pending, strong: true }"
                >{{ r.pending ? '暂扣 ' + r.paid : r.net }} {{ r.asset }}
                {{ picked === r.order + r.fill ? '−' : '＋' }}</text
              ></view
            >
            <view class="line muted"
              ><text>{{ feeOrderLabel(r) }}</text
              ><text>{{ when(r.atMs) }}</text></view
            >
          </button>
          <view v-if="picked === r.order + r.fill" class="proof line-proof">
            <view class="line"
              ><text>成交 #{{ r.fill }}</text
              ><text>{{ r.quantity }} × {{ r.price }}</text></view
            >
            <view class="line"
              ><text>标准费 · {{ feePercent(r.ratePpm) }}</text
              ><text>{{ r.standardFee }} {{ r.standardAsset }}</text></view
            >
            <text v-if="r.bnbState" class="muted block">{{ bnbText[r.bnbState] }}</text>
            <view class="line"
              ><text>{{ r.pending ? '暂扣' : '实付' }}</text
              ><text>{{ r.paid }} {{ r.asset }}</text></view
            >
            <view v-if="r.waived !== '0'" class="line"
              ><text>已减免</text><text>{{ r.waived }} {{ r.asset }}</text></view
            >
            <view v-if="r.xlanDelta !== '0'" class="line"
              ><text>平台币变动</text><text>{{ r.xlanDelta }} XLAN</text></view
            >
            <view v-for="[k, name] in benefits" :key="k">
              <view v-if="r[k] !== '0'" class="line"
                ><text>{{ name }}</text
                ><text class="up">+{{ r[k] }} {{ r.asset }}</text></view
              >
            </view>
            <view class="line strong"
              ><text>净支出</text><text>{{ r.pending ? '待结算' : r.net + ' ' + r.asset }}</text></view
            >
            <text selectable class="tiny muted block">委托 {{ r.order }}</text>
            <view class="links">
              <button
                class="text-btn cost-fill"
                @click="livePage('fillChart', { order: r.order, fill: r.fill, zone: 'Beijing' })"
              >
                原成交
              </button>
              <button
                v-if="r.xlanId"
                class="text-btn cost-xlan"
                @click="livePage('xlan', { order: r.xlanId })"
              >
                XLAN 凭证
              </button>
              <button v-if="r.vipId" class="text-btn cost-vip" @click="livePage('vip', { order: r.vipId })">
                VIP 凭证
              </button>
              <button
                v-if="r.inviteId"
                class="text-btn cost-invite"
                @click="livePage('invite', { order: r.inviteId })"
              >
                好友返费
              </button>
              <button class="text-btn cost-help" @click="contactReceipt({ type: 'order', id: r.order })">
                咨询这笔委托
              </button>
            </view>
          </view>
        </view>
        <view v-if="page.next || trail.length" class="line nav">
          <button class="chip" :disabled="busy || !trail.length" @click="read(trail.slice(0, -1))">
            上一页
          </button>
          <button class="chip" :disabled="busy || !page.next" @click="read([...trail, page.next])">
            下一页
          </button>
        </view>
      </view>
    </template>
  </view>
</template>
<script setup>
import { ref, computed, watch, onScopeDispose } from 'vue'
import Decimal from 'decimal.js'
import {
  feeCostModel,
  feeQuery,
  feeOrderLabel,
  feeSymbols,
  feeAssets,
  feeMarkets,
  feeNotes,
  costPeriods,
  initialFees
} from '../../../shared/security/fee-costs.js'
import { livePage, contactReceipt, profile, request, token } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import { feePercent } from '../../utils/tradeFees.js'
const p = defineProps({ owner: String, order: String })
const model = feeCostModel(Decimal.clone({ precision: 80, toExpPos: 90 }))
const day = () => new Date(Date.now() + 28800000).toISOString().slice(0, 10)
const when = (ms) => new Date(ms + 28800000).toISOString().slice(0, 19).replace('T', ' ')
const today = ref(day()),
  visible = useChartVisibility(),
  f = ref(initialFees(p.owner, p.order))
const page = ref(null),
  summary = ref(null),
  trail = ref([]),
  picked = ref(''),
  show = ref(''),
  error = ref(''),
  busy = ref(false)
const markets = feeSymbols.map((k) => (k === 'all' ? '全部交易对' : k + '/USDT')),
  coins = feeAssets.map((k) => (k === 'all' ? '全部扣费币种' : k + ' 扣费'))
const bnbText = {
  pending: '逐仓先收原币，等待 BNB 结算。',
  applied: '已按 BNB 支付，标准费仅供核对。',
  standard: '本次未使用 BNB，按原币收取。'
}
const benefits = [
  ['xlanRefund', 'XLAN 抵扣返还'],
  ['vipRefund', 'VIP 返费'],
  ['friendRefund', '好友返费']
]
const count = computed(() => summary.value?.currencies.reduce((s, c) => s + c.count, 0) || 0)
const range = computed(() => {
  const period = page.value?.filters?.period
  return period ? period.start + ' 至 ' + period.end + ' · 北京时间' : '按北京时间统计'
})
let epoch = 0
function reset() {
  f.value = initialFees(p.owner)
  read()
}
function set(change) {
  f.value = { ...f.value, ...change }
  read()
}
async function read(history = []) {
  const id = ++epoch,
    session = token.value
  if (!session || !visible.value || p.owner !== profile.value?.user?.id) return
  const before = history[history.length - 1] || ''
  const query = { ...f.value }
  if (before && !query.order) query.end = page.value.filters.period.end
  busy.value = true
  error.value = ''
  picked.value = ''
  if (!before) {
    page.value = null
    summary.value = null
    show.value = ''
    trail.value = []
  }
  try {
    const r = await request(feeQuery(query, before))
    if (id !== epoch || session !== token.value) return
    if (!model.valid(r, query, before, summary.value)) throw Error('账单金额或账户范围不符，请重新读取')
    page.value = r
    if (!before) summary.value = r.summary
    trail.value = history
  } catch (e) {
    if (id === epoch) error.value = e.message
  } finally {
    if (id === epoch) busy.value = false
  }
}
watch(
  [token, () => profile.value?.user?.id, visible],
  () => {
    epoch++
    page.value = null
    summary.value = null
    trail.value = []
    busy.value = false
    error.value = ''
    today.value = day()
    if (visible.value && token.value && p.owner === profile.value?.user?.id) read()
  },
  { immediate: true }
)
onScopeDispose(() => {
  epoch++
})
</script>
<style scoped>
.fee-costs {
  font-size: 12px;
  color: var(--ink);
  line-height: 1.6;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.fee-costs > .panel + .panel {
  margin-top: 8px;
}
.line,
.options,
.selectors,
.links {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.line > text {
  min-width: 0;
}
.line > text:last-child {
  text-align: right;
}
.options {
  margin: 8px 0;
}
.options button,
.select {
  padding: 6px 3px;
  min-width: 0;
  background: #f5f6f8;
  border-radius: 5px;
  font-size: 12px;
  text-align: center;
  color: #51616d;
  line-height: 1.5;
}
.options button,
.selectors picker {
  flex: 1;
  min-width: 0;
}
.options .chosen {
  background: #fff4ca;
  color: #795808;
  box-shadow: inset 0 0 0 1px #f1d476;
  font-weight: 600;
}
.range,
.proof,
.cost-toggle {
  font-size: 12px;
}
.range {
  color: #677680;
  font-size: 11px;
}
.date-end {
  white-space: nowrap;
  color: #795808;
}
.scope {
  margin-top: 5px;
  display: grid;
  gap: 5px;
}
.text-btn {
  font-size: 12px;
  line-height: 1.6;
  padding: 4px 1px;
  margin: 0;
  flex-shrink: 0;
}
.amounts {
  display: grid;
  grid-template-columns: 1fr repeat(3, 1.53fr);
  gap: 5px;
  align-items: baseline;
  width: 100%;
  text-align: right;
  padding: 8px 0;
  line-height: 1.5;
  font-size: 12px;
  background: transparent;
  border-radius: 0;
  overflow-wrap: anywhere;
}
.amounts > text {
  min-width: 0;
}
.amounts > text:first-child {
  text-align: left;
}
.cost-toggle::after,
.amounts::after {
  border: none;
}
.asset-line,
.credits,
.cost-item {
  border-top: 1px solid #ebeff2;
}
.table-head {
  color: #667784;
  font-size: 11px;
}
.credits {
  margin: 6px 0;
  padding: 8px 0 0;
}
.credits > view {
  min-width: 0;
}
.credits .strong {
  font-size: 15px;
}
.proof {
  background: #f6f8fa;
  padding: 8px;
  border-radius: 5px;
  line-height: 1.8;
  margin-bottom: 8px;
}
.pending {
  color: #986a00;
}
.empty,
.nav {
  padding: 15px 0;
  display: block;
}
.cost-toggle {
  display: block;
  border-radius: 0;
  text-align: left;
  padding: 10px 0 9px;
  background: transparent;
  line-height: 1.7;
}
.cost-toggle .muted {
  font-size: 11px;
}
.cost-item {
  margin-top: 3px;
}
.links {
  margin-top: 4px;
  justify-content: flex-start;
  flex-wrap: wrap;
  gap: 4px 10px;
}
.nav {
  display: flex;
  gap: 10px;
}
.nav button {
  flex: 1;
}
</style>
