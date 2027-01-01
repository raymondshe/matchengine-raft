<template>
  <view class="exit-desk stack">
    <view class="panel pad">
      <view class="row-between">
        <text class="h2">逐仓账户</text>
        <button class="text-btn small" @click="rules = true">结算规则</button>
      </view>
      <view v-if="!reference" class="pairs">
        <button
          v-for="s in venueSymbols.margin"
          :key="s"
          :class="['pair', { on: s === symbol }]"
          :disabled="busy"
          @click="choose(s)"
        >
          {{ s }}
        </button>
      </view>
      <view v-if="!reference" class="balances">
        <view class="columns small muted"><text>币种</text><text>可用</text><text>应还本息</text></view>
        <view v-for="s in ['USDT', symbol]" :key="s" class="columns numeric">
          <text>{{ s }}</text
          ><text>{{ account?.assets?.[s]?.free ?? '—' }}</text
          ><text>{{ account?.assets?.[s]?.owed ?? '—' }}</text>
        </view>
      </view>
      <view v-else class="between"
        ><text class="muted small">关联流水或借还凭证</text
        ><button class="text-btn" @click="reference = ''">全部记录</button></view
      >
      <view class="tabs exit-tabs">
        <button
          v-for="(label, k) in exitModes"
          :key="k"
          :class="['tab', 'exit-' + k, { on: k === mode }]"
          :disabled="busy"
          @click="switchMode(k)"
        >
          {{ label }}
        </button>
      </view>
    </view>
    <view v-if="pending" class="panel pad details">
      <text class="strong">{{ pending.body.terms.request.symbol }} / USDT 有待确认的结算</text>
      <text class="small muted">找回已成交的回执，或终止尚未入账的申请，避免重复结算。</text>
      <button class="btn primary exit-resolve" :disabled="busy" @click="resolve">核对原申请</button>
    </view>
    <text v-if="note" class="small">{{ note }}</text>
    <text v-if="problem && !review" role="alert" class="small down exit-error">{{ problem }}</text>
    <template v-if="mode !== 'history'">
      <view class="panel pad details">
        <view v-if="mode === 'close'" class="between">
          <text class="strong">结算为</text>
          <view class="toggle">
            <button
              v-for="c in ['USDT', symbol]"
              :key="c"
              :class="['pair', { on: settle === c }]"
              :disabled="busy"
              @click="settle = c"
            >
              {{ c }}
            </button>
          </view>
        </view>
        <view class="between">
          <text class="strong">标记价偏离上限</text>
          <SelectBox v-model="band" :options="Object.keys(exitBands)" :names="exitBands" />
        </view>
        <button
          class="between sweep"
          role="checkbox"
          :aria-checked="sweep"
          :disabled="busy"
          @click="sweep = !sweep"
        >
          <text>结余自动转回现货</text
          ><text :class="['tick', { selected: sweep }]">{{ sweep ? '✓' : '' }}</text>
        </button>
        <view class="explain small muted">
          <text>{{
            mode === 'repay'
              ? '用逐仓可用余额还本付息。缺少某种币时，只交易补足该笔欠款所需的数量。'
              : '还清本息，再把可成交的余额折为 ' + settle + '。低于最小交易单位的零头保留原币。'
          }}</text>
          <text
            >只动用本交易对的逐仓资产。{{
              sweep ? '两种币的结余都转到现货账户。' : '两种币的结余都留在逐仓账户。'
            }}</text
          >
        </view>
        <button
          class="btn primary wide exit-preview"
          :disabled="busy || !!pending || !!profile?.user?.frozen || !account"
          @click="preview"
        >
          {{ busy ? '处理中…' : '预览' + exitModes[mode] }}
        </button>
        <view class="between small">
          <button class="text-btn" @click="livePage('funds', { mode: 'transfer', to: 'margin:' + symbol })">
            划入保证金
          </button>
          <button class="text-btn exit-open-orders" @click="cancelOpen = true">核对挂单与撤单 ›</button>
        </view>
      </view>
    </template>
    <view v-else class="panel pad details">
      <view class="between"
        ><text class="strong">{{ reference ? '结算回执' : symbol + ' / USDT 结算记录' }}</text
        ><button class="text-btn small" :disabled="loading" @click="read()">刷新</button></view
      >
      <text v-if="historyError" role="alert" class="down small">{{ historyError }}</text>
      <text v-if="!items.length && !historyError" class="muted small">{{
        loading ? '正在读取…' : '暂无结算记录'
      }}</text>
      <view v-for="r in items" :key="r.id" class="exit-row">
        <view class="between"
          ><text class="strong">{{ r.symbol }} / USDT · {{ exitModes[r.mode] }}</text
          ><text class="status">{{ r.mode === 'close' ? '已平仓' : '已还清' }}</text></view
        >
        <text class="muted tiny">{{ when(r.createdMs / 1000) }}</text>
        <view v-if="r.trade" class="between small"
          ><text>{{ r.trade.side === 'buy' ? '买回' : '卖出' }} {{ r.trade.quantity }} {{ r.symbol }}</text
          ><text>{{ r.trade.cash }} USDT</text></view
        >
        <view v-for="l in r.legs" :key="l.asset" class="between small"
          ><text>{{ l.asset }} 还款</text><text class="numeric">{{ l.paid }}</text></view
        >
        <view class="between"
          ><button class="text-btn small exit-detail" @click="receipt = r">查看回执 ›</button
          ><button class="text-btn small exit-support" @click="contact(r)">咨询这笔结算</button></view
        >
      </view>
      <view v-if="trail.length || next" class="between"
        ><button v-if="trail.length" class="chip" :disabled="loading" @click="back">上一页</button
        ><button v-if="next" class="chip" :disabled="loading" @click="forward">下一页</button></view
      >
    </view>
    <Sheet v-if="cancelOpen" title="核对挂单与撤单" @close="cancelOpen = false">
      <text class="small muted block">撤单需要单独确认，完成后请重新预览逐仓结算。</text>
      <CancelOrders :owner="owner" :wallet="'margin:' + symbol" :symbol="symbol" />
    </Sheet>
    <Sheet v-if="rules" title="逐仓结算规则" @close="rules = false">
      <view class="details small">
        <text
          >还款按原币先还利息，再还本金。若资金足够，还清本息无需对手单。开始前请先处理本逐仓的挂单和条件单。</text
        >
        <text
          >需要交易时，在站内现货盘口按价格和时间优先成交，跳过自己的订单。只接受偏离标记价在所选范围内的报价，确认后不会以更差的价格成交。</text
        >
        <text
          >按利息、手续费和最小交易单位向上取足所需的数量。单笔委托至少 5
          USDT，少量欠款可能需要较大的委托，剩余归账户所有。</text
        >
        <text
          >成交不足或无法全部还款时，整笔结算撤回。自动转回涵盖该逐仓的两种币。后续手续费返还按各自规则单独记账。</text
        >
      </view>
    </Sheet>
    <Sheet v-if="review" :title="'确认' + exitModes[review.request.mode]" @close="close">
      <view class="details exit-review">
        <view class="between"
          ><text class="h3">{{ review.request.symbol }} / USDT</text
          ><text class="muted small">{{ seconds ? seconds + ' 秒内有效' : '试算已过期' }}</text></view
        >
        <view v-if="review.trade" class="explain">
          <view class="between"
            ><text class="strong">{{ review.trade.side === 'buy' ? '市价买入' : '市价卖出' }}</text
            ><text class="numeric strong">{{ review.trade.quantity }} {{ review.request.symbol }}</text></view
          >
          <view class="between"
            ><text>标记价</text><text>{{ review.trade.mark }} USDT</text></view
          >
          <view class="between"
            ><text>{{ review.trade.side === 'buy' ? '最高买价' : '最低卖价' }}</text
            ><text class="numeric">{{ review.trade.price }} USDT</text></view
          >
          <view class="between"
            ><text>预计成交额 · {{ review.trade.levels }} 档</text
            ><text class="numeric">{{ review.trade.cash }} USDT</text></view
          >
          <view class="between"
            ><text>标准手续费</text
            ><text
              >{{ review.trade.fee }} {{ review.trade.side === 'buy' ? review.request.symbol : 'USDT' }}</text
            ></view
          >
          <text class="tiny muted">{{
            review.bnb.enabled
              ? '已启用 BNB 抵扣，符合条件时另从现货扣除 BNB 并退回原手续费。'
              : (review.xlan.scopes?.margin ?? review.xlan.mode) !== 'off'
                ? '已启用 XLAN，实际权益以成交凭证为准。'
                : '按实际成交金额结算手续费。'
          }}</text>
        </view>
        <text v-else class="small muted">本次无需下单，直接按逐仓原币结算。</text>
        <XlanFeeHint v-if="review.trade" :review="review" />
        <VipFeeHint v-if="review.trade" :review="review" />
        <view v-for="(l, i) in review.legs" :key="l.asset" class="leg">
          <view class="between"
            ><text class="strong">{{ l.asset }} 预计归还</text
            ><text class="numeric strong">{{ exitAmount(review, i).due }}</text></view
          >
          <text class="tiny muted"
            >本金 {{ l.principal }}　利息 {{ l.interest }}　最多归还 {{ l.ceiling }}</text
          >
          <view class="between"
            ><text>{{ review.request.sweep ? '预计转至现货' : '预计逐仓结余' }}</text
            ><text>{{ exitAmount(review, i).left }} {{ l.asset }}</text></view
          >
        </view>
        <text class="small muted"
          >利息按结算时刻计算。{{
            review.request.settle ? '结算币种为 ' + review.request.settle + '。' : ''
          }}不足最小单位的零头保留原币，未能全部结清则整笔撤回。</text
        >
        <text v-if="problem" class="down small" role="alert">{{ problem }}</text>
        <button
          class="btn primary wide exit-confirm"
          @click="submit"
          :disabled="busy || !!profile?.user?.frozen || !seconds"
        >
          {{ busy ? '正在结算…' : review.trade ? '确认成交并结算' : '确认结算' }}
        </button>
        <button class="text-btn" :disabled="busy" @click="close">返回修改</button>
      </view>
    </Sheet>
    <Sheet v-if="receipt" title="逐仓结算回执" @close="receipt = null">
      <view class="details exit-receipt">
        <view class="between"
          ><text class="h3">{{ receipt.symbol }} / USDT</text><text class="status">本息已结清</text></view
        >
        <text class="small muted"
          >{{ when(receipt.createdMs / 1000) }} ·
          {{ receipt.settle ? '结算为 ' + receipt.settle : '按原币还清' }}</text
        >
        <view v-if="receipt.trade" class="explain">
          <view class="between"
            ><text
              >{{ receipt.trade.side === 'buy' ? '买入' : '卖出' }} · {{ receipt.trade.fills }} 笔成交</text
            ><text>{{ receipt.trade.quantity }} {{ receipt.symbol }}</text></view
          >
          <view class="between"
            ><text>实际成交额</text><text>{{ receipt.trade.cash }} USDT</text></view
          >
          <view class="between"
            ><text>原币手续费</text><text>{{ receipt.trade.fee }} {{ receipt.trade.feeAsset }}</text></view
          >
          <button class="text-btn small exit-trade" @click="tradePage(receipt)">查看逐笔成交和抵扣 ›</button>
        </view>
        <view v-for="l in receipt.legs" :key="l.asset" class="leg">
          <view class="between"
            ><text class="strong">{{ l.asset }} 已归还</text
            ><text class="numeric strong">{{ l.paid }}</text></view
          >
          <text class="tiny muted">本金 {{ l.principal }}　利息 {{ l.interest }}</text>
          <view class="between"
            ><text>{{ receipt.sweep ? '已转回现货' : '逐仓结余' }}</text
            ><text>{{ receipt.sweep ? l.transferred : l.remaining }} {{ l.asset }}</text></view
          >
          <text v-if="l.credit" class="tiny muted">逐仓流水 #{{ l.debit }} → 现货流水 #{{ l.credit }}</text>
          <text v-if="l.repayment" class="tiny muted" selectable>还款 {{ l.repayment }}</text>
        </view>
        <text class="tiny muted" selectable>结算 {{ receipt.id }}</text>
        <view class="between"
          ><button class="text-btn small" @click="livePage('orders', { section: 'flows' })">资金流水</button
          ><button class="text-btn small exit-ask" @click="contact(receipt)">咨询这笔结算</button></view
        >
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import VipFeeHint from './VipFeeHint.vue'
import XlanFeeHint from './XlanFeeHint.vue'
import { computed, ref, shallowRef, onScopeDispose, watch } from 'vue'
import Sheet from '../Sheet.vue'
import SelectBox from './SelectBox.vue'
import CancelOrders from './CancelOrders.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useMarginAccount } from '../../services/marginRisk.js'
import { useExitPages } from '../../services/exitPages.js'
import { venueSymbols } from '../../utils/venueMarkets.js'
import {
  exitModes,
  exitBands,
  exitAmount,
  validExitPage,
  validExitQuote,
  validExitReceipt
} from '../../utils/marginExit.js'
import {
  command,
  request,
  profile,
  token,
  livePage,
  when,
  rememberCommand,
  forgetCommand,
  refresh,
  platformApiOrigin,
  contactReceipt
} from '../../services/platform.js'
const props = defineProps({ owner: String, initialSymbol: String, reference: String, initial: String })
const owner = props.owner,
  session = token.value,
  slot = 'exchange.isolated-exit.v1.' + platformApiOrigin + '.' + owner
const reference = ref(props.reference || ''),
  symbol = ref(venueSymbols.margin.includes(props.initialSymbol) ? props.initialSymbol : 'ETH')
const mode = ref(
  reference.value ? 'history' : Object.prototype.hasOwnProperty.call(exitModes, props.initial) ? props.initial : 'repay'
)
const visible = useChartVisibility(),
  settle = ref('USDT'),
  sweep = ref(false),
  band = ref('100')
const { account } = useMarginAccount(
  symbol,
  computed(() => owner),
  visible
)
const rules = ref(false),
  cancelOpen = ref(false),
  review = shallowRef(null),
  receipt = shallowRef(null)
const busy = ref(false),
  problem = ref(''),
  note = ref(''),
  pending = shallowRef(null),
  seconds = ref(0)
let active = true,
  deadline = 0,
  timer
const current = () => active && token.value === session && profile.value?.user?.id === owner
const scope = computed(() =>
  visible.value && mode.value === 'history' && current()
    ? '/margin/exits?scope=mine' +
      (reference.value ? '&reference=' + encodeURIComponent(reference.value) : '&symbol=' + symbol.value)
    : ''
)
const {
  items,
  next,
  trail,
  error: historyError,
  busy: loading,
  read,
  forward,
  back
} = useExitPages(scope, {
  token,
  request,
  validate: (p) => validExitPage(p, owner, reference.value ? '' : symbol.value, reference.value),
  interval: 15000
})
const contact = (r) => contactReceipt({ type: 'margin_exit', id: r.id })
const tradePage = (r) =>
  livePage('orders', { section: 'executions', mode: 'margin', symbol: r.symbol, order: r.trade.order })
function choose(s) {
  if (busy.value) return
  symbol.value = s
  settle.value = 'USDT'
  reference.value = ''
  problem.value = ''
  note.value = ''
  review.value = null
}
function switchMode(k) {
  if (busy.value) return
  mode.value = k
  problem.value = ''
  note.value = ''
  if (k !== 'history') reference.value = ''
}
function stored() {
  const q = uni.getStorageSync(slot)
  return q &&
    q.owner === owner &&
    q.body?.kind === 'margin_exit' &&
    q.body?.terms?.owner === owner &&
    typeof q.key === 'string' &&
    /^[\w-]{12,96}$/.test(q.nonce)
    ? q
    : null
}
function release(q) {
  if (uni.getStorageSync(slot)?.nonce === q.nonce) uni.removeStorageSync(slot)
  forgetCommand(q.key, q.nonce)
  pending.value = null
}
function close() {
  if (!busy.value) {
    review.value = null
    problem.value = ''
  }
}
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
async function preview() {
  if (!current() || busy.value || pending.value) return
  const params = {
    symbol: symbol.value,
    mode: mode.value,
    settle: mode.value === 'close' ? settle.value : '',
    sweep: sweep.value,
    bandBps: Number(band.value)
  }
  problem.value = note.value = ''
  busy.value = true
  const started = Date.now()
  try {
    const q = await request('/margin/exits/preview', 'POST', params)
    if (!current() || !visible.value) return
    if (!validExitQuote(q, owner, params)) throw Error('试算与当前逐仓或本息不一致，请重新核对')
    deadline = started + q.terms.expiresMs - q.serverMs
    tick()
    review.value = { ...q.terms, stamp: q.stamp }
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
async function posted(q, r) {
  if (!validExitReceipt(r, owner, q.body.terms)) throw Error('回执与原确认不一致，请核对原申请')
  release(q)
  review.value = null
  problem.value = ''
  symbol.value = r.symbol
  reference.value = ''
  mode.value = 'history'
  receipt.value = r
  await refresh().catch(() => {})
}
async function submit() {
  if (!current() || busy.value || !review.value || !seconds.value || Date.now() >= deadline) return
  busy.value = true
  problem.value = ''
  let q
  try {
    const old = stored()
    if (old) {
      pending.value = old
      review.value = null
      return
    }
    const { stamp, ...terms } = review.value
    const body = { kind: 'margin_exit', terms, stamp }
    q = { ...rememberCommand(body), owner, body }
    uni.setStorageSync(slot, q)
    if (stored()?.nonce !== q.nonce) throw Error('无法保存结算请求，请检查本机存储空间')
    const r = await command(body, q.nonce)
    if (current()) await posted(q, r)
  } catch (e) {
    if (!current()) return
    if (q && (!e.status || e.commandNonce || e.status >= 500 || e.status === 401 || e.status === 408))
      pending.value = q
    else if (q) release(q)
    review.value = null
    problem.value = e.message
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const q = pending.value
  if (!current() || !q || busy.value) return
  busy.value = true
  problem.value = ''
  try {
    const r = await request('/margin/exits/resolve', 'POST', q.body, q.nonce)
    if (!current()) return
    if (r.operation !== q.nonce || r.owner !== owner) throw Error('请从原账户查询结算')
    if (r.status === 'posted') await posted(q, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(q)
      note.value = '原请求未入账，已终止。可重新试算。'
      await refresh()
    } else throw Error('请继续核对原结算申请')
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
watch(review, (value) => {
  clearInterval(timer)
  if (value) timer = setInterval(tick, 250)
})
watch(
  visible,
  (v) => {
    if (v && current() && !busy.value) pending.value = stored()
    if (!v && !busy.value) review.value = null
  },
  { immediate: true }
)
onScopeDispose(() => {
  active = false
  clearInterval(timer)
})
</script>
<style scoped>
.exit-desk {
  font-size: 13px;
  line-height: 1.52;
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
}
.pairs,
.columns,
.toggle,
.details,
.balances,
.leg,
.exit-row,
.explain {
  display: grid;
  gap: 9px;
  min-width: 0;
}
.pairs {
  grid-template-columns: repeat(4, minmax(0, 1fr));
  margin: 12px 0;
}
.toggle {
  grid-template-columns: repeat(2, minmax(60px, 1fr));
  gap: 5px;
}
.pair {
  text-align:center;
  background: #f6f7f9;
  border-radius: 6px;
  padding: 8px 4px;
  color: #535d6c;
  font-size: 13px;
  line-height: 1.25;
}
.pair.on,
.tick.selected {
  color: #202630;
  background: #fff0bb;
  font-weight: 600;
}
.columns {
  grid-template-columns: 1fr 1.4fr 1.4fr;
  gap: 4px;
}
.columns text:not(:first-child) {
  text-align: right;
}
.exit-tabs {
  margin-top: 14px;
  border-top: 1px solid #eef0f3;
  padding-top: 11px;
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 4px;
}
.exit-tabs .tab {
  font-size: 13px;
  white-space: normal;
  padding: 7px 3px;
  text-align: center;
}
.between {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  min-width: 0;
}
.between > * {
  min-width: 0;
  overflow-wrap: anywhere;
}
.between > *:last-child {
  text-align: right;
}
.sweep {
  width: 100%;
  font-size: 13px;
  font-weight: 600;
  min-height: 36px;
}
.tick {
  border: 1px solid #aab3bf;
  width: 17px;
  height: 17px;
  border-radius: 4px;
  display: grid;
  place-content: center;
  flex-shrink: 0;
  line-height: 1;
}
.tick.selected {
  border-color: #efbe34;
  background: #fcd535;
}
.explain {
  background: #f6f7f9;
  border-radius: 6px;
  padding: 10px;
  gap: 6px;
}
.leg,
.exit-row {
  gap: 5px;
  border-top: 1px solid #edf0f2;
  padding-top: 10px;
}
.status {
  color: #098962;
  background: #eaf8f2;
  padding: 2px 6px;
  font-size: 12px;
  border-radius: 4px;
  flex-shrink: 0;
}
.exit-review,
.exit-receipt {
  font-size: 13px;
  line-height: 1.52;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
</style>
