<template>
  <view class="balance-days stack">
    <view class="panel pad daily-head">
      <view class="pair">
        <button class="asset-select" @click="menu = 'asset'">
          <Coin :code="asset" :size="20" />{{ asset }} ▾
        </button>
        <button class="wallet-select" @click="menu = 'wallet'">
          {{ wallet ? walletName(wallet) : '全部账户' }} ▾
        </button>
        <button
          class="text-btn privacy"
          :aria-label="hidden ? '显示余额' : '隐藏余额'"
          @click="toggleBalances"
        >
          <Icon :name="hidden ? 'eyeoff' : 'eye'" :size="18" />
        </button>
      </view>
      <view class="seg periods"
        ><button
          v-for="(value, key) in ranges"
          :key="key"
          :class="['period-' + key, { on: period === key }]"
          @click="choosePeriod(key)"
        >
          {{ value }}
        </button></view
      >
      <view v-if="period === 'custom'" class="pair choose-range">
        <picker mode="date" :value="from" start="1970-01-01" :end="today" @change="from = $event.detail.value"
          ><view class="date-field">{{ from }}</view></picker
        ><text>至</text>
        <picker mode="date" :value="to" :start="from" :end="today" @change="to = $event.detail.value"
          ><view class="date-field">{{ to }}</view></picker
        >
        <button class="text-btn" @click="apply">查询</button>
      </view>
      <view class="pair sub">
        <button class="text-btn zone" @click="zone = zone === 'UTC' ? 'UTC+8' : 'UTC'">
          {{ zoneTitle(zone) }} ⇄
        </button>
        <text v-if="report">{{ report.start.slice(2) }} 至 {{ report.end.slice(2) }}</text>
        <button class="text-btn day-reload" :disabled="busy || hidden" @click="reload">刷新</button>
      </view>
      <view v-if="hidden" class="empty">已隐藏余额，点右上角显示</view>
      <view v-else-if="error" class="empty down" role="alert">{{ error }}</view>
      <view v-else-if="!report" class="empty">正在核对账本…</view>
      <template v-else>
        <view class="metrics"
          ><button
            v-for="(name, key) in metrics"
            :key="key"
            :class="['metric-' + key, { on: key === metric }]"
            @click="metric = key"
          >
            {{ name }}
          </button></view
        >
        <view class="pair title-row"
          ><text>{{
            cursor === 0
              ? '期初'
              : selected.day +
                (selected.day === report.today
                  ? ' · 截至 ' + timestamp(report.asOf, zone).slice(11, 16)
                  : ' · 日末')
          }}</text
          ><text>{{ asset }}</text></view
        >
        <view class="pair readout"
          ><text class="day-amount">{{ quantity }}</text
          ><text v-if="selected" :class="['day-change', tone(selected.delta[metric])]"
            >当日 {{ signed(selected.delta[metric]) }}</text
          ></view
        >
        <view class="pair sub scale"
          ><text>低 {{ plot.low }}</text
          ><text>高 {{ plot.high }}</text></view
        >
        <BalanceLine :values="plot.values" :selected="cursor" @pick="selectDay" />
        <view class="pair sub axis"
          ><text>期初</text><text>拖动查看每日余额</text><text>{{ report.end.slice(5) }}</text></view
        >
        <view class="day-actions pair">
          <button :disabled="cursor === 0" aria-label="前一天" @click="selectDay(cursor - 1)">‹</button>
          <button :disabled="!selected?.count" class="view-day" @click="open(selected)">
            {{
              selected
                ? selected.day.slice(5) +
                  (selected.count ? ' · 查看 ' + selected.count + ' 笔流水' : ' · 暂无流水')
                : '期初余额'
            }}
          </button>
          <button
            aria-label="后一天"
            :disabled="cursor >= report.items.length"
            @click="selectDay(cursor + 1)"
          >
            ›
          </button>
        </view>
        <view class="figures"
          ><view
            v-for="(v, k) in { 期初: report.opening[metric], 期末: last.balance[metric], 区间变动: change }"
            :key="k"
          >
            <text>{{ k }}</text
            ><text :class="k === '区间变动' ? tone(v) : ''">{{ k === '区间变动' ? signed(v) : v }}</text>
          </view></view
        >
        <text class="hint"
          >原币数量含冻结及借入资产。借款本息、合约浮盈亏请到资产分析核对。{{
            wallet ? '' : '账户间划转合计为零。'
          }}</text
        >
      </template>
    </view>
    <view v-if="report && !hidden" class="panel pad day-list">
      <view class="pair">
        <text class="h3">每日余额</text>
        <button class="text-btn export-range" @click="exportDays()">导出账单</button>
        <button
          class="only-active"
          role="checkbox"
          :aria-checked="onlyActive"
          @click="onlyActive = !onlyActive"
        >
          <text :class="['tiny-box', { yes: onlyActive }]">{{ onlyActive ? '✓' : '' }}</text
          >只看有流水的日期
        </button>
      </view>
      <view class="daily-grid sub labels"
        ><text>日期 / 流水</text><text>{{ metrics[metric] }}</text
        ><text>当日变动</text></view
      >
      <button
        :class="['daily-grid', 'daily-row', { highlight: cursor === x.index }]"
        v-for="x in shown"
        :key="x.day"
        @click="open(x)"
      >
        <view
          ><text>{{ x.day.slice(5) }}</text
          ><text class="sub">{{ x.count }} 笔</text></view
        >
        <text>{{ x.balance[metric] }}</text
        ><text :class="tone(x.delta[metric])">{{ signed(x.delta[metric]) }}</text>
        <Icon name="right" :size="12" v-if="x.count" />
      </button>
      <view class="empty" v-if="!shown.length">这个区间没有流水</view>
    </view>
    <Sheet v-if="menu" :title="menu === 'asset' ? '选择币种' : '选择账户'" @close="menu = ''">
      <button
        v-for="key in menu === 'asset' ? coins : options"
        :key="key"
        :class="['choice', { chosen: (menu === 'asset' ? asset : wallet) === key }]"
        @click="choose(key)"
      >
        <Coin v-if="menu === 'asset'" :code="key" :size="21" />{{
          menu === 'asset' ? key : key ? walletName(key) : '全部账户'
        }}
      </button>
    </Sheet>
    <Sheet
      v-if="sheet && report && selected && !hidden"
      :title="selected.day + ' · 资金流水'"
      @close="sheet = false"
    >
      <view class="day-detail">
        <view class="pair sub"
          ><text>{{ wallet ? walletName(wallet) : '全部账户' }} · {{ asset }}</text
          ><text>{{ zoneTitle(zone) }} · {{ selected.count }} 笔</text></view
        >
        <view class="figures">
          <view v-for="(label, key) in metrics" :key="key"
            ><text>{{ label }}</text
            ><text>{{ selected.balance[key] }}</text></view
          >
        </view>
        <text class="down" v-if="entryError" role="alert">{{ entryError }}</text>
        <view v-for="x in rows" :key="x.seq" class="day-entry">
          <button
            class="pair toggle-entry"
            :aria-expanded="expanded === x.seq"
            @click="expanded = expanded === x.seq ? '' : x.seq"
          >
            <view
              ><text class="strong">{{ x.reason }}</text
              ><text class="sub"
                >{{ walletName(x.wallet) }} · {{ timestamp(x.created, zone).slice(11) }}</text
              ></view
            >
            <view
              ><text v-if="x.free_delta !== '0'"
                >{{ x.wallet === 'earn' ? '持仓' : '可用' }} {{ signed(x.free_delta) }}</text
              ><text v-if="x.held_delta !== '0'">冻结 {{ signed(x.held_delta) }}</text></view
            ><text>{{ expanded === x.seq ? '⌃' : '⌄' }}</text>
          </button>
          <view v-if="expanded === x.seq" class="entry-fields">
            <view class="entry-grid"
              ><text></text><text>{{ x.wallet === 'earn' ? '持仓' : '可用' }}</text
              ><text>冻结</text> <text>变动前</text
              ><text>{{ beforeMovement(x.free_after, x.free_delta) }}</text
              ><text>{{ beforeMovement(x.held_after, x.held_delta) }}</text> <text>变动后</text
              ><text>{{ x.free_after }}</text
              ><text>{{ x.held_after }}</text>
            </view>
            <text class="sub" selectable>流水 #{{ x.seq }} · {{ x.ref }}</text>
            <button
              v-if="['账户划出', '账户划入'].includes(x.reason)"
              class="text-btn ask-transfer"
              @click="contactReceipt({ type: 'transfer', id: x.ref })"
            >
              咨询这笔划转 ›
            </button>
            <button
              v-else-if="['资金费补足划出', '资金费补足划入'].includes(x.reason)"
              class="text-btn ask-transfer ask-cover"
              @click="contactReceipt({ type: 'funding_cover', id: x.ref })"
            >
              咨询这笔资金费补足 ›
            </button>
          </view>
        </view>
        <button class="text-btn export-day" @click="exportDays(selected.day)">导出当日流水 ›</button>
        <view class="pair pages"
          ><button class="chip" :disabled="!trail.length || entryBusy" @click="back">上一页</button>
          <button class="text-btn" :disabled="entryBusy" @click="read">
            {{ entryError ? '重试' : entryBusy ? '读取中…' : '第 ' + (trail.length + 1) + ' 页' }}
          </button>
          <button class="chip" :disabled="!next || entryBusy" @click="forward">下一页</button></view
        >
      </view>
    </Sheet>
    <AccountStatements
      v-if="exporting && allowed"
      :owner="props.owner"
      initial-kind="ledger"
      :initial-account="wallet"
      :initial-asset="asset"
      :initial-range="exporting"
      @close="exporting = null"
    />
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import AccountStatements from './AccountStatements.vue'
import BalanceLine from './BalanceLine.vue'
import Coin from '../Coin.vue'
import Icon from '../Icon.vue'
import Sheet from '../Sheet.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { token, contactReceipt, profile, request, walletName } from '../../services/platform.js'
import { balancesHidden as hidden, toggleBalances } from '../../services/portfolio.js'
import {
  accounts,
  coins,
  metrics,
  balanceLine,
  delta,
  validDays,
  validDayEntries,
  path
} from '../../utils/balanceDays.js'
import { ranges, zoneTitle, signed, timestamp, tone, validWindow } from '../../utils/futuresPnl.js'
import { beforeMovement } from '../../utils/walletJournal.js'

const props = defineProps({ owner: String, asset: String, account: String })
const visible = useChartVisibility()
const asset = ref(coins.includes(props.asset) ? props.asset : 'USDT'),
  wallet = ref(accounts.includes(props.account) ? props.account : '')
const report = shallowRef(null),
  zone = ref('UTC+8'),
  period = ref('30d'),
  metric = ref('total'),
  cursor = ref(0)
const from = ref(''),
  to = ref(''),
  custom = ref(null),
  clock = ref(Math.floor(Date.now() / 1000))
const error = ref(''),
  busy = ref(false),
  sheet = ref(false),
  expanded = ref(''),
  onlyActive = ref(true),
  menu = ref('')
const allowed = computed(
  () =>
    !!token.value &&
    !!props.owner &&
    profile.value?.user?.id === props.owner &&
    visible.value &&
    !hidden.value
)
const options = computed(() => [...new Set(['', ...(report.value?.wallets || []), wallet.value])])
const today = computed(() => timestamp(clock.value, zone.value).slice(0, 10))
const base = computed(() => ({
  asset: asset.value,
  zone: zone.value,
  ...(wallet.value ? { wallet: wallet.value } : {})
}))
const query = computed(() => ({
  ...base.value,
  ...(period.value === 'custom' ? custom.value : { period: period.value })
}))
const selected = computed(() => report.value?.items[cursor.value - 1])
const last = computed(() => report.value.items[report.value.items.length - 1])
const plot = computed(() => balanceLine(report.value, metric.value))
const quantity = computed(() => (selected.value?.balance || report.value.opening)[metric.value])
const change = computed(() => delta(last.value.balance[metric.value], report.value.opening[metric.value]))
const shown = computed(() =>
  report.value.items
    .map((x, i) => ({ ...x, index: i + 1 }))
    .filter((x) => !onlyActive.value || x.count)
    .reverse()
)
const target = computed(() =>
  allowed.value && sheet.value && selected.value?.snapshot
    ? { ...base.value, day: selected.value.day, snapshot: selected.value.snapshot }
    : null
)
const scope = computed(() => (target.value ? path(target.value, true) : ''))
const {
  items: rows,
  trail,
  busy: entryBusy,
  next,
  back,
  forward,
  read,
  error: entryError
} = useExitPages(scope, {
  token,
  request,
  validate: (r) => validDayEntries(r, props.owner, target.value, trail.value.length, selected.value.count)
})
watch([trail, scope], () => {
  expanded.value = ''
})
let version = 0
const exporting = ref(null)
function exportDays(day) {
  if (!allowed.value || !report.value) return
  sheet.value = false
  exporting.value = { zone: zone.value, start: day || report.value.start, end: day || report.value.end }
}
function clear() {
  exporting.value = null
  version++
  report.value = null
  busy.value = false
  error.value = ''
  cursor.value = 0
  sheet.value = false
  menu.value = ''
}
async function reload() {
  const user = props.owner,
    session = token.value,
    q = query.value
  const same = report.value?.items[cursor.value - 1]?.day
  clear()
  if (!allowed.value) return
  if (period.value === 'custom' && !validWindow(q.start, q.end, today.value)) {
    error.value = '请选择截至今天、不超过 92 天的完整日期范围'
    return
  }
  const id = version
  const active = () => id === version && allowed.value && session === token.value && user === props.owner
  busy.value = true
  try {
    const r = await request(path(q))
    if (!active()) return
    if (!validDays(r, user, q)) throw Error('原币余额与当前账户或日期不一致，请重新核对')
    clock.value = r.asOf
    cursor.value = (same ? r.items.findIndex((x) => x.day === same) + 1 : 0) || r.items.length
    report.value = r
  } catch (e) {
    if (active()) error.value = e.message || '读取失败'
  } finally {
    if (active()) busy.value = false
  }
}
watch(
  [allowed, token, () => props.owner, query],
  () => {
    clear()
    if (allowed.value) reload()
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(clear)
function selectDay(i) {
  if (report.value && Number.isInteger(i) && i >= 0 && i <= report.value.items.length && !sheet.value)
    cursor.value = i
}
function open(x) {
  if (!x) return
  if (x.index) selectDay(x.index)
  if (x.count) sheet.value = true
}
function choose(key) {
  if (menu.value === 'asset') {
    wallet.value = ''
    asset.value = key
  } else wallet.value = key
  menu.value = ''
}
function choosePeriod(p) {
  if (p === period.value) return
  if (p === 'custom') {
    from.value = report.value?.start || today.value
    to.value = report.value?.end || today.value
    custom.value = { start: from.value, end: to.value }
  }
  period.value = p
}
function apply() {
  custom.value = { start: from.value, end: to.value }
}
registerChartBack(() => {
  if (exporting.value) {
    exporting.value = null
    return true
  }
  if (menu.value) {
    menu.value = ''
    return true
  }
  if (sheet.value) {
    sheet.value = false
    return true
  }
  return false
})
</script>
<style scoped>
.balance-days {
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
  color: #1e2329;
  font-size: 14px;
}
.balance-days button {
  margin: 0;
  min-width: 0;
  line-height: 1.45;
  white-space: normal;
}
.balance-days button:not(.chip):not(.text-btn):not(.btn) {
  background: none;
  color: inherit;
  padding: 0;
  font-size: inherit;
}
.balance-days button[disabled] {
  opacity: 0.45;
}
.pair,
.asset-select,
.metrics,
.day-actions,
.choice,
.only-active {
  display: flex;
  gap: 7px;
  align-items: center;
  justify-content: space-between;
}
.asset-select,
.wallet-select {
  font-weight: 650;
}
.asset-select {
  font-size: 17px !important;
}
.wallet-select {
  margin-left: auto !important;
}
.privacy {
  padding: 6px !important;
}
.seg {
  display: flex;
  align-items: center;
  background: #f5f6f8;
  border-radius: 6px;
  padding: 3px;
  margin-top: 12px;
}
.balance-days .seg button,
.balance-days .day-actions button {
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
}
.seg button {
  flex: 1;
  padding: 6px 0 !important;
  font-size: 12px !important;
  color: #626d7f !important;
}
.seg button.on {
  background: white !important;
  box-shadow: 0 1px 3px #1e232917;
  color: #1e2329 !important;
  font-weight: 650;
}
.choose-range {
  margin-top: 10px;
  font-size: 12px;
  flex-wrap: wrap;
}
.date-field {
  border-radius: 5px;
  background: #f5f6f8;
  padding: 8px 6px;
}
.sub,
.hint,
.title-row,
.figures text:first-child {
  color: #647084;
  font-size: 12px;
}
.daily-head > .sub {
  margin-top: 9px;
}
.daily-head .text-btn {
  font-size: 12px;
  padding: 4px 0;
}
.metrics {
  justify-content: flex-start;
  gap: 20px;
  margin-top: 12px;
  border-bottom: 1px solid #edf0f4;
}
.metrics button {
  padding: 6px 0 8px !important;
  border-radius: 0;
  border-bottom: 2px solid transparent;
  color: #687385 !important;
  font-size: 13px !important;
}
.metrics button.on {
  border-color: #efb809;
  color: #1e2329 !important;
  font-weight: 650;
}
.title-row {
  margin: 14px 0 1px;
}
.readout {
  flex-wrap: wrap;
  align-items: baseline;
}
.day-amount {
  font-size: 25px;
  font-weight: 700;
  letter-spacing: -0.4px;
  min-width: 0;
}
.day-change {
  font-size: 12px;
}
.scale,
.axis {
  font-size: 11px;
  gap: 12px;
}
.scale text:last-child {
  text-align: right;
}
.day-actions {
  margin: 13px 0;
  color: #343c48;
  gap: 10px;
}
.day-actions button {
  background: #f5f6f8 !important;
  border-radius: 6px;
  width: 36px;
  height: 35px;
  font-size: 19px !important;
}
.day-actions .view-day {
  flex: 1;
  font-size: 13px !important;
  background: #fff5cf !important;
  color: #765303 !important;
  font-weight: 600;
}
.figures {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
  margin: 13px 0 9px;
  font-size: 14px;
  font-weight: 600;
}
.figures > view:last-child {
  text-align: right;
}
.figures text,
.daily-grid view text,
.toggle-entry view text,
.entry-fields > .sub {
  display: block;
}
.figures text:first-child {
  font-weight: 400;
  margin-bottom: 4px;
}
.hint {
  display: block;
  line-height: 1.65;
  font-size: 11.5px;
}
.only-active {
  font-size: 12px !important;
  color: #667388 !important;
}
.tiny-box {
  height: 14px;
  width: 14px;
  line-height: 14px;
  border: 1px solid #c3cad1;
  border-radius: 3px;
  text-align: center;
  display: block;
}
.yes {
  color: #1e2329;
  border-color: #f4c221;
  background: #fcd535;
}
.labels {
  margin-top: 6px;
}
.daily-grid {
  display: grid;
  grid-template-columns: 68px 1fr 1fr 12px;
  gap: 6px;
  text-align: right;
  align-items: center;
  padding: 10px 0 !important;
  border-bottom: 1px solid #edf0f3;
  width: 100%;
  border-radius: 0 !important;
}
.daily-grid > * {
  min-width: 0;
}
.daily-grid > :first-child {
  text-align: left;
}
.daily-grid.daily-row {
  font-size: 13px !important;
}
.daily-grid.highlight {
  background: #fffaf0 !important;
}
.empty {
  text-align: center;
  padding: 26px 4px;
  color: #687386;
}
.choice {
  width: 100%;
  justify-content: flex-start;
  gap: 12px;
  border-bottom: 1px solid #edeff2;
  padding: 12px !important;
}
.choice.chosen {
  background: #fff8db !important;
  font-weight: 600;
}
.day-entry {
  border-bottom: 1px solid #e8eaee;
}
.toggle-entry {
  width: 100%;
  font-size: 13px !important;
  padding: 12px 0 !important;
  text-align: left;
}
.toggle-entry > view {
  flex: 1;
  min-width: 0;
}
.toggle-entry > view:nth-child(2) {
  text-align: right;
}
.entry-fields {
  padding: 11px;
  background: #f6f7f9;
  border-radius: 5px;
  margin-bottom: 8px;
  font-size: 13px;
}
.entry-grid {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) minmax(0, 1fr);
  gap: 8px;
  text-align: right;
  margin-bottom: 10px;
}
.entry-grid > :nth-child(3n + 1) {
  text-align: left;
}
.entry-grid > :nth-child(-n + 3) {
  color: #657083;
}
.ask-transfer {
  margin-top: 6px !important;
}
.pages {
  margin: 14px 0 5px;
}
@media (max-width: 356px) {
  .asset-select {
    font-size: 14px !important;
  }
  .daily-grid {
    grid-template-columns: 56px 1fr 1fr 10px;
  }
  .sub,
  .zone {
    font-size: 11px !important;
  }
  .figures {
    font-size: 13px;
  }
  .metrics {
    gap: 14px;
  }
}
.day-list .pair {
  flex-wrap: wrap;
}
.export-day,
.export-range {
  font-size: 12px;
  padding: 5px 0;
}
.export-day {
  margin: 8px auto !important;
}
</style>
