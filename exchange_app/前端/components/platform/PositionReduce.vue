<template>
  <view class="reduce-root">
    <view v-if="pending" class="panel pad stack pending-reduce">
      <text class="h3">有一笔减仓待核对</text>
      <text class="small muted"
        >{{ pending.body.symbol }} · {{ direction[pending.body.terms.request.direction] }} ·
        {{ pending.body.terms.quantity }} {{ pending.body.symbol }}</text
      >
      <text class="small">核对只查原申请。若尚未入账，系统会终止它，避免重复减仓。</text>
      <button class="btn primary wide resolve-reduce" :disabled="busy" @click="resolve">核对原申请</button>
    </view>
    <text v-if="note" class="small muted">{{ note }}</text>
    <view v-if="!reference && !pending" class="panel pad stack reduce-form">
      <view class="line"
        ><text class="h3">选择仓位</text
        ><button class="text-btn refresh-reduce" :disabled="busy" @click="load()">刷新</button></view
      >
      <view v-if="groups.length" class="groups">
        <button
          v-for="g in groups"
          :key="groupKey(g)"
          class="group"
          :class="{ chosen: groupKey(g) === selected }"
          :disabled="busy"
          @click="select(g)"
        >
          <view class="line"
            ><text class="strong">{{ g.symbol }}/USDT</text
            ><text class="small" :class="g.direction === 'long' ? 'up' : 'down'">{{
              direction[g.direction]
            }}</text></view
          >
          <text class="tiny muted block">{{ g.positions }} 笔 · 可平 {{ g.available }}</text>
        </button>
      </view>
      <text v-else class="small muted">{{
        busy ? '正在读取持仓…' : problem ? '持仓读取失败' : '暂无永续合约持仓'
      }}</text>
      <template v-if="info">
        <view class="facts">
          <view
            ><text class="muted tiny">持仓量（{{ info.symbol }}）</text
            ><text class="strong">{{ info.quantity }}</text></view
          >
          <view
            ><text class="muted tiny">挂单占用</text><text class="strong">{{ info.locked }}</text></view
          >
          <view
            ><text class="muted tiny">保证金（USDT）</text><text class="strong">{{ info.margin }}</text></view
          >
          <view
            ><text class="muted tiny">开仓均价</text><text class="strong">{{ info.average }}</text></view
          >
          <view
            ><text class="muted tiny">标记价格</text><text class="strong">{{ info.mark || '—' }}</text></view
          >
          <view
            ><text class="muted tiny">未实现盈亏</text
            ><text class="strong" :class="sign(info.pnl)">{{ info.pnl ?? '—' }}</text></view
          >
        </view>
        <view class="line"
          ><text class="strong">减仓数量</text
          ><view class="switch">
            <button
              v-for="k in ['percent', 'quantity']"
              :key="k"
              :class="{ chosen: mode === k }"
              :disabled="busy"
              @click="mode = k"
            >
              {{ k === 'percent' ? '按比例' : '按数量' }}
            </button>
          </view></view
        >
        <view v-if="mode === 'percent'" class="choices percentages">
          <button
            v-for="v in [25, 50, 75, 100]"
            :key="v"
            :disabled="busy"
            :class="{ on: percent === v }"
            @click="percent = v"
          >
            {{ v }}%
          </button>
          <button :class="{ on: percent === null }" :disabled="busy" @click="percent = null">自定义</button>
        </view>
        <view v-if="mode === 'percent' && percent === null" class="qty-input custom-pct">
          <input
            type="number"
            :maxlength="3"
            placeholder="输入 1 至 100 的整数"
            :disabled="busy"
            v-model="custom"
          />
          <text class="muted">%</text>
        </view>
        <view v-if="mode === 'quantity'" class="qty-input">
          <input type="digit" :maxlength="15" placeholder="最小 0.0001" :disabled="busy" v-model="qty" />
          <text class="small muted">{{ info.symbol }}</text
          ><button class="text-btn" :disabled="busy" @click="qty = info.available">全部</button>
        </view>
        <view class="line small"
          ><text class="muted">预计减仓</text
          ><text class="strong">{{ amount || '—' }} {{ info.symbol }}</text></view
        >
        <view class="choices allocation">
          <button
            v-for="(label, k) in allocations"
            :key="k"
            :class="{ on: allocation === k }"
            :disabled="busy"
            @click="allocation = k"
          >
            {{ label }}
          </button>
        </view>
        <text class="tiny muted"
          >{{
            allocation === 'proportional'
              ? '按各笔可平量分配，尾差优先分给余数最大的仓位。'
              : allocation === 'oldest'
                ? '先平开仓最早的仓位，直到达到目标数量。'
                : '先平开仓最晚的仓位，直到达到目标数量。'
          }}已有平仓挂单保留。</text
        >
        <view class="line"
          ><text class="strong">价格保护</text
          ><text class="small muted" v-if="bounds">{{ bounds[0] }} – {{ bounds[1] }} USDT</text></view
        >
        <view class="choices bands">
          <button v-for="v in bands" :key="v" :class="{ on: band === v }" :disabled="busy" @click="band = v">
            {{ v / 100 }}%
          </button>
        </view>
        <text v-if="cooling" class="tiny gold">冷静期内允许减仓，开仓仍暂停。</text>
        <text v-if="blocked" class="small down">{{ blocked }}</text>
        <button class="btn primary wide preview-reduce" :disabled="!!blocked || busy" @click="preview">
          {{ busy ? '正在核对…' : '试算减仓' }}
        </button>
        <text class="tiny muted"
          >按标记价保护范围市价成交，跳过本人挂单和会拆分本人其他仓位的平仓单。每组最多减 32 笔仓位、成交 64 笔，深度不足时整组撤回。</text
        >
      </template>
      <button v-else-if="groups.length" class="text-btn" @click="select(groups[0])">
        原方向仓位已变化，重新选择
      </button>
      <button v-else-if="!busy" class="text-btn" @click="goFutures">前往永续合约 ›</button>
    </view>
    <view v-if="problem" class="stack panel pad error-reduce">
      <text class="small down">{{ problem }}</text>
      <button v-if="!pending" class="text-btn" :disabled="busy" @click="load()">刷新持仓后重试</button>
    </view>
    <view class="panel pad stack reduce-history">
      <view class="line"
        ><text class="h3">{{ reference ? '指定减仓回执' : '减仓记录' }}</text>
        <button class="text-btn" :disabled="loading" @click="reference ? allRecords() : read()">
          {{ reference ? '全部记录' : '刷新' }}
        </button>
      </view>
      <view class="choices" v-if="!reference">
        <button
          v-for="s in ['', ...coins]"
          :key="s || 'all'"
          :class="{ on: market === s }"
          @click="market = s"
        >
          {{ s || '全部' }}
        </button>
      </view>
      <text v-if="historyError" class="small down">{{ historyError }}</text>
      <text v-else-if="!items.length" class="small muted">{{ loading ? '正在读取…' : '暂无减仓记录' }}</text>
      <button v-for="r in items" :key="r.id" class="history-row" @click="receipt = r">
        <view class="line"
          ><text class="strong">{{ r.symbol }}/USDT · {{ direction[r.direction] }}</text
          ><text>{{ r.quantity }} {{ r.symbol }} ›</text></view
        >
        <view class="line tiny muted"
          ><text>{{ stamp(r.createdMs) }}</text
          ><text
            >{{ r.terms.lines.length }} 笔仓位 · 盈亏
            <text :class="sign(r.terms.total.pnl)">{{ r.terms.total.pnl }}</text></text
          ></view
        >
      </button>
      <view class="line" v-if="next || trail.length">
        <button class="text-btn" @click="back" :disabled="loading || !trail.length">上一页</button>
        <text class="tiny muted">第 {{ trail.length + 1 }} 页</text>
        <button class="text-btn" @click="forward" :disabled="loading || !next">下一页</button>
      </view>
    </view>
    <Sheet v-if="shown" :title="receipt ? '同向减仓回执' : '确认同向减仓'" @close="close">
      <view class="stack review-reduce">
        <view class="line"
          ><text class="h3">{{ shown.request.symbol }}/USDT · {{ direction[shown.request.direction] }}</text
          ><text class="small">{{ allocations[shown.request.allocation] }}</text></view
        >
        <view class="summary">
          <text class="small muted"
            >减仓 {{ shown.quantity }} {{ shown.request.symbol
            }}{{ shown.request.percent ? ' · 可平量的 ' + shown.request.percent + '%' : '' }}</text
          >
          <view class="line"
            ><text class="big">{{ shown.size }} → {{ shown.remaining }}</text
            ><text class="small muted">{{ shown.request.symbol }}</text></view
          >
          <view class="line small"
            ><text>实现盈亏（USDT）</text
            ><text class="strong" :class="sign(shown.total.pnl)">{{ shown.total.pnl }}</text></view
          >
        </view>
        <view class="line small"
          ><text class="muted">标记价 / 均价</text
          ><text>{{ shown.mark }} / {{ shown.total.average }}</text></view
        >
        <view class="line small"
          ><text class="muted">保护范围</text><text>{{ shown.low }} – {{ shown.high }} USDT</text></view
        >
        <view class="line small"
          ><text class="muted">释放保证金</text><text>{{ shown.total.margin }} USDT</text></view
        >
        <view class="line small"
          ><text class="muted">手续费</text><text>{{ shown.total.fee }} USDT</text></view
        >
        <view class="line small" v-for="x in extras" :key="x.key"
          ><text class="muted">{{ x.label }}</text
          ><text>{{ shown.total[x.key] }} {{ x.unit }}</text></view
        >
        <view class="line small"
          ><text class="muted">合约可用变化</text><text>{{ shown.net }} USDT</text></view
        >
        <view class="line small"
          ><text class="muted">可用余额</text
          ><text>{{ shown.freeBefore }} → {{ shown.freeAfter }} USDT</text></view
        >
        <view v-if="receipt" class="stack">
          <text class="tiny muted" selectable
            >{{ stamp(receipt.createdMs) }} 北京时间 · {{ receipt.id }}</text
          >
          <button
            class="btn wide support-reduce"
            @click="contactReceipt({ type: 'position_reduce', id: receipt.id })"
          >
            带凭证咨询客服
          </button>
        </view>
        <text class="strong"
          >分配明细 · {{ shown.lines.length }} 笔仓位 · {{ shown.total.count }} 笔成交</text
        >
        <view v-for="(l, i) in shown.lines" :key="l.contract" class="leg">
          <view class="line"
            ><text class="strong">#{{ i + 1 }}　{{ l.size }} → {{ l.remaining }}</text
            ><text class="small muted">{{ l.leverage ? l.leverage + '×' : '' }}</text></view
          >
          <text class="tiny muted" selectable
            >{{ stamp(l.opened * 1000) }} 开仓 · {{ l.contract.slice(-8) }}</text
          >
          <view class="line small"
            ><text class="muted">开仓 / 平仓均价</text
            ><text>{{ l.entry }} / {{ l.close.average }}</text></view
          >
          <view class="line small"
            ><text class="muted">可平 / 本次减仓</text><text>{{ l.available }} / {{ l.quantity }}</text></view
          >
          <view class="line small"
            ><text class="muted">保证金释放 / 盈亏</text
            ><text
              >{{ l.close.margin }} / <text :class="sign(l.close.pnl)">{{ l.close.pnl }}</text></text
            ></view
          >
          <view class="line small"
            ><text class="muted">手续费</text
            ><text
              >{{ l.close.fee }} USDT{{ l.close.bnbFee !== '0' ? ' + ' + l.close.bnbFee + ' BNB' : '' }}</text
            ></view
          >
          <text v-if="l.stops || l.guard !== 'off'" class="tiny gold"
            >止盈止损 {{ l.stops }} 组 · {{ guardLabels[l.guard] }}。{{
              l.remaining === '0' ? '本仓全平后保护结束。' : '请核对余仓保护。'
            }}</text
          >
          <button v-if="receipt" class="text-btn reduce-order" @click="trades(receipt.orders[i])">
            查看 {{ l.close.count }} 笔成交 ›
          </button>
        </view>
        <template v-if="!receipt">
          <text class="tiny muted">试算不锁定盘口。确认时若仓位、费用或成交发生变化，本次将整组撤回。</text>
          <button
            class="btn primary wide confirm-reduce"
            :disabled="busy || !seconds || frozen"
            @click="submit"
          >
            {{ busy ? '正在确认…' : seconds ? '确认减仓 · ' + seconds + 's' : '试算已过期' }}
          </button>
          <button class="text-btn" :disabled="busy" @click="close">返回调整</button>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, shallowRef, ref, watch, onScopeDispose } from 'vue'
import { useCooling } from '../../services/cooling.js'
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

import { coins, direction, bands, reversalBand, hex } from '../../utils/reversals.js'
import {
  validTerms,
  validGroups,
  validPreview,
  validReduction,
  validPage,
  reduceCommand,
  groupKey,
  estimate,
  allocations
} from '../../utils/groupReduce.js'
import Decimal from 'decimal.js'
const props = defineProps({ owner: String, reference: String, initialSymbol: String, initialSide: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const cooling = useCooling('futures')
const slot = 'exchange.reduce.v1.' + platformApiOrigin + '.' + owner
const reference = ref(props.reference || ''),
  market = ref(''),
  groups = shallowRef([]),
  selected = ref('')
const mode = ref('percent'),
  percent = ref(50),
  custom = ref(''),
  qty = ref(''),
  allocation = ref('oldest'),
  band = ref(100)
const info = computed(() => groups.value.find((g) => groupKey(g) === selected.value))
const params = computed(() =>
  info.value
    ? {
        symbol: info.value.symbol,
        direction: info.value.direction,
        allocation: allocation.value,
        bandBps: band.value,
        ...(mode.value === 'percent'
          ? { percent: percent.value ?? (/^[1-9][0-9]{0,2}$/.test(custom.value) ? Number(custom.value) : 0) }
          : { quantity: qty.value.trim() })
      }
    : null
)
const amount = computed(() => estimate(info.value?.available, params.value))
const guardLabels = { auto: '自动追加', alert: '预警', off: '未开启保证金保护' }
const problem = ref(''),
  busy = ref(false),
  note = ref(''),
  seconds = ref(0)
const receipt = shallowRef(null),
  review = shallowRef(null),
  pending = shallowRef(null)
const frozen = computed(() => !!profile.value?.user.frozen)

const bounds = computed(() => reversalBand(info.value?.mark, band.value))
const blocked = computed(() => {
  const g = info.value
  if (!g) return '请选择仓位'
  if (frozen.value) return '账户已冻结'
  if (!g.mark || !bounds.value) return '标记价格未更新，请刷新后再试'
  if (g.risk) return '持仓已触及维持保证金线，等待风控结算'
  if (mode.value === 'percent' && (!params.value.percent || params.value.percent > 100))
    return '请输入 1 至 100 的整数比例'
  if (g.available === '0') return '平仓挂单已占用全部数量'
  if (!amount.value || amount.value === '0') return '请输入有效数量或提高比例，最小 0.0001'
  if (new Decimal(amount.value).gt(g.available)) return '数量超过当前可平量'
  return ''
})
const shown = computed(() => receipt.value?.terms || review.value?.terms)
const stamp = (n) => chartDate(n, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const sign = (n) => (!n || n === '0' ? '' : n.startsWith('-') ? 'down' : 'up')
const extras = computed(() =>
  [
    ['bnbFee', 'BNB 实付', 'BNB'],
    ['waived', '费用减免', 'USDT'],
    ['xlanDelta', '平台币变动', 'XLAN'],
    ['xlanRefund', '抵扣返还', 'USDT'],
    ['vipUsdt', 'VIP 返费', 'USDT'],
    ['vipBnb', 'VIP 返费', 'BNB']
  ]
    .filter(([key]) => shown.value && shown.value.total[key] !== '0')
    .map(([key, label, unit]) => ({ key, label, unit }))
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
    ? '/positions/reduce?scope=mine' +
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
  validate: (p) => validPage(p, owner, reference.value, market.value),
  interval: 20000
})

function select(g) {
  if (busy.value) return
  selected.value = groupKey(g)
  qty.value = ''
  percent.value = 50
  custom.value = ''
  problem.value = note.value = ''
}
function allRecords() {
  reference.value = ''
  if (!pending.value) load()
}
async function load(silent = false) {
  if (
    !current() ||
    !visible.value ||
    busy.value ||
    pending.value ||
    review.value ||
    receipt.value ||
    reference.value
  )
    return
  if (!silent) busy.value = true
  if (!silent) problem.value = ''
  const n = ++version
  try {
    const result = await request('/positions/reduce/groups')
    if (!current() || n !== version || !visible.value || review.value || receipt.value || pending.value)
      return
    if (!validGroups(result, owner)) throw Error('持仓资料与账户不一致')
    const list = result.items
    groups.value = list
    if (!selected.value && list.length) {
      const sym = (props.initialSymbol || '').replace(/USDT$/, '')
      const match = ['long', 'short'].includes(props.initialSide)
        ? list.find((g) => g.symbol === sym && g.direction === props.initialSide)
        : list.find((g) => g.symbol === sym) || list[0]
      if (match) selected.value = groupKey(match)
      else problem.value = '原方向已无持仓，请重新选择'
    }
  } catch (e) {
    if (current() && n === version && !review.value && !receipt.value) {
      problem.value = e.message
      groups.value = []
    }
  } finally {
    if (!silent) busy.value = false
  }
}
let version = 0,
  groupTimer
function close() {
  if (busy.value) return
  review.value = receipt.value = null
  load(true)
}
const tick = () => {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
watch(review, (v) => {
  clearInterval(timer)
  if (v) timer = setInterval(tick, 250)
})

async function preview() {
  if (busy.value || pending.value || !current() || !visible.value || blocked.value) return
  version++
  const start = Date.now(),
    body = params.value,
    group = info.value
  problem.value = note.value = ''
  busy.value = true
  try {
    const q = await request('/positions/reduce/preview', 'POST', body)
    if (!current() || !visible.value) return
    if (!validPreview(q, owner, body, group)) throw Error('仓位或可平数量已变化，请刷新持仓后重试')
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
    p.body?.kind !== 'position_reduce' ||
    !validTerms(p.body.terms, owner) ||
    !hex(p.body.stamp) ||
    p.body.terms.request.symbol !== p.body.symbol ||
    typeof p.key !== 'string' ||
    !/^[-\w]{12,96}$/.test(p.nonce)
  )
    throw Error('本机待核对记录异常，请在减仓记录中核实成交')
  return p
}
function release(q) {
  if (uni.getStorageSync(slot)?.nonce === q.nonce) uni.removeStorageSync(slot)
  forgetCommand(q.key, q.nonce)
  pending.value = null
}
async function posted(q, r) {
  if (!current()) return
  if (!validReduction(r, owner, q.body.terms)) throw Error('减仓回执与确认不一致，请核对原请求')
  review.value = null
  release(q)
  qty.value = ''
  trail.value = []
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
    const body = reduceCommand(review.value)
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
    const r = await request('/positions/reduce/resolve', 'POST', q.body, q.nonce)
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
    if (!pending.value && !receipt.value) load()
  }
}
watch(
  visible,
  (v) => {
    clearInterval(groupTimer)
    if (!v) {
      review.value = null
      return
    }
    groupTimer = setInterval(() => load(true), 15000)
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
  clearInterval(groupTimer)
  live = false
  clearInterval(timer)
})
</script>
<style scoped>
.reduce-root,
.stack,
.leg {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 11px;
  font-size: 14px;
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
}
.line {
  display: flex;
  justify-content: space-between;
  gap: 6px;
  align-items: center;
  min-width: 0;
  flex-wrap: wrap;
}
.line > text:last-child {
  margin-left: auto;
  text-align: right;
}
.groups,
.facts,
.choices {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 7px;
}
.group,
.choices button,
.switch button,
.history-row {
  box-sizing: border-box;
  color: #202630;
  margin: 0;
  line-height: 1.45;
  font-size: 13px;
}
.group,
.history-row {
  padding: 9px 10px;
  width: 100%;
  border: 1px solid #e7e9eb;
  text-align: left;
  border-radius: 6px;
  background: #fff;
}
.group .tiny {
  margin-top: 3px;
}
.group.chosen {
  border-color: #e6b900;
  background: #fffbed;
}
.facts {
  grid-template-columns: repeat(3, minmax(0, 1fr));
  row-gap: 10px;
  padding: 4px 0 12px;
  border-bottom: 1px solid #eee;
}
.facts text {
  display: block;
}
.facts .strong {
  font-size: 13px;
  margin-top: 3px;
}
.switch,
.qty-input,
.summary {
  display: flex;
  gap: 4px;
  padding: 3px;
  background: #f5f6f7;
  border-radius: 6px;
}
.switch button,
.choices button {
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
  padding: 7px 3px;
  border-radius: 5px;
  width: 100%;
  background: #f5f6f7;
  white-space: nowrap;
}
.switch button {
  padding: 4px 10px;
  color: #727a86;
  width: auto;
  font-size: 12px;
}
.switch .chosen,
.choices .on {
  background: #fff;
  color: #181c22;
  box-shadow: 0 1px 4px #171b2514;
  font-weight: 600;
}
.choices .on {
  box-shadow: inset 0 0 0 1px #252a30;
}
.choices {
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 6px;
}

.allocation {
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.qty-input {
  align-items: center;
  gap: 10px;
  padding: 9px 11px;
}
.qty-input input {
  flex: 1;
  min-width: 0;
  font-size: 16px;
}
.history-row {
  padding: 9px 0;
  border: 0;
  border-radius: 0;
  border-bottom: 1px solid #eee;
  background: #fff;
}
.history-row .line + .line {
  margin-top: 4px;
}
.review-reduce .summary {
  flex-direction: column;
  padding: 12px;
  gap: 6px;
}
.big {
  font-size: 22px;
  font-weight: 650;
  letter-spacing: -0.3px;
}
.leg {
  padding: 12px 0;
  border-top: 1px solid #eceef0;
  gap: 7px;
}
.leg .text-btn {
  align-self: flex-end;
}
.support-reduce {
  background: #f5f6f7;
}
.reduce-root .tiny {
  line-height: 1.5;
}
@media (max-width: 360px) {
  .group {
    padding: 7px;
  }
  .group .strong,
  .facts .strong {
    font-size: 12px;
  }
  .facts {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .choices button {
    font-size: 12px;
  }
}
</style>
