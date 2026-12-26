<template>
  <view class="scaled-screen stack">
    <view class="panel pad pile">
      <view class="navigation">
        <button
          v-for="(name, k) in tabs"
          :key="k"
          :class="['nav-' + k, { on: tab === k && !selected }]"
          :disabled="busy"
          @click="navigate(k)"
        >
          {{ name }}
        </button>
        <button class="text-btn" @click="reload" :disabled="busy || reading">刷新</button>
      </view>
      <view v-if="pending" class="well pile unconfirmed">
        <text class="strong">上次{{ pending.body.kind === 'scaled_cancel' ? '撤单' : '委托' }}待核对</text>
        <text class="small muted">使用原编号取回结果。如果未提交，核对时将关闭原请求。</text>
        <button class="btn outline resolve-request" :disabled="busy" @click="resolve">核对原回执</button>
      </view>
      <text v-if="problem || error" class="warning-text small error-message" role="alert">{{
        problem || error
      }}</text>
      <text v-if="note" class="small">{{ note }}</text>
      <template v-if="!pending && !selected && tab === 'new'">
        <view v-if="!closing" class="segments markets"
          ><button
            v-for="(name, k) in markets"
            :key="k"
            :class="['market-' + k, { chosen: draft.market === k }]"
            @click="choose(k, draft.symbol)"
          >
            {{ name }}
          </button></view
        >
        <view v-if="!closing" class="choices coins">
          <button
            v-for="c in symbols"
            :key="c"
            :class="['symbol-' + c, { picked: draft.symbol === c }]"
            @click="choose(draft.market, c)"
          >
            {{ c }}
          </button>
        </view>
        <view class="line"
          ><view class="coin-line"
            ><Coin :code="draft.symbol" :size="23" /><text class="h3">{{ draft.symbol }}/USDT</text></view
          >
          <button class="text-btn mark small" @click="loadPrice">
            {{ draft.market === 'futures' ? '标记价' : '参考价' }} {{ mark || '刷新' }} ↻
          </button></view
        >
        <view v-if="closing" class="well pile">
          <text class="strong">只减仓 · {{ label(form) }}</text>
          <text class="small muted"
            >指定仓位 {{ short(contract) }} ·
            {{ lot ? '持仓 ' + lot.quantity + ' ' + lot.symbol : '正在核对仓位' }}</text
          >
          <view v-if="lot" class="line small">
            <text class="muted">已占用 {{ lot.pendingClose }} {{ lot.symbol }}</text>
            <text class="strong">可平 {{ lot.closeable }} {{ lot.symbol }}</text>
          </view>
        </view>
        <view v-else class="directions">
          <button
            v-for="d in ['buy', 'sell']"
            :key="d"
            :class="['side-' + d, { selectedSide: draft.side === d }]"
            @click="draft.side = d"
          >
            {{ label({ ...form, side: d }) }}
          </button>
        </view>
        <view v-if="!closing && draft.market === 'futures'" class="choices leverages">
          <button
            v-for="v in [1, 2, 3, 5, 10]"
            :key="v"
            :class="['lev-' + v, { picked: leverage === v }]"
            @click="leverage = v"
          >
            {{ v }}×
          </button>
        </view>
        <view class="line"
          ><text class="strong">价格区间 <text class="small muted">USDT</text></text>
          <view class="bands"
            ><button v-for="v in [2, 5, 10]" :key="v" :class="'band-' + v" :disabled="!mark" @click="band(v)">
              ±{{ v }}%
            </button></view
          >
        </view>
        <view class="duo">
          <view class="box"
            ><text>最低价</text
            ><input v-model="lower" class="scaled-lower" type="digit" placeholder="0.00" maxlength="13"
          /></view>
          <view class="box"
            ><text>最高价</text
            ><input v-model="upper" class="scaled-upper" type="digit" placeholder="0.00" maxlength="13"
          /></view>
        </view>
        <view class="duo">
          <view class="box"
            ><text>总数量 · {{ draft.symbol }}</text
            ><input
              v-model="quantity"
              class="scaled-quantity"
              type="digit"
              placeholder="输入总量"
              maxlength="19"
          /></view>
          <view class="box"
            ><text>委托档数 · 2 到 20</text>
            <view class="counter"
              ><button :disabled="form.parts <= 2" @click="adjust(-1)">−</button
              ><input v-model="parts" type="number" class="scaled-parts" maxlength="2" /><button
                :disabled="form.parts >= 20"
                @click="adjust(1)"
              >
                ＋
              </button></view
            >
          </view>
        </view>
        <view class="line small muted"
          ><button
            v-if="closing"
            class="text-btn fill-close"
            :disabled="!lot || lot.closeable === '0'"
            @click="quantity = lot.closeable"
          >
            填入可平 {{ available }}</button
          ><text v-else>可用 {{ available }}</text
          ><text>步长 {{ step }}</text></view
        >
        <view v-if="draft.market === 'margin'" class="choices effects">
          <button
            v-for="(name, k) in effects"
            :key="k"
            :class="['effect-' + k, { picked: effect === k }]"
            @click="effect = k"
          >
            {{ name }}
          </button>
        </view>
        <text class="strong">数量分配 <text class="small muted">按价格由低到高排列</text></text>
        <view class="choices allocation">
          <button
            v-for="(name, k) in allocation"
            :key="k"
            :class="['shape-' + k, { picked: draft.distribution === k }]"
            @click="draft.distribution = k"
          >
            <view class="sticks"
              ><view v-for="(h, i) in shapes[k]" :key="i" :style="{ height: h + '%' }" /></view
            >{{ name }}
          </button>
        </view>
        <view v-if="draft.distribution === 'random'" class="line">
          <text class="small muted">随机偏差</text>
          <view class="choices variance"
            ><button
              v-for="v in [1, 3, 5, 7, 10]"
              :key="v"
              :class="{ picked: variance === v }"
              @click="variance = v"
            >
              {{ v }}%
            </button></view
          >
        </view>
        <view class="line"
          ><button
            role="checkbox"
            :aria-checked="postOnly"
            class="check post-only"
            @click="postOnly = !postOnly"
          >
            <text>{{ postOnly ? '✓' : '' }}</text
            >只挂单
          </button>
          <text class="small muted">{{
            postOnly ? '任一档会立即成交则拒绝整批' : '普通限价 · 成交或撤销前有效'
          }}</text></view
        >
        <view class="well">
          <text v-if="hint" class="small muted">{{ hint }}</text>
          <template v-else-if="draft.distribution === 'random'"
            ><text class="small">随机分配以预览中的档位为准，提交后不会重新分配。</text></template
          >
          <template v-else>
            <view class="line"
              ><text class="small muted">限价加权均价</text
              ><text class="strong numeric">{{ layout.average }} USDT</text></view
            >
            <view class="line"
              ><text class="small muted">分批委托总额</text
              ><text class="strong numeric">{{ layout.total }} USDT</text></view
            >
          </template>
        </view>
        <text v-if="frozen || cooled" class="warning-text small">{{
          frozen ? '账户资金已冻结' : '当前处于合约开仓冷静期，可从持仓发起分批平仓'
        }}</text>
        <button
          :class="['btn submit-draft', form.side]"
          :disabled="busy || !!hint || frozen || cooled"
          @click="preview"
        >
          预览{{ form.parts >= 2 && form.parts <= 20 ? ' ' + form.parts + ' 档' : '' }} · {{ label(form) }}
        </button>
      </template>
      <template v-else-if="!selected && tab !== 'new'">
        <text v-if="!items.length" class="small muted blank">{{
          reading ? '正在读取分批委托' : '暂无' + tabs[tab] + '的分批委托'
        }}</text>
        <button v-for="p in items" :key="p.id" class="batch-row pile" @click="open(p.id)">
          <view class="line"
            ><text class="strong">{{ p.spec.symbol }}/USDT · {{ markets[p.spec.market] }}</text
            ><text class="small">{{ states[p.state] }} ›</text></view
          >
          <view class="line"
            ><text :class="p.spec.side">{{ label(p.spec) }} · {{ p.spec.parts }} 档</text
            ><text>{{ p.spec.lower }} – {{ p.spec.upper }}</text></view
          >
          <view class="line small muted"
            ><text>{{ beijing(p.createdMs) }}</text
            ><text>已成 {{ p.filled }} / {{ p.spec.quantity }}</text></view
          >
        </button>
        <view class="line" v-if="next || trail.length"
          ><button class="chip" :disabled="reading || !trail.length" @click="back">上一页</button
          ><button class="chip" :disabled="reading || !next" @click="forward">下一页</button></view
        >
      </template>
      <template v-else-if="selected && plan">
        <view class="line"
          ><view class="coin-line"
            ><Coin :code="plan.spec.symbol" :size="24" /><text class="h3"
              >{{ plan.spec.symbol }}/USDT</text
            ></view
          ><text class="state">{{ states[plan.state] }}</text></view
        >
        <view class="line">
          <text class="strong"
            >{{ markets[plan.spec.market] }} ·
            <text :class="plan.spec.side">{{ label(plan.spec) }} {{ multiple(plan.spec) }}</text></text
          >
          <text>{{ plan.spec.parts }} 档 · {{ allocation[plan.spec.distribution] }}</text>
        </view>
        <view class="well pile">
          <view class="line"
            ><text class="muted">已成交 / 总量</text
            ><text class="strong numeric"
              >{{ plan.filled }} / {{ plan.spec.quantity }} {{ plan.spec.symbol }}</text
            ></view
          >
          <view class="meter"
            ><view :class="plan.spec.side" :style="{ width: ratio(plan.filled, plan.spec.quantity) + '%' }"
          /></view>
          <view class="line"
            ><text class="muted">成交均价</text
            ><text class="strong numeric">{{ plan.execution.average || '—' }} USDT</text></view
          >
          <view class="line"
            ><text class="muted">成交金额</text><text>{{ plan.execution.cash }} USDT</text></view
          >
          <view class="line"
            ><text class="muted">剩余挂单 · {{ plan.open }} 笔</text
            ><text>{{ plan.resting }} {{ plan.spec.symbol }}</text></view
          >
          <view class="line" v-if="!plan.spec.contract"
            ><text class="muted">挂单冻结</text
            ><text>{{ plan.execution.held }} {{ plan.snapshot.layout.asset }}</text></view
          >
          <view v-if="plan.execution.borrowed !== '0'" class="line"
            ><text class="muted">累计借入</text
            ><text>{{ plan.execution.borrowed }} {{ plan.snapshot.layout.asset }}</text></view
          >
          <text class="small muted" v-if="plan.cancel"
            >批量撤销 {{ plan.cancel.count }} 笔，共 {{ plan.cancel.quantity }} {{ plan.spec.symbol }}</text
          >
        </view>
        <view class="line small muted"
          ><text>北京 {{ beijing(plan.createdMs) }}</text
          ><button class="text-btn copy-id" @click="copy(plan.id)">{{ short(plan.id) }} ⧉</button></view
        >
        <view class="line operations"
          ><button class="btn outline scaled-help" @click="contactReceipt({ type: 'scaled', id: plan.id })">
            咨询此批委托
          </button>
          <button
            class="btn outline cancel-batch"
            v-if="plan.open"
            :disabled="blocked"
            @click="change = plan"
          >
            撤销余单
          </button>
          <button class="btn outline" v-else @click="navigate('new')">新建委托</button>
        </view>
      </template>
      <text v-else-if="selected && reading" class="small muted">正在加载委托详情</text>
    </view>
    <view v-if="selected && plan" class="panel pad">
      <view class="line"><text class="h3">逐档委托</text><text class="muted small">低价 → 高价</text></view>
      <view v-for="r in items" :key="r.id" class="leg pile">
        <view class="line"
          ><view class="coin-line"
            ><text class="level">{{ r.level }}</text
            ><text class="strong">{{ r.price }} USDT</text></view
          ><text class="small">{{ orderState[r.state] }}</text></view
        >
        <view class="line small"
          ><text class="muted">已成 / 委托</text
          ><text>{{ r.filled }} / {{ r.quantity }} {{ plan.spec.symbol }}</text></view
        >
        <view v-if="r.fills" class="line small"
          ><text class="muted">均价 · {{ r.fills }} 笔成交</text><text>{{ r.average }} USDT</text></view
        >
        <view v-if="r.fills" class="line small"
          ><text class="muted">实付手续费</text><text>{{ paid(r.commission) }}</text></view
        >
        <text class="small muted" v-if="r.prevented !== '0'"
          >自成交保护 {{ r.prevented }} {{ plan.spec.symbol }}</text
        >
        <view class="line"
          ><button class="text-btn leg-detail" @click="child = r.id">委托回报 ›</button>
          <button v-if="r.state === 'open'" class="chip cancel-level" :disabled="blocked" @click="change = r">
            撤此档
          </button>
          <text v-else class="small muted">{{ short(r.id) }}</text>
        </view>
      </view>
    </view>
    <Sheet v-if="child" title="委托回报" @close="close"><OrderFills :order-id="child" /></Sheet>
    <Sheet
      v-if="change"
      :title="change.level ? '撤销第 ' + change.level + ' 档' : '撤销剩余挂单'"
      @close="close"
    >
      <view class="pile"
        ><text class="strong">{{
          change.level
            ? '第 ' + change.level + ' 档 · ' + change.price + ' USDT'
            : '当前剩余 ' + change.open + ' 笔挂单'
        }}</text>
        <text class="small muted"
          >仅撤销处理时仍在挂单的数量。已成交部分保留，撤单期间可能有新成交。自动借款委托按原规则处理未使用的借款。</text
        >
        <button class="btn primary confirm-cancel" :disabled="blocked" @click="cancel">确认撤单</button></view
      >
    </Sheet>
    <Sheet v-if="review" title="核对分批委托" @close="close">
      <view class="pile review">
        <view class="line"
          ><text class="h3">{{ spec.symbol }}/USDT · {{ markets[spec.market] }}</text
          ><text class="strong" :class="spec.side">{{ label(spec) }} {{ multiple(spec) }}</text></view
        >
        <view class="line small muted"
          ><text
            >{{ spec.postOnly ? '只挂单' : '普通限价' }} · {{ allocation[spec.distribution]
            }}{{ spec.variance ? ' ±' + spec.variance + '%' : '' }}</text
          ><text>{{ spec.parts }} 档 · 共 {{ spec.quantity }} {{ spec.symbol }}</text></view
        >
        <view class="review-table">
          <view class="price-row muted"
            ><text>档</text><text>限价</text><text>数量</text
            ><text
              >{{ spec.contract ? '占用仓位' : spec.market === 'futures' ? '预留' : '冻结' }} ·
              {{ snap.layout.asset }}</text
            ></view
          >
          <view v-for="r in snap.layout.rows" :key="r.level" class="price-row signed-leg">
            <view class="bar" :class="spec.side" :style="{ width: ratio(r.quantity, largest) + '%' }" />
            <text>{{ r.level }}</text
            ><text>{{ r.price }}</text
            ><text>{{ r.quantity }}</text
            ><text>{{ r.required }}</text>
          </view>
        </view>
        <view class="line small"
          ><text class="muted">限价加权均价</text><text>{{ snap.layout.average }} USDT</text></view
        >
        <view class="line small"
          ><text class="muted">委托总额</text><text>{{ snap.layout.total }} USDT</text></view
        >
        <view class="line strong"
          ><text>{{
            spec.contract ? '占用可平数量' : spec.market === 'futures' ? '按限价预留' : '预计冻结'
          }}</text
          ><text>{{ snap.layout.required }} {{ snap.layout.asset }}</text></view
        >
        <view v-if="spec.market === 'margin'" class="line small"
          ><text>{{ effects[spec.effect] }} · 最多借入</text
          ><text>{{ snap.borrow }} {{ snap.layout.asset }}</text></view
        >
        <text v-if="snap.borrow !== '0'" class="small warning-text"
          >借款将计息。撤销时自动尝试归还未用借款，已用本金和利息需核对逐仓负债。</text
        >
        <text v-if="spec.market === 'futures' && !spec.contract" class="small muted"
          >含手续费预留。按实际成交价结算开仓保证金，若卖出价更高可能追加占用。杠杆交易存在强平风险。</text
        >
        <text class="small muted"
          >{{ feeRatesText(snap.fees) }} · 使用 {{ spec.parts }} /
          {{ snap.capacity.available }} 个可用名额</text
        >
        <text :class="['small', snap.crosses ? 'warning-text' : 'muted']"
          >{{
            spec.postOnly
              ? '任一档可能立即成交时拒绝整批。'
              : snap.crosses
                ? '已有档位触及对手价，可能立即成交。'
                : '盘口会变化，提交后可能立即成交。'
          }}各档独立成交，可单独撤单，不能改单。</text
        >
        <button role="checkbox" :aria-checked="agreed" class="check agree" @click="agreed = !agreed">
          <text>{{ agreed ? '✓' : '' }}</text
          >已核对全部价格、数量与资金占用
        </button>
        <button
          :class="['btn confirm-scaled', spec.side]"
          :disabled="blocked || !agreed || !seconds || frozen"
          @click="submit"
        >
          {{ seconds ? '确认提交 ' + spec.parts + ' 笔 · ' + seconds + ' 秒' : '预览已过期，请重新预览' }}
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, reactive, watch, onBeforeUnmount } from 'vue'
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
  contactReceipt,
  platformApiOrigin
} from '../../services/platform.js'
import { beijing } from '../../utils/tradeCooling.js'
import { markets, label, uid, stepFor, symbols } from '../../utils/twap.js'
import { validPosition } from '../../utils/reversals.js'
import { feeRatesText } from '../../utils/tradeFees.js'
import {
  states,
  allocation,
  effects,
  canonical,
  orderState,
  calculate,
  closeCapacity,
  priceBand,
  validQuote,
  validList,
  validDetail,
  validPending,
  validReply,
  quoteBody
} from '../../utils/scaled.js'

const props = defineProps({
  owner: String,
  initial: String,
  side: String,
  section: String,
  reference: String,
  symbol: String
})
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const closing = props.section === 'close',
  contract = closing ? props.reference : null
const selected = ref(!closing && uid(props.reference) ? props.reference : '')
const root = '/orders/scaled',
  slot = 'exchange.scaled.v1.' + platformApiOrigin + '.' + owner
const tabs = { new: '新建', open: '挂单中', history: '已结束' }
const tab = ref(props.section === 'open' ? 'open' : 'new')
const shapes = {
  flat: [70, 70, 70, 70, 70],
  ascending: [22, 41, 61, 81, 100],
  descending: [100, 81, 61, 41, 22],
  random: [63, 83, 55, 74, 91]
}
const draft = reactive({
  market: closing ? 'futures' : Object.hasOwn(markets, props.initial) ? props.initial : 'spot',
  symbol: symbols.includes(props.symbol) ? props.symbol : 'ETH',
  side: props.side === 'sell' ? 'sell' : 'buy',
  distribution: 'flat'
})
const lower = ref(''),
  upper = ref(''),
  quantity = ref(''),
  parts = ref('4'),
  leverage = ref(1),
  effect = ref('NO_SIDE_EFFECT'),
  variance = ref(10),
  postOnly = ref(false)
const child = ref(''),
  pending = ref(null),
  review = ref(null),
  change = ref(null),
  lot = ref(null),
  mark = ref(''),
  busy = ref(false),
  agreed = ref(false),
  seconds = ref(0),
  problem = ref(''),
  note = ref('')
let live = true,
  timer,
  deadline = 0,
  generation = 0,
  lotRequest = 0
const current = () => live && token.value === session && profile.value?.user?.id === owner
const frozen = computed(() => !!profile.value?.user?.frozen)
const blocked = computed(() => busy.value || !!pending.value)
const cooled = computed(() => !closing && draft.market === 'futures' && !!profile.value?.cooling?.futures)
const spec = computed(() => review.value?.terms.spec)
const snap = computed(() => review.value?.terms.snapshot)
const largest = computed(() => Decimal.max(...snap.value.layout.rows.map((o) => o.quantity)).toFixed())
const ratio = (a, b) => new Decimal(a).div(b).times(100).toNumber()
const short = (s) => s?.slice(0, 8) + '…' + s?.slice(-5)
const copy = (data) => uni.setClipboardData({ data })
const multiple = (s) => (s.market === 'futures' && !s.contract ? s.leverage + '×' : '')
const paid = (r) =>
  (r.paidByAsset || [{ amount: r.paid, asset: r.asset }]).map((a) => a.amount + ' ' + a.asset).join(' + ')
const step = computed(() => stepFor(draft.market, draft.symbol))
const available = computed(() => {
  if (closing) return lot.value ? lot.value.closeable + ' ' + lot.value.symbol : '—'
  const wallet = draft.market === 'margin' ? 'margin:' + draft.symbol : draft.market
  const coin = draft.market === 'futures' || draft.side === 'buy' ? 'USDT' : draft.symbol
  return (
    (profile.value?.wallets?.find((x) => x.wallet === wallet && x.asset === coin)?.free || '0') + ' ' + coin
  )
})
const form = computed(() => ({
  ...draft,
  lower: canonical(lower.value),
  upper: canonical(upper.value),
  quantity: canonical(quantity.value),
  parts: /^\d{1,2}$/.test(parts.value) ? Number(parts.value) : 0,
  variance: draft.distribution === 'random' ? variance.value : 0,
  leverage: draft.market === 'futures' && !closing ? leverage.value : 1,
  postOnly: postOnly.value,
  contract,
  effect: draft.market === 'margin' ? effect.value : 'NO_SIDE_EFFECT'
}))
const estimate = computed(() => {
  if (closing && !lot.value) return { error: '请先核对原仓位' }
  if (closing && lot.value.blocked) return { error: lot.value.blocked }
  if (closing && lot.value.closeable === '0') return { error: '当前无可平数量，请先核对已有平仓委托' }
  if (!lower.value || !upper.value || !quantity.value)
    return {
      error: '输入区间和总量后预览。' + (closing ? '每档至少一个交易单位。' : '每档金额至少 5 USDT。')
    }
  try {
    const layout = calculate(form.value, 'draft', { revision: '0', makerPpm: 0, takerPpm: 0 })
    if (closing && new Decimal(form.value.quantity).gt(lot.value.closeable))
      return { error: '总数量超过当前可平数量，请核对其余平仓委托' }
    return { layout }
  } catch (e) {
    return { error: e.message }
  }
})
const layout = computed(() => estimate.value.layout)
const hint = computed(() => estimate.value.error)
function adjust(change) {
  parts.value = String(Math.min(20, Math.max(2, form.value.parts + change)))
}
function band(percent) {
  const b = priceBand(mark.value, percent)
  if (b) {
    lower.value = b.lower
    upper.value = b.upper
  }
}
function choose(m, s) {
  if (closing || (m === draft.market && s === draft.symbol)) return
  lower.value = upper.value = quantity.value = mark.value = problem.value = note.value = ''
  effect.value = 'NO_SIDE_EFFECT'
  leverage.value = 1
  draft.market = m
  draft.symbol = s
  loadPrice()
}
function loadPrice() {
  if (closing) return loadLot()
  const symbol = draft.symbol,
    venue = draft.market === 'futures' ? 'perp' : 'spot',
    v = ++generation
  if (!visible.value || tab.value !== 'new' || selected.value) return
  request('/market?venue=' + venue + '&symbol=' + symbol)
    .then((r) => {
      if (current() && v === generation) mark.value = r.mark?.fresh ? canonical(r.mark.price) : ''
    })
    .catch(() => {
      if (v === generation) mark.value = ''
    })
}
async function loadLot() {
  if (!closing || !current() || !visible.value || tab.value !== 'new' || selected.value) return
  const requestId = ++lotRequest
  const accepts = () =>
    current() && visible.value && requestId === lotRequest && tab.value === 'new' && !selected.value
  try {
    if (!uid(contract)) throw Error('请从指定持仓进入分批平仓')
    const r = await request('/positions/margin?contract=' + encodeURIComponent(contract))
    if (!accepts()) return
    if (!validPosition(r, owner, contract) || !closeCapacity(r)) throw Error('无法核对要平仓的持仓')
    lot.value = r
    draft.symbol = r.symbol
    draft.side = r.side === 'long' ? 'sell' : 'buy'
    mark.value = r.mark?.fresh ? canonical(r.mark.price) : ''
  } catch (e) {
    if (accepts()) {
      lot.value = null
      problem.value = e.message
    }
  }
}
const scope = computed(() => {
  if (!current() || !visible.value) return ''
  if (selected.value) return root + '/detail?id=' + encodeURIComponent(selected.value)
  return tab.value === 'new' ? '' : root + '?active=' + (tab.value === 'open')
})
const {
  page,
  items,
  error,
  busy: reading,
  read,
  trail,
  next,
  forward,
  back
} = useExitPages(scope, {
  token,
  request,
  validate: (r) =>
    selected.value ? validDetail(r, owner, selected.value) : validList(r, owner, tab.value === 'open'),
  interval: (r) => (selected.value ? (r?.batch?.open ? 4500 : 0) : tab.value === 'open' ? 6500 : 0)
})
const plan = computed(() => (selected.value ? page.value?.batch : null))
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
function close(force = false) {
  if (busy.value && force !== true) return
  child.value = ''
  review.value = change.value = null
  agreed.value = false
}
function reload() {
  if (busy.value) return
  problem.value = note.value = ''
  if (scope.value) read()
  else loadPrice()
}
function navigate(k) {
  close()
  problem.value = note.value = ''
  tab.value = k
  selected.value = ''
  if (k === 'new') loadPrice()
}
function open(id) {
  selected.value = id
  problem.value = note.value = ''
}
async function preview() {
  if (!current() || blocked.value || hint.value || frozen.value || cooled.value) return
  busy.value = true
  problem.value = note.value = ''
  const body = form.value,
    at = Date.now()
  try {
    const q = await request(root + '/preview', 'POST', body)
    if (!current() || !visible.value || body !== form.value || tab.value !== 'new') return
    if (!validQuote(q, owner, body)) throw Error('分档结果与输入不一致，请重新核对')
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
async function cancel() {
  if (blocked.value || !current() || !change.value) return
  const r = change.value
  if (!r.level) return send({ kind: 'scaled_cancel', id: r.id })
  busy.value = true
  problem.value = ''
  try {
    await command({ kind: 'cancel_order', id: r.id })
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    if (current()) {
      busy.value = false
      close()
      read()
      refresh(false).catch(() => {})
    }
  }
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机的待核对记录异常，请核对分批委托历史')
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
    loadPrice()
    let count = 0
    timer = setInterval(() => {
      tick()
      if (++count % 15 === 0 && !review.value && !busy.value && tab.value === 'new') loadPrice()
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
    navigate(plan.value?.open ? 'open' : 'history')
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
.scaled-screen {
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  color: #191d24;
}
.scaled-screen .panel {
  border-radius: 9px;
}
.scaled-screen .pad {
  padding: 14px;
}
.pile {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}
.line,
.navigation,
.coin-line,
.bands,
.counter,
.check {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.line,
.counter,
.navigation {
  justify-content: space-between;
}
.line > text:last-child {
  text-align: right;
  min-width: 0;
}
.line > text:first-child {
  flex-shrink: 0;
}
.scaled-screen button {
  margin: 0;
  line-height: 1.45;
  font-size: 13px;
  color: #242831;
}
.navigation {
  justify-content: flex-start;
  gap: 20px;
  border-bottom: 1px solid #eef0f3;
}
.navigation button {
  position: relative;
  font-weight: 560;
  color: #757e8c;
  padding: 0 0 12px;
}
.navigation button.on {
  color: #11171e;
  font-weight: 660;
}
.navigation button.on::after {
  content: '';
  height: 3px;
  border-radius: 2px;
  background: #f4bd06;
  position: absolute;
  bottom: 0;
  left: 15%;
  right: 15%;
}
.navigation .text-btn {
  margin-left: auto;
  font-size: 12px;
}
.segments,
.choices,
.duo,
.directions {
  display: grid;
  gap: 6px;
  grid-template-columns: repeat(4, minmax(0, 1fr));
}
.duo,
.directions {
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}
.segments,
.box,
.directions button,
.bands button,
.choices button,
.well {
  background: #f5f6f8;
  border-radius: 6px;
}
.markets {
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 2px;
  padding: 3px;
}
.markets button,
.choices button,
.directions button,
.bands button,
.counter button {
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
}
.markets button {
  padding: 7px 0;
  color: #717986;
  border-radius: 5px;
}
.markets button.chosen {
  background: white;
  color: #17191f;
  font-weight: 620;
  box-shadow: 0 1px 4px #49515e1f;
}
.choices button,
.directions button {
  padding: 8px 2px;
  min-width: 0;
}
.directions button {
  height: 36px;
  font-weight: 610;
}
.choices .picked {
  background: #fff7db;
  box-shadow: inset 0 0 0 1px #eebc18;
  color: #705100;
  font-weight: 630;
}
.choices.leverages {
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.buy {
  color: #008962;
}
.sell {
  color: #dc384f;
}
.directions .side-buy.selectedSide,
.btn.buy,
.bar.buy,
.meter .buy {
  color: white;
  background: #07966c;
}
.directions .side-sell.selectedSide,
.btn.sell,
.bar.sell,
.meter .sell {
  color: white;
  background: #e6475e;
}
.coin-line {
  gap: 7px;
}
.bands {
  gap: 5px;
}
.bands button {
  padding: 5px 8px;
  font-size: 12px;
}
.box {
  padding: 9px 11px;
}
.box > text {
  font-size: 12px;
  color: #6b7482;
  display: block;
  margin-bottom: 4px;
}
.box input {
  min-width: 0;
  text-align: right;
  height: 25px;
  line-height: 25px;
  font-weight: 600;
  font-size: 16px;
  width: 100%;
}
.counter input {
  text-align: center;
  flex: 1;
  width: 0;
}
.scaled-screen .fill-close {
  color: #966600;
  font-size: 12px;
  padding: 4px 0;
}
.counter button {
  font-size: 17px;
  width: 28px;
  height: 25px;
}
.effects button,
.variance button {
  font-size: 12px;
}
.allocation button {
  gap: 5px;
  padding: 9px 2px;
}
.sticks {
  display: flex;
  align-items: flex-end;
  gap: 1.5px;
  height: 14px;
}
.sticks > view {
  width: 3px;
  background: #a0a8b1;
  border-radius: 1px;
}
.picked .sticks > view {
  background: #d39a05;
}
.variance {
  grid-template-columns: repeat(5, minmax(0, 1fr));
  flex: 1;
}
.check {
  font-size: 13px;
  text-align: left;
  flex: none;
}
.check > text {
  width: 16px;
  height: 16px;
  line-height: 16px;
  text-align: center;
  border: 1px solid #c7cbd0;
  border-radius: 4px;
  flex: none;
}
.check[aria-checked='true'] > text {
  background: #ffcf23;
  border-color: #f5be04;
  color: #17191f;
}
.line .check + text {
  max-width: 69%;
}
.well {
  padding: 12px;
  font-size: 13px;
}
.well > .line + .line {
  margin-top: 5px;
}
.well.pile {
  gap: 7px;
}
.scaled-screen .small {
  font-size: 12px;
  line-height: 1.5;
}
.scaled-screen .btn {
  min-height: 41px;
  border-radius: 7px;
  font-size: 14px;
  font-weight: 600;
}
.scaled-screen .btn[disabled] {
  opacity: 0.52;
}
.state {
  font-size: 12px;
  background: #fff5ce;
  color: #815a04;
  border-radius: 4px;
  padding: 5px 8px;
}
.meter,
.meter > view {
  height: 5px;
  border-radius: 5px;
  background: #e4e7eb;
}
.operations .btn {
  flex: 1;
  min-width: 0;
}
.blank {
  padding: 30px 0;
  text-align: center;
}
.batch-row,
.leg {
  border-bottom: 1px solid #eff0f2;
  padding: 12px 0;
  gap: 7px;
}
.batch-row:last-child,
.leg:last-child {
  border-bottom: 0;
  padding-bottom: 0;
}
.level {
  font-size: 12px;
  background: #f1f3f5;
  width: 21px;
  line-height: 21px;
  text-align: center;
  border-radius: 4px;
}
.scaled-screen .text-btn {
  font-size: 12px;
  color: #555f70;
}
.scaled-screen .review {
  gap: 10px;
}
.price-row {
  position: relative;
  display: grid;
  grid-template-columns: 18px 1fr 1fr 1.28fr;
  padding: 8px 5px;
  gap: 4px;
  font-size: 12px;
  align-items: center;
}
.price-row text {
  text-align: right;
  z-index: 1;
}
.price-row text:first-of-type {
  text-align: left;
}
.price-row + .price-row {
  border-top: 1px solid #fff;
}
.bar {
  position: absolute;
  inset: 0 0 0 auto;
  opacity: 0.09;
  border-radius: 3px;
}
@media (max-width: 355px) {
  .scaled-screen .pad {
    padding: 11px;
  }
  .pile {
    gap: 10px;
  }
  .navigation {
    gap: 14px;
  }
  .choices {
    gap: 4px;
  }
  .allocation button {
    gap: 3px;
  }
  .effects button {
    font-size: 11px;
  }
  .scaled-screen .small,
  .price-row {
    font-size: 11px;
  }
  .box {
    padding: 8px;
  }
  .line {
    gap: 6px;
  }
}
</style>
