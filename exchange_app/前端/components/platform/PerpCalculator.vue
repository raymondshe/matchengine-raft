<template>
  <view class="calc">
    <view class="pair line">
      <view
        ><text class="strong">{{ symbol }} / USDT</text
        ><text class="tiny muted"> · {{ lot ? '持仓试算' : '开仓试算' }}</text></view
      >
      <button class="text-btn small calc-edit" v-if="result" :disabled="busy" @click="edit">修改参数</button>
      <text v-else class="tiny muted">逐仓 · U 本位</text>
    </view>
    <template v-if="!result">
      <view v-if="lot" class="summary">
        <view class="line small"
          ><text :class="long ? 'up' : 'down'"
            >{{ long ? '多仓' : '空仓' }} · {{ lot.leverage ? lot.leverage + '× ' : '' }}#{{
              lot.id.slice(0, 8)
            }}</text
          ><text>开仓 {{ lot.entry }}</text></view
        >
        <view class="line tiny muted"
          ><text>数量 {{ lot.quantity }} {{ symbol }}</text
          ><text>保证金 {{ long ? lot.long_margin : lot.short_margin }} USDT</text></view
        >
      </view>
      <template v-else>
        <view class="pills directions">
          <button class="calc-long" :class="{ positive: long }" @click="long = true">做多</button>
          <button class="calc-short" :class="{ negative: !long }" @click="long = false">做空</button>
        </view>
        <view class="pills lev">
          <button v-for="l in leverages" :key="l" :class="{ on: l === lev }" @click="lev = l">
            {{ l }}×
          </button>
        </view>
        <view class="input-row">
          <text>开仓价</text>
          <input
            class="calc-entry"
            v-model="entry"
            aria-label="试算开仓价"
            type="digit"
            maxlength="19"
            placeholder="USDT"
          />
          <button class="text-btn small" :disabled="!markPrice" @click="entry = markPrice">标记价</button>
        </view>
      </template>
      <view class="pills size">
        <button :class="{ on: sizeMode === 'quantity' }" @click="sizeMode = 'quantity'">按数量</button>
        <button v-if="!lot" :class="{ on: sizeMode === 'budget' }" @click="sizeMode = 'budget'">
          按预算
        </button>
        <button :class="{ on: sizeMode === 'available' }" @click="sizeMode = 'available'">
          {{ lot ? '全部可平' : '全部可用' }}
        </button>
      </view>
      <view v-if="sizeMode !== 'available'" class="input-row">
        <text>{{ sizeMode === 'budget' ? '预算含预留' : lot ? '平仓数量' : '开仓数量' }}</text>
        <input
          v-if="sizeMode === 'quantity'"
          class="calc-size"
          v-model="qty"
          aria-label="试算数量"
          type="digit"
          maxlength="19"
          placeholder="0.0001"
        />
        <input
          v-else
          class="calc-budget"
          v-model="budget"
          aria-label="试算预算"
          type="digit"
          maxlength="19"
          placeholder="0"
        />
        <text>{{ sizeMode === 'quantity' ? symbol : 'USDT' }}</text>
      </view>
      <view class="line tiny muted"
        ><text>{{ lot ? '可平 ' + available + ' ' + symbol : '合约可用 ' + free + ' USDT' }}</text>
        <text>标记价 {{ markPrice || '待更新' }}</text>
      </view>
      <view class="pills goal">
        <button v-for="t in modes" :key="t.key" :class="{ on: t.key === mode }" @click="mode = t.key">
          {{ t.name }}
        </button>
      </view>
      <view class="input-row">
        <button v-if="mode !== 'price'" class="calc-sign" :class="loss ? 'down' : 'up'" @click="loss = !loss">
          {{ loss ? '亏损 −' : '盈利 +' }}
        </button>
        <text v-else>平仓价</text>
        <input
          v-model="values[mode]"
          class="calc-target"
          type="digit"
          aria-label="试算目标"
          maxlength="19"
          :placeholder="mode === 'price' ? '0.01' : '0 表示保本'"
        />
        <text>{{ mode === 'roi' ? '%' : 'USDT' }}</text>
      </view>
      <view class="line">
        <text class="tiny muted">成交假设</text>
        <view class="roles">
          <button v-if="!lot" class="role-open" @click="openRole = flip(openRole)">
            开仓{{ roleName(openRole) }} ⇄
          </button>
          <button class="role-exit" @click="exitRole = flip(exitRole)">平仓{{ roleName(exitRole) }} ⇄</button>
        </view>
      </view>
      <text class="tiny muted"
        >{{
          lot
            ? '收益率按本次释放的保证金计算，不重复扣历史开仓费。'
            : '假设单笔按输入价格成交，收益率按初始保证金计算。'
        }}不计资金费、BNB 或 XLAN 抵扣和返佣。</text
      >
      <text class="down small" v-if="error" role="alert">{{ error }}</text>
      <button class="btn primary calc-run" @click="run(false)" :disabled="busy">
        {{ busy ? '正在试算…' : '计算' }}
      </button>
    </template>
    <template v-else>
      <view class="summary calc-result">
        <view class="line small">
          <text :class="result.positionSide === 'long' ? 'up' : 'down'"
            >{{ result.positionSide === 'long' ? '多仓' : '空仓' }}
            {{ result.leverage ? result.leverage + '×' : '' }} · {{ result.quantity }} {{ symbol }}</text
          >
          <text class="muted">{{ result.entry }} → {{ result.exit }}</text>
        </view>
        <view class="headline">
          <view
            ><text class="tiny muted">{{
              mode === 'price' ? '预估净盈亏 · USDT' : '目标平仓价 · USDT'
            }}</text>
            <text class="h2 main-value" :class="mode === 'price' ? tone : ''">{{
              mode === 'price' ? result.net : result.exit
            }}</text></view
          >
          <view
            ><text class="tiny muted">净收益率</text
            ><text class="h3" :class="tone">{{ roiText(result.roi) }}</text></view
          >
        </view>
        <view class="line small"
          ><text class="muted">{{ mode === 'price' ? '保本平仓价' : '预估净盈亏' }}</text
          ><text>{{
            mode === 'price'
              ? result.breakEven
                ? result.breakEven + ' USDT'
                : '不可达'
              : result.net + ' USDT'
          }}</text></view
        >
        <view v-if="mode !== 'price'" class="line small"
          ><text class="muted">保本平仓价</text><text>{{ result.breakEven || '不可达' }}</text></view
        >
      </view>
      <view v-if="!lot" class="pills view-mode">
        <button :class="{ on: !compare }" @click="compare = false">试算明细</button>
        <button :class="{ on: compare }" class="compare-tab" @click="compare = true">对比杠杆</button>
      </view>
      <template v-if="compare">
        <text class="tiny muted"
          >固定开平价和 {{ result.quantity }} {{ symbol }} 数量。可开上限已扣除手续费预留。</text
        >
        <view class="compare-table">
          <view class="grid muted tiny"
            ><text>杠杆</text><text>占用 USDT</text><text>强平价</text><text>可开 {{ symbol }}</text></view
          >
          <view
            v-for="row in result.comparison"
            :key="row.leverage"
            class="grid scenario"
            :class="{ selected: row.leverage === result.leverage }"
          >
            <text class="strong">{{ row.leverage }}×</text><text>{{ row.hold }}</text
            ><text>{{ row.liquidation || '无' }}</text
            ><text>{{ row.maxQuantity }}</text>
            <text class="calc-caption muted tiny"
              >保证金 {{ row.margin }} · 净收益率 {{ roiText(row.roi) }}</text
            >
          </view>
        </view>
      </template>
      <template v-else>
        <view class="facts">
          <view v-for="f in facts" :key="f[0]" class="line small"
            ><text class="muted">{{ f[0] }}</text
            ><text>{{ f[1] }}</text></view
          >
        </view>
        <view class="risk">
          <view class="line small"
            ><text>本方预警价 / 强平价</text
            ><text class="strong">{{ result.warning || '无' }} / {{ result.liquidation || '无' }}</text></view
          >
          <view v-if="lot" class="line small"
            ><text>对手方强平价</text><text>{{ result.paired || '无' }}</text></view
          >
          <view class="line tiny muted"
            ><text>标记价 {{ result.mark?.fresh ? result.mark.price : '待更新' }}</text
            ><text>北京 {{ stamp(result.serverMs) }}</text></view
          >
          <view v-if="result.atMark" class="line tiny muted"
            ><text>标记价下仓位权益</text><text>{{ result.atMark.equity }}</text></view
          >
          <view v-if="result.atMark" class="line tiny muted"
            ><text>维持保证金</text><text>{{ result.atMark.maintenance }}</text></view
          >
        </view>
      </template>
      <text class="tiny down" v-if="result.ownAtExit || result.pairedAtExit"
        >若标记价到达试算平仓价，{{
          result.ownAtExit ? '本方' : '对手方'
        }}已触及维持保证金线，可能提前发生风控结算。</text
      >
      <text class="tiny muted"
        >{{
          lot
            ? '按当前仓位和双方保证金估算本次平仓，不计历史开仓费。'
            : '未开仓，无法预知对手方保证金上限，实际可实现盈亏可能不同。'
        }}只按常规 USDT 费率估算，实际以成交和结算为准。</text
      >
      <text v-if="result.unavailable" class="small down blocked" role="status">{{ result.unavailable }}</text>
      <text v-if="error" class="small down" role="alert">{{ error }}</text>
      <text class="tiny muted" v-if="result.draft"
        >仅填入{{ lot ? '平仓' : '开仓' }}限价 {{ result.draft.price }} 和数量，使用
        GTC。将清空表单内未提交的条件设置，已有委托不变，仍需手动下单。</text
      >
      <view class="footer">
        <button class="btn outline retry" :disabled="busy" @click="run(false)">重算</button>
        <button v-if="result.draft" class="btn primary calc-apply" :disabled="busy" @click="run(true)">
          {{ busy ? '核对中…' : lot ? '填入平仓限价' : '填入开仓限价' }}
        </button>
      </view>
    </template>
  </view>
</template>
<script setup>
import { ref, shallowRef, computed, onScopeDispose } from 'vue'
import { profile, token, request } from '../../services/platform.js'
import {
  calcInput,
  validScenario,
  markTick,
  roiText,
  sameDraft,
  leverages
} from '../../utils/perpCalculator.js'
import { chartDate } from '../../utils/chart.js'
import { feePercent } from '../../utils/tradeFees.js'
const props = defineProps({
  owner: String,
  symbol: String,
  lot: Object,
  available: String,
  free: String,
  mark: Object,
  initial: Object
})
const emit = defineEmits(['apply'])
const session = token.value
const lot = props.lot
const markPrice = computed(() => (props.mark?.fresh ? markTick(props.mark.price) : ''))
const long = ref(lot ? lot.buyer === props.owner : props.initial.side !== 'sell')
const lev = ref(props.initial.lev)
const entry = ref(props.initial.price || markPrice.value)
const sizeMode = ref(lot ? 'available' : 'quantity')
const qty = ref(lot ? props.available : props.initial.quantity || '')
const budget = ref('')
const mode = ref('price'),
  loss = ref(false)
const values = ref({ price: lot ? markPrice.value : '', net: '', roi: '' })
const modes = [
  { key: 'price', name: '盈亏' },
  { key: 'net', name: '目标净盈亏' },
  { key: 'roi', name: '目标收益率' }
]
const openRole = ref('taker'),
  exitRole = ref('taker')
const flip = (s) => (s === 'maker' ? 'taker' : 'maker')
const roleName = (s) => (s === 'maker' ? '挂单' : '吃单')
const stamp = (ms) => chartDate(ms, 'Asia/Shanghai', 'HH:mm:ss')
const error = ref(''),
  busy = ref(false),
  compare = ref(false),
  result = shallowRef(null)
const tone = computed(() =>
  !result.value || result.value.net === '0' ? '' : result.value.net.startsWith('-') ? 'down' : 'up'
)
const facts = computed(() => {
  const r = result.value
  if (!r) return []
  const label = (name, role) =>
    name + '费 · ' + roleName(role) + ' ' + feePercent(r.feeSchedule[role + 'Ppm'])
  return [
    [lot ? '本次释放保证金' : '初始保证金', r.initialMargin],
    ...(!lot
      ? [
          ['委托总占用 · 含手续费预留', r.hold],
          ['名义金额', r.notional],
          [label('开仓', r.request.openRole), r.openFee]
        ]
      : []),
    [label('平仓', r.request.exitRole), r.exitFee],
    ...(r.exitFeeDue !== r.exitFee ? [['平仓应收手续费', r.exitFeeDue]] : []),
    ...(r.raw !== r.gross ? [['未封顶价差盈亏', r.raw]] : []),
    ['扣费前盈亏', r.gross]
  ]
})
function spec() {
  const m = sizeMode.value,
    kind = mode.value
  const size = calcInput(m === 'budget' ? budget.value : qty.value, m === 'budget' ? 8 : 4)
  if (m !== 'available' && (!size || size === '0')) throw Error('请填写正数预算或数量，数量最多 4 位小数')
  const input = calcInput(values.value[kind], kind === 'price' ? 2 : 8)
  if (!input || (kind === 'price' && input === '0'))
    throw Error(kind === 'price' ? '请输入正数平仓价，最多 2 位小数' : '请输入目标数值，最多 8 位小数')
  const target = (kind !== 'price' && loss.value && input !== '0' ? '-' : '') + input
  const o = {
    symbol: props.symbol,
    sizeMode: m,
    ...(m === 'available' ? {} : { size }),
    exitRole: exitRole.value,
    targetMode: kind,
    target
  }
  if (lot) return { ...o, contract: lot.id }
  const price = calcInput(entry.value, 2)
  if (!price || price === '0') throw Error('请输入正数开仓价，最多 2 位小数')
  return {
    ...o,
    entry: price,
    leverage: lev.value,
    side: long.value ? 'long' : 'short',
    openRole: openRole.value
  }
}
function edit() {
  result.value = null
  compare.value = false
  error.value = ''
}
let alive = true
onScopeDispose(() => {
  alive = false
})
const current = () => alive && session === token.value && profile.value?.user?.id === props.owner
async function run(apply) {
  if (busy.value || !current()) return
  error.value = ''
  busy.value = true
  try {
    const s = spec(),
      old = result.value
    const r = await request('/positions/calculator', 'POST', s)
    if (!current()) return
    if (JSON.stringify(s) !== JSON.stringify(spec())) throw Error('参数已修改，请重新计算')
    if (!validScenario(r, s, props.owner)) throw Error('试算结果与当前参数不符，请重新计算')
    result.value = r
    if (apply) {
      if (!sameDraft(old, r)) throw Error('持仓、可用余额、费率或试算结果已变化，请核对新结果')
      emit('apply', { draft: r.draft, rates: r.feeSchedule })
    }
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    if (current()) busy.value = false
  }
}
</script>
<style scoped>
.calc,
.facts,
.summary,
.risk,
.compare-table {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
  line-height: 1.48;
  min-width: 0;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.line,
.pills,
.roles,
.input-row,
.headline,
.footer {
  display: flex;
  align-items: center;
  gap: 6px;
  justify-content: space-between;
}
.pills,
.summary,
.input-row,
.risk {
  border-radius: 6px;
  background: #f5f6f8;
}
.pills {
  padding: 3px;
  gap: 3px;
}
.pills button,
.roles button,
.calc-sign {
  padding: 7px 2px;
  text-align: center;
  justify-content: center;
  font-size: 13px;
  color: #677386;
  background: transparent;
  line-height: 1.35;
  border-radius: 4px;
}
.pills button,
.footer .primary {
  flex: 1;
}
.pills .on {
  color: #181a20;
  font-weight: 650;
  background: #fff;
  box-shadow: 0 1px 3px #0001;
}
.pills .positive {
  background: #16885e;
  color: white;
  font-weight: 650;
}
.pills .negative {
  background: #ce324b;
  color: white;
  font-weight: 650;
}
.input-row {
  padding: 4px 10px;
  font-size: 13px;
}
.input-row input {
  flex: 1;
  min-width: 0;
  width: 0;
  height: 34px;
  text-align: right;
  font-size: 15px;
  font-weight: 600;
  background: transparent;
  padding: 0;
}
.roles button {
  font-size: 12px;
  color: #354359;
  background: #f5f6f8;
  padding: 6px;
}
.summary,
.risk {
  padding: 10px;
  gap: 6px;
}
.risk {
  background: white;
  border: 1px solid #e5e8ed;
}
.headline view {
  display: grid;
  gap: 2px;
  min-width: 0;
}
.headline view:last-child,
.line > text:last-child {
  text-align: right;
}
.headline .h2 {
  font-size: 21px;
}
.facts {
  gap: 7px;
}
.compare-table {
  gap: 2px;
}
.grid {
  display: grid;
  grid-template-columns: 0.6fr 1.15fr 1.15fr 1.1fr;
  align-items: center;
  gap: 4px;
  text-align: right;
  font-size: 12px;
}
.grid text:first-child,
.calc-caption {
  text-align: left;
}
.calc-caption {
  grid-column: 2/-1;
  font-size: 11px;
  font-weight: 400;
}
.scenario {
  padding: 4px 0;
  border-top: 1px solid #edf0f3;
  line-height: 1.38;
}
.selected {
  background: #fff9df;
}
.footer .retry {
  min-width: 26%;
  flex: 1;
}
.footer .primary {
  flex: 2.6;
}
.calc-sign.up {
  color: #148457;
}
.calc-sign.down {
  color: #c63347;
}
@media (max-width: 360px) {
  .roles button,
  .pills button {
    font-size: 12px;
  }
  .headline .h2 {
    font-size: 18px;
  }
  .grid {
    font-size: 11px;
  }
}
</style>
