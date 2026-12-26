<template>
  <view class="day-report">
    <view class="panel pad">
      <view class="d-row">
        <picker :range="pairs" :value="dayMarkets.indexOf(f.symbol)" @change="market($event.detail.value)">
          <text class="h3">{{ f.symbol }}/USDT 逐仓 ▾</text>
        </picker>
        <view class="d-choice">
          <button
            v-for="coin in ['USDT', f.symbol]"
            :key="coin"
            :class="{ on: coin === f.asset }"
            @click="set({ asset: coin })"
          >
            {{ coin }}
          </button>
        </view>
      </view>
      <view class="d-row d-periods">
        <view class="d-choice">
          <button
            v-for="n in periods"
            :key="n"
            :class="['span-' + n, { on: f.days === n }]"
            @click="set({ days: n })"
          >
            {{ n }} 天
          </button>
        </view>
        <button class="text-btn d-zone" @click="set({ zone: f.zone === 'UTC' ? 'Beijing' : 'UTC' })">
          {{ zoneNames[f.zone] }} ⇄
        </button>
      </view>
      <view class="d-row muted">
        <picker
          mode="date"
          start="2009-01-03"
          :end="today"
          :value="f.end || today"
          @change="set({ end: $event.detail.value })"
          ><text class="d-end">截至 {{ report?.scope.end || f.end || today }} ▾</text></picker
        >
        <button v-if="f.end" class="text-btn" @click="set({ end: '' })">回到今天</button>
        <button v-else class="text-btn" :disabled="busy" @click="read()">刷新</button>
      </view>
    </view>
    <view v-if="error" class="panel pad"
      ><text class="down block">{{ error }}</text
      ><button class="text-btn" @click="read()">刷新日账单</button></view
    >
    <view v-else-if="!report" class="panel pad muted">正在核对计息区间…</view>
    <template v-else>
      <view class="panel pad d-summary">
        <view class="d-row muted">
          <text>本期产生利息 · {{ f.asset }}</text
          ><text>年化 {{ report.annualPercent }}%</text>
        </view>
        <text class="d-total block">{{ report.rows.length ? report.totals.accrued : '—' }}</text>
        <view v-if="report.rows.length" class="d-row d-values">
          <view
            ><text class="muted">本期入账</text
            ><text class="block strong">{{ report.totals.booked }}</text></view
          >
          <view
            ><text class="muted">本期实付</text
            ><text class="block strong">{{ report.totals.paid }}</text></view
          >
          <view
            ><text class="muted">期末应付</text
            ><text class="block strong">{{ report.rows[0].close.due }}</text></view
          >
        </view>
        <text v-if="report.since" class="block cutoff"
          >可逐日核对的记录从 {{ timeLabel(report.since, f.zone) }} 开始。更早的记录可查借还流水。</text
        >
        <template v-if="graph.length">
          <view class="d-row d-chart-head">
            <text class="strong">每日产生利息</text><text class="muted">最高 {{ peak }}</text>
          </view>
          <view class="d-chart">
            <button
              v-for="v in graph"
              :key="v.date"
              :aria-label="v.date + ' 产生 ' + v.accrued"
              @click="open(v.date)"
            >
              <view :class="{ value: v.accrued !== '0' }" :style="{ height: v.height + '%' }" />
            </button>
          </view>
          <view class="d-row muted axis"
            ><text>{{ graph[0].date }}</text
            ><text>{{ report.scope.end }}</text></view
          >
        </template>
        <text class="tiny block muted">{{ dailyNote }}</text>
        <view class="d-row links">
          <button class="text-btn" @click="receipt()">借还流水 ›</button>
          <button
            v-if="!restricted && current && report.rows[0]?.close.due !== '0' && report.rows.length"
            class="text-btn day-pay"
            @click="livePage('walletRepay', { symbol: f.symbol, asset: f.asset, section: 'interest' })"
          >
            仅还当前利息 ›
          </button>
        </view>
      </view>
      <view v-if="report.rows.length" class="panel pad">
        <view class="d-row">
          <text class="h3">每日明细</text
          ><button class="text-btn d-filter" @click="all = !all">
            {{ all ? '只看有负债的日期' : '显示全部日期' }}
          </button>
        </view>
        <text v-if="!rows.length" class="block muted no-debt">该时段没有借还或未清负债。</text>
        <template v-else>
          <view class="d-cols muted"
            ><text>日期</text><text>当日产生</text><text>实付利息</text><text>期末应付</text></view
          >
          <button v-for="d in rows" :key="d.date" class="d-cols d-open" @click="open(d.date)">
            <text>{{ d.date.slice(5) }} ›</text><text class="strong">{{ d.accrued }}</text
            ><text :class="{ up: d.paid !== '0' }">{{ d.paid }}</text
            ><text>{{ d.close.due }}</text>
          </button>
        </template>
      </view>
    </template>
    <Sheet v-if="focus" :title="focus + ' · ' + f.asset" @close="closeDay">
      <view v-if="problem" class="pad"
        ><text class="down block">{{ problem }}</text
        ><button class="text-btn" @click="read()">刷新日账单</button></view
      >
      <text v-else-if="!day" class="muted">正在核对本日计息…</text>
      <view v-else class="day-proof">
        <view class="d-row muted"
          ><text>{{ zoneNames[f.zone] }} · {{ time(day.from) }} 至 {{ stop(day.until) }}</text
          ><text>{{ day.count }} 笔</text></view
        >
        <view class="d-row"
          ><text>本金计息时长</text><text>{{ elapsedLabel(day.seconds) }}</text></view
        >
        <view class="d-row"
          ><text>期初本金 / 欠息</text><text>{{ day.open.principal }} / {{ day.open.due }}</text></view
        >
        <view v-for="[k, label] in dailyFields" :key="k" class="d-row" :class="{ strong: k === 'accrued' }"
          ><text>{{ label }}</text
          ><text>{{ day[k] }}</text></view
        >
        <view class="d-row"
          ><text>期末本金 / 欠息</text><text>{{ day.close.principal }} / {{ day.close.due }}</text></view
        >
        <view class="d-row muted"
          ><text>其中未入账</text><text>{{ day.close.pending }}</text></view
        >
        <text class="strong block d-chart-head">按时间核对</text>
        <view v-for="x in entries" :key="x.seq" class="day-event">
          <view class="d-row strong"
            ><text>{{ time(x.at) }} · {{ x.action === 'borrow' ? '借入' : '还款' }}</text
            ><text>{{ loanSources[x.source] || '逐仓' }}</text></view
          >
          <view class="d-row"
            ><text>此前 {{ elapsedLabel(x.at - x.from) }} · 本金 {{ x.principal }}</text
            ><text>产生 {{ x.accrued }}</text></view
          >
          <view class="d-row"
            ><text>本次入账 / 付息</text><text>{{ x.booked }} / {{ x.paid }}</text></view
          >
          <view class="d-row"
            ><text>本金变动 / 余本</text><text>{{ x.change }} / {{ x.balance.principal }}</text></view
          >
          <view class="d-row links"
            ><button class="text-btn day-receipt" @click="receipt(x.id)">查看原凭证 ›</button
            ><button class="text-btn day-help" @click="contactReceipt({ type: 'margin_interest', id: x.id })">
              咨询这笔借还 ›
            </button></view
          >
        </view>
        <button v-if="next" class="text-btn" :disabled="busy" @click="open(focus, next)">继续加载 ›</button>
        <view v-else class="day-event">
          <view class="d-row strong"
            ><text>{{ time(day.tail.from) }} 至 {{ stop(day.until) }}</text
            ><text>产生 {{ day.tail.accrued }}</text></view
          >
          <text class="muted"
            >本金 {{ day.close.principal }} {{ f.asset }} · 按秒计息，期末未入账部分随下次借还结算。</text
          >
        </view>
      </view>
    </Sheet>
  </view>
</template>

<script setup>
import { ref, computed, watch, onScopeDispose, shallowRef } from 'vue'
import Decimal from 'decimal.js'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { profile, token, livePage, contactReceipt, request } from '../../services/platform.js'
import { loanSources } from '../../utils/marginCredit.js'
import {
  dailyFields,
  dayMarkets,
  zoneNames,
  periods,
  localDay,
  timeLabel,
  elapsedLabel,
  dailyNote,
  dayQuery,
  interestDays
} from '../../../shared/security/interest-days.js'

const props = defineProps({ owner: String, initialSymbol: String, initialAsset: String })
const D = Decimal.clone({ precision: 70 })
const model = interestDays(D)
const symbol = dayMarkets.includes(props.initialSymbol) ? props.initialSymbol : 'ETH'
const f = ref({
  owner: props.owner,
  symbol,
  asset: props.initialAsset === symbol ? symbol : 'USDT',
  days: 7,
  end: '',
  zone: 'Beijing'
})
const pairs = dayMarkets.map((s) => s + '/USDT')
const visible = useChartVisibility(),
  report = shallowRef(null),
  busy = ref(false),
  error = ref(''),
  all = ref(false)
const focus = ref(''),
  day = shallowRef(null),
  entries = shallowRef([]),
  problem = ref(''),
  next = ref(null)
const clock = ref(Date.now() / 1000)
const today = computed(() => localDay(clock.value, f.value.zone))
const restricted = computed(() => profile.value?.user?.frozen || profile.value?.user?.banned)
const current = computed(
  () => report.value?.scope.end === localDay(report.value?.scope.asOf || 0, f.value.zone)
)
const rows = computed(() =>
  (report.value?.rows || []).filter(
    (d) => all.value || d.count || d.seconds || d.close.due !== '0' || d.close.principal !== '0'
  )
)
const peak = computed(() =>
  (report.value?.rows || []).reduce((m, d) => (new D(m).lt(d.accrued) ? d.accrued : m), '0')
)
const graph = computed(() =>
  peak.value === '0'
    ? []
    : report.value.rows
        .slice()
        .reverse()
        .map((x) => ({
          ...x,
          height: x.accrued === '0' ? 0 : Math.max(2, new D(x.accrued).mul(100).div(peak.value).toNumber())
        }))
)
const time = (t) => timeLabel(t, f.value.zone).slice(-8)
const stop = (t) => (localDay(t, f.value.zone) !== focus.value ? '24:00:00' : time(t))
let turn = 0
function set(patch) {
  f.value = { ...f.value, ...patch }
  read()
}
function market(i) {
  const symbol = dayMarkets[i]
  set({ symbol, asset: f.value.asset === 'USDT' ? 'USDT' : symbol })
}
function receipt(id) {
  livePage('marginInterest', { symbol: f.value.symbol, asset: f.value.asset, order: id || '' })
}
function closeDay() {
  turn++
  focus.value = ''
  day.value = null
  entries.value = []
  next.value = null
  problem.value = ''
  busy.value = false
}
function active() {
  return visible.value && token.value && profile.value?.user?.id === props.owner
}
async function read() {
  closeDay()
  clock.value = Date.now() / 1000
  report.value = null
  error.value = ''
  if (!active()) return
  const id = turn,
    session = token.value,
    filter = f.value
  busy.value = true
  try {
    const r = await request(dayQuery(filter))
    if (id !== turn || session !== token.value || !active()) return
    if (!model.valid(r, filter)) throw Error('日期、账户或利息合计不符，请重新核对')
    report.value = r
  } catch (e) {
    if (id === turn) error.value = e.message || '读取日账单失败'
  } finally {
    if (id === turn) busy.value = false
  }
}
async function open(date, after) {
  if (!active() || busy.value || !report.value) return
  if (!after) closeDay()
  const id = ++turn,
    session = token.value
  focus.value = date
  busy.value = true
  try {
    const r = await request(dayQuery(f.value, report.value, date, after))
    if (id !== turn || session !== token.value || !active()) return
    if (!model.detail(r, report.value, date, entries.value)) throw Error('计息时段与汇总不符，请重新核对')
    entries.value = [...entries.value, ...r.items]
    next.value = r.next
    day.value = r.rows[0]
  } catch (e) {
    if (id === turn) problem.value = e.message || '读取当日凭证失败'
  } finally {
    if (id === turn) busy.value = false
  }
}
watch([token, visible, () => profile.value?.user?.id], read, { immediate: true })
onScopeDispose(() => turn++)
</script>
<style scoped>
.day-report {
  color: var(--ink);
  font-size: 12px;
  line-height: 1.6;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.day-report > .panel + .panel {
  margin-top: 8px;
}
.d-row,
.d-choice {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.d-choice {
  gap: 4px;
}
.d-row > text:first-child {
  flex-shrink: 0;
}
.d-row > text:last-child {
  text-align: right;
  min-width: 0;
}
.d-choice button,
.d-open,
.d-chart button {
  padding: 0;
  margin: 0;
  border: 0;
  line-height: 1.55;
  color: inherit;
  font-size: 12px;
  background: transparent;
  border-radius: 0;
}
.d-choice button::after,
.d-open::after,
.d-chart button::after {
  border: none;
}
.d-choice button {
  background: #f4f6f7;
  border-radius: 5px;
  padding: 5px 11px;
}
.d-choice .on {
  color: #765000;
  background: #fff3cb;
  box-shadow: inset 0 0 0 1px #ffcf4c;
  font-weight: 600;
}
.day-report .text-btn {
  font-size: 12px;
  line-height: 1.6;
  padding: 4px 0;
  margin: 0;
}
.d-periods {
  margin: 12px 0 6px;
}
.d-end,
.d-zone,
.links .text-btn,
.d-filter {
  color: #896100;
}
.d-total {
  font-size: 24px;
  font-weight: 700;
  line-height: 1.3;
  margin: 2px 0 8px;
}
.d-values {
  gap: 4px;
  margin-bottom: 9px;
}
.d-values > view {
  min-width: 0;
  flex: 1;
}
.d-values > view:last-child {
  text-align: right;
}
.d-values > view:nth-child(2) {
  text-align: center;
}
.cutoff {
  padding: 7px;
  background: #fff8e4;
  color: #785721;
  border-radius: 4px;
  margin-bottom: 7px;
}
.d-chart-head {
  margin: 12px 0 6px;
}
.d-chart {
  display: flex;
  gap: 1px;
  align-items: flex-end;
  border-bottom: 1px solid #dce3e8;
  height: 65px;
  background: linear-gradient(to bottom, transparent 49%, #f3f5f7 50%, transparent 51%);
}
.d-chart button {
  flex: 1;
  min-width: 0;
  height: 100%;
  display: flex;
  align-items: flex-end;
  justify-content: center;
}
.d-chart .value {
  width: 78%;
  max-width: 24px;
  background: #f1be27;
  border-radius: 2px 2px 0 0;
}
.axis {
  margin: 4px 0 9px;
  font-size: 10px;
}
.links {
  margin-top: 6px;
}
.d-cols {
  display: grid;
  line-height: 1.55;
  grid-template-columns: 48px repeat(3, minmax(0, 1fr));
  font-size: 12px;
  gap: 3px;
  align-items: center;
  width: 100%;
  padding: 9px 0;
  text-align: right;
  overflow-wrap: anywhere;
}
.d-cols > text:first-child {
  text-align: left;
}
.d-open {
  border-top: 1px solid #ecf0f3;
}
.no-debt {
  padding: 16px 0;
}
.day-proof .d-row {
  padding: 3px 0;
}
.day-event {
  background: #f6f8fa;
  border-radius: 6px;
  padding: 6px 8px;
  margin-top: 7px;
}
.day-event .d-row > text:first-child {
  flex-shrink: 1;
}
@media (max-width: 350px) {
  .d-cols,
  .day-proof,
  .d-values {
    font-size: 11px;
  }
  .d-choice button {
    padding: 5px 8px;
  }
}
</style>
