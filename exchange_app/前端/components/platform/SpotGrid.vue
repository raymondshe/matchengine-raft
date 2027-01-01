<template>
  <view class="grid-screen">
    <view class="panel pad pile">
      <view class="grid-nav">
        <button
          v-for="(label, k) in tabs"
          :key="k"
          :disabled="busy"
          :class="['grid-tab', 'grid-tab-' + k, { picked: tab === k }]"
          @click="navigate(k)"
        >
          {{ label }}
        </button>
        <text v-if="selected" class="grid-tab picked">详情</text>
      </view>
      <view v-if="pending" class="warning pile"
        ><text class="strong">上一笔网格操作待核对</text
        ><text>已受理会取回原回执，未受理的请求将作废。</text>
        <button class="btn primary grid-resolve" :disabled="busy" @click="resolve">核对原申请</button></view
      >
      <text v-if="problem || error" class="error-wrap grid-error">{{ problem || error }}</text>
      <text v-if="note" class="small">{{ note }}</text>
      <template v-if="!pending && tab === 'new'">
        <view class="switcher"
          ><button
            v-for="c in symbols"
            :key="c"
            :class="['grid-symbol-' + c, { picked: draft.symbol === c }]"
            @click="choose(c)"
          >
            {{ c }}
          </button></view
        >
        <view class="line"
          ><view class="coin-line"
            ><Coin :code="draft.symbol" /><text class="strong">{{ draft.symbol }}/USDT</text></view
          ><button class="grid-market" @click="loadPrice">
            参考价 <text class="strong">{{ mark || '刷新' }}</text> ↻
          </button></view
        >
        <view class="line"
          ><text class="strong">价格区间 <text class="muted small">USDT</text></text>
          <view class="tools"
            ><button
              v-for="n in [5, 10, 20]"
              :key="n"
              :disabled="!mark"
              :class="'band-' + n"
              @click="around(n)"
            >
              ±{{ n }}%
            </button></view
          ></view
        >
        <view class="fields range">
          <input class="grid-low" v-model="draft.lower" type="digit" placeholder="最低价" maxlength="13" />
          <text class="muted">–</text>
          <input class="grid-high" v-model="draft.upper" type="digit" placeholder="最高价" maxlength="13" />
        </view>
        <view class="fields">
          <view
            ><text class="caption">间距方式</text
            ><view class="switcher"
              ><button
                v-for="(name, k) in method"
                :key="k"
                :class="['grid-' + k, { picked: draft.spacing === k }]"
                @click="draft.spacing = k"
              >
                {{ name }}
              </button></view
            ></view
          >
          <view
            ><text class="caption">网格数</text
            ><input class="grid-parts" type="number" v-model="draft.grids" maxlength="2" placeholder="2 – 32"
          /></view>
        </view>
        <view class="fields">
          <view
            ><text class="caption">每格卖出量 · {{ draft.symbol }}</text
            ><input
              type="digit"
              class="grid-size"
              v-model="draft.quantity"
              maxlength="19"
              :placeholder="'步长 ' + step"
          /></view>
          <view
            ><text class="caption">每格轮数</text
            ><input
              type="number"
              class="grid-rounds"
              v-model="draft.rounds"
              maxlength="3"
              placeholder="1 – 100"
          /></view>
        </view>
        <view
          ><text class="caption">最长运行时间</text
          ><view class="switcher"
            ><button
              v-for="x in times"
              :key="x[0]"
              :class="['grid-term-' + x[0], { picked: draft.seconds === x[0] }]"
              @click="draft.seconds = x[0]"
            >
              {{ x[1] }}
            </button></view
          ></view
        >
        <button class="line grid-guard" :aria-expanded="guards" @click="toggle">
          <text>触价停止 <text class="muted small">选填</text></text
          ><text class="muted">{{ guards ? '收起 ⌃' : '设置 ›' }}</text>
        </button>
        <view v-if="guards" class="pile">
          <view class="fields">
            <view
              ><text class="caption">下界停止价</text
              ><input
                class="grid-stop-price"
                v-model="draft.stop"
                type="digit"
                maxlength="13"
                placeholder="低于区间及现价"
            /></view>
            <view
              ><text class="caption">上界停止价</text
              ><input
                class="grid-take-price"
                v-model="draft.take"
                type="digit"
                maxlength="13"
                placeholder="高于区间及现价"
            /></view>
          </view>
          <text class="small muted">参考价触线后停止并撤单。保留已成交资产，不自动卖出。</text></view
        >
        <view class="well pile">
          <template v-if="layout">
            <view class="line initial-split"
              ><text class="bid strong">{{ layout.pivot }} 笔买单</text
              ><text class="muted">{{ method[draft.spacing] }} · {{ form.grids }} 格</text
              ><text class="ask strong">{{ form.grids - layout.pivot }} 笔卖单</text></view
            >
            <view class="ladder"><view v-for="c in layout.cells" :key="c.cell" :class="c.first" /></view>
            <view class="line"
              ><text>首批冻结 USDT</text
              ><text :class="['strong', { ask: shortCash }]">{{ layout.quote }}</text></view
            >
            <view class="line"
              ><text>首批冻结 {{ draft.symbol }}</text
              ><text :class="['strong', { ask: shortBase }]">{{ layout.base }}</text></view
            >
          </template>
          <text v-else class="muted small">{{ hint }}</text>
          <view class="line small muted"
            ><text>现货可用</text
            ><text
              >{{ available('USDT') }} USDT · {{ available(draft.symbol) }} {{ draft.symbol }}</text
            ></view
          >
        </view>
        <view v-if="shortBase || shortCash" class="line small ask"
          ><text>首批挂单余额不足</text
          ><button
            class="text-btn"
            @click="
              livePage('funds', { mode: 'transfer', asset: shortCash ? 'USDT' : draft.symbol, to: 'spot' })
            "
          >
            划转 ›
          </button></view
        >
        <button
          class="btn primary grid-preview"
          :disabled="!layout || busy || frozen || shortBase || shortCash"
          @click="preview"
        >
          {{ frozen ? '账户已冻结' : '预览网格' }}
        </button>
        <text class="small muted"
          >每格买卖各成交一次为一轮。下方挂买单，上方挂卖单，首批仅挂单。币价下跌可能产生持币亏损。</text
        >
      </template>
      <template v-else-if="!pending && !selected">
        <view v-if="!items.length" class="blank"
          ><text>{{ loading ? '正在查询…' : tab === 'open' ? '暂无运行中的网格' : '暂无历史网格' }}</text
          ><button class="text-btn" @click="navigate('new')">新建网格 ›</button></view
        >
        <view v-for="p in items" :key="p.id" class="record pile grid-item" @click="open(p.id)">
          <view class="line"
            ><text class="strong">{{ p.spec.symbol }}/USDT · {{ method[p.spec.spacing] }}</text
            ><text :class="active(p) ? 'bid' : 'muted'">{{ states[p.state] }} ›</text></view
          >
          <view class="line small"
            ><text>{{ p.spec.lower }} – {{ p.spec.upper }} USDT</text
            ><text>{{ p.spec.grids }} 格 · {{ p.open }} 笔在挂</text></view
          >
          <view class="line small muted"
            ><text>{{ beijing(p.createdMs) }}</text
            ><text>已配对 {{ p.completed }} 轮</text></view
          >
        </view>
      </template>
      <text v-else-if="!pending && !plan" class="small muted">{{
        loading ? '正在读取网格…' : '暂时无法读取计划'
      }}</text>
      <template v-else-if="!pending && plan">
        <view class="line"
          ><view class="coin-line"
            ><Coin :code="rule.symbol" /><text class="strong">{{ rule.symbol }}/USDT</text></view
          >
          <text :class="['strong', 'grid-status', active(plan) ? 'bid' : 'muted']">{{
            states[plan.state]
          }}</text></view
        >
        <view class="line small"
          ><text>{{ rule.lower }} – {{ rule.upper }} USDT</text
          ><text>{{ method[rule.spacing] }} · {{ rule.grids }} 格</text></view
        >
        <view class="well pile grid-total">
          <view class="line"
            ><text class="strong">已配对 {{ plan.completed }} / {{ rule.grids * rule.rounds }} 轮</text
            ><text>{{ plan.open }} 笔在挂</text></view
          >
          <view class="progress"
            ><view :style="{ width: (plan.completed * 100) / (rule.grids * rule.rounds) + '%' }"
          /></view>
          <view class="numbers head"><text>资产变动</text><text>配对部分</text><text>全部成交</text></view>
          <view
            v-for="k in ['quote', 'base', 'bnbFee']"
            :key="k"
            class="numbers"
            v-show="k !== 'bnbFee' || plan.totals.net.bnbFee !== '0'"
            ><text>{{ k === 'quote' ? 'USDT' : k === 'base' ? rule.symbol : '另付 BNB' }}</text>
            <text>{{ plan.totals.paired[k] }}</text
            ><text>{{ plan.totals.net[k] }}</text></view
          >
          <text class="tiny muted"
            >按实际成交扣除原币手续费，BNB 抵扣另列。未折算持币涨跌、XLAN 权益和 VIP 返费。</text
          >
        </view>
        <view class="line small"
          ><text>当前冻结</text
          ><text>{{ plan.heldQuote }} USDT · {{ plan.heldBase }} {{ rule.symbol }}</text></view
        >
        <text v-if="plan.reason" class="warning"
          >{{ plan.reason }}{{ plan.hit ? ' · ' + plan.hit.price + ' USDT' : '' }} · 撤单
          {{ plan.cancelled }} 笔</text
        >
        <view class="line small muted"
          ><text>{{ plan.endedMs ? '结束' : '到期' }}时间</text
          ><text>{{ beijing(plan.endedMs || plan.expiresMs) }}</text></view
        >
        <view class="commands"
          ><button class="btn outline grid-help" @click="contactReceipt({ type: 'spot_grid', id: plan.id })">
            咨询客服
          </button>
          <button v-if="active(plan)" class="btn outline grid-stop" @click="change = plan">停止网格</button>
          <button v-else class="btn outline grid-clone" @click="copyPlan">按参数新建</button></view
        >
        <button class="line small muted grid-meta" @click="more = !more">
          <text>创建参数与编号</text><text>{{ more ? '收起 ⌃' : '展开 ›' }}</text>
        </button>
        <view v-if="more" class="well pile small">
          <text selectable>计划 {{ plan.id }}</text
          ><text>创建 {{ beijing(plan.createdMs) }}</text>
          <text>参考价 {{ plan.terms.mark }} · 每格 {{ rule.rounds }} 轮</text>
          <text>{{ feeRatesText(plan.terms.fees) }} · 版本 {{ plan.terms.fees.revision }}</text>
          <text>下界停止 {{ rule.stop || '—' }} · 上界停止 {{ rule.take || '—' }}</text>
          <text v-if="plan.hit">触及 {{ plan.hit.price }} · {{ beijing(plan.hit.atMs) }}</text>
        </view>
        <view class="switcher"
          ><button :class="{ picked: !history }" @click="history = false">各格进度</button>
          <button class="grid-history" :class="{ picked: history }" @click="history = true">
            全部委托 ({{ plan.orders }})
          </button></view
        >
        <template v-if="!history">
          <view class="numbers head"><text>格 / 方向</text><text>限价 USDT</text><text>待成交量</text></view>
          <button v-for="h in plan.heads" :key="h.order" class="numbers grid-head" @click="child = h.order">
            <text :class="h.side === 'buy' ? 'bid' : 'ask'"
              >{{ h.cell }} · {{ h.side === 'buy' ? '买入' : '卖出' }}</text
            >
            <text>{{ h.price }}</text
            ><text
              >{{
                h.state === 'open' ? h.remaining : h.renew && active(plan) ? '等待补单' : orderState[h.state]
              }}
              ›</text
            >
          </button>
        </template>
        <view
          v-for="e in history ? items : []"
          :key="e.order"
          class="pile record grid-child"
          @click="child = e.order"
        >
          <view class="line"
            ><text class="strong" :class="e.side === 'buy' ? 'bid' : 'ask'"
              >第 {{ e.cell }} 格 · {{ e.side === 'buy' ? '买入' : '卖出' }} {{ e.price }}</text
            ><text>{{ orderState[e.state] }} ›</text></view
          >
          <view class="line small"
            ><text>成交 {{ e.filled }} / {{ e.quantity }}</text
            ><text>{{ e.cash }} USDT</text></view
          >
          <view class="line small muted"
            ><text>{{ beijing(e.atMs) }}</text
            ><text
              >手续费 {{ e.fee }} {{ e.side === 'buy' ? rule.symbol : 'USDT'
              }}{{ e.bnbFee !== '0' ? ' + ' + e.bnbFee + ' BNB' : '' }}</text
            ></view
          >
        </view>
      </template>
      <view class="line" v-if="!pending && tab !== 'new' && (!selected || history || error)">
        <button class="text-btn" :disabled="!trail.length || loading" @click="back">上一页</button>
        <button class="text-btn" :disabled="loading" @click="read()">刷新</button>
        <button class="text-btn" :disabled="!next || loading" @click="forward">下一页</button></view
      >
    </view>
    <Sheet v-if="child" title="委托回报" @close="child = ''"><OrderFills :order-id="child" /></Sheet>
    <Sheet v-if="change" title="停止现货网格" @close="close"
      ><view class="pile"
        ><text class="strong">{{ change.spec.symbol }}/USDT · {{ change.spec.grids }} 格</text>
        <text>将撤回计划中所有尚未成交的挂单，停止后续补单。已成交的资产保留在现货账户。</text>
        <text class="small muted">目前约 {{ change.open }} 笔，实际撤销数量以确认时为准。</text>
        <button class="btn primary grid-end" @click="control" :disabled="busy">确认停止并撤单</button></view
      ></Sheet
    >
    <Sheet v-if="review" title="确认现货网格" @close="close"
      ><view class="pile grid-sheet">
        <view class="line strong"
          ><text>{{ form.symbol }}/USDT · {{ method[form.spacing] }}</text
          ><text>{{ form.grids }} 格 × {{ form.rounds }} 轮</text></view
        >
        <view class="line"
          ><text>区间 USDT</text><text>{{ form.lower }} – {{ form.upper }}</text></view
        >
        <view class="line"
          ><text>最长运行</text><text>{{ duration(form.seconds) }}</text></view
        >
        <view class="line" v-if="form.stop || form.take"
          ><text>停止价（下界 / 上界）</text
          ><text>{{ form.stop || '—' }} / {{ form.take || '—' }}</text></view
        >
        <view class="line"
          ><text>首批冻结</text><text>{{ proof.quote }} USDT · {{ proof.base }} {{ form.symbol }}</text></view
        >
        <view class="line small"
          ><text>每格买入 / 卖出量</text
          ><text>{{ proof.buyQty }} / {{ proof.sellQty }} {{ form.symbol }}</text></view
        >
        <view class="line small"
          ><text>费率</text><text>{{ feeRatesText(review.terms.fees) }}</text></view
        >
        <view class="well grid-prices">
          <view class="levels head"
            ><text>首单</text><text>买价</text><text>卖价</text><text>净价差</text></view
          >
          <view v-for="c in proof.cells" :key="c.cell" class="levels"
            ><text :class="c.first === 'buy' ? 'bid' : 'ask'"
              >{{ c.cell }} {{ c.first === 'buy' ? '买' : '卖' }}</text
            ><text>{{ c.bid }}</text
            ><text>{{ c.ask }}</text
            ><text>{{ c.spread }}</text></view
          >
        </view>
        <text class="tiny muted"
          >净价差按一轮限价和较高费率估算，单位 USDT。买入量已为手续费按步长向上取整，余币留在现货。</text
        >
        <text class="warning"
          >首单仅挂单，整笔成交后反向补限价单，补单可能立即成交。触发保护、参考行情过期或补单受阻将停止并撤单。停止时不自动卖币，持币可能亏损。</text
        >
        <button class="consent grid-agree" :aria-pressed="agreed" @click="agreed = !agreed">
          <text :class="['tick', { checked: agreed }]">{{ agreed ? '✓' : '' }}</text
          ><text>我同意按以上价格和规则自动交易</text>
        </button>
        <button
          class="btn primary grid-confirm"
          :disabled="busy || !agreed || !seconds || frozen"
          @click="submit"
        >
          {{ seconds ? '确认创建（' + seconds + 's）' : '已过期，请重新预览' }}
        </button>
      </view></Sheet
    >
  </view>
</template>
<script setup>
import { ref, reactive, computed, watch, onBeforeUnmount } from 'vue'
import Decimal from 'decimal.js'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
import OrderFills from '../chart/OrderFills.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import {
  token,
  profile,
  request,
  refresh,
  command,
  rememberCommand,
  forgetCommand,
  livePage,
  contactReceipt,
  platformApiOrigin
} from '../../services/platform.js'
import { beijing } from '../../utils/tradeCooling.js'

import { duration, uid, stepFor, symbols } from '../../utils/twap.js'
import { feeRatesText } from '../../utils/tradeFees.js'
import {
  states,
  method,
  orderState,
  canonical,
  calculate,
  validQuote,
  validList,
  validDetail,
  validPending,
  validReply,
  quoteBody
} from '../../utils/spotGrid.js'
const props = defineProps({ owner: String, symbol: String, reference: String, section: String })
const { owner } = props,
  session = token.value,
  visible = useChartVisibility()
let live = true,
  generation = 0,
  timer,
  deadline = 0
const current = () => live && token.value === session && profile.value?.user?.id === owner
const root = '/orders/grid',
  slot = 'exchange.grid.v1.' + platformApiOrigin + '.' + owner
const tabs = { new: '新建', open: '进行中', history: '历史' }

const selected = ref(uid(props.reference) ? props.reference : '')
const tab = ref(selected.value ? 'detail' : props.section === 'open' ? 'open' : 'new')
const active = (p) => p?.state === 'active'
const more = ref(false),
  history = ref(false),
  guards = ref(false)
const child = ref(''),
  busy = ref(false),
  problem = ref(''),
  note = ref(''),
  pending = ref(null),
  agreed = ref(false),
  review = ref(null),
  change = ref(null),
  seconds = ref(0)

const mark = ref(''),
  fees = ref(null)
const frozen = computed(() => !!profile.value?.user?.frozen)
const draft = reactive({
  symbol: symbols.includes(props.symbol) ? props.symbol : 'BTC',
  spacing: 'arithmetic',
  lower: '',
  upper: '',
  quantity: '',
  grids: '4',
  rounds: '5',
  seconds: 86400,
  stop: '',
  take: ''
})
const times = computed(() => [
  ...(profile.value?.sandbox ? [[30, '30 秒']] : []),
  [300, '5 分'],
  [3600, '1 小时'],
  [86400, '1 天'],
  [604800, '7 天'],
  [2592000, '30 天']
])
function toggle() {
  guards.value = !guards.value
  if (!guards.value) draft.stop = draft.take = ''
}
function choose(symbol) {
  if (draft.symbol === symbol) return
  draft.symbol = symbol
  draft.lower = draft.upper = draft.stop = draft.take = draft.quantity = ''
  problem.value = note.value = ''
}
function around(n) {
  if (!mark.value) return
  const m = new Decimal(mark.value)
  draft.lower = m
    .times(100 - n)
    .floor()
    .div(100)
    .toFixed()
  draft.upper = m
    .times(100 + n)
    .ceil()
    .div(100)
    .toFixed()
}
const step = computed(() => stepFor('spot', draft.symbol))
const form = computed(() => ({
  ...draft,
  lower: canonical(draft.lower),
  upper: canonical(draft.upper),
  quantity: canonical(draft.quantity),
  grids: /^\d+$/.test(draft.grids) ? Number(draft.grids) : 0,
  rounds: /^\d+$/.test(draft.rounds) ? Number(draft.rounds) : 0,
  stop: draft.stop ? canonical(draft.stop) : null,
  take: draft.take ? canonical(draft.take) : null
}))
const computedLayout = computed(() => {
  if (!form.value.quantity || !form.value.lower || !form.value.upper)
    return { message: '输入价格区间和每格数量，查看首批买卖单及冻结金额。' }
  try {
    return { value: calculate(form.value, mark.value, fees.value) }
  } catch (e) {
    return { message: e.message }
  }
})
const layout = computed(() => computedLayout.value.value)
const hint = computed(() => computedLayout.value.message)
const proof = computed(() => review.value?.terms.layout)
function available(asset) {
  return profile.value?.wallets?.find((r) => r.asset === asset && r.wallet === 'spot')?.free || '0'
}
const shortBase = computed(() => layout.value && new Decimal(available(draft.symbol)).lt(layout.value.base))
const shortCash = computed(() => layout.value && new Decimal(available('USDT')).lt(layout.value.quote))
const scope = computed(() => {
  if (!current() || !visible.value || tab.value === 'new') return ''
  return selected.value
    ? root + '/events?id=' + encodeURIComponent(selected.value)
    : root + '?active=' + (tab.value === 'open')
})
const {
  page,
  items,
  next,
  trail,
  read,
  forward,
  back,
  busy: loading,
  error
} = useExitPages(scope, {
  token,
  request,
  validate: (v) =>
    selected.value ? validDetail(v, owner, selected.value) : validList(v, owner, tab.value === 'open'),
  interval: (v) => (selected.value ? (active(v?.plan) ? 3000 : 0) : tab.value === 'open' ? 5000 : 0)
})
const plan = computed(() => (selected.value ? page.value?.plan : null))
const rule = computed(() => plan.value?.spec)
function copyPlan() {
  const s = rule.value
  if (!s || busy.value) return
  Object.assign(draft, s, {
    grids: String(s.grids),
    rounds: String(s.rounds),
    stop: s.stop || '',
    take: s.take || ''
  })
  guards.value = !!(s.stop || s.take)
  navigate('new')
}
function close(force = false) {
  if (busy.value && force !== true) return
  review.value = change.value = null
  agreed.value = false
  child.value = ''
}
function navigate(k) {
  if (busy.value) return
  close()
  problem.value = note.value = ''
  selected.value = ''
  history.value = more.value = false
  tab.value = k
}
function open(id) {
  if (!current() || !uid(id)) return
  close(true)
  selected.value = id
  history.value = more.value = false
  tab.value = 'detail'
  problem.value = note.value = ''
}

async function loadPrice() {
  const symbol = draft.symbol,
    v = ++generation
  if (!current() || !visible.value || tab.value !== 'new') return
  try {
    const r = await request('/market?venue=spot&symbol=' + symbol)
    if (!current() || generation !== v) return
    mark.value = r.mark?.fresh ? canonical(r.mark.price) : ''
    fees.value = r.rules?.feeSchedule
  } catch {
    if (generation === v) mark.value = ''
  }
}
watch(
  [() => draft.symbol, tab, visible],
  () => {
    mark.value = ''
    fees.value = null
    loadPrice()
  },
  { immediate: true }
)
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
async function preview() {
  if (
    !current() ||
    busy.value ||
    !layout.value ||
    frozen.value ||
    pending.value ||
    shortCash.value ||
    shortBase.value
  )
    return
  busy.value = true
  problem.value = note.value = ''
  const s = form.value,
    at = Date.now()
  try {
    const q = await request(root + '/preview', 'POST', s)
    if (!current() || !visible.value || s !== form.value || tab.value !== 'new') return
    if (!validQuote(q, owner, s)) throw Error('预览与输入不符，请重新核对')
    deadline = at + q.terms.expiresMs - q.serverMs
    tick()
    agreed.value = false
    review.value = q
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
function submit() {
  if (!review.value || Date.now() >= deadline || !agreed.value || frozen.value) return
  send(quoteBody(review.value))
}

function control() {
  if (change.value) send({ kind: 'grid_stop', id: change.value.id })
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机的待核对记录异常，请核对现货网格历史')
  return p
}
function release(p) {
  if (uni.getStorageSync(slot)?.nonce === p.nonce) uni.removeStorageSync(slot)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
async function posted(p, r) {
  if (!current()) return
  if (!validReply(r, p)) throw Error('回执与申请不符，请核对原申请')
  release(p)
  close(true)
  const same = selected.value === r.id
  open(r.id)
  if (same) await read()
  await refresh(false).catch(() => {})
}
async function send(body) {
  if (!current() || busy.value || !visible.value) return
  let p,
    sent = false
  busy.value = true
  problem.value = note.value = ''
  try {
    const old = stored()
    if (old) {
      pending.value = old
      close(true)
      return
    }
    p = { ...rememberCommand(body), body, owner }
    uni.setStorageSync(slot, p)
    if (stored()?.nonce !== p.nonce) throw Error('无法保存请求编号，未提交')
    sent = true
    await posted(p, await command(body, p.nonce))
  } catch (e) {
    if (!current()) return
    close(true)
    if (p && sent && (!e.status || e.commandNonce || e.status >= 500 || [401, 408, 409].includes(e.status)))
      pending.value = p
    else if (p) release(p)
    problem.value = e.message
    read()
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const p = pending.value
  if (!p || busy.value || !current()) return
  busy.value = true
  problem.value = ''
  try {
    const r = await request(root + '/resolve', 'POST', p.body, p.nonce)
    if (!current()) return
    if (r.owner !== owner || r.operation !== p.nonce) throw Error('请回到提交时的账户核对')
    if (r.status === 'posted') await posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原请求未提交，已作废。'
      read()
    } else throw Error('请重新核对原请求')
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
watch(
  visible,
  (on) => {
    clearInterval(timer)
    if (!on) {
      close(true)
      return
    }
    if (!current()) return
    try {
      pending.value = stored()
    } catch (e) {
      problem.value = e.message
    }
    let count = 0
    timer = setInterval(() => {
      tick()
      if (++count % 15 === 0 && !review.value && tab.value === 'new') loadPrice()
    }, 1000)
  },
  { immediate: true }
)
registerChartBack(() => {
  if (review.value || change.value || child.value) {
    close()
    return true
  }
  if (selected.value && !props.reference) {
    navigate(active(plan.value) ? 'open' : 'history')
    return true
  }
  return false
})
onBeforeUnmount(() => {
  live = false
  clearInterval(timer)
  generation++
})
</script>
<style scoped>
.grid-screen,
.grid-sheet {
  font-variant-numeric: tabular-nums;
  font-size: 14px;
  line-height: 1.44;
  overflow-wrap: anywhere;
}
.pile {
  display: flex;
  flex-direction: column;
  box-sizing: border-box;
  min-width: 0;
  gap: 11px;
  width: 100%;
}
.grid-nav,
.coin-line,
.line,
.tools,
.consent,
.commands,
.switcher,
.ladder {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.grid-nav {
  gap: 18px;
  border-bottom: 1px solid var(--line);
}
.grid-tab {
  position: relative;
  font-weight: 600;
  color: var(--muted);
  font-size: 14px;
  padding: 1px 0 10px;
  line-height: 1.45;
}
.grid-tab.picked {
  color: #202632;
  background: transparent;
}
.grid-tab.picked:after {
  content: '';
  position: absolute;
  bottom: -1px;
  left: 18%;
  right: 18%;
  height: 3px;
  background: #efb909;
}
.line {
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 3px 6px;
  width: 100%;
}
.line > * {
  min-width: 0;
  overflow-wrap: anywhere;
}
.line > *:last-child {
  text-align: right;
  margin-left: auto;
}
.coin-line {
  font-size: 16px;
  gap: 6px;
}
.switcher,
.well {
  background: #f5f6f8;
  border-radius: 6px;
}
.switcher {
  padding: 3px;
  gap: 2px;
}
.switcher button {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: 1 1 0;
  min-width: 0;
  height: 32px;
  padding: 0;
  border-radius: 5px;
  color: #666f7a;
  font-size: 13px;
  font-weight: 600;
  white-space: nowrap;
}
.switcher button.picked {
  background: white;
  color: #1a2028;
  box-shadow: 0 1px 4px #1c263015;
}
.tools {
  gap: 5px;
}
.tools button {
  color: #58616c;
  font-size: 12px;
  padding: 4px 8px;
  background: #f3f4f6;
  border-radius: 4px;
}
.grid-market,
.caption {
  color: #647182;
  font-size: 12px;
}
.caption {
  display: block;
  margin-bottom: 5px;
}
.grid-market .strong {
  color: #222a35;
}
.fields {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  align-items: end;
  gap: 9px;
}
.fields.range {
  grid-template-columns: minmax(0, 1fr) 10px minmax(0, 1fr);
  align-items: center;
  margin-top: -4px;
}
.fields input {
  display: block;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  height: 39px;
  border-radius: 6px;
  border: 1px solid #dfe3e8;
  padding: 0 9px;
  font-size: 15px;
  font-weight: 550;
  color: #191f28;
}
.fields input:focus-within {
  border-color: #e8b408;
}
.grid-guard,
.grid-meta {
  padding: 2px 0;
  font-size: 13px;
  font-weight: 550;
}
.well {
  padding: 10px;
  gap: 7px;
  font-size: 13px;
}
.initial-split > *:last-child {
  margin-left: 0;
}
.grid-screen > .pile {
  gap: 9px;
}
.ladder {
  gap: 3px;
}
.ladder > view {
  height: 6px;
  flex: 1;
  min-width: 1px;
  border-radius: 1px;
}
.ladder .buy,
.progress > view {
  background: #19a787;
}
.ladder .sell {
  background: #eb6275;
}
.bid {
  color: #007d65;
}
.ask,
.error-wrap {
  color: #c2364d;
}
.warning {
  font-size: 12px;
  background: #fff9ea;
  color: #774708;
  padding: 9px 11px;
  border-radius: 6px;
  line-height: 1.55;
}
.error-wrap {
  font-size: 13px;
}
.grid-preview,
.grid-confirm,
.grid-end {
  width: 100%;
  flex: none;
}
.commands button {
  flex: 1;
  font-size: 13px;
  height: 36px;
  min-width: 0;
}
.commands .grid-stop {
  color: #bd354f;
  border-color: #edccd1;
}
.blank {
  padding: 26px 0;
  display: flex;
  align-items: center;
  flex-direction: column;
  color: #6a7280;
  gap: 14px;
}
.record {
  gap: 7px;
  border-bottom: 1px solid var(--line);
  padding: 3px 0 11px;
}
.progress {
  height: 4px;
  background: #e4e7eb;
  border-radius: 2px;
  overflow: hidden;
}
.progress > view {
  height: 100%;
}
.numbers,
.levels {
  display: grid;
  grid-template-columns: minmax(0, 0.84fr) repeat(2, minmax(0, 1fr));
  align-items: center;
  font-size: 13px;
  gap: 5px;
  text-align: right;
  width: 100%;
  line-height: 1.45;
}
.levels {
  grid-template-columns: 0.65fr 1fr 1fr 1fr;
  font-size: 12px;
  padding: 4px 0;
}
.numbers text,
.levels text {
  overflow-wrap: anywhere;
  min-width: 0;
}
.numbers text:first-child,
.levels text:first-child {
  text-align: left;
}
.grid-head {
  margin-top: -10px;
  border-bottom: 1px solid var(--line);
  padding: 9px 0;
}
.head {
  color: #6a7280;
  font-size: 12px;
}
.grid-sheet {
  gap: 10px;
}
.grid-prices {
  padding: 6px 9px;
}
.consent {
  text-align: left;
  font-size: 13px;
  padding: 4px 0;
  white-space: normal;
}
.tick {
  width: 17px;
  height: 17px;
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
  box-sizing: border-box;
  border: 1px solid #bcc4ce;
  border-radius: 4px;
}
.tick.checked {
  background: #ffca20;
  border-color: #ffca20;
  color: #181a20;
}
@media (max-width: 355px) {
  .switcher button,
  .numbers,
  .grid-screen .small {
    font-size: 12px;
  }
  .tools button {
    padding: 4px 6px;
  }
  .levels,
  .switcher button.grid-term-3600,
  .switcher button.grid-term-30 {
    font-size: 11px;
  }
  .grid-sheet {
    font-size: 13px;
  }
}
</style>
