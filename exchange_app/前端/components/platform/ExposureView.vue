<template>
  <view class="exposure">
    <view class="panel sheet">
      <view class="line">
        <view class="inline"
          ><text class="h3">逐仓合约</text
          ><button class="eye" :aria-label="hidden ? '显示资产' : '隐藏资产'" @click="toggleBalances">
            <Icon :name="hidden ? 'eyeoff' : 'eye'" :size="17" /></button
        ></view>
        <view class="inline">
          <button class="text-btn risk-rules" @click="rules = true">计算规则</button>
          <button class="text-btn risk-refresh" :disabled="busy || hidden" @click="refresh()">刷新</button>
        </view>
      </view>
      <text v-if="hidden" class="muted">持仓和盈亏已隐藏</text>
      <template v-else-if="visible">
        <view class="tabs">
          <button
            v-for="(label, k) in modes"
            :key="k"
            :class="['pick-' + k, { chosen: mode === k }]"
            :disabled="busy"
            @click="switchTo(k)"
          >
            {{ label }}
          </button>
        </view>
        <template v-if="mode !== 'current'">
          <view v-if="mode === 'move'" class="picks">
            <button
              v-for="n in [-10, -5, 5, 10]"
              :key="n"
              class="shock"
              :class="{ preset: move === String(n) }"
              :disabled="busy"
              @click="preset(n)"
            >
              {{ n > 0 ? '+' : '' }}{{ n }}%
            </button>
          </view>
          <view v-else class="picks">
            <button
              v-for="asset in markets"
              :key="asset"
              :class="['market-' + asset, { preset: symbol === asset }]"
              :disabled="busy"
              @click="symbol = asset"
            >
              {{ asset }}
            </button>
          </view>
          <view class="inline form">
            <view class="field">
              <input
                v-if="mode === 'move'"
                v-model="move"
                class="move-input"
                :disabled="busy"
                placeholder="涨跌幅，可填负数"
                :maxlength="9"
                @confirm="apply"
              />
              <input
                v-else
                v-model="price"
                type="digit"
                class="assumed-input"
                :disabled="busy"
                :placeholder="symbol + ' 假设标记价'"
                :maxlength="20"
                @confirm="apply"
              />
              <text class="muted">{{ mode === 'move' ? '%' : 'USDT' }}</text>
            </view>
            <button class="apply" :disabled="busy" @click="apply">试算</button>
          </view>
          <text class="muted small-note"
            >试算只影响本页估值。{{
              draft ? '条件已编辑，请点试算更新下方结果。' : '实际交易使用实时价格。'
            }}</text
          >
        </template>
        <text v-if="error" class="down message">{{ error }}</text>
        <text v-if="busy && !page" class="muted">正在核对持仓…</text>
        <template v-if="page">
          <view class="line info"
            ><text class="strong applied">{{ label(page.scenario) }}</text
            ><text class="muted">{{ when(page.asOfMs) }} 北京时间</text></view
          >
          <text v-if="unused" class="warn"
            >未持有 {{ page.scenario.symbol }} 合约，其余交易对按当前报价试算。</text
          >
          <text v-if="page.restricted" class="down">账户操作受限，仅供查看</text>
          <text v-if="!page.total.count" class="muted blank">当前没有未平仓合约</text>
          <template v-else-if="!focus">
            <view class="line top-value"
              ><view
                ><text class="muted">当前浮动盈亏 (USDT)</text
                ><text class="value" :class="tone(page.total.live?.pnl)">{{
                  signed(page.total.live?.pnl)
                }}</text></view
              >
              <view v-if="page.scenario"
                ><text class="muted">试算浮动盈亏</text
                ><text class="value" :class="tone(page.total.trial?.pnl)">{{
                  signed(page.total.trial?.pnl)
                }}</text></view
              >
              <view v-else
                ><text class="muted">持仓笔数</text><text class="value">{{ page.total.count }}</text></view
              >
            </view>
            <view class="line muted"
              ><text>保证金合计</text><text class="number">{{ page.total.margin }} USDT</text></view
            >
            <text v-if="page.total.unpriced" class="warn"
              >有 {{ page.total.unpriced }} 笔缺少有效报价，暂不合计盈亏与风险。</text
            >
            <ExposureFigures v-else :item="page.total" summary />
          </template>
        </template>
      </template>
    </view>
    <template v-if="page && visible && !hidden && page.total.count">
      <view class="line section">
        <button v-if="focus" class="text-btn to-main" :disabled="busy" @click="drill(null)">
          ‹ 所有仓位
        </button>
        <text v-else class="h3">持仓分布 · {{ page.total.count }} 笔</text>
        <text class="muted">{{ focus ? '风险优先' : '按交易对及方向' }}</text>
      </view>
      <view v-for="g in display" :key="g.symbol + g.side" class="panel sheet position">
        <view class="line">
          <view class="inline"
            ><text class="badge" :class="g.side">{{ side[g.side] }}</text
            ><text class="pair">{{ g.symbol }}/USDT</text><text class="muted">{{ g.count }} 笔</text></view
          >
          <button v-if="!focus" class="text-btn drill" :disabled="busy" @click="inspect(g)">
            逐笔风险 ›
          </button>
        </view>
        <text class="muted">{{ leverage(g) }}</text>
        <view class="facts">
          <view
            ><text>开仓均价</text><text>{{ g.entry }}</text></view
          >
          <view
            ><text>保证金 (USDT)</text><text>{{ g.margin }}</text></view
          >
          <view
            ><text>持仓量 ({{ g.symbol }})</text><text>{{ g.quantity }}</text></view
          >
          <view
            ><text>可平 / 占用</text><text>{{ g.available }} / {{ g.locked }}</text></view
          >
        </view>
        <ExposureFigures v-if="g.live" :item="g" />
        <text v-else class="warn">缺少有效标记价，风险暂不可估算</text>
        <view v-if="!page.restricted" class="actions">
          <button class="adjust" :disabled="busy" @click="operate('leverageBatch', g)">批量调杠杆</button>
          <button class="reduce" :disabled="busy || g.available === '0'" @click="operate('reduce', g)">
            同向减仓
          </button>
        </view>
      </view>
      <template v-if="focus">
        <view class="line section"
          ><text class="h3">{{ page.scenario ? '试算筛选' : '当前筛选' }} · {{ page.matches }} 笔</text
          ><text class="muted">金额单位 USDT</text></view
        >
        <view class="picks filters">
          <button
            v-for="(v, k) in filters"
            :key="k"
            :class="['filter-' + k, { preset: focus.filter === k }]"
            :disabled="busy"
            @click="filter(k)"
          >
            {{ v }}
          </button>
        </view>
        <text v-if="!page.matches" class="muted blank">没有符合条件的持仓</text>
        <view v-for="r in page.items" :key="r.id" class="panel sheet risk-lot">
          <view class="line">
            <text class="strong"
              >{{ r.symbol }} · {{ side[r.side] }} {{ r.leverage ? r.leverage + '×' : '历史仓' }}</text
            >
            <text class="muted">{{ stamp(r.created) }}</text>
          </view>
          <text class="muted id" selectable>仓位 {{ r.id }}</text>
          <view class="facts">
            <view
              ><text>开仓价</text><text>{{ r.entry }}</text></view
            >
            <view
              ><text>保证金</text><text>{{ r.margin }}</text></view
            >
            <view
              ><text>持仓 / 占用</text><text>{{ r.quantity }} / {{ r.locked }}</text></view
            >
            <view
              ><text>可平量</text><text>{{ r.available }}</text></view
            >
            <view
              ><text>预警价</text><text>{{ r.warningPrice || '—' }}</text></view
            >
            <view
              ><text>强平价</text><text>{{ r.boundary || '—' }}</text></view
            >
          </view>
          <ExposureFigures v-if="r.live" :item="r" lot />
          <view v-if="!page.restricted" class="actions">
            <button class="guard" :disabled="busy" @click="operate('guard', r)">仓位保护</button>
            <button class="ladder" :disabled="busy" @click="operate('exitLadder', r)">分档止盈止损</button>
          </view>
        </view>
        <view v-if="focus.page || page.more" class="line section">
          <button class="chip" :disabled="busy || !focus.page" @click="flip(-1)">上一页</button>
          <text>第 {{ focus.page + 1 }} 页</text>
          <button class="chip" :disabled="busy || !page.more" @click="flip(1)">下一页</button>
        </view>
      </template>
    </template>
    <Sheet v-if="rules" title="合约风险计算规则" @close="rules = false"
      ><view class="sheet rule-copy"
        ><text v-for="v in copy" :key="v">{{ v }}</text></view
      ></Sheet
    >
  </view>
</template>
<script setup>
import { ref, shallowRef, computed, watch, onScopeDispose } from 'vue'
import Decimal from 'decimal.js'
import {
  exposureMarkets as markets,
  exposureSide as side,
  exposureFilters as filters,
  exposureRules as copy,
  exposureLeverage as leverage,
  exposureWhen as when,
  exposureLabel as label,
  exposureSigned as signed,
  exposureInput,
  exposureBody,
  exposureModel
} from '../../../shared/security/exposure.js'
import { balancesHidden as hidden, toggleBalances } from '../../services/portfolio.js'
import { token, request, livePage, profile } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import Sheet from '../Sheet.vue'
import Icon from '../Icon.vue'
import ExposureFigures from './ExposureFigures.vue'
const props = defineProps({ owner: String, initial: String })
const modes = { current: '当前风险', move: '按涨跌幅', price: '指定标记价' }
const visible = useChartVisibility(),
  rules = ref(false),
  mode = ref('current'),
  move = ref(''),
  price = ref('')
const initial = (props.initial || '').replace(/USDT$/, '')
const symbol = ref(markets.includes(initial) ? initial : 'BTC')
const page = shallowRef(null),
  busy = ref(false),
  error = ref(''),
  scenario = shallowRef(null)
const draft = computed(() => {
  if (!page.value || mode.value === 'current') return false
  const active = page.value.scenario
  const raw = mode.value === 'move' ? move.value : price.value
  if (!active && !raw) return false
  try {
    const input = exposureInput(mode.value, raw, symbol.value)
    return (
      !active ||
      input.kind !== active.kind ||
      input.bps !== active.bps ||
      input.price !== active.price ||
      input.symbol !== active.symbol
    )
  } catch {
    return true
  }
})
const focus = computed(() => page.value?.detail)
const unused = computed(
  () =>
    page.value?.scenario?.kind === 'price' &&
    page.value.total.count &&
    !page.value.groups.some((g) => g.symbol === page.value.scenario.symbol)
)
const display = computed(() =>
  focus.value
    ? page.value.groups.filter((g) => g.symbol === focus.value.symbol && g.side === focus.value.side)
    : page.value.groups
)
const model = exposureModel(Decimal.clone({ precision: 90, toExpPos: 100 }))
const tone = (v) => (!v || v === '0' ? '' : v.startsWith('-') ? 'down' : 'up')
const stamp = (t) => new Date(t * 1000 + 28800000).toISOString().slice(0, 19).replace('T', ' ')
let epoch = 0,
  expiry
function clear() {
  ++epoch
  clearTimeout(expiry)
  busy.value = false
  page.value = null
  error.value = ''
}
function expire() {
  clear()
  error.value = '快照已到期，请刷新后查看'
}
async function read(q, top = false) {
  const session = token.value
  if (!visible.value || hidden.value || !session || props.owner !== profile.value?.user?.id) return
  const n = ++epoch,
    started = Date.now()
  busy.value = true
  error.value = ''
  try {
    const data = await request('/positions/exposure', 'POST', q)
    if (n !== epoch || token.value !== session || props.owner !== profile.value?.user?.id) return
    if (!model.valid(data, q, props.owner)) throw Error('持仓或盈亏数据不一致，请刷新核对')
    const ttl = data.validUntilMs - data.serverMs - Math.max(0, Date.now() - started)
    if (ttl <= 0) return expire()
    clearTimeout(expiry)
    expiry = setTimeout(expire, ttl)
    page.value = data
    if (top) uni.pageScrollTo({ scrollTop: 0, duration: 0 })
  } catch (e) {
    if (n === epoch) {
      clear()
      error.value = e.message || '读取失败，请刷新重试'
      uni.pageScrollTo({ scrollTop: 0, duration: 0 })
    }
  } finally {
    if (n === epoch) busy.value = false
  }
}
function refresh() {
  clear()
  read(exposureBody(scenario.value))
}
function switchTo(k) {
  mode.value = k
  if (k === 'current') {
    scenario.value = null
    refresh()
  }
}
function apply() {
  try {
    scenario.value = exposureInput(mode.value, mode.value === 'move' ? move.value : price.value, symbol.value)
    refresh()
  } catch (e) {
    error.value = e.message
  }
}
function preset(n) {
  move.value = String(n)
  apply()
}
function drill(d, top = true) {
  if (!busy.value && page.value) read(exposureBody(page.value.scenario, d, page.value.snapshot), top)
}
function inspect(g) {
  drill({ symbol: g.symbol, side: g.side, filter: 'all', page: 0 })
}
function filter(k) {
  drill({ ...focus.value, filter: k, page: 0 }, false)
}
function flip(n) {
  drill({ ...focus.value, page: focus.value.page + n })
}
function operate(screen, g) {
  if (!page.value || page.value.restricted || busy.value) return
  livePage(screen, g.id ? { symbol: g.symbol, order: g.id } : { symbol: g.symbol, mode: g.side })
}
watch(
  [visible, token, hidden, () => profile.value?.user?.id],
  (values, prior) => {
    rules.value = false
    if (!prior || values[1] !== prior[1] || values[3] !== prior[3] || hidden.value) {
      scenario.value = null
      mode.value = 'current'
      move.value = price.value = ''
    }
    refresh()
  },
  { immediate: true }
)
onScopeDispose(clear)
</script>
<style scoped>
.exposure {
  font-size: 12px;
  line-height: 1.52;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  color: #1e2329;
}
.sheet {
  padding: 11px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  border-radius: 8px;
}
.panel.sheet {
  background: #fff;
  margin-bottom: 8px;
}
.line,
.inline,
.field,
.actions,
.picks,
.tabs {
  display: flex;
  align-items: center;
  gap: 8px;
}
.line {
  justify-content: space-between;
  flex-wrap: wrap;
}
.line > * {
  min-width: 0;
}
button {
  font-size: 12px;
  line-height: 1.45;
}
.eye {
  display: flex;
  padding: 5px;
  background: transparent;
}
.tabs {
  background: #f4f5f6;
  padding: 3px;
  border-radius: 7px;
  gap: 2px;
}
.tabs button,
.actions button,
.picks button {
  flex: 1;
  min-width: 0;
  text-align: center;
  justify-content: center;
  font-weight: 550;
  padding: 8px 2px;
  border-radius: 5px;
}
.tabs button {
  color: #636d7c;
  background: transparent;
}
.tabs .chosen {
  background: #fff;
  color: #1e2329;
  box-shadow: 0 1px 3px #16181912;
}
.picks button,
.actions button {
  background: #f5f6f8;
}
.picks .preset,
.actions .reduce {
  background: #fff5d6;
  color: #7c5900;
}
.filters {
  flex-wrap: wrap;
  gap: 4px;
  margin-bottom: 10px;
}
.filters button {
  flex: auto;
  font-size: 11px;
  padding: 7px 4px;
}
.field {
  flex: 1;
  background: #f5f6f8;
  border-radius: 6px;
  padding: 8px 10px;
  min-width: 0;
}
.field input {
  min-width: 0;
  flex: 1;
  font-size: 14px;
}
.apply {
  background: #fcd535;
  font-size: 13px;
  font-weight: 600;
  padding: 10px 22px;
  border-radius: 6px;
}
.small-note,
.id {
  font-size: 11px;
}
.info {
  border-top: 1px solid #edf0f2;
  padding-top: 9px;
  font-size: 11px;
}
.applied,
.number {
  color: #1e2329;
  font-weight: 600;
}
.top-value {
  align-items: flex-start;
  flex-wrap: nowrap;
}
.top-value > view:last-child {
  text-align: right;
}
.value {
  display: block;
  font-size: 22px;
  font-weight: 650;
  letter-spacing: -0.4px;
}
.section {
  margin: 14px 3px 9px;
}
.pair {
  font-size: 15px;
  font-weight: 640;
}
.badge {
  font-weight: 600;
  font-size: 11px;
  padding: 3px 6px;
  border-radius: 4px;
}
.long {
  color: #07855e;
  background: #e8f8f0;
}
.short {
  color: #d63755;
  background: #ffedf0;
}
.warn {
  color: #805700;
  background: #fff7db;
  padding: 8px;
  border-radius: 5px;
}
.blank {
  display: block;
  padding: 18px 0;
  text-align: center;
}
.facts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px 10px;
}
.facts text {
  display: block;
}
.facts text:first-child {
  color: #697383;
  font-size: 11px;
}
.facts text:last-child {
  font-weight: 550;
  font-size: 13px;
}
.facts > view:nth-child(even) {
  text-align: right;
}
.rule-copy {
  font-size: 13px;
  line-height: 1.65;
  color: #454e5a;
}
</style>
