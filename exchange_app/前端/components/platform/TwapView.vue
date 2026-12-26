<template>
  <view class="twap">
    <view class="panel pad tw-block">
      <view class="tw-nav">
        <button
          v-for="(name, k) in tabs"
          :key="k"
          :class="['tw-tab', 'tw-tab-' + k, { chosen: tab === k }]"
          :disabled="busy"
          @click="navigate(k)"
        >
          {{ name }}
        </button>
        <button v-if="selected" class="tw-tab chosen" disabled>详情</button>
      </view>
      <view v-if="pending" class="tw-hint">
        <text class="strong">上一笔操作的结果待核对</text>
        <text>已提交的操作会取回原回执，尚未提交的请求将作废。</text>
        <button class="btn primary tw-resolve" :disabled="busy" @click="resolve">核对原申请</button>
      </view>
      <template v-else-if="tab === 'new'">
        <view v-if="lot" class="tw-hint">
          <text class="strong"
            >{{ lot.symbol }}/USDT · 只减仓 · {{ lot.side === 'long' ? '平多' : '平空' }}</text
          >
          <text>原仓数量 {{ lot.quantity }} {{ lot.symbol }} · 下单前核对可平量</text>
          <text class="tiny muted wrap" selectable>{{ lot.contract }}</text>
        </view>
        <template v-else-if="!contract">
          <view class="seg"
            ><button
              v-for="(n, m) in markets"
              :key="m"
              :class="['tw-market-' + m, { chosen: draft.market === m }]"
              @click="chooseMarket(m)"
            >
              {{ n }}
            </button></view
          >
          <view class="seg coins"
            ><button
              v-for="s in symbols"
              :key="s"
              :class="['tw-coin-' + s, { chosen: draft.symbol === s }]"
              @click="draft.symbol = s"
            >
              {{ s }}
            </button></view
          >
        </template>
        <view class="tw-row"
          ><view class="tw-coin"
            ><Coin :code="draft.symbol" /><text class="strong">{{ draft.symbol }}/USDT</text></view
          >
          <button class="tw-mark" :disabled="!mark" @click="price = limitFromMark(mark, draft.side)">
            <text>{{ draft.market === 'futures' ? '标记' : '参考' }}价 </text
            ><text class="strong">{{ mark || '—' }}</text
            ><text v-if="mark"> ↙</text>
          </button></view
        >
        <view v-if="!contract" class="seg sides">
          <button
            v-for="v in ['buy', 'sell']"
            :key="v"
            :class="[v, 'tw-side-' + v, { chosen: draft.side === v }]"
            @click="draft.side = v"
          >
            {{ label({ ...draft, side: v }) }}
          </button>
        </view>
        <view v-if="draft.market === 'futures' && !contract" class="seg"
          ><button
            v-for="n in [1, 2, 3, 5, 10]"
            :key="n"
            :class="['tw-lev-' + n, { chosen: draft.leverage === n }]"
            @click="draft.leverage = n"
          >
            {{ n }}×
          </button></view
        >
        <view class="tw-pair">
          <label
            >{{ draft.side === 'buy' ? '最高买价' : '最低卖价' }} (USDT)<input
              class="tw-price"
              v-model="price"
              type="digit"
              maxlength="18"
              placeholder="限价"
          /></label>
          <label
            >总量 ({{ draft.symbol }})<input
              class="tw-qty"
              type="digit"
              maxlength="20"
              v-model="qty"
              placeholder="输入数量"
          /></label>
        </view>
        <view class="tw-row small muted"
          ><text>{{ contract ? '原仓' : '可用' }} {{ available }}</text
          ><text>步长 {{ step }}</text></view
        >
        <text class="small strong">每期间隔</text>
        <view class="seg interval"
          ><button
            v-for="sec in intervals"
            :key="sec"
            :class="['tw-sec-' + sec, { chosen: draft.interval === sec }]"
            @click="draft.interval = sec"
          >
            {{ sec < 60 ? sec + ' 秒' : sec / 60 + ' 分' }}
          </button></view
        >
        <view class="tw-pair">
          <label
            >期数<input class="tw-parts" type="number" v-model="parts" maxlength="4" placeholder="2 – 1440"
          /></label>
          <label
            >延迟开始 (分钟)<input
              class="tw-delay"
              type="number"
              maxlength="5"
              v-model="delay"
              placeholder="0 即立即执行"
          /></label>
        </view>
        <view class="tw-runway">
          <view class="tw-row"
            ><text>总时长 {{ duration((+parts || 0) * draft.interval) }}</text
            ><text class="muted">{{ +delay > 0 ? duration(+delay * 60) + '后' : '确认后' }}开始</text></view
          >
          <view class="bars"><view v-for="i in barCount" :key="i" class="bar" :class="draft.side" /></view>
          <view class="tw-row"
            ><text>基础每期</text><text class="strong">{{ range }}</text></view
          >
          <view v-if="stats" class="tw-row"
            ><text>按限价折合</text><text class="strong">{{ stats.notional }} USDT</text></view
          >
          <text v-else class="muted">{{ hint }}</text>
        </view>
        <button class="tw-option tw-carry" :aria-pressed="draft.carry" @click="draft.carry = !draft.carry">
          <text>未成交数量顺延到下期</text
          ><view class="toggle" :class="{ enabled: draft.carry }"><view class="knob" /></view>
        </button>
        <button
          v-if="draft.market === 'margin'"
          class="tw-option tw-repay"
          :aria-pressed="draft.autoRepay"
          @click="draft.autoRepay = !draft.autoRepay"
        >
          <text>成交所得自动还款</text
          ><view class="toggle" :class="{ enabled: draft.autoRepay }"><view class="knob" /></view>
        </button>
        <text v-if="draft.market === 'margin'" class="muted tiny">仅使用逐仓可用余额，不会自动借入。</text>
        <button v-if="cooled" class="text-btn tw-cooled" @click="livePage('cooling', { mode: 'futures' })">
          合约开仓冷静期生效中 ›
        </button>
        <button
          class="btn wide tw-preview"
          :class="draft.side"
          :disabled="!stats || busy || frozen || cooled || (!!contract && !lot)"
          @click="preview"
        >
          预览{{ label(form) }}计划
        </button>
        <text class="muted tiny"
          >按期发出限价 IOC 子单，未成交部分即时撤回。订单需要对手盘，实际成交均价和成交数量以回报为准。</text
        >
      </template>
      <template v-else-if="!selected">
        <view class="seg"
          ><button
            v-for="(name, k) in filters"
            :key="k"
            :class="['tw-filter-' + k, { chosen: filter === k }]"
            @click="filter = k"
          >
            {{ name }}
          </button></view
        >
        <view class="tw-row"
          ><text class="small muted">{{ tab === 'open' ? '执行中和暂停的计划' : '已完成或结束的计划' }}</text
          ><button class="text-btn" @click="read()">刷新</button></view
        >
        <button v-for="p in items" :key="p.id" class="tw-plan" @click="open(p.id)">
          <view class="tw-row"
            ><text class="strong">{{ p.terms.spec.symbol }}/USDT · {{ markets[p.terms.spec.market] }}</text
            ><text :class="active(p) ? 'gold' : 'muted'">{{ states[p.state] }} ›</text></view
          >
          <view class="tw-row"
            ><text :class="p.terms.spec.side === 'buy' ? 'up' : 'down'"
              >{{ label(p.terms.spec) }} · {{ p.terms.spec.price }}</text
            ><text>{{ p.done }} / {{ p.terms.spec.parts }} 期</text></view
          >
          <view class="track"><view :style="{ width: (p.done / p.terms.spec.parts) * 100 + '%' }" /></view>
          <view class="tw-row"
            ><text class="small">已成交 {{ p.filled }} / {{ p.terms.spec.quantity }}</text
            ><text class="tiny muted">{{ beijing(p.createdMs).slice(5) }}</text></view
          >
        </button>
        <text v-if="!items.length" class="tw-empty muted">{{
          loading ? '正在读取…' : '暂无相关分时委托'
        }}</text>
      </template>
      <template v-else-if="plan">
        <view class="tw-row"
          ><view class="tw-coin"
            ><Coin :code="rule.symbol" /><text class="strong">{{ rule.symbol }}/USDT</text></view
          ><text class="tw-state" :class="active(plan) ? 'gold' : 'muted'">{{
            states[plan.state]
          }}</text></view
        >
        <view class="tw-row small"
          ><text>{{ markets[rule.market] }} · {{ label(rule) }} {{ times(rule) }}</text
          ><text>限价 {{ rule.price }} USDT</text></view
        >
        <view class="tw-runway">
          <view class="tw-row"
            ><text class="strong">已执行 {{ plan.done }} / {{ rule.parts }} 期</text
            ><text>{{ duration(rule.interval) }}一期</text></view
          >
          <view class="track"><view :style="{ width: (plan.done / rule.parts) * 100 + '%' }" /></view>
          <view class="tw-row"
            ><text>累计成交 ({{ rule.symbol }})</text
            ><text class="strong tw-filled">{{ plan.filled }} / {{ rule.quantity }}</text></view
          >
          <view class="tw-row"
            ><text>成交均价</text><text>{{ plan.average || '—' }} USDT</text></view
          >
          <view class="tw-row"
            ><text>{{ rule.market === 'futures' ? '成交名义金额' : '成交金额' }}</text
            ><text>{{ plan.amount }} USDT</text></view
          >
          <view class="tw-row" v-if="plan.missed !== '0'"
            ><text>错过未补发</text><text>{{ plan.missed }} {{ rule.symbol }}</text></view
          >
          <view class="tw-row" v-if="active(plan)"
            ><text>下期计划</text><text>{{ plan.scheduled }} {{ rule.symbol }}</text></view
          >
          <view class="tw-row"
            ><text>余量处理</text
            ><text>{{ rule.carry ? '顺延' : '不顺延' }}{{ rule.autoRepay ? ' · 成交还款' : '' }}</text></view
          >
          <text v-if="plan.reason" class="tw-reason muted">{{ plan.reason }}</text>
        </view>
        <view class="tw-row small"
          ><text>创建时间</text><text>{{ beijing(plan.createdMs) }}</text></view
        >
        <view v-if="plan.nextMs" class="tw-row small"
          ><text>{{ plan.state === 'paused' ? '暂停到期' : '下期时间' }}</text
          ><text>{{ beijing(plan.nextMs) }}</text></view
        >
        <text class="tiny muted wrap" selectable>北京时间 · 计划编号 {{ plan.id }}</text>
        <view v-if="active(plan)" class="tw-actions">
          <button
            class="btn outline tw-toggle"
            :disabled="busy || frozen"
            @click="manage(plan.state === 'paused' ? 'resume' : 'pause')"
          >
            {{ plan.state === 'paused' ? '恢复执行' : '暂停执行' }}
          </button>
          <button class="btn outline tw-end" :disabled="busy" @click="manage('cancel')">结束计划</button>
        </view>
        <view class="tw-row"
          ><button class="text-btn tw-help" @click="contactReceipt({ type: 'twap', id: plan.id })">
            凭此计划咨询客服 ›</button
          ><button class="text-btn" @click="read()">刷新</button></view
        >
      </template>
      <text v-else-if="selected && loading" class="muted small">正在读取计划…</text>
      <text v-if="problem || error" role="alert" class="down small wrap">{{ problem || error }}</text>
      <text v-if="note" class="muted small">{{ note }}</text>
    </view>
    <view v-if="plan && !pending" class="panel pad tw-block">
      <view class="tw-row"
        ><text class="strong">执行明细</text><text class="small muted">{{ plan.attempts }} 笔子单</text></view
      >
      <view v-for="e in items" :key="e.seq" class="tw-event">
        <view class="tw-row"
          ><text class="strong">{{
            e.order
              ? '第 ' + e.first + ' 期'
              : actions[e.action] + (e.action === 'missed' ? ' · ' + e.count + ' 期' : '')
          }}</text
          ><text class="muted tiny">{{ beijing(e.atMs) }}</text></view
        >
        <view v-if="e.order" class="tw-row small"
          ><text>已成交 {{ e.filled }} / {{ e.quantity }}</text
          ><text>均价 {{ e.average || '—' }}</text></view
        >
        <text v-if="e.note" class="small muted wrap">{{ e.note }}</text>
        <button v-if="e.order" class="text-btn tw-child" @click="child = e.order">委托回报与手续费 ›</button>
      </view>
      <text v-if="!items.length" class="small muted">首期尚未执行</text>
    </view>
    <view v-if="(trail.length || next) && !pending" class="tw-row panel pad">
      <button class="chip" :disabled="loading || !trail.length" @click="back">上一页</button>
      <text class="small muted">第 {{ trail.length + 1 }} 页</text>
      <button class="chip" :disabled="loading || !next" @click="forward">下一页</button>
    </view>
    <Sheet v-if="child" title="委托回报" @close="child = ''"><OrderFills :order-id="child" /></Sheet>
    <Sheet v-if="review" title="确认分时委托" @close="close">
      <view class="tw-block tw-confirm-body">
        <view class="tw-row"
          ><text class="h3">{{ confirmSpec.symbol }}/USDT</text
          ><text class="strong"
            >{{ markets[confirmSpec.market] }} · {{ label(confirmSpec) }} {{ times(confirmSpec) }}</text
          ></view
        >
        <view class="tw-row"
          ><text>计划数量</text><text>{{ confirmSpec.quantity }} {{ confirmSpec.symbol }}</text></view
        >
        <view class="tw-row"
          ><text>{{ confirmSpec.side === 'buy' ? '最高买价' : '最低卖价' }}</text
          ><text>{{ confirmSpec.price }} USDT</text></view
        >
        <view class="tw-row"
          ><text>基础每期</text><text>{{ sizeLabel(review.terms, confirmSpec.symbol) }}</text></view
        >
        <view class="tw-row"
          ><text>共 {{ confirmSpec.parts }} 期</text
          ><text>每 {{ duration(confirmSpec.interval) }} 一期</text></view
        >
        <view class="tw-row"
          ><text>首期</text
          ><text>{{ confirmSpec.delay ? duration(confirmSpec.delay) + '后' : '确认后立即执行' }}</text></view
        >
        <view class="tw-row"
          ><text>{{ contract ? '需可平数量' : '限价估算所需' }}</text
          ><text>{{ review.terms.funds.required }} {{ review.terms.funds.asset }}</text></view
        >
        <view class="tw-row"
          ><text>吃单费率</text
          ><text
            >{{ review.terms.fees.takerPpm / 10000 }}% · 版本 {{ review.terms.fees.revision }}</text
          ></view
        >
        <view class="tw-hint">
          <text
            >{{
              confirmSpec.carry ? '未成交余量累加到下期，单期可能执行全部余量。' : '本期剩余数量不顺延。'
            }}错过整期不补发。</text
          >
          <text
            >不预占资金或仓位。每期核对可交易条件，余额不足时暂停。自成交时保留原挂单。批量撤单不会停止计划。</text
          >
          <text v-if="confirmSpec.market === 'margin'"
            >不新增借款。{{
              confirmSpec.autoRepay ? '成交所得优先自动偿还对应币种负债。' : '不自动还款。'
            }}</text
          >
          <text v-if="confirmSpec.market === 'futures'"
            >{{
              contract ? '只平指定仓位，不会反向开仓。' : '分期开仓仍有强平风险，开仓冷静期会结束本计划。'
            }}市价全平会结束合约分时计划。</text
          >
        </view>
        <button class="tw-option tw-consent" :aria-pressed="agreed" @click="agreed = !agreed">
          <text class="tick" :class="{ on: agreed }">{{ agreed ? '✓' : '' }}</text
          ><text>我同意按上述规则自动执行子单</text>
        </button>
        <button
          class="btn primary tw-confirm"
          :disabled="busy || !agreed || !seconds || frozen"
          @click="submit()"
        >
          {{ seconds ? '确认创建（' + seconds + 's）' : '已过期，请重新预览' }}
        </button>
      </view>
    </Sheet>
    <Sheet v-if="change" :title="actions[change.action] + '分时委托'" @close="close">
      <view class="tw-block">
        <text class="strong">{{ change.symbol }}/USDT · {{ change.title }}</text>
        <text class="small wrap" selectable>计划 {{ change.id }}</text>
        <text class="small">{{ controlMessage[change.action] }}</text>
        <button class="btn primary tw-approve" :disabled="busy" @click="control">
          确认{{ actions[change.action] }}
        </button>
      </view>
    </Sheet>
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
import { validPosition } from '../../utils/reversals.js'
import {
  markets,
  states,
  actions,
  intervals,
  symbols,
  label,
  duration,
  uid,
  active,
  stepFor,
  limitFromMark,
  portions,
  validQuote,
  validList,
  validEvents,
  validPending,
  validReply,
  quoteBody
} from '../../utils/twap.js'
const props = defineProps({
  owner: String,
  initial: String,
  symbol: String,
  reference: String,
  section: String,
  side: String
})
const { owner } = props,
  session = token.value,
  visible = useChartVisibility()
let live = true,
  generation = 0,
  timer,
  deadline = 0
const current = () => live && token.value === session && profile.value?.user?.id === owner
const root = '/orders/twap',
  slot = 'exchange.twap.v1.' + platformApiOrigin + '.' + owner
const tabs = { new: '新建', open: '进行中', history: '历史' }
const filters = { all: '全部', ...markets }
const contract = props.section === 'close' ? props.reference : ''
const selected = ref(!contract && uid(props.reference) ? props.reference : '')
const tab = ref(selected.value ? 'detail' : props.section === 'open' ? 'open' : 'new'),
  filter = ref('all')
const child = ref(''),
  busy = ref(false),
  problem = ref(''),
  note = ref(''),
  pending = ref(null),
  agreed = ref(false),
  review = ref(null),
  change = ref(null),
  seconds = ref(0)
const controlMessage = {
  cancel: '结束后不再提交新的子单。已成交的订单保留，不能撤回。',
  pause: '暂停后不会继续提交。7 天内可恢复，超过期限将自动结束。',
  resume: '恢复后从待执行期继续，已到期的下一笔会立即尝试执行，价格和费率沿用原计划。'
}
const draft = reactive({
  market: contract ? 'futures' : Object.hasOwn(markets, props.initial) ? props.initial : 'spot',
  symbol: symbols.includes(props.symbol) ? props.symbol : 'BTC',
  side: props.side === 'sell' ? 'sell' : 'buy',
  leverage: 1,
  interval: 60,
  carry: true,
  autoRepay: false
})
const price = ref(''),
  qty = ref(''),
  delay = ref('0'),
  parts = ref('5'),
  lot = ref(null),
  mark = ref('')
const frozen = computed(() => !!profile.value?.user?.frozen)
const cooled = computed(() => draft.market === 'futures' && !contract && !!profile.value?.cooling?.futures)
const step = computed(() => stepFor(draft.market, draft.symbol))
const available = computed(() => {
  if (contract) return lot.value ? lot.value.quantity + ' ' + lot.value.symbol : '—'
  const wallet = draft.market === 'margin' ? 'margin:' + draft.symbol : draft.market
  const asset = wallet === 'futures' || draft.side === 'buy' ? 'USDT' : draft.symbol
  const n = profile.value?.wallets?.find((r) => r.wallet === wallet && r.asset === asset)?.free
  return (n || '0') + ' ' + asset
})
const canonical = (v) => (/^(?:\d{1,10}(?:\.\d{0,8})?|\.\d{1,8})$/.test(v) ? new Decimal(v).toFixed() : '')
const form = computed(() => ({
  ...draft,
  quantity: canonical(qty.value),
  price: canonical(price.value),
  contract: contract || null,
  delay: /^\d*$/.test(delay.value) ? Number(delay.value) * 60 : -1,
  parts: /^\d+$/.test(parts.value) ? Number(parts.value) : 0
}))
const minimum = computed(() => (profile.value?.sandbox ? 20 : 300))
const stats = computed(() => portions(form.value, minimum.value))
const barCount = computed(() => Math.max(2, Math.min(24, form.value.parts)))
const sizeLabel = (s, coin) => s.minimum + (s.minimum === s.maximum ? '' : ' – ' + s.maximum) + ' ' + coin
const range = computed(() => (stats.value ? sizeLabel(stats.value, draft.symbol) : '—'))
const times = (s) => (s.market === 'futures' && !s.contract ? s.leverage + '×' : '')
const hint = computed(() => {
  const s = form.value
  if (s.parts < 2 || s.parts > 1440 || s.parts * s.interval < minimum.value || s.parts * s.interval > 86400)
    return '2 至 1440 期，总时长 ' + duration(minimum.value) + ' 至 24 小时'
  if (s.delay < 0 || s.delay > 604800) return '可延迟 0 至 10080 分钟'
  if (!s.quantity || !s.price) return '输入限价和总量后可查看每期数量'
  if (new Decimal(s.price).dp() > 2) return '限价精确到 0.01 USDT'
  if (!new Decimal(s.quantity).mod(step.value).isZero()) return '数量须为步长的整数倍'
  return contract ? '分期后每期至少一个交易单位' : '每期至少 5 USDT，请核对数量、限价和期数'
})
const confirmSpec = computed(() => review.value?.terms.spec)
const scope = computed(() => {
  if (!current() || !visible.value || tab.value === 'new') return ''
  return selected.value
    ? root + '/events?id=' + encodeURIComponent(selected.value)
    : root + '?active=' + (tab.value === 'open') + (filter.value === 'all' ? '' : '&market=' + filter.value)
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
  validate: (v) => (selected.value ? validEvents(v, owner, selected.value) : validList(v, owner)),
  interval: (v) => (selected.value ? (active(v?.plan) ? 3000 : 0) : tab.value === 'open' ? 5000 : 0)
})
const plan = computed(() => (selected.value ? page.value?.plan : null))
const rule = computed(() => plan.value?.terms.spec)
function chooseMarket(m) {
  if (contract) return
  draft.market = m
  draft.leverage = 1
  draft.autoRepay = false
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
  tab.value = k
}
function open(id) {
  if (!current() || !uid(id)) return
  close(true)
  selected.value = id
  tab.value = 'detail'
  problem.value = note.value = ''
}
function markPrice() {
  const symbol = draft.symbol,
    venue = draft.market === 'futures' ? 'perp' : 'spot',
    v = ++generation
  mark.value = ''
  if (!visible.value || tab.value !== 'new') return
  request('/market?venue=' + venue + '&symbol=' + symbol)
    .then((r) => {
      if (current() && generation === v && r.mark?.fresh && canonical(r.mark.price))
        mark.value = canonical(r.mark.price)
    })
    .catch(() => {})
}
async function loadLot() {
  if (!contract || !current()) return
  try {
    const r = await request('/positions/margin?contract=' + encodeURIComponent(contract))
    if (!current() || !visible.value) return
    if (!validPosition(r, owner, contract)) throw Error('无法核对要平仓的持仓')
    lot.value = r
    draft.symbol = r.symbol
    draft.side = r.side === 'long' ? 'sell' : 'buy'
  } catch (e) {
    if (current()) {
      lot.value = null
      problem.value = e.message
    }
  }
}
watch(
  () => draft.symbol,
  () => {
    price.value = qty.value = ''
  }
)
watch([() => draft.symbol, () => draft.market, tab, visible], markPrice, { immediate: true })
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
async function preview() {
  if (!current() || busy.value || !stats.value || frozen.value || pending.value || cooled.value) return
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
function manage(action) {
  if (!current() || busy.value || !active(plan.value) || pending.value) return
  const p = plan.value,
    s = p.terms.spec
  change.value = {
    action,
    id: p.id,
    revision: p.revision,
    symbol: s.symbol,
    title: markets[s.market] + ' · ' + label(s)
  }
}
function submit() {
  if (!review.value || Date.now() >= deadline || !agreed.value || frozen.value) return
  send(quoteBody(review.value))
}
function control() {
  if (!change.value) return
  const { action, id, revision } = change.value
  send({ kind: 'twap_control', action, id, revision })
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机的待核对记录异常，请核对分时委托历史')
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
    loadLot()
    let count = 0
    timer = setInterval(() => {
      tick()
      if (++count % 15 === 0 && !review.value && tab.value === 'new') markPrice()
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
.twap,
.tw-block,
.tw-runway,
.tw-hint,
.tw-event,
.tw-plan {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 10px;
}
.twap {
  font-variant-numeric: tabular-nums;
  font-size: 14px;
  gap: 8px;
}
.tw-block {
  width: 100%;
  box-sizing: border-box;
}
.tw-nav,
.tw-coin,
.tw-row,
.seg,
.tw-actions,
.tw-option {
  display: flex;
  align-items: center;
  min-width: 0;
  gap: 8px;
}
.tw-nav {
  gap: 16px;
  border-bottom: 1px solid var(--line);
}
.tw-tab {
  font-weight: 600;
  color: var(--muted);
  padding: 0 0 10px;
  position: relative;
  font-size: 14px;
}
.tw-tab.chosen {
  background: transparent;
  color: #202632;
  opacity: 1;
}
.tw-tab.chosen:after {
  content: '';
  position: absolute;
  bottom: -1px;
  left: 22%;
  right: 22%;
  height: 3px;
  background: #f0b90b;
}
.tw-row,
.tw-option {
  justify-content: space-between;
  line-height: 1.46;
  flex-wrap: wrap;
  gap: 3px 8px;
}
.tw-row > * {
  min-width: 0;
  overflow-wrap: anywhere;
}
.tw-row > :last-child {
  text-align: right;
  margin-left: auto;
}
.tw-coin {
  font-size: 16px;
  gap: 6px;
}
.tw-mark {
  font-size: 12px;
  color: #68717d;
}
.tw-mark .strong {
  color: #202632;
}
.seg,
.tw-runway {
  padding: 3px;
  background: #f5f6f8;
  border-radius: 7px;
}
.seg {
  gap: 3px;
}
.seg button {
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
  flex: 1 1 0;
  min-width: 0;
  font-weight: 600;
  font-size: 13px;
  height: 32px;
  border-radius: 5px;
  color: #616b78;
}
.seg button.chosen {
  background: white;
  box-shadow: 0 1px 3px #18232d18;
  color: #171b1e;
}
.seg.sides .chosen.buy,
.tw-preview.buy,
.bar.buy {
  background: #088b67;
  color: white;
}
.seg.sides .chosen.sell,
.tw-preview.sell,
.bar.sell {
  background: #db425d;
  color: white;
}
.tw-pair {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}
.tw-pair label {
  min-width: 0;
  color: #626d7b;
  font-size: 12px;
}
.tw-pair input {
  display: block;
  box-sizing: border-box;
  border: 1px solid #e2e5e8;
  border-radius: 6px;
  padding: 0 9px;
  width: 100%;
  height: 39px;
  margin-top: 5px;
  color: #151a1f;
  font-size: 15px;
  font-weight: 550;
}
.tw-runway {
  padding: 11px;
  gap: 6px;
  font-size: 13px;
}
.bars {
  display: flex;
  gap: 3px;
  margin: 3px 0;
}
.bar {
  height: 5px;
  flex: 1;
  border-radius: 1px;
  opacity: 0.74;
}
.tw-option {
  display: flex;
  width: 100%;
  font-size: 13px;
  min-height: 30px;
  text-align: left;
}
.toggle {
  display: flex;
  border-radius: 16px;
  background: #c1c7d0;
  width: 37px;
  height: 21px;
  align-items: center;
  padding: 3px;
}
.toggle .knob {
  height: 15px;
  width: 15px;
  background: white;
  border-radius: 50%;
}
.toggle.enabled {
  background: #efb916;
  justify-content: flex-end;
}
.tw-preview {
  width: 100%;
  font-size: 15px;
  font-weight: 600;
  min-height: 43px;
}
.tw-hint {
  gap: 5px;
  border-radius: 6px;
  padding: 10px;
  font-size: 13px;
  line-height: 1.5;
  background: #fff9e9;
  color: #704e10;
}
.tw-plan,
.tw-event {
  width: 100%;
  font-size: 14px;
  text-align: left;
  gap: 7px;
  padding: 10px 0;
  border-top: 1px solid var(--line);
  align-items: stretch;
}
.tw-child {
  align-self: flex-start;
  font-size: 13px;
}
.tw-actions button {
  flex: 1;
}
.tw-empty {
  padding: 26px 0;
  text-align: center;
  font-size: 13px;
}
.track {
  height: 4px;
  background: #e5e9ee;
  border-radius: 4px;
  overflow: hidden;
}
.track view {
  height: 100%;
  background: #efb809;
}
.tw-confirm-body {
  gap: 12px;
  font-size: 14px;
}
.tw-consent {
  justify-content: flex-start;
  flex-wrap: nowrap;
}
.tick {
  flex: none;
  width: 18px;
  height: 18px;
  border-radius: 4px;
  background: #eceef1;
  text-align: center;
  font-size: 14px;
}
.tick.on {
  background: #ffcf21;
  color: #151515;
}
.wrap,
.tw-reason {
  overflow-wrap: anywhere;
  word-break: break-all;
}
@media (max-width: 352px) {
  .tw-nav {
    gap: 12px;
  }
  .seg button {
    font-size: 12px;
  }
  .tw-pair label {
    font-size: 11px;
  }
  .tw-block {
    gap: 8px;
  }
  .tw-row {
    font-size: 13px;
  }
}
</style>
