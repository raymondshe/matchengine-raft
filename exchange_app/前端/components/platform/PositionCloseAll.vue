<template>
  <view class="close-all-panel">
    <view v-if="pending" class="recovery">
      <text class="strong">原平仓申请待核对</text>
      <text class="small muted">按原编号查询提交结果后可继续操作。</text>
      <view class="batch-actions">
        <button class="chip" :disabled="posting" @click="lookup()">查原平仓回执</button>
        <button v-if="missing" class="chip" :disabled="posting" @click="lookup(true)">结束未提交申请</button>
      </view>
    </view>
    <view v-if="screen === 'quote'" class="batch-body">
      <view class="row-between"
        ><text class="h3">全部 U 本位合约</text
        ><button class="text-btn" @click="openHistory">平仓记录</button></view
      >
      <template v-if="quote">
        <text v-if="quote.pnlTarget" class="small down">提交市价全平后，正在监控的盈亏全平计划也将停止。</text>
        <view v-for="p in quote.positions" :key="p.symbol + p.side" class="batch-line">
          <view class="row-between"
            ><text class="strong">{{ p.symbol }}USDT · {{ sideName(p.side) }}</text
            ><text>{{ p.quantity }} {{ p.symbol }}</text></view
          >
          <text class="small muted"
            >{{ p.lots }} 笔持仓 · {{ p.side === 'long' ? '卖出最低价' : '买入最高价' }}
            {{ p.bound || '待行情更新' }}{{ p.bound ? ' USDT' : '' }}</text
          >
          <text v-if="p.feeSchedule" class="small muted block">吃单手续费 {{feePercent(p.feeSchedule.takerPpm)}} · USDT</text>
        </view>
        <text class="small"
          >将撤销 {{ quote.orders }} 笔合约挂单、{{ quote.conditions }} 笔未触发的平仓条件，解冻委托保证金
          {{ quote.released }} USDT。</text
        >
        <text class="small muted"
          >盘口不足时余量继续持仓，原止盈止损将撤销。执行中和暂停的合约 TWAP 计划都会结束。确认后
          {{ quote.executionSeconds }} 秒截止，届时停止尚未开始的平仓。</text
        >
        <text v-if="quote.reason || expired" class="small down">{{
          quote.reason || '试算已过期，请刷新'
        }}</text>
        <button v-if="quote.running" class="chip" @click="openDetail(quote.running)">
          查看正在执行的批次
        </button>
        <button
          class="btn primary confirm-close-all"
          :disabled="posting || busy || !!pending || !quote.authorization || expired"
          @click="submit(quote)"
        >
          确认市价全部平仓
        </button>
      </template>
      <button class="text-btn" :disabled="busy || posting" @click="read">刷新试算</button>
    </view>
    <view v-else-if="screen === 'history'" class="batch-body">
      <view class="row-between"
        ><text class="h3">全部平仓记录</text
        ><button class="text-btn" @click="openQuote">市价全平</button></view
      >
      <button v-for="batch in history" :key="batch.id" class="batch-record" @click="openDetail(batch.id)">
        <text class="strong">{{ batchStates[batch.state] }}</text
        ><text class="small">{{ stamp(batch.createdMs) }}</text>
        <text class="small muted">撤销 {{ batch.orders }} 笔委托 · {{ batch.conditions }} 笔条件</text>
      </button>
      <text v-if="!history.length && !busy && !error" class="small muted">暂无全部平仓记录</text>
    </view>
    <view v-else-if="detail" class="batch-body">
      <view class="row-between"
        ><text class="h3">{{ batchStates[detail.batch.state] }}</text
        ><button class="text-btn" @click="openHistory">全部记录</button></view
      >
      <text class="tiny muted" selectable
        >批次 {{ detail.batch.id }} · {{ stamp(detail.batch.createdMs) }}</text
      >
      <text v-if="detail.batch.reason" class="small down">{{ detail.batch.reason }}</text>
      <view v-for="p in detail.totals" :key="p.symbol + p.side" class="batch-line">
        <text class="strong"
          >{{ p.symbol }}USDT · {{ sideName(p.side) }} · {{ p.quantity }} {{ p.symbol }}</text
        >
        <text class="small"
          >本批成交 {{ p.filled }} · 余量 {{ p.remaining
          }}<template v-if="p.otherClosed !== '0'"> · 其他结算 {{ p.otherClosed }}</template
          ><template v-if="p.waiting"> · {{ p.waiting }} 笔待执行</template></text
        >
      </view>
      <text class="small"
        >已撤 {{ detail.batch.orders }} 笔挂单、{{ detail.batch.conditions }} 笔条件，解冻
        {{ detail.batch.released }} USDT。</text
      >
      <button
        v-if="detail.batch.state === 'running'"
        class="chip"
        :disabled="posting || stopping"
        @click="stop"
      >
        {{ confirmStop ? '确认停止未执行部分' : '停止余下平仓' }}
      </button>
      <view class="batch-actions"
        ><button
          v-for="[v, f, title] in views"
          :key="v + f"
          :class="['chip', { picked: view === v && filter === f }]"
          @click="select(v, f)"
        >
          {{ title }}
        </button></view
      >
      <view
        v-for="item in detail.view === view && detail.filter === filter ? detail.items : []"
        :key="item.seq"
        class="batch-line"
      >
        <template v-if="view === 'legs'">
          <view class="row-between"
            ><text class="strong">{{ item.symbol }} · {{ sideName(item.side) }}</text
            ><text class="small">{{ legStates[item.state] }}</text></view
          >
          <text class="small">成交 {{ item.filled }} / {{ item.quantity }} · 保护价 {{ item.bound }}</text>
          <text v-if="item.moved !== '0' || item.root !== item.contract" class="small muted"
            >原仓位 {{ item.root
            }}<template v-if="item.moved !== '0'"> · 转入承接仓位 {{ item.moved }}</template></text
          >
          <text v-if="item.reason" class="small muted">{{ item.reason }}</text>
          <button
            v-if="item.remaining !== '0' && item.state !== 'waiting'"
            class="chip protect-remainder"
            :disabled="!!checkingLot"
            @click="protect(item)"
          >
            {{p.batchId?'查看余仓保证金与保护':'为余仓设置止盈止损'}}
          </button>
          <button v-if="item.order" class="chip" @click="child = child === item.order ? '' : item.order">
            {{ child === item.order ? '收起成交' : '逐笔成交' }}
          </button>
          <OrderFills v-if="child && child === item.order" :order-id="child" zone="Asia/Shanghai" />
        </template>
        <template v-else>
          <text class="strong"
            >{{ item.symbol }} ·
            {{ item.kind === 'order' ? '已撤委托' : item.kind === 'conditional_open' ? '条件开仓' : item.kind === 'entry_exit' ? '开仓止盈止损' : item.kind === 'fixed' ? '固定止盈止损' : '跟踪止损' }} ·
            {{ item.side === 'buy' ? '买入' : '卖出' }}</text
          >
          <text class="small"
            >数量 {{ item.quantity || '全部可平'
            }}<template v-if="item.kind === 'order'"> · 解冻 {{ item.released }} USDT</template></text
          >
          <text class="tiny muted" selectable>{{ item.id }}</text>
        </template>
      </view>
      <text v-if="!detail.items.length" class="small muted">本页没有相应记录</text>
    </view>
    <text v-if="busy && !quote && !detail && !history.length" class="small muted">正在读取…</text>
    <text v-if="error || actionError" class="small down" role="alert">{{ error || actionError }}</text>
    <view v-if="screen !== 'quote'" class="batch-actions">
      <button v-if="pages.length" class="chip" :disabled="busy" @click="page(false)">上一页</button>
      <button class="text-btn" :disabled="busy" @click="read">刷新进度</button>
      <button v-if="next" class="chip" :disabled="busy" @click="page(true)">下一页</button>
    </view>
  </view>
</template>
<script setup>
import {feePercent} from '../../utils/tradeFees.js'
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { request, token, newKey, platformApiOrigin, command } from '../../services/platform.js'
import {
  batchStates,
  legStates,
  sideName,
  validBatchDetail,
  validBatchQuote,
  useCloseAllActions
} from '../../services/closeAll.js'
import { chartDate } from '../../utils/chart.js'
import OrderFills from '../chart/OrderFills.vue'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, batchId: String, initial: { type: String, default: 'quote' } }),
  emit = defineEmits(['changed', 'protect'])
const owner = computed(() => p.owner),
  visible = useChartVisibility(),
  screen = ref('quote'),
  quote = shallowRef(null),
  detail = shallowRef(null),
  history = shallowRef([])
const view = ref('legs'),
  filter = ref('all'),
  id = ref(''),
  child = ref(''),
  pages = ref([]),
  next = ref(''),
  error = ref(''),
  busy = ref(false)
const stopping = ref(false),
  confirmStop = ref(false),
  now = ref(0),
  received = ref(0)
const views = [
  ['legs', 'all', '仓位'],
  ['legs', 'residual', '未平余量'],
  ['orders', 'all', '已撤委托'],
  ['conditions', 'all', '已撤条件']
]
const expired = computed(
  () =>
    quote.value?.authorization &&
    quote.value.serverTime + Math.max(0, now.value - received.value) >=
      quote.value.authorization.terms.expiresMs
)
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
let generation = 0,
  timer,
  clock,
  lastState = ''
const {
  pending,
  busy: posting,
  error: actionError,
  missing,
  lookup,
  submit
} = useCloseAllActions(owner, {
  token,
  origin: platformApiOrigin,
  request,
  newKey,
  store: {
    get: (k) => uni.getStorageSync(k),
    set: (k, v) => uni.setStorageSync(k, v),
    remove: (k) => uni.removeStorageSync(k)
  },
  accepted: (r) => {
    openDetail(r.id)
    emit('changed')
  }
})
function resetPage() {
  pages.value = []
  next.value = ''
  child.value = ''
  confirmStop.value = false
}
function openQuote() {
  resetPage()
  screen.value = 'quote'
  quote.value = null
  read()
}
function openHistory() {
  resetPage()
  screen.value = 'history'
  history.value = []
  read()
}
function openDetail(batch) {
  resetPage()
  screen.value = 'detail'
  id.value = batch
  detail.value = null
  view.value = 'legs'
  filter.value = 'all'
  lastState = ''
  read()
}
function select(v, f) {
  resetPage()
  view.value = v
  filter.value = f
  read()
}
function page(forward) {
  if (busy.value || (forward ? !next.value : !pages.value.length)) return
  pages.value = forward ? [...pages.value, next.value] : pages.value.slice(0, -1)
  child.value = ''
  read()
}
async function read() {
  const version = ++generation
  clearTimeout(timer)
  clearInterval(clock)
  busy.value = true
  error.value = ''
  const mode = screen.value,
    before = pages.value[pages.value.length - 1],
    query = 'limit=12' + (before ? '&before=' + encodeURIComponent(before) : '')
  try {
    if (!visible.value || !owner.value || !token.value) return
    if (mode === 'quote') {
      const r = await request('/positions/close-all/quote')
      if (version !== generation) return
      if (!validBatchQuote(r, owner.value)) throw Error('收到的平仓试算与当前账户不一致')
      quote.value = r
      received.value = now.value = Date.now()
      if (r.authorization)
        clock = setInterval(() => {
          now.value = Date.now()
        }, 500)
    } else if (mode === 'history') {
      const r = await request('/positions/close-all?' + query)
      if (version !== generation) return
      if (r.owner !== owner.value || !Array.isArray(r.items) || r.items.some((b) => b.owner !== owner.value))
        throw Error('平仓历史账户不一致')
      history.value = r.items
      next.value = r.next || ''
    } else {
      const r = await request(
        '/positions/close-all/' +
          encodeURIComponent(id.value) +
          '?view=' +
          view.value +
          '&filter=' +
          filter.value +
          '&' +
          query
      )
      if (version !== generation) return
      if (!validBatchDetail(r, owner.value, id.value, view.value, filter.value))
        throw Error('平仓记录与当前账户或金额不一致')
      detail.value = r
      next.value = r.next || ''
      if (lastState === 'running' && r.batch.state !== 'running') emit('changed')
      lastState = r.batch.state
      if (r.batch.state === 'running') timer = setTimeout(read, 1000)
    }
  } catch (e) {
    if (version === generation) error.value = e.message
  } finally {
    if (version === generation) busy.value = false
  }
}
const checkingLot = ref('')
async function protect(item) {
  if (checkingLot.value || !detail.value || detail.value.batch.owner !== owner.value) return
  const version = generation,
    session = token.value,
    account = owner.value
  checkingLot.value = item.contract
  try {
    const current = await request(
      '/positions/history?state=open&limit=1&selected=' + encodeURIComponent(item.contract)
    )
    if (version !== generation || token.value !== session || owner.value !== account) return
    const lot = current.selected
    if (
      current.owner !== account ||
      lot?.id !== item.contract ||
      lot.symbol !== item.symbol ||
      lot.state !== 'open' ||
      (item.side === 'long' ? lot.buyer : lot.seller) !== account
    )
      throw Error('这笔仓位已变化，请在当前仓位核对')
    emit('protect', lot)
  } catch (e) {
    if (version === generation) error.value = e.message
  } finally {
    checkingLot.value = ''
  }
}
async function stop() {
  if (!confirmStop.value) {
    confirmStop.value = true
    return
  }
  if (stopping.value) return
  const batch = id.value,
    session = token.value
  stopping.value = true
  try {
    await command({ kind: 'stop_close_all', id: batch })
    if (id.value === batch && token.value === session) {
      confirmStop.value = false
      read()
    }
  } catch (e) {
    if (id.value === batch && token.value === session) error.value = e.message
  } finally {
    stopping.value = false
  }
}
watch(visible, read, { flush: 'sync' })
watch(
  [owner, token, () => p.initial, () => p.batchId],
  () => {
    detail.value = null
    quote.value = null
    history.value = []
    stopping.value = false
    if (p.batchId) openDetail(p.batchId)
    else if (p.initial === 'history') openHistory()
    else openQuote()
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  generation++
  clearInterval(clock)
  clearTimeout(timer)
})
</script>
<style scoped>
.close-all-panel,
.batch-body,
.recovery,
.batch-line {
  display: grid;
  gap: 9px;
  text-align: left;
}
.batch-line {
  border-top: 1px solid #e8ecef;
  padding: 10px 0;
}
.batch-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  align-items: center;
}
.batch-line .chip {
  justify-self: start;
}
.batch-actions .picked {
  background: #fff2be;
  color: #654a15;
}
.recovery {
  background: #fff8df;
  padding: 10px;
  border-radius: 8px;
}
.batch-record {
  display: grid;
  gap: 5px;
  background: #f7f9fa;
  text-align: left;
  padding: 12px;
}
</style>
