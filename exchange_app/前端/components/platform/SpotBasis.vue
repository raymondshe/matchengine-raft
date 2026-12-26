<template>
  <view class="spot-basis">
    <view class="panel pad">
      <view class="line"
        ><view class="choices">
          <button
            v-for="a in basisAssets"
            :key="a"
            :class="['coin', { on: asset === a }]"
            :aria-pressed="a === asset"
            @click="choose(a)"
          >
            {{ a }}
          </button>
        </view>
        <button class="eye" :aria-label="hidden ? '显示资产' : '隐藏资产'" @click="toggleBalances">
          <Icon :name="hidden ? 'eyeoff' : 'eye'" :size="17" /></button
      ></view>
      <view class="line top-line"
        ><text class="muted">现货持仓 · {{ asset }}</text>
        <view class="tools"
          ><button class="text-btn calc-rule" @click="rules = true">计算规则</button
          ><button class="text-btn basis-refresh" :disabled="busy || hidden" @click="load(view)">
            {{ busy ? '读取中' : '刷新 ↻' }}
          </button></view
        >
      </view>
      <view v-if="hidden" class="masked"
        ><text class="balance">••••••</text><text>已隐藏余额和成本明细</text></view
      >
      <view v-else-if="error" class="warn" role="alert"
        >{{ error
        }}<button v-if="parent" class="text-btn" @click="load('history')">返回成本变动</button></view
      >
      <template v-else-if="s">
        <view class="line main-qty"
          ><text class="balance">{{ s.total }}</text
          ><text class="muted">冻结 {{ s.held }}</text></view
        >
        <view class="numbers">
          <view
            ><text>剩余成本 · USDT</text><text>{{ s.known === '0' ? '—' : s.cost }}</text></view
          >
          <view
            ><text>持仓均价 · USDT</text><text>{{ s.average ?? '—' }}</text></view
          >
          <view
            ><text>浮动盈亏 · USDT</text><text :class="tone(floatPnl)">{{ basisSigned(floatPnl) }}</text
            ><text v-if="ratio" :class="tone(floatPnl)">{{ ratio }}</text></view
          >
          <view
            ><text>累计已实现 · USDT</text><text :class="tone(s.realized)">{{ basisSigned(s.realized) }}</text
            ><button class="text-btn sale-check" @click="load('sales')">
              核对 {{ s.sales }} 笔卖出 ›
            </button></view
          >
        </view>
        <view class="line quote"
          ><text>{{ fresh ? '参考价 ' + s.price + ' USDT' : '参考价未更新' }}</text
          ><text>北京 {{ basisWhen(Math.floor(page.asOfMs / 1000)) }}</text></view
        >
        <button class="warn basis-new" v-if="changed" @click="load(view)">钱包已有新流水，刷新核对 ›</button>
        <view class="warn" v-if="s.unknown !== '0' || s.unpriced !== '0'">
          <text v-if="s.unknown !== '0'"
            >持仓中 {{ s.unknown }} {{ asset }} 成本未知。均价与浮盈亏仅计算已知的 {{ s.known }}
            {{ asset }}。</text
          >
          <text v-if="s.unpriced !== '0'"
            >已卖出的 {{ s.unpriced }} {{ asset }} 成本未知，净收入 {{ s.unpricedProceeds }} USDT
            未计入盈亏。</text
          >
        </view>
      </template>
    </view>
    <view v-if="page && !hidden && !error" class="panel pad details">
      <view class="tabs" v-if="!parent">
        <button
          v-for="k in ['history', 'lots', 'sales']"
          :key="k"
          :class="['tab', 'basis-' + k, { on: view === k }]"
          @click="load(k)"
        >
          {{ basisViews[k] }}
        </button>
      </view>
      <view v-else class="line"
        ><text class="strong">{{ basisViews[view] }} · {{ page.count }} 批</text
        ><button class="text-btn sources-back" @click="back">
          返回{{ basisViews[parent.view] }} ›
        </button></view
      >
      <view class="proof" v-if="view === 'sales'">
        <view class="line"
          ><text>已知成本的卖出数量</text><text>{{ s.priced }} {{ asset }}</text></view
        >
        <view class="line"
          ><text>对应净收入</text><text>{{ s.proceeds }} USDT</text></view
        >
        <view class="line"
          ><text>对应成本</text><text>{{ s.saleCost }} USDT</text></view
        ><view v-if="s.expense !== '0'" class="line"
          ><text>买入净额为零的支出</text><text>{{ s.expense }} USDT</text></view
        >
      </view>
      <view v-if="page.target" class="proof">
        <view class="line"
          ><text>{{ basisLabel(page.target) }} #{{ page.event }}</text
          ><text>{{ page.target.quantity }} {{ asset }}</text></view
        >
        <view class="line"
          ><text>已知成本部分</text><text>{{ page.target.known }} {{ asset }}</text></view
        >
        <view class="line"
          ><text>对应成本</text><text>{{ page.target.cost ?? '—' }} USDT</text></view
        >
        <text class="muted">{{
          view === 'received'
            ? '按划入时的批次拆分，包含后来已转出或卖出的部分。'
            : '按最早入账顺序扣除，下方最新批次在前。'
        }}</text>
      </view>
      <view v-if="!page.items.length" class="empty">{{
        view === 'lots' ? '暂无剩余批次' : view === 'sales' ? '暂无卖出成交' : '暂无现货数量变动'
      }}</view>
      <view v-for="r in page.items" :key="basisKey(r)" class="record">
        <button
          class="line basis-toggle"
          :aria-expanded="opened === basisKey(r)"
          @click="opened = opened === basisKey(r) ? '' : basisKey(r)"
        >
          <view
            ><text class="strong">{{ basisLabel(r) }}</text
            ><text class="minor">{{ basisWhen(r.created) }} · #{{ r.seq }}</text></view
          >
          <view class="right"
            ><text class="strong">{{ part ? '' : basisUp(r) ? '+' : '−' }}{{ r.quantity }} {{ asset }}</text>
            <text v-if="r.realized != null" :class="['minor', tone(r.realized)]"
              >盈亏 {{ basisSigned(r.realized) }} USDT</text
            >
            <text v-else class="minor">{{
              r.cost === null
                ? '成本未知'
                : (part ? '批次成本 ' : r.carry ? '带入成本 ' : basisUp(r) ? '买入成本 ' : '转出成本 ') +
                  r.cost +
                  ' USDT'
            }}</text> </view
          ><text class="chev">{{ opened === basisKey(r) ? '⌃' : '⌄' }}</text>
        </button>
        <view v-if="opened === basisKey(r)" class="proof">
          <view class="line"
            ><text>北京时间</text><text>{{ newDate(r.created) }}</text></view
          >
          <template v-if="part">
            <view class="line"
              ><text>{{ r.origin ? '本批划入' : '原始入账' }}</text
              ><text>{{ r.initial }} {{ asset }}</text></view
            >
            <view class="line"
              ><text>{{ r.origin ? '带入成本' : '原始成本' }}</text
              ><text>{{ money(r.initialCost) }}</text></view
            >
            <view v-if="view !== 'received'" class="line"
              ><text>{{ view === 'lots' ? '剩余成本' : '本次分摊成本' }}</text
              ><text>{{ money(r.cost) }}</text></view
            >
            <template v-if="r.origin">
              <view class="line"
                ><text>原始来源</text
                ><text>{{ basisWallet(r.origin.wallet) }} · {{ r.origin.reason }}</text></view
              >
              <button class="text-btn show-path" @click="selected = r">
                追溯 {{ r.origin.hops }} 次划转 ›
              </button>
            </template>
          </template>
          <template v-else>
            <view v-if="r.carry" class="line"
              ><text>划出账户</text><text>{{ basisWallet(r.carry.from) }} · #{{ r.carry.debit }}</text></view
            >
            <view v-if="r.cash !== null" class="line"
              ><text>{{ basisUp(r) ? '支付金额' : '收入金额' }}</text
              ><text>{{ money(r.cash) }}</text></view
            >
            <view v-if="r.fee !== '0'" class="line"
              ><text>成交手续费</text><text>{{ r.fee }} {{ basisUp(r) ? asset : 'USDT' }}</text></view
            >
            <view v-if="r.bnb !== '0'" class="line"
              ><text>另付 {{ r.bnb }} BNB</text><text>折合 {{ money(r.bnbValue) }}</text></view
            >
            <view v-if="!basisUp(r) || r.carry" class="line"
              ><text>已知成本数量</text><text>{{ r.known }} {{ asset }}</text></view
            >
            <view v-if="r.proceeds !== null" class="line"
              ><text>对应净收入</text><text>{{ money(r.proceeds) }}</text></view
            >
            <view v-if="r.kind !== 'expense'" class="line"
              ><text>{{ basisUp(r) ? '入账成本' : '对应成本' }}</text
              ><text>{{ money(r.cost) }}</text></view
            >
            <view v-if="r.realized !== null" class="line"
              ><text>本笔已实现盈亏</text
              ><text :class="tone(r.realized)">{{ basisSigned(r.realized) }} USDT</text></view
            >
            <view v-if="r.known !== r.quantity" class="muted">
              其中 {{ difference(r.quantity, r.known) }} {{ asset }} 成本未知。<text v-if="r.net !== null"
                >对应净收入 {{ difference(r.net, r.proceeds || '0') }} USDT 不计入盈亏。</text
              >
            </view>
            <button v-if="r.carry" class="text-btn show-received" @click="sources(r)">
              查看 {{ r.carry.lots }} 批划入来源 ›
            </button>
            <button v-if="r.sources" class="text-btn show-sources" @click="sources(r)">
              查看 {{ r.sources }} 批成本来源 ›
            </button>
          </template>
          <view class="tools">
            <button class="text-btn basis-journal" @click="journal(r)">资金流水 ›</button>
            <button
              v-if="r.fill"
              class="text-btn"
              @click="livePage('fillChart', { order: r.order, fill: r.fill })"
            >
              成交 K 线 ›
            </button>
            <button v-if="r.swap" class="text-btn" @click="livePage('convert', { order: r.swap })">
              闪兑凭证 ›
            </button>
            <button v-if="r.order || r.swap" class="text-btn basis-support" @click="consult(r)">
              咨询客服 ›
            </button>
          </view>
          <SpotDelivery v-if="r.fill" :order="r.order" :fill="r.fill" />
        </view>
      </view>
      <view class="line pages" v-if="trail.length || page.next">
        <button class="chip" :disabled="!trail.length || busy" @click="load(view, trail.slice(0, -1))">
          上一页
        </button>
        <text>第 {{ trail.length + 1 }} 页 · {{ page.count }} 笔</text>
        <button
          class="chip basis-next"
          :disabled="!page.next || busy"
          @click="load(view, [...trail, page.next])"
        >
          下一页
        </button>
      </view>
    </view>
    <CostPath
      v-if="selected && !hidden && visible"
      :lot="selected"
      :owner="owner"
      :asset="asset"
      @close="selected = null"
    />
    <Sheet v-if="rules" title="现货成本计算规则" @close="rules = false">
      <view class="rules"
        ><text v-for="t in basisRules" :key="t">{{ t }}</text></view
      >
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, watch, onScopeDispose } from 'vue'
import Decimal from 'decimal.js'
import {
  basisAssets,
  basisViews,
  basisLabel,
  basisKey,
  basisWallet,
  basisUp,
  basisSigned,
  basisWhen,
  basisRules,
  basisQuery,
  basisModel
} from '../../../shared/security/spot-basis.js'
import { balancesHidden as hidden, toggleBalances } from '../../services/portfolio.js'
import { livePage, contactReceipt, profile, request, token } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import Icon from '../Icon.vue'
import Sheet from '../Sheet.vue'
import CostPath from './CostPath.vue'
import SpotDelivery from './SpotDelivery.vue'
const p = defineProps({ owner: String, initial: String })
const asset = ref(basisAssets.includes(p.initial) ? p.initial : 'BTC'),
  view = ref('history'),
  rules = ref(false),
  visible = useChartVisibility()
const selected = ref(null),
  page = ref(null),
  trail = ref([]),
  opened = ref(''),
  busy = ref(false),
  error = ref(''),
  parent = ref(null),
  event = ref('')
const fresh = ref(false),
  s = computed(() => page.value?.summary),
  part = computed(() => ['lots', 'sources', 'received'].includes(view.value))
const floatPnl = computed(() => (fresh.value ? s.value?.floating : null))
const D = Decimal.clone({ precision: 90, toExpPos: 100 }),
  model = basisModel(D)
const ratio = computed(() => {
  if (floatPnl.value == null || s.value.cost === '0') return ''
  const n = new D(floatPnl.value).times(100).div(s.value.cost).toDecimalPlaces(2, Decimal.ROUND_DOWN)
  return (n.gt(0) ? '+' : '') + n.toFixed(2) + '%'
})
const tone = (v) => (!v || v === '0' ? '' : v.startsWith('-') ? 'down' : 'up')
const newDate = (t) => new Date(t * 1000 + 28800000).toISOString().slice(0, 19).replace('T', ' ')
const difference = (a, b) => new D(a).minus(b).toFixed()
const revision = () => profile.value?.accountStream?.cursor?.movements
const checked = ref(null),
  changed = computed(() => checked.value != null && checked.value !== revision())
const money = (v) => (v == null ? '未知' : v + ' USDT')
function journal(r) {
  livePage('orders', {
    section: 'flows',
    mode: 'spot',
    symbol: asset.value,
    movement: r.seq,
    order: 'basis-' + r.seq
  })
}
function consult(r) {
  contactReceipt(r.order ? { type: 'order', id: r.order } : { type: 'convert', id: r.swap })
}
let epoch = 0,
  expiry
function reset() {
  epoch++
  clearTimeout(expiry)
  selected.value = null
  page.value = null
  busy.value = false
  opened.value = ''
  error.value = ''
  trail.value = []
  fresh.value = false
}
function choose(a) {
  asset.value = a
  load('history')
}
function sources(r) {
  parent.value = { view: view.value, trail: trail.value, opened: r.seq }
  event.value = r.seq
  load(r.carry ? 'received' : 'sources')
}
function back() {
  const prev = parent.value
  load(prev.view, prev.trail, prev.opened)
}
async function load(tab, history = [], focus = '') {
  reset()
  if (!['sources', 'received'].includes(tab)) {
    parent.value = null
    event.value = ''
  }
  view.value = tab
  const id = epoch,
    session = token.value,
    at = revision(),
    started = Date.now()
  if (!visible.value || hidden.value || !session || p.owner !== profile.value?.user?.id) return
  const q = {
    scope: 'mine',
    owner: p.owner,
    actor: p.owner,
    asset: asset.value,
    view: tab,
    event: event.value,
    cursor: history[history.length - 1]
  }
  busy.value = true
  try {
    const data = await request(basisQuery(q))
    if (id !== epoch || token.value !== session || p.owner !== profile.value?.user?.id) return
    if (!model.valid(data, q)) throw Error('无法核对现货成本，请刷新重试')
    checked.value = at
    page.value = data
    trail.value = history
    opened.value = focus
    const ttl = data.summary.priceAt + 90000 - data.asOfMs - Math.max(0, Date.now() - started)
    if (data.summary.price !== null && ttl > 0) {
      fresh.value = true
      expiry = setTimeout(() => {
        if (id === epoch) fresh.value = false
      }, ttl)
    }
  } catch (e) {
    if (id === epoch) error.value = e.message || '读取失败，请重试'
  } finally {
    if (id === epoch) busy.value = false
  }
}
watch(
  [visible, token, hidden, () => profile.value?.user?.id],
  () => {
    rules.value = false
    load(parent.value ? 'history' : view.value)
  },
  { immediate: true }
)
onScopeDispose(reset)
</script>
<style scoped>
.spot-basis {
  font-size: 12px;
  line-height: 1.55;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  color: #1e2329;
}
.spot-basis .panel {
  border-radius: 9px;
  padding: 12px;
}
.spot-basis .panel + .panel {
  margin-top: 8px;
}
.line,
.choices,
.tools {
  display: flex;
  align-items: center;
  gap: 8px;
}
.line {
  justify-content: space-between;
}
.line > * {
  min-width: 0;
}
.choices {
  gap: 4px;
}
.coin,
.eye,
.basis-toggle {
  background: transparent;
  color: inherit;
  padding: 0;
  margin: 0;
}
.coin {
  font-weight: 600;
  padding: 7px 12px;
  background: #f5f6f8;
  border-radius: 6px;
  font-size: 13px;
}
.coin.on {
  background: #fff3cc;
  color: #815700;
}
.eye {
  padding: 6px;
  display: flex;
}
.tools {
  gap: 12px;
  flex-wrap: wrap;
}
.spot-basis .text-btn {
  font-size: 12px;
  margin: 0;
  padding: 4px 0;
}
.top-line {
  margin-top: 12px;
}
.main-qty {
  align-items: baseline;
}
.balance {
  font-size: 25px;
  line-height: 1.25;
  font-weight: 680;
  letter-spacing: -0.4px;
}
.numbers {
  margin: 15px 0 9px;
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 14px 12px;
}
.numbers text,
.masked text,
.basis-toggle text,
.warn text {
  display: block;
}
.numbers text:first-child,
.quote,
.minor,
.masked,
.proof .line > text:first-child {
  color: #657184;
}
.numbers text:nth-child(2) {
  font-size: 16px;
  font-weight: 650;
  margin: 1px 0;
}
.numbers .sale-check {
  padding: 0;
}
.quote {
  font-size: 11px;
  border-top: 1px solid #edf0f4;
  padding-top: 9px;
  flex-wrap: wrap;
  gap: 4px;
}
.warn {
  padding: 9px;
  margin-top: 8px;
  color: #815700;
  background: #fff8e3;
  border-radius: 6px;
}
.basis-new {
  display: block;
  margin: 6px 0 0;
  width: 100%;
  font-size: 12px;
  text-align: center;
}
.tabs {
  display: flex;
  gap: 16px;
  padding: 0;
}
.tab {
  margin: 0;
  padding: 4px 0 9px;
  font-size: 14px;
  border-radius: 0;
  border-bottom: 3px solid transparent;
}
.tab.on {
  background: transparent;
  border-color: #f0b90b;
}
.record {
  border-bottom: 1px solid #edf0f4;
}
.basis-toggle {
  width: 100%;
  text-align: left;
  font-size: 13px;
  padding: 13px 0;
  line-height: 1.55;
  gap: 6px;
}
.right,
.proof .line > text:last-child {
  text-align: right;
}
.right {
  margin-left: auto;
}
.minor {
  font-size: 11px;
  margin-top: 2px;
}
.chev {
  color: #8792a1;
  font-size: 14px;
}
.spot-basis .strong {
  font-weight: 620;
}
.spot-basis .up {
  color: #087f58;
}
.spot-basis .down {
  color: #c13850;
}
.proof {
  display: grid;
  gap: 6px;
  background: #f7f8fa;
  border-radius: 7px;
  padding: 10px;
  margin: 4px 0 10px;
}
.proof .line {
  align-items: flex-start;
}
.proof .line > text:last-child {
  font-weight: 550;
}
.proof .show-path,
.proof .show-received,
.proof .show-sources {
  justify-self: start;
}
.rules {
  display: grid;
  gap: 14px;
  line-height: 1.7;
  font-size: 13px;
}
.pages {
  margin-top: 12px;
}
.empty {
  text-align: center;
  padding: 22px 0;
  color: #697486;
}
@media (max-width: 355px) {
  .spot-basis .panel {
    padding: 10px;
  }
  .coin {
    padding: 7px 8px;
  }
  .tab {
    font-size: 13px;
  }
  .numbers text:nth-child(2) {
    font-size: 14px;
  }
  .basis-toggle {
    font-size: 12px;
  }
}
</style>
