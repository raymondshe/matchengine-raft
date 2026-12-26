<template>
  <view class="reverse-panel">
    <view v-if="pending" class="panel pad block-list pending-reverse">
      <text class="h3">上次反手的结果待核对</text>
      <text class="small muted">将查回已成交的原回执，或终止还未入账的请求。核对期间无需重新下单。</text>
      <button :disabled="busy" class="btn primary wide resolve-reverse" @click="resolve">核对原请求</button>
    </view>
    <view v-if="problem" class="panel pad issue" role="alert">
      <text class="down small">{{ problem }}</text>
      <button v-if="contract && !pending && !done" class="text-btn" :disabled="busy" @click="load">
        刷新持仓
      </button>
    </view>
    <text v-if="note" class="small muted">{{ note }}</text>
    <view v-if="contract && cooling && !pending && !done" class="panel pad block-list">
      <text class="small gold">开仓冷静期内暂停反手，已有持仓仍可平仓。</text>
      <button class="text-btn" @click="livePage('cooling',{mode:'futures'})">查看冷静期 ›</button>
    </view>
    <view v-else-if="contract && !done && !pending" class="panel pad block-list reversal-entry">
      <template v-if="info">
        <view class="row-line">
          <text class="h3">{{ info.symbol }}/USDT 永续</text>
          <button class="text-btn" @click="load" :disabled="busy">刷新</button>
        </view>
        <view class="switching">
          <view
            ><text class="muted small block">市价平仓</text
            ><text class="large" :class="info.side === 'long' ? 'up' : 'down'"
              >{{ direction[info.side] }} {{ info.leverage ? info.leverage + '×' : '' }}</text
            ></view
          >
          <Icon name="swap" :size="20" color="#848e9c" />
          <view
            ><text class="muted small block">反向开仓</text
            ><text class="large" :class="info.side === 'long' ? 'down' : 'up'"
              >{{ info.side === 'long' ? '空仓' : '多仓' }} {{ leverage }}×</text
            ></view
          >
        </view>
        <view class="row-line"
          ><text class="muted">每笔数量</text
          ><text class="strong">{{ info.quantity }} {{ info.symbol }}</text></view
        >
        <view class="row-line"
          ><text class="muted">开仓价 / 标记价</text
          ><text>{{ info.entry }} / {{ info.mark?.price || '—' }}</text></view
        >
        <view class="row-line"
          ><text class="muted">原仓保证金</text><text>{{ info.margin }} USDT</text></view
        >
        <view class="row-line"
          ><text class="muted">合约可用</text><text>{{ info.free }} USDT</text></view
        >
        <text v-if="info.blocked" class="down small">{{ info.blocked }}</text>
        <template v-else>
          <text class="strong caption">新仓杠杆</text>
          <view class="choices">
            <button
              v-for="n in leverages"
              :key="n"
              class="chip rev-lev"
              :class="{ on: leverage === n }"
              :disabled="busy"
              :aria-pressed="leverage === n"
              @click="leverage = n"
            >
              {{ n }}×
            </button>
          </view>
          <text class="strong caption">允许偏离标记价</text>
          <view class="choices">
            <button
              v-for="b in bands"
              :key="b"
              class="chip rev-band"
              :class="{ on: band === b }"
              :disabled="busy"
              :aria-pressed="band === b"
              @click="band = b"
            >
              {{ b / 100 }}%
            </button>
          </view>
          <view class="row-line small"
            ><text class="muted">当前价格范围</text
            ><text>{{ bounds ? bounds.join(' – ') + ' USDT' : '无有效档位' }}</text></view
          >
          <text class="small muted"
            >两笔均在站内撮合，跳过本人挂单。深度或保证金不足时整体撤回。旧仓的止盈止损和自动追加保证金设置不会转至新仓。</text
          >
          <button
            class="btn primary wide preview-reverse"
            :disabled="busy || !bounds || frozen"
            @click="preview"
          >
            {{ busy ? '正在核对…' : '试算平仓和开仓' }}
          </button>
        </template>
      </template>
      <text v-else-if="busy" class="muted small">正在读取持仓…</text>
      <button v-else class="text-btn" @click="goFutures">查看当前仓位</button>
    </view>
    <view class="panel pad block-list reversal-history">
      <view class="row-line"
        ><text class="h3">{{ reference ? '指定反手回执' : '反手记录' }}</text>
        <button class="text-btn" :disabled="loading" @click="reference ? (reference = '') : read()">
          {{ reference ? '全部记录' : '刷新' }}
        </button>
      </view>
      <view v-if="!reference" class="choices">
        <button
          v-for="s in ['', ...coins]"
          :key="s || 'all'"
          class="chip"
          :class="{ on: market === s }"
          @click="market = s"
        >
          {{ s || '全部' }}
        </button>
      </view>
      <text v-if="historyError" class="small down">{{ historyError }}</text>
      <text v-else-if="!items.length" class="small muted empty">{{
        loading ? '正在读取…' : '暂无反手记录'
      }}</text>
      <view v-for="r in items" :key="r.id" class="history-row" role="button" @click="receipt = r">
        <view class="row-line"
          ><text class="strong"
            >{{ r.symbol }}/USDT · {{ r.direction === 'long' ? '空转多' : '多转空' }}
            {{ r.terms.request.leverage }}×</text
          >
          <text>{{ r.quantity }} {{ r.symbol }} ›</text></view
        >
        <view class="row-line small muted"
          ><text>{{ stamp(r.createdMs) }}</text
          ><text
            >平仓盈亏 <text :class="sign(r.terms.close.pnl)">{{ r.terms.close.pnl }}</text> USDT</text
          ></view
        >
      </view>
      <view class="row-line" v-if="next || trail.length">
        <button class="text-btn" @click="back" :disabled="loading || !trail.length">上一页</button>
        <text class="tiny muted">第 {{ trail.length + 1 }} 页</text>
        <button class="text-btn" @click="forward" :disabled="loading || !next">下一页</button>
      </view>
      <button class="text-btn" v-if="!contract || done" @click="goFutures">前往永续合约 ›</button>
    </view>
    <Sheet v-if="shown" :title="receipt ? '合约反手回执' : '确认反手'" @close="close">
      <view class="block-list reverse-detail">
        <view class="row-line">
          <text class="h3"
            >{{ shown.symbol }}/USDT · {{ shown.direction === 'long' ? '空转多' : '多转空' }}</text
          >
          <text class="strong" :class="shown.direction === 'long' ? 'up' : 'down'"
            >{{ shown.request.leverage }}× 逐仓</text
          >
        </view>
        <text class="tiny muted"
          >{{ receipt ? stamp(receipt.createdMs) + ' · 已全额成交' : '试算标记价 ' + shown.mark + ' USDT' }} ·
          {{ shown.low }} – {{ shown.high }} USDT</text
        >
        <view class="compare">
          <text></text><text class="strong">平{{ shown.side === 'long' ? '多' : '空' }}仓</text
          ><text class="strong">开{{ shown.direction === 'long' ? '多' : '空' }}仓</text> <text>数量</text
          ><text>{{ shown.quantity }}</text
          ><text>{{ shown.quantity }}</text> <text>{{ receipt ? '成交均价' : '预计均价' }}</text
          ><text>{{ shown.close.average }}</text
          ><text>{{ shown.open.average }}</text> <text>成交笔数</text><text>{{ shown.close.count }}</text
          ><text>{{ shown.open.count }}</text> <text>保证金</text><text>释放 {{ shown.close.margin }}</text
          ><text>占用 {{ shown.open.margin }}</text> <text>手续费</text><text>{{ shown.close.fee }}</text
          ><text>{{ shown.open.fee }}</text>
          <template v-for="f in extras" :key="f.key">
            <text>{{ f.label }}</text
            ><text>{{ shown.close[f.key] }}</text
            ><text>{{ shown.open[f.key] }}</text>
          </template>
        </view>
        <text class="tiny muted"
          >数量单位为 {{ shown.symbol }}，金额默认以 USDT 计。返费另记入资金账户。</text
        >
        <view class="row-line"
          ><text>平仓盈亏</text
          ><text class="strong" :class="sign(shown.close.pnl)">{{ shown.close.pnl }} USDT</text></view
        >
        <view class="row-line"
          ><text>合约可用</text
          ><text class="strong">{{ shown.freeBefore }} → {{ shown.freeAfter }}</text></view
        >
        <view class="row-line"
          ><text>新仓首个强平触发价</text
          ><text class="strong">{{
            shown.nearestTrigger ? shown.nearestTrigger + ' USDT' : '有效价格内无触发点'
          }}</text></view
        >
        <template v-if="receipt">
          <view class="row-line">
            <button class="text-btn rev-close-trades" @click="trades(receipt.closeOrder)">平仓成交 ›</button>
            <button class="text-btn rev-open-trades" @click="trades(receipt.openOrder)">开仓成交 ›</button>
            <button
              class="text-btn rev-support"
              @click="contactReceipt({ type: 'position_reverse', id: receipt.id })"
            >
              咨询客服
            </button>
          </view>
          <text class="tiny muted" selectable>反手编号 {{ receipt.id }}</text>
          <text class="tiny muted"
            >合约账本 #{{ receipt.before }} → #{{ receipt.between }} → #{{ receipt.after }}</text
          >
          <text class="strong">反向开仓明细</text>
          <view v-for="l in receipt.lots" :key="l.id" class="lot-record">
            <view class="row-line"
              ><text class="strong">{{ l.quantity }} {{ receipt.symbol }} · {{ l.entry }} USDT</text>
              <button class="text-btn rev-guard" @click="livePage('guard', { order: l.id })">
                查看保护 ›
              </button></view
            >
            <text class="small muted">成交 #{{ l.fill }} · 保证金 {{ l.margin }} USDT</text>
            <text class="small muted block"
              >开仓时强平触发价 {{ l.ownTrigger ? l.ownTrigger + ' USDT' : '—' }}</text
            >
            <text class="tiny muted block" selectable>仓位 {{ l.id }}</text>
          </view>
        </template>
        <template v-else>
          <text class="caution"
            >强平价按试算时保证金计算。配对方触线或保证金变化也会影响仓位。{{
              shown.stops ? '原仓 ' + shown.stops + ' 项止盈止损将到期。' : ''
            }}{{ shown.guard !== 'off' ? '原仓合约保护随平仓结束。' : '' }}新仓需单独设置保护。{{
              shown.entryProtections
                ? '当前方向还有 ' + shown.entryProtections + ' 组开仓附带条件，触发后可能减仓。'
                : ''
            }}</text
          >
          <button
            class="btn primary wide submit-reverse"
            :disabled="busy || frozen || !seconds"
            @click="submit"
          >
            {{ busy ? '正在处理…' : seconds ? '确认反手 · ' + seconds + ' 秒' : '试算已过期' }}
          </button>
          <button class="text-btn" @click="close" :disabled="busy">返回修改</button>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, shallowRef, ref, watch, onScopeDispose } from 'vue'
import Icon from '../Icon.vue'
import {useCooling} from '../../services/cooling.js'
import Sheet from '../Sheet.vue'
import { main } from '../../utils/navigation.js'
import { chartDate } from '../../utils/chartTime.js'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import {
  command,
  contactReceipt,
  livePage,
  profile,
  token,
  refresh,
  request,
  rememberCommand,
  forgetCommand,
  platformApiOrigin
} from '../../services/platform.js'
import {
  validTerms,
  validPreview,
  validPosition,
  validReversal,
  validReversalPage,
  reversalCommand,
  reversalBand,
  bands,
  leverages,
  direction,
  coins
} from '../../utils/reversals.js'
const props = defineProps({ owner: String, contract: String, reference: String })
const owner = props.owner,
  contract = props.contract,
  session = token.value,
  visible = useChartVisibility()
const cooling=useCooling('futures')
const slot = 'exchange.reverse.v1.' + platformApiOrigin + '.' + owner
const reference = ref(props.reference || ''),
  market = ref(''),
  info = shallowRef(null),
  band = ref(100),
  leverage = ref(1)
const problem = ref(''),
  busy = ref(false),
  done = ref(false),
  note = ref(''),
  seconds = ref(0)
const receipt = shallowRef(null),
  review = shallowRef(null),
  pending = shallowRef(null)
const frozen = computed(() => !!profile.value?.user.frozen)
const bounds = computed(() => reversalBand(info.value?.mark?.price, band.value))
const shown = computed(() => receipt.value?.terms || review.value?.terms)
const sign = (n) => (n.startsWith('-') ? 'down' : n === '0' ? '' : 'up')
const stamp = (n) => chartDate(n, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const extras = computed(() =>
  Object.entries({
    bnbFee: 'BNB 实付',
    waived: '费用减免',
    xlanDelta: 'XLAN 变动',
    xlanRefund: '抵扣返还',
    vipUsdt: 'VIP 返费',
    vipBnb: 'VIP 返 BNB'
  })
    .filter(([k]) => shown.value && [shown.value.close, shown.value.open].some((l) => l[k] !== '0'))
    .map(([key, label]) => ({ key, label }))
)
const trades = (order) =>
  livePage('orders', { section: 'executions', mode: 'perp', symbol: receipt.value.symbol, order })
const goFutures = () => main('futures', info.value ? { symbol: info.value.symbol + 'USDT' } : {})
let live = true,
  timer,
  deadline = 0
const current = () => live && session === token.value && profile.value?.user?.id === owner
const scope = computed(() =>
  visible.value && current()
    ? '/positions/reversals?scope=mine' +
      (reference.value
        ? '&reference=' + encodeURIComponent(reference.value)
        : market.value
          ? '&symbol=' + market.value
          : '')
    : ''
)
const {
  items,
  busy: loading,
  read,
  error: historyError,
  trail,
  next,
  back,
  forward
} = useExitPages(scope, {
  token,
  request,
  validate: (p) => validReversalPage(p, owner, reference.value, market.value),
  interval: 20000
})
async function load() {
  if (!contract || !current() || busy.value || done.value || pending.value) return
  busy.value = true
  problem.value = ''
  try {
    const v = await request('/positions/margin?contract=' + encodeURIComponent(contract))
    if (!current()) return
    if (!validPosition(v, owner, contract)) throw Error('持仓资料与账户不一致')
    info.value = v
    leverage.value = v.leverage || 1
  } catch (e) {
    if (current()) {
      problem.value = e.message
      info.value = null
    }
  } finally {
    busy.value = false
  }
}
function close() {
  if (busy.value) return
  review.value = null
  receipt.value = null
}
const tick = () => {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
watch(review, (v) => {
  clearInterval(timer)
  if (v) timer = setInterval(tick, 250)
})
async function preview() {
  if (busy.value || pending.value || !current() || !info.value || frozen.value) return
  const params = { contract, leverage: leverage.value, bandBps: band.value }
  const start = Date.now()
  problem.value = note.value = ''
  busy.value = true
  try {
    const q = await request('/positions/reversals/preview', 'POST', params)
    if (!current() || !visible.value) return
    if (!validPreview(q, owner, params, info.value)) throw Error('持仓或试算已变化，请刷新持仓后重试')
    deadline = start + q.terms.expiresMs - q.serverMs
    tick()
    review.value = q
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (
    p.owner !== owner ||
    p.body?.kind !== 'position_reverse' ||
    !validTerms(p.body.terms, owner) ||
    p.body.terms.request.contract !== p.body.contract ||
    typeof p.key !== 'string' ||
    !/^[-\w]{12,96}$/.test(p.nonce)
  )
    throw Error('本机待核对记录异常，请在反手记录中核实成交')
  return p
}
function release(q) {
  if (uni.getStorageSync(slot)?.nonce === q.nonce) uni.removeStorageSync(slot)
  forgetCommand(q.key, q.nonce)
  pending.value = null
}
async function posted(q, r) {
  if (!current()) return
  if (!validReversal(r, owner, q.body.terms)) throw Error('反手回执与确认不一致，请核对原请求')
  review.value = null
  release(q)
  done.value = r.contract === contract
  receipt.value = r
  reference.value = market.value = ''
  await Promise.all([read(), refresh(false).catch(() => {})])
}
async function submit() {
  if (
    busy.value ||
    !current() ||
    !visible.value ||
    pending.value ||
    !review.value ||
    Date.now() >= deadline ||
    frozen.value
  )
    return
  busy.value = true
  problem.value = ''
  let q,
    sent = false
  try {
    const old = stored()
    if (old) {
      pending.value = old
      review.value = null
      return
    }
    const body = reversalCommand(review.value)
    q = { ...rememberCommand(body), owner, body }
    uni.setStorageSync(slot, q)
    if (stored()?.nonce !== q.nonce) throw Error('无法存下原请求，本次未提交')
    sent = true
    await posted(q, await command(body, q.nonce))
  } catch (e) {
    if (!current()) return
    review.value = null
    if (q && sent && (!e.status || e.commandNonce || e.status >= 500 || [401, 408, 409].includes(e.status)))
      pending.value = q
    else if (q) release(q)
    problem.value = e.message
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const q = pending.value
  if (!current() || busy.value || !q) return
  busy.value = true
  problem.value = ''
  try {
    const r = await request('/positions/reversals/resolve', 'POST', q.body, q.nonce)
    if (!current()) return
    if (r.owner !== owner || r.operation !== q.nonce) throw Error('原请求所属账户不符')
    if (r.status === 'posted') await posted(q, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(q)
      note.value = '原请求未入账，已经终止。可以重新试算。'
    } else throw Error('请继续核对原请求')
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
    if (!pending.value && !done.value && !info.value) load()
  }
}
watch(
  visible,
  (v) => {
    if (!v) {
      review.value = null
      return
    }
    if (!current() || busy.value) return
    try {
      pending.value = stored()
      if (!pending.value && !receipt.value) load()
    } catch (e) {
      problem.value = e.message
    }
  },
  { immediate: true }
)
onScopeDispose(() => {
  live = false
  clearInterval(timer)
})
</script>
<style scoped>
.reverse-panel,
.block-list {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
  font-size: 13px;
  line-height: 1.52;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.row-line,
.issue,
.switching {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.switching {
  padding: 13px 16px;
  background: #f7f8fa;
  border-radius: 7px;
}
.switching > view:last-child {
  text-align: right;
}
.large {
  font-size: 19px;
  line-height: 1.6;
  font-weight: 650;
}
.caption {
  margin-top: 5px;
}
.choices {
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 5px;
}
.choices .chip {
  min-width: 0;
  justify-content: center;
  text-align: center;
  padding: 8px 0;
  font-size: 13px;
}
.choices .on {
  color: #181a20;
  box-shadow: inset 0 0 0 1px #e9b105;
  background: #fff8de;
  font-weight: 600;
}
.text-btn {
  font-size: 12px;
  padding: 0;
  min-height: 28px;
  margin: 0;
}
.empty {
  padding: 13px 0;
  text-align: center;
}
.history-row,
.lot-record {
  border-top: 1px solid #eceef1;
  padding: 10px 0 4px;
}
.history-row > .row-line + .row-line {
  margin-top: 5px;
}
.compare {
  display: grid;
  grid-template-columns: 1.1fr 1fr 1fr;
  gap: 8px 5px;
  font-weight: 500;
  font-size: 13px;
  text-align: right;
  padding: 11px 10px;
  background: #f6f7f9;
  border-radius: 6px;
}
.compare > text:nth-child(3n + 1) {
  text-align: left;
  color: #707a8a;
}
.caution {
  font-size: 12px;
  color: #614b0c;
  background: #fff9e8;
  border-radius: 6px;
  padding: 9px;
}
@media (max-width: 355px) {
  .compare {
    padding: 8px 6px;
    font-size: 12px;
  }
  .switching {
    padding: 11px;
  }
  .large {
    font-size: 17px;
  }
}
</style>
