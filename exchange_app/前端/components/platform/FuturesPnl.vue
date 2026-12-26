<template>
  <view class="profit-page">
    <view class="panel profit-box">
      <view class="pnl-row">
        <view class="seg">
          <button
            v-for="coin in ['USDT', 'BNB']"
            :key="coin"
            :class="[{ chosen: asset === coin }, 'coin-' + coin]"
            @click="switchAsset(coin)"
          >
            {{ coin }}
          </button>
        </view>
        <view class="pnl-row tools">
          <button class="zone-switch" @click="switchZone">{{ zoneTitle(zone) }} ⇄</button>
          <button class="text-btn pnl-refresh" :disabled="loading" @click="reload()">刷新</button>
        </view>
      </view>
      <view class="seg periods">
        <button
          v-for="(label, key) in ranges"
          :key="key"
          :class="['period-' + key, { chosen: key === period }]"
          @click="selectPeriod(key)"
        >
          {{ key === 'month' && past ? '按月' : label }}
        </button>
      </view>
      <view v-if="period === 'custom'" class="pnl-row custom-range">
        <picker mode="date" :value="from" start="1970-01-01" :end="today" @change="from = $event.detail.value"
          ><view class="pick-day">{{ from }}</view></picker
        >
        <text class="muted">至</text>
        <picker mode="date" :value="to" :start="from" :end="today" @change="to = $event.detail.value"
          ><view class="pick-day">{{ to }}</view></picker
        >
        <button class="text-btn query-days" :disabled="loading" @click="reload()">查询</button>
      </view>
      <view v-if="period === 'month'" class="pnl-row month-nav">
        <button
          class="arrow previous-month"
          aria-label="上个月"
          :disabled="loading || month === '1970-01'"
          @click="step(-1)"
        >
          ‹
        </button>
        <button class="month-name" @click="selectPeriod('month')">
          {{ month.slice(0, 4) }} 年 {{ +month.slice(5) }} 月 <text v-if="past" class="gold"> · 回本月</text>
        </button>
        <button class="arrow next-month" aria-label="下个月" :disabled="!past || loading" @click="step(1)">
          ›
        </button>
      </view>
      <view v-else-if="report" class="period-hint">{{ report.start }} 至 {{ report.end }}</view>
      <view v-if="loading" class="pnl-note muted">正在核对合约流水…</view>
      <view v-else-if="error" class="pnl-note" role="alert">
        <text class="down">{{ error }}</text>
        <view class="pnl-row"
          ><button class="text-btn" @click="reload()">重试</button
          ><button class="text-btn" @click="contact()">联系客服</button></view
        >
      </view>
      <template v-else-if="report">
        <view class="pnl-row">
          <button class="pnl-label" @click="explain = true">
            已结算净盈亏（{{ asset }}）<text class="info-dot">?</text>
          </button>
          <text class="asof muted">截至 {{ timestamp(report.at, zone).slice(11) }}</text>
        </view>
        <view class="pnl-row profit-heading">
          <text class="profit-number" :class="tone(total.pnl)" selectable>{{ signed(total.pnl) }}</text>
          <text class="pnl-percent" :class="tone(total.pnl)">{{ percentage(total.returnPct) }}</text>
        </view>
        <view class="day-stats">
          <view
            ><text class="muted">盈利天数</text><text class="up">{{ report.profitDays }}</text></view
          >
          <view
            ><text class="muted">亏损天数</text><text class="down">{{ report.lossDays }}</text></view
          >
          <view
            ><text class="muted">持平天数</text><text>{{ report.flatDays }}</text></view
          >
        </view>
        <text v-if="asset === 'BNB'" class="muted fine">这里只统计合约账户实扣的 BNB 手续费。</text>
      </template>
    </view>
    <template v-if="report">
      <view class="panel profit-box pnl-visual">
        <view class="pnl-row">
          <text class="h3">{{ view === 'month' ? '盈亏日历' : '盈亏走势' }}</text>
          <view class="seg plot-mode">
            <button v-if="period === 'month'" :class="{ chosen: view === 'month' }" @click="view = 'month'">
              日历
            </button>
            <button :class="{ chosen: view === 'pnl' }" class="show-daily" @click="view = 'pnl'">每日</button>
            <button
              :class="{ chosen: view === 'cumulative' }"
              class="show-total"
              @click="view = 'cumulative'"
            >
              累计
            </button>
          </view>
        </view>
        <template v-if="view === 'month'">
          <view class="pnl-grid">
            <text v-for="label in ['一', '二', '三', '四', '五', '六', '日']" :key="label" class="weekday">{{
              label
            }}</text>
            <template v-for="(cell, i) in squares" :key="i">
              <view v-if="!cell" class="gap-day" />
              <button
                v-else
                class="day-cell"
                :aria-label="cell.day + ' ' + (cell.row ? cell.row.pnl + ' ' + asset : '')"
                :disabled="!cell.row"
                :class="cellClass(cell)"
                @click="openDay(cell.row)"
              >
                <text class="date-no">{{ cell.n }}</text>
                <text v-if="cell.row" class="cell-amount" :class="tone(cell.row.pnl)">{{
                  cell.row.incomeCount ? compact(cell.row.pnl) : '·'
                }}</text>
              </button>
            </template>
          </view>
          <text class="muted fine">点日期看明细 · 金额为简写 · 灰点表示无盈亏收支</text>
        </template>
        <template v-else>
          <view class="plot-wrap">
            <view class="pnl-row muted plot-axis"
              ><text>最高 {{ signed(plot.high) }}</text
              ><text>最低 {{ signed(plot.low) }}</text></view
            >
            <view class="profit-chart">
              <view class="axis" :style="{ bottom: plot.zero + '%' }" />
              <button
                v-for="v in plot.points"
                :key="v.d.day"
                class="day-bar"
                :aria-label="v.d.day + ' ' + v.d[view]"
                @click="openDay(v.d)"
              >
                <view
                  :class="['bar-fill', v.tone]"
                  :style="{ bottom: v.bottom + '%', height: v.height + '%' }"
                />
              </button>
            </view>
            <view class="pnl-row muted plot-axis"
              ><text>{{ report.start.slice(5) }}</text
              ><text>{{ report.end.slice(5) }}</text></view
            >
          </view>
          <text class="muted fine">每柱代表一天 · 点击查看该日收支</text>
        </template>
      </view>
      <view class="panel profit-box">
        <view class="pnl-row"
          ><text class="h3">盈亏构成</text
          ><text class="muted fine">{{ total.incomeCount }} 笔 · {{ asset }}</text></view
        >
        <view v-for="v in parts(total)" :key="v[0]" class="pnl-row number-row">
          <text>{{ v[0] }}</text
          ><text :class="tone(v[1])" selectable>{{ signed(v[1]) }}</text>
        </view>
        <view class="rule"></view>
        <view v-for="v in balances(total)" :key="v[0]" class="pnl-row number-row">
          <text>{{ v[0] }}</text
          ><text selectable>{{ v[1] }}</text>
        </view>
        <text class="muted fine">期末余额含冻结。划转、冻结和释放均不计盈亏。未实现盈亏请在风险总览查看。</text>
        <view class="pnl-row links">
          <button class="text-btn" @click="livePage('exposure')">风险总览</button>
          <button class="text-btn" @click="livePage('funds', { mode: 'transfer', to: 'futures', asset })">
            资金划转
          </button>
          <button class="text-btn" @click="livePage(asset === 'BNB' ? 'bnbFees' : 'vip')">
            {{ asset === 'BNB' ? 'BNB 抵扣' : 'VIP 返费' }}
          </button>
          <button class="text-btn" @click="livePage('orders', { section: 'executions', mode: 'perp' })">
            成交历史
          </button>
        </view>
      </view>
      <view class="panel profit-box daily-list">
        <view class="pnl-row"
          ><text class="h3">每日盈亏</text
          ><button class="text-btn filter-days" @click="onlyActive = !onlyActive">
            {{ onlyActive ? '显示全部' : '仅看有流水' }}
          </button></view
        >
        <view class="daily-head"
          ><text>日期</text><text>当日 / {{ asset }}</text
          ><text>累计 / {{ asset }}</text></view
        >
        <button v-for="d in daily" :key="d.day" class="daily-line" @click="openDay(d)">
          <text>{{ d.day.slice(5) }}</text
          ><text :class="tone(d.pnl)">{{ signed(d.pnl) }}</text
          ><text>{{ signed(d.cumulative) }} ›</text>
        </button>
        <text v-if="!daily.length" class="muted fine">本账期暂无合约流水</text>
      </view>
    </template>
    <Sheet v-if="selected" :title="selected.day + ' 收支'" @close="closeDay">
      <view class="pnl-detail">
        <view class="pnl-row"
          ><text class="muted">{{ zoneTitle(zone) }} · 净盈亏</text
          ><text :class="tone(selected.pnl)" class="day-value"
            >{{ signed(selected.pnl) }} {{ asset }}</text
          ></view
        >
        <view class="pnl-row"
          ><text class="muted">当日收益率</text><text>{{ percentage(selected.returnPct) }}</text></view
        >
        <view v-for="line in parts(selected)" :key="line[0]" class="pnl-row"
          ><text>{{ line[0] }}</text
          ><text>{{ signed(line[1]) }}</text></view
        >
        <view class="pnl-row"
          ><text class="muted">划入 / 划出</text
          ><text>{{ selected.inflow }} / {{ selected.outflow }}</text></view
        >
        <view class="pnl-row"
          ><text class="muted">冻结 / 释放</text
          ><text>{{ selected.reserved }} / {{ selected.released }}</text></view
        >
        <view class="pnl-row"
          ><text>期初 → 期末</text><text>{{ selected.opening }} → {{ selected.closing }}</text></view
        >
        <view class="pnl-row"
          ><text class="muted">期末可用 / 冻结</text
          ><text>{{ selected.free }} / {{ selected.held }}</text></view
        >
        <view v-if="selected.snapshot" class="entry-filters">
          <button
            v-for="key in filters"
            :key="key"
            :class="['entry-' + key, { chosen: key === category }]"
            @click="getRows(key)"
          >
            {{ groups[key] }}
          </button>
        </view>
        <view v-for="v in entries" :key="v.seq" class="income-line">
          <view class="pnl-row">
            <text class="strong">{{ v.reason }}</text>
            <text class="entry-amount" :class="tone(v.amount)">{{ signed(v.amount) }} {{ asset }}</text>
          </view>
          <view class="pnl-row fine muted"
            ><text
              >{{ timestamp(v.created, zone).slice(11)
              }}{{ v.symbol ? ' · ' + v.symbol + '/USDT' : '' }}</text
            ><text selectable>流水 #{{ v.seq }}</text></view
          >
          <view class="pnl-row fine"
            ><text>可用变动 {{ signed(v.freeDelta) }}</text
            ><text>冻结变动 {{ signed(v.heldDelta) }}</text></view
          >
          <view class="pnl-row fine"
            ><text>变动后可用 {{ v.free }}</text
            ><text>冻结 {{ v.held }}</text></view
          >
          <text class="fine muted ref" selectable>关联号 {{ v.ref }}</text>
          <view class="pnl-row entry-actions">
            <button
              v-if="v.order"
              class="text-btn order-link"
              @click="
                livePage('orders', { mode: 'perp', section: 'executions', order: v.order, symbol: v.symbol })
              "
            >
              原委托
            </button>
            <button
              v-if="v.liquidation"
              class="text-btn"
              @click="livePage('liquidation', { order: v.liquidation })"
            >
              强平凭证
            </button>
            <button v-if="v.category !== 'margin'" class="text-btn income-contact" :class="{'cover-income-contact':v.reason==='资金费补足划入'}" @click="ask(v)">
              凭此笔联系客服
            </button>
          </view>
        </view>
        <text v-if="pending" class="muted fine">正在核对当日流水…</text>
        <view v-else-if="detailError" class="pnl-note"
          ><text class="down">{{ detailError }}</text
          ><button class="text-btn" @click="getRows(category)">重新读取</button></view
        >
        <button v-else-if="next" class="btn more-entries" @click="getRows(category, next)">加载更多</button>
        <text v-else-if="!entries.length" class="muted fine">{{
          selected.snapshot ? '当日没有这类收支' : '当日无合约流水'
        }}</text>
      </view>
    </Sheet>
    <Sheet v-if="explain" title="盈亏怎么算" @close="explain = false">
      <view class="profit-help">
        <text class="strong">净盈亏 = 期末余额 − 期初余额 − 净划入</text>
        <text
          >合约余额包含可用和冻结。按入账时间汇总已结算盈亏、已收付资金费、实收保险赔付和实扣手续费。接续持仓已经结算的部分也会记入当天。</text
        >
        <text
          >收益率 = 净盈亏 ÷（期初余额 + 期间划入）×
          100%。分母为零时显示「—」。累计金额从所选账期首日开始计算。</text
        >
        <text
          >USDT 与 BNB 分币统计，不折算。资金账户的 VIP
          返费和星澜币权益另记。今日数据截至本次刷新，尚未结算的浮动盈亏不计入。</text
        >
        <text
          >盈利、亏损和持平按每天的净盈亏统计，没有流水也计作持平。选择「冻结与释放」能看到保证金和预留手续费在可用与冻结之间的变动。</text
        >
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, onMounted, onBeforeUnmount, watch } from 'vue'
import Sheet from '../Sheet.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import { contact, contactReceipt, livePage, profile, request, token } from '../../services/platform.js'
import {
  bars,
  calendar,
  compact,
  groups,
  monthRange,
  ranges,
  signed,
  timestamp,
  tone,
  url,
  validEntries,
  validReport,
  validWindow,
  zoneTitle
} from '../../utils/futuresPnl.js'
const props = defineProps({ owner: String, asset: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const asset = ref(props.asset === 'BNB' ? 'BNB' : 'USDT'),
  zone = ref('UTC+8'),
  period = ref('month'),
  view = ref('month')
const report = ref(null),
  loading = ref(false),
  error = ref(''),
  explain = ref(false),
  onlyActive = ref(true)
const from = ref(''),
  to = ref(''),
  anchor = ref(''),
  clock = ref(Math.floor(Date.now() / 1000))
const selected = ref(null),
  entries = ref([]),
  next = ref(null),
  pending = ref(false),
  detailError = ref(''),
  category = ref('cash')
const today = computed(() => timestamp(clock.value, zone.value).slice(0, 10))
const month = computed(() => (anchor.value || today.value).slice(0, 7))
const past = computed(() => month.value < today.value.slice(0, 7))
const total = computed(() => report.value?.totals)
const squares = computed(() => calendar(report.value))
const plot = computed(() => bars(report.value.days, view.value))
const daily = computed(() => report.value.days.filter((d) => !onlyActive.value || d.snapshot).reverse())
const filters = computed(() =>
  asset.value === 'BNB'
    ? ['cash', 'commission', 'transfer']
    : ['cash', 'income', 'settlement', 'commission', 'funding', 'insurance', 'transfer', 'margin', 'all']
)
let generation = 0,
  detail = 0,
  alive = true
const current = () => alive && token.value === session && profile.value?.user?.id === owner
const percentage = (n) => (n === null ? '—' : signed(n) + '%')
const negative = (n) => (n === '0' ? '0' : '-' + n)
function parts(v) {
  if (asset.value === 'BNB') return [['BNB 抵扣手续费', negative(v.commission)]]
  return [
    ['已结算盈亏', v.settled],
    ['成交手续费', negative(v.commission)],
    ['收到资金费', v.fundingIn],
    ['支付资金费', negative(v.fundingOut)],
    ['保险基金赔付', v.insurance]
  ]
}
function balances(v) {
  return [
    ['期初余额', v.opening],
    ['划入 / 划出', v.inflow + ' / ' + v.outflow],
    ['净划入', signed(v.netTransfer)],
    ['期末余额', v.closing],
    ['期末可用 / 冻结', v.free + ' / ' + v.held]
  ]
}
function cellClass(cell) {
  const d = cell.row
  return {
    future: !d,
    today: cell.day === today.value,
    win: d && tone(d.pnl) === 'up',
    lose: d && tone(d.pnl) === 'down',
    hasentry: d && d.snapshot
  }
}
function switchAsset(coin) {
  if (coin === asset.value) return
  asset.value = coin
  reload()
}
function switchZone() {
  zone.value = zone.value === 'UTC' ? 'UTC+8' : 'UTC'
  if (anchor.value && anchor.value > today.value) anchor.value = ''
  if (to.value > today.value) to.value = today.value
  if (from.value > to.value) from.value = to.value
  reload()
}
function selectPeriod(key) {
  period.value = key
  anchor.value = ''
  view.value = key === 'month' ? 'month' : 'pnl'
  if (key === 'custom') {
    from.value = report.value?.start || today.value.slice(0, 8) + '01'
    to.value = report.value?.end || today.value
  }
  reload()
}
function step(delta) {
  const range = monthRange(month.value + '-01', delta, today.value)
  if (!range) return
  anchor.value = range.start.slice(0, 7) === today.value.slice(0, 7) ? '' : range.start
  view.value = 'month'
  reload()
}
function invalidate() {
  generation++
  closeDay()
  report.value = null
  error.value = ''
  loading.value = false
}
async function reload() {
  invalidate()
  const id = generation
  const q = { asset: asset.value, zone: zone.value }
  if (period.value === 'custom') {
    if (!validWindow(from.value, to.value, today.value)) {
      error.value = '请选择先后相符且不超过 92 天的日期范围'
      return
    }
    Object.assign(q, { start: from.value, end: to.value })
  } else if (period.value === 'month' && anchor.value) {
    Object.assign(q, monthRange(anchor.value, 0, today.value))
  } else q.period = period.value
  loading.value = true
  try {
    const r = await request(url('', q))
    if (!current() || id !== generation) return
    if (period.value === 'custom' && (q.start !== from.value || q.end !== to.value)) return
    if (!validReport(r, owner, q)) throw Error('账期或金额核对失败，请刷新重试')
    clock.value = r.at
    report.value = r
  } catch (e) {
    if (current() && id === generation) error.value = e.message || '读取合约收支失败'
  } finally {
    if (id === generation) loading.value = false
  }
}
function openDay(d) {
  if (!d) return
  selected.value = d
  getRows(d.incomeCount + d.transferCount === 0 ? 'margin' : 'cash')
}
function closeDay() {
  detail++
  selected.value = null
  entries.value = []
  next.value = null
  pending.value = false
  detailError.value = ''
}
async function getRows(group, before = null) {
  const id = ++detail
  category.value = group
  const d = selected.value
  if (!before) entries.value = []
  next.value = null
  detailError.value = ''
  pending.value = false
  if (!d?.snapshot) return
  const q = {
    day: d.day,
    zone: zone.value,
    asset: asset.value,
    snapshot: d.snapshot,
    category: group,
    limit: 10
  }
  if (before) q.before = before
  pending.value = true
  try {
    const page = await request(url('/entries', q))
    if (id !== detail || !current()) return
    if (!validEntries(page, owner, q)) throw Error('流水与当前日期不符，请重新查询')
    entries.value = entries.value.concat(page.items)
    next.value = page.next
  } catch (e) {
    if (current() && id === detail) detailError.value = e.message || '读取明细失败'
  } finally {
    if (id === detail) pending.value = false
  }
}
function ask(v) {
  if (current() && selected.value && entries.value.includes(v))
    contactReceipt(
      v.category === 'transfer'
        ? { type: v.reason === '资金费补足划入' ? 'funding_cover' : 'transfer', id: v.ref }
        : { type: 'futures_income', id: v.seq }
    )
}
watch([from, to], () => {
  if (
    period.value === 'custom' &&
    report.value &&
    (from.value !== report.value.start || to.value !== report.value.end)
  )
    invalidate()
})
watch(token, () => {
  if (!current()) invalidate()
})
watch(visible, (v) => {
  if (
    v &&
    current() &&
    !selected.value &&
    !loading.value &&
    report.value &&
    Date.now() / 1000 - report.value.at > 30
  )
    reload()
})
registerChartBack(() => {
  if (selected.value) {
    closeDay()
    return true
  }
  if (explain.value) {
    explain.value = false
    return true
  }
  return false
})
onMounted(reload)
onBeforeUnmount(() => {
  alive = false
  invalidate()
})
</script>
<style scoped>
.profit-page,
.pnl-detail,
.profit-help {
  display: flex;
  flex-direction: column;
  gap: 9px;
  min-width: 0;
  font-variant-numeric: tabular-nums;
  color: var(--ink);
  font-size: 13px;
  line-height: 1.45;
}
.profit-box {
  min-width: 0;
  padding: 13px;
  border-radius: 8px;
  background: #fff;
}
.profit-page button {
  font-family: inherit;
  font-variant-numeric: tabular-nums;
  min-width: 0;
  line-height: 1.4;
  margin: 0;
}
.profit-page .text-btn {
  font-size: 12px;
}
.pnl-row,
.day-stats {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.pnl-row > text {
  min-width: 0;
  overflow-wrap: anywhere;
}
.pnl-row > text:last-child {
  text-align: right;
}
.tools {
  gap: 15px;
  font-size: 12px;
}
.seg {
  display: flex;
  align-items: stretch;
  background: #f3f5f7;
  border-radius: 6px;
  padding: 3px;
  gap: 2px;
}
.seg button,
.entry-filters button {
  padding: 5px 10px;
  font-weight: 500;
  font-size: 12px;
  color: #626c7a;
  white-space: nowrap;
}
.seg .chosen,
.entry-filters .chosen {
  background: #fff;
  color: #151b22;
  border-radius: 4px;
  box-shadow: 0 1px 4px #1d26341c;
  font-weight: 650;
}
.periods {
  margin: 10px 0;
}
.periods button {
  text-align: center;
  flex: 1;
  padding: 5px 1px;
}
.month-nav {
  padding-bottom: 10px;
}
.arrow {
  text-align: center;
  height: 27px;
  width: 34px;
  font-size: 21px;
  font-weight: 500;
  color: var(--ink);
}
.arrow[disabled] {
  background: transparent;
  color: #cfd4da;
}
.month-name {
  font-weight: 600;
  font-size: 14px;
}
.month-name .gold {
  font-size: 12px;
}
.custom-range,
.period-hint {
  font-size: 12px;
  padding: 4px 0 10px;
}
.period-hint {
  color: var(--muted);
  text-align: center;
}
.pick-day {
  background: var(--soft);
  border-radius: 4px;
  padding: 7px 6px;
  font-size: 12px;
}
.profit-page .pnl-label {
  font-size: 13px;
  color: #56616d;
}
.info-dot {
  display: inline-block;
  border: 1px solid #9da6b2;
  width: 15px;
  height: 15px;
  font-size: 10px;
  border-radius: 50%;
  line-height: 13px;
  text-align: center;
}
.profit-heading {
  flex-wrap: wrap;
  margin: 4px 0 12px;
}
.profit-number {
  font-size: clamp(23px, 7.2vw, 32px);
  font-weight: 680;
  line-height: 1.23;
  letter-spacing: -0.7px;
}
.pnl-percent {
  font-weight: 600;
  font-size: 15px;
}
.asof,
.fine {
  font-size: 11px;
}
.fine {
  display: block;
  line-height: 1.6;
  overflow-wrap: anywhere;
}
.pnl-row.fine {
  display: flex;
}
.day-stats {
  border-top: 1px solid var(--line);
  padding-top: 10px;
}
.day-stats > view {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1;
  font-size: 11px;
}
.day-stats > view:nth-child(2) {
  text-align: center;
}
.day-stats > view:last-child {
  text-align: right;
}
.day-stats > view > text:last-child {
  font-size: 16px;
  font-weight: 600;
}
.pnl-visual .seg button {
  padding: 4px 9px;
}
.pnl-grid {
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 4px;
  margin: 12px 0 8px;
}
.weekday {
  color: #697583;
  text-align: center;
  font-size: 12px;
  padding: 1px 0 4px;
}
.day-cell {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 3px;
  padding: 4px 0;
  min-height: 46px;
  width: 100%;
  border-radius: 5px;
  background: #f6f7f9;
  box-shadow: inset 0 0 0 1px transparent;
}
.day-cell.win {
  background: #def6ec;
}
.day-cell.lose {
  background: #ffe9ed;
}
.day-cell.today {
  box-shadow: inset 0 0 0 1.5px #e6b208;
}
.day-cell.future {
  color: #b8bec5;
  background: #fff;
  opacity: 1;
}
.hasentry .date-no {
  font-weight: 680;
}
.date-no {
  font-size: 13px;
}
.cell-amount {
  font-size: clamp(10px, 2.7vw, 12px);
  letter-spacing: -0.35px;
  color: #86909c;
  white-space: nowrap;
}
.cell-amount.up {
  color: #087456;
}
.cell-amount.down {
  color: #bb2846;
}
.day-cell.future .date-no {
  margin-bottom: 16px;
}
.plot-wrap {
  margin: 10px 0 5px;
}
.plot-axis {
  font-size: 11px;
}
.profit-chart {
  position: relative;
  display: flex;
  height: 128px;
  margin: 9px 0;
  border-top: 1px dashed #edf0f2;
  border-bottom: 1px dashed #edf0f2;
}
.axis {
  position: absolute;
  left: 0;
  right: 0;
  height: 1px;
  background: #cdd5de;
}
.day-bar {
  position: relative;
  flex: 1;
  min-width: 0;
  overflow: hidden;
}
.bar-fill {
  position: absolute;
  left: 16%;
  width: 68%;
  max-width: 36px;
  border-radius: 2px;
}
.bar-fill.up {
  background: #16ae81;
}
.bar-fill.down {
  background: #ef556b;
}
.number-row {
  margin: 10px 0;
  font-size: 13px;
}
.number-row > text:first-child {
  color: #626c7a;
  flex: none;
}
.rule {
  height: 1px;
  background: var(--line);
}
.links {
  flex-wrap: wrap;
  margin-top: 8px;
}
.daily-head,
.daily-line {
  display: grid;
  grid-template-columns: 46px minmax(0, 1fr) minmax(0, 1.15fr);
  align-items: center;
  gap: 7px;
  text-align: right;
  width: 100%;
  padding: 10px 0;
  overflow-wrap: anywhere;
  font-size: 13px;
}
.daily-head > text:first-child,
.daily-line > text:first-child {
  text-align: left;
}
.daily-head {
  font-size: 11px;
  color: var(--muted);
}
.daily-line {
  border-top: 1px solid var(--line);
}
.day-value {
  font-size: 17px;
  font-weight: 650;
}
.pnl-detail {
  gap: 7px;
}
.entry-filters {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  margin: 7px 0;
}
.entry-filters button {
  background: var(--soft);
  border-radius: 5px;
  padding: 5px 9px;
}
.entry-filters .chosen {
  background: #fff4c9;
  color: #604803;
  box-shadow: none;
}
.income-line {
  border-top: 1px solid var(--line);
  padding: 11px 0 5px;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.entry-actions {
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 12px;
}
.entry-amount {
  font-weight: 650;
}
.ref {
  word-break: break-all;
}
.profit-help {
  line-height: 1.75;
  font-size: 14px;
}
.pnl-note {
  padding: 15px 0;
  text-align: center;
  line-height: 1.7;
}
@media (max-width: 350px) {
  .profit-box {
    padding: 10px;
  }
  .pnl-grid {
    gap: 3px;
  }
  .day-cell {
    min-height: 42px;
  }
  .asof,
  .pnl-detail .fine {
    font-size: 10px;
  }
  .pnl-row {
    gap: 4px;
  }
  .pick-day {
    padding: 7px 3px;
    font-size: 11px;
  }
  .entry-filters button {
    font-size: 11px;
    padding: 5px 7px;
  }
}
</style>
