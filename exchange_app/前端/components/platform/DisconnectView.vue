<template>
  <view class="disconnect-page">
    <view class="panel pad">
      <view class="line">
        <view class="heading"><Icon name="shield" :size="21" /><text class="h2">断线撤单保护</text></view>
        <button class="text-btn small dg-refresh" :disabled="busy" @click="load()">刷新</button>
      </view>
      <view v-if="active" class="dg-active">
        <view class="line">
          <text class="strong" :class="online ? 'up' : 'warn'">{{ pulseLabel }}</text>
          <text class="small muted">{{ active.size }} 笔 · 超时 {{ active.seconds }} 秒</text>
        </view>
        <view class="line">
          <view
            ><text class="tiny muted block">距离自动撤单</text
            ><text class="count numeric">{{ left }}<text class="small"> 秒</text></text></view
          >
          <view class="align-r"
            ><text class="tiny muted block">当前截止时间 · 本机</text
            ><text class="numeric small">{{ clock(deadline) }}</text></view
          >
        </view>
        <view class="progress"
          ><view :style="{ width: Math.min(100, (100 * left) / active.seconds) + '%' }"
        /></view>
        <text class="tiny muted block"
          >第 {{ beat }} 次心跳 · 仅在本次登录且 App
          位于前台时续期。断网、退出或转到后台都可能触发撤单。</text
        >
        <view class="actions">
          <button class="btn outline dg-open" @click="open(active.id)">查看挂单</button>
          <button
            class="btn outline dg-stop"
            :disabled="busy || left <= 0 || frozen || !!pending"
            @click="stopping = active"
          >
            关闭保护
          </button>
        </view>
        <button
          v-if="!heartbeatOn && active.renewable && left > 0"
          class="btn primary wide dg-resume"
          :disabled="busy || frozen"
          @click="resume"
        >
          在此页面接续心跳
        </button>
        <text v-if="!active.renewable" class="small warn">此保护由其他登录会话开启。当前会话不能续期。</text>
      </view>
      <view v-else>
        <text class="small block muted"
          >按挂单逐笔选择。若平台在设定时间内未收到本次登录的心跳，自动撤销所选委托的未成交部分。</text
        >
        <text class="small block section-gap">断线多久后撤单</text>
        <view class="windows"
          ><button
            v-for="s in windows"
            :key="s"
            :class="['duration', 'dg-time-' + s, { selected: s === seconds }]"
            :aria-pressed="s === seconds"
            @click="seconds = s"
          >
            {{ duration(s) }}
          </button></view
        >
        <text class="tiny muted block"
          >切到后台、锁屏、关闭标签页或退出登录都可能停止心跳。新挂单不会自动加入。</text
        >
      </view>
      <view v-if="pending" class="attention">
        <text class="small block"
          >上次{{ pending.body.kind === 'disconnect_arm' ? '开启' : '关闭' }}请求结果待核对。</text
        >
        <button class="text-btn dg-resolve" :disabled="busy" @click="resolve">核对原请求</button>
      </view>
      <text v-if="message" class="small block dg-message" role="status" :class="failed ? 'down' : 'up'">{{
        message
      }}</text>
    </view>
    <view class="panel pad">
      <view class="tabs">
        <button :class="['tab', 'dg-select', { on: mode === 'candidates' }]" @click="switchTab('candidates')">
          选择挂单
        </button>
        <button :class="['tab', 'dg-history', { on: mode === 'history' }]" @click="switchTab('history')">
          保护记录
        </button>
      </view>
      <view v-if="mode === 'candidates'">
        <view v-if="active" class="empty"
          ><text class="small muted">每个账户可启用一组保护。结束后可重新选择。</text
          ><button class="text-btn" @click="open(active.id)">查看当前保护 ›</button></view
        >
        <template v-else>
          <view class="filters">
            <SelectBox v-model="market" :options="Object.keys(guardMarkets)" :names="guardMarkets" />
            <SelectBox v-model="pair" :options="['all', ...guardSymbols]" :names="{ all: '全部币对' }" />
            <SelectBox
              v-model="side"
              :options="['all', 'buy', 'sell']"
              :names="{ all: '全部方向', ...guardSides }"
            />
          </view>
          <view class="line">
            <text class="small muted">已选 {{ picks.length }} / 32 笔</text>
            <button class="text-btn small dg-all" :disabled="busy || !rows.length" @click="selectAll">
              {{ all ? '清空选择' : rows.length > 32 || next ? '选择前 32 笔' : '全选' }}
            </button>
          </view>
          <text v-if="!rows.length" class="empty small muted block">{{
            busy ? '核对挂单中…' : '没有适用的普通挂单'
          }}</text>
          <button
            v-for="o in rows"
            :key="o.id"
            :class="['candidate', 'dg-candidate', { checked: picks.includes(o.id) }]"
            :disabled="busy"
            :aria-pressed="picks.includes(o.id)"
            @click="toggle(o.id)"
          >
            <text class="check">{{ picks.includes(o.id) ? '✓' : '' }}</text>
            <view class="details"
              ><view class="line"
                ><text class="strong"
                  >{{ o.symbol }}/USDT <text class="small muted">· {{ account(o) }}</text></text
                >
                <text :class="o.side === 'buy' ? 'up' : 'down'"
                  >{{ guardSides[o.side] }} {{ o.price }}</text
                ></view
              >
              <view class="line small"
                ><text>剩余 {{ o.remaining }} {{ o.symbol }}</text
                ><text class="muted">冻结 {{ o.reserved }} {{ o.asset }}</text></view
              >
              <text class="tiny muted block"
                >#{{ o.id.slice(0, 8) }}{{ o.iceberg !== '0' ? ' · 含冰山隐藏量' : ''
                }}{{ o.goodTillMs ? ' · 指定到期 ' + clock(o.goodTillMs) : '' }}</text
              >
            </view>
          </button>
          <button v-if="next" class="text-btn" :disabled="busy" @click="load(next)">更多挂单</button>
          <view class="fine small muted"
            >仅支持独立现货、逐仓和永续开仓限价单。平仓、止盈止损、条件单、组合及策略子单不参与。保护期间可以撤单，改单需先关闭保护。</view
          >
          <button
            class="btn primary wide dg-preview"
            :disabled="busy || !picks.length || !!pending || frozen"
            @click="preview"
          >
            核对 {{ picks.length }} 笔挂单
          </button>
        </template>
      </view>
      <view v-else>
        <text v-if="!rows.length" class="empty small muted block">{{
          busy ? '读取记录中…' : '暂无保护记录'
        }}</text>
        <button v-for="g in rows" :key="g.id" class="candidate dg-log" @click="open(g.id)">
          <view class="details">
            <view class="line"
              ><text class="strong">{{ guardStates[g.state] }}</text
              ><text class="small">已撤 {{ g.cancelled }} / {{ g.size }} 笔 ›</text></view
            >
            <text class="tiny muted"
              >{{ clock(g.startMs) }} · {{ duration(g.seconds) }} · #{{ g.id.slice(0, 8) }}</text
            >
          </view>
        </button>
        <button v-if="next" class="text-btn" :disabled="busy" @click="load(next)">更早记录</button>
      </view>
    </view>

    <Sheet v-if="review" title="确认断线撤单" @close="review = null">
      <view class="dialog-body">
        <view class="line"
          ><text class="strong">共 {{ review.terms.orders.length }} 笔</text
          ><text>连续 {{ review.terms.seconds }} 秒无心跳</text></view
        >
        <view class="summary-box">
          <view v-for="t in lockedTotals(review.terms.orders)" :key="t.asset">
            <view class="line small"
              ><text>预计最多解冻</text><text class="numeric">{{ t.held }} {{ t.asset }}</text></view
            >
            <text v-if="t.repay !== '0'" class="tiny muted block"
              >其中最多 {{ t.repay }} {{ t.asset }} 用于自动还款</text
            >
          </view>
        </view>
        <view v-for="o in review.terms.orders" :key="o.id" class="mini">
          <view class="line"
            ><text class="strong">{{ account(o) }} · {{ o.symbol }} {{ guardSides[o.side] }}</text
            ><text class="numeric">{{ o.remaining }} × {{ o.price }}</text></view
          >
          <text class="tiny muted block">#{{ o.id.slice(0, 8) }} · 冻结 {{ o.reserved }} {{ o.asset }}</text>
        </view>
        <text class="attention small"
          >仅在应用前台发送心跳。超时后无法恢复原单，已成交部分保留，逐仓按原委托设置还款。请确认锁屏或切入后台也允许自动撤单。</text
        >
        <button class="btn primary wide dg-confirm" :disabled="busy" @click="submitArm">确认开启保护</button>
      </view>
    </Sheet>
    <Sheet v-if="stopping" title="关闭断线保护" @close="stopping = null">
      <text class="block"
        >确认关闭这 {{ stopping.size }} 笔委托的保护？挂单会继续保留，断线后不再自动撤销。</text
      >
      <button class="btn primary wide section-gap dg-stop-confirm" :disabled="busy" @click="submitStop">
        关闭保护并保留挂单
      </button>
    </Sheet>
    <Sheet v-if="record" title="断线保护凭证" @close="record = null">
      <view class="dialog-body dg-detail">
        <view class="line"
          ><text class="h3">{{ guardStates[record.state] }}</text
          ><text>已撤 {{ record.cancelled }} / {{ record.size }} 笔</text></view
        >
        <view class="summary-box small">
          <view class="line"
            ><text>保护时长</text><text>{{ record.seconds }} 秒</text></view
          >
          <view class="line"
            ><text>开启时间</text><text>{{ clock(record.startMs) }}</text></view
          >
          <view class="line"
            ><text>最后确认</text><text>{{ clock(record.lastMs) }}</text></view
          >
          <view class="line"
            ><text>撤单截止</text><text>{{ clock(record.deadlineMs) }}</text></view
          >
          <view v-if="record.endMs" class="line"
            ><text>处理时间</text><text>{{ clock(record.endMs) }}</text></view
          >
        </view>
        <view v-for="o in record.orders" :key="o.id" class="mini dg-result">
          <view class="line"
            ><text class="strong">{{ account(o) }} · {{ o.symbol }} {{ guardSides[o.side] }}</text
            ><text>{{ resultText(o) }}</text></view
          >
          <view class="line small"
            ><text>已成交 {{ o.result.filled }}</text
            ><text>剩余 {{ o.result.remaining }} {{ o.symbol }}</text></view
          >
          <view v-if="o.result.applied" class="line small"
            ><text>解冻 {{ o.result.released }} {{ o.asset }}</text
            ><text v-if="o.result.repaid !== '0'">还款 {{ o.result.repaid }} {{ o.asset }}</text></view
          >
          <view class="line"
            ><text class="tiny muted"
              >#{{ o.id.slice(0, 8) }}{{ o.result.movement ? ' · 流水 #' + o.result.movement : '' }}</text
            >
            <button class="text-btn small dg-origin" @click="livePage('orders', { order: o.id })">
              原委托 ›
            </button></view
          >
        </view>
        <text class="tiny muted" selectable>{{ record.id }}</text>
        <button class="btn wide dg-help" @click="contactReceipt({ type: 'disconnect', id: record.id })">
          携带凭证咨询客服
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, watch, onBeforeUnmount } from 'vue'
import {
  remainingSeconds,
  guardMarkets,
  guardSymbols,
  guardSides,
  guardStates,
  account,
  windows,
  validOrders,
  validGuard,
  guardId,
  validPreview,
  lockedTotals
} from '../../utils/disconnect.js'
import { heartbeat, startHeartbeat, stopHeartbeat } from '../../services/disconnect.js'
import {
  request,
  platformApiOrigin,
  token,
  profile,
  command,
  newKey,
  forgetCommand,
  pendingCommand,
  refresh,
  contactReceipt,
  livePage
} from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import { stamp } from '../../utils/format.js'
import Icon from '../Icon.vue'
import Sheet from '../Sheet.vue'
import SelectBox from './SelectBox.vue'

const p = defineProps({ owner: String, initial: String, symbol: String, reference: String, section: String })
const visible = useChartVisibility()
const active = ref(null),
  record = ref(null),
  review = ref(null),
  stopping = ref(null),
  seconds = ref(60)
const mode = ref(p.reference || p.section === 'history' ? 'history' : 'candidates')
const market = ref(p.initial?.startsWith('margin') ? 'margin' : guardMarkets[p.initial] ? p.initial : 'all')
const pair = ref(guardSymbols.includes(p.symbol) ? p.symbol : 'all'),
  side = ref('all')
const rows = ref([]),
  picks = ref([]),
  next = ref(null),
  busy = ref(false),
  pending = ref(null),
  failed = ref(false),
  message = ref('')
const now = ref(Date.now()),
  offset = ref(0)
const frozen = computed(() => !!profile.value?.user?.frozen)
const all = computed(() => rows.value.length > 0 && picks.value.length === Math.min(32, rows.value.length))
const base = '/orders/disconnect'
const session = token.value
const key = 'exchange.disconnect.v1.' + platformApiOrigin + '.' + p.owner
const pulse = computed(() =>
  heartbeat.value?.id === active.value?.id && heartbeat.value?.owner === p.owner ? heartbeat.value : null
)
const heartbeatOn = computed(() => pulse.value && pulse.value.state !== 'ended')
const online = computed(() => pulse.value?.state === 'online' && left.value > 0)
const deadline = computed(() => Math.max(pulse.value?.deadlineMs || 0, active.value?.deadlineMs || 0))
const beat = computed(() => Math.max(pulse.value?.beat || 0, active.value?.beat || 0))
const left = computed(() =>
  remainingSeconds(active.value?.seconds, deadline.value, now.value + (pulse.value?.offset ?? offset.value))
)
const pulseLabel = computed(() =>
  !left.value
    ? '已到截止时间，核对结果中'
    : online.value
      ? '心跳正常'
      : heartbeatOn.value
        ? '等待心跳确认'
        : '本页面未续期'
)
const duration = (s) => (s < 60 ? s + ' 秒' : s / 60 + ' 分')
const clock = (ms) => stamp(ms) + ':' + String(new Date(ms).getSeconds()).padStart(2, '0')
const resultText = (o) =>
  o.result.applied
    ? '超时撤销'
    : { open: '挂单中', filled: '已成交', cancelled: '另行撤销', expired: '已到期' }[o.result.state] ||
      '已结束'
let alive = true,
  version = 0,
  first = true,
  checkAt = 0
const current = () => alive && token.value === session && profile.value?.user?.id === p.owner
function notice(text = '', bad = false) {
  message.value = text
  failed.value = bad
}
function toggle(id) {
  if (picks.value.includes(id)) picks.value = picks.value.filter((x) => x !== id)
  else if (picks.value.length < 32) picks.value.push(id)
  else notice('每组最多选择 32 笔', true)
}
function selectAll() {
  picks.value = all.value ? [] : rows.value.slice(0, 32).map((o) => o.id)
}
function switchTab(m) {
  if (busy.value || m === mode.value) return
  mode.value = m
  rows.value = []
  picks.value = []
  next.value = null
  load()
}
function sync(r) {
  if (
    !r ||
    r.owner !== p.owner ||
    r.scope !== 'mine' ||
    !Number.isSafeInteger(r.serverMs) ||
    (r.active !== null && (!validGuard(r.active, p.owner, true) || r.active.state !== 'armed'))
  )
    throw Error('保护状态核对失败，请刷新')
  const previous = active.value
  if (heartbeat.value?.owner === p.owner && heartbeat.value?.id !== r.active?.id)
    stopHeartbeat(heartbeat.value.id)
  if (previous && previous.id !== r.active?.id) {
    stopHeartbeat(previous.id)
    stopping.value = null
    notice()
  }
  active.value = r.active
  offset.value = r.serverMs - Date.now()
  now.value = Date.now()
  if (record.value?.state === 'armed' && record.value.id === active.value?.id) record.value = active.value
  return previous
}
async function load(before = null, attach = '') {
  if (!current()) return
  const turn = ++version
  busy.value = true
  try {
    const params =
      '?view=' +
      mode.value +
      (mode.value === 'candidates'
        ? '&wallet=' + market.value + '&symbol=' + pair.value + '&side=' + side.value
        : '') +
      (before ? '&before=' + before : '')
    const r = await request(base + params)
    if (!current() || turn !== version) return
    sync(r)
    if (
      !Array.isArray(r.items) ||
      (mode.value === 'candidates' ? !validOrders(r.items) : !r.items.every((x) => validGuard(x, p.owner))) ||
      (r.next !== null && !/^[1-9]\d*$/.test(r.next))
    )
      throw Error('保护清单未通过核对')
    rows.value = before ? [...rows.value, ...r.items] : r.items
    next.value = r.next
    if (!before) picks.value = []
    if (attach && r.active?.id === attach) startHeartbeat(r.active, r.serverMs)
    if (failed.value && !pending.value) notice()
  } catch (e) {
    if (current() && turn === version) notice(e.message, true)
  } finally {
    if (turn === version) busy.value = false
  }
}
async function open(id) {
  if (busy.value || !current() || !guardId(id)) return
  const turn = ++version
  busy.value = true
  try {
    const r = await request(base + '?reference=' + id)
    if (!current() || turn !== version) return
    sync(r)
    if (!validGuard(r.item, p.owner, true) || r.item.id !== id) throw Error('保护凭证与原委托不符')
    record.value = r.item
  } catch (e) {
    if (current()) notice(e.message, true)
  } finally {
    if (turn === version) busy.value = false
  }
}
async function preview() {
  if (busy.value || pending.value || !picks.value.length) return
  const ids = [...picks.value],
    n = seconds.value
  busy.value = true
  notice()
  try {
    const r = await request(base + '/preview', 'POST', { seconds: n, ids })
    if (!current()) return
    if (
      !validPreview(
        r,
        p.owner,
        n,
        rows.value.filter((x) => ids.includes(x.id))
      )
    )
      throw Error('挂单有变化，请刷新并重新选择')
    review.value = r
  } catch (e) {
    notice(e.message, true)
  } finally {
    busy.value = false
  }
}
function submitArm() {
  const q = review.value
  if (!q) return
  review.value = null
  submit({ kind: 'disconnect_arm', terms: q.terms, stamp: q.stamp })
}
function submitStop() {
  const g = stopping.value
  if (!g) return
  stopping.value = null
  submit({ kind: 'disconnect_stop', id: g.id })
}
function resetPending(item) {
  const old = uni.getStorageSync(key)
  if (old?.nonce === item.nonce) uni.removeStorageSync(key)
  if (pending.value?.nonce === item.nonce) pending.value = null
  const mark = pendingCommand(item.body)
  if (mark?.nonce === item.nonce) forgetCommand(mark.key, item.nonce)
}
async function apply(item, out) {
  const arm = item.body.kind === 'disconnect_arm'
  const id = arm ? item.body.terms.id : item.body.id
  if (!current()) return
  if (
    !out ||
    out.owner !== p.owner ||
    out.id !== id ||
    out.kind !== item.body.kind ||
    out.state !== (arm ? 'armed' : 'stopped')
  )
    throw Error('保护回执未核实')
  if (!arm) stopHeartbeat(id)
  resetPending(item)
  record.value = null
  await load(null, arm ? id : '')
  if (!current()) return
  if (arm) {
    if (heartbeatOn.value) notice('已开启保护。请保持 App 在前台。')
    else notice('已收到开启回执，需刷新核对当前状态和心跳。', true)
  } else notice('已关闭保护，原挂单继续保留。')
}
async function submit(body) {
  if (!current() || busy.value || pending.value || frozen.value) return
  busy.value = true
  notice()
  const item = { owner: p.owner, body, nonce: newKey() }
  try {
    uni.setStorageSync(key, item)
    pending.value = item
    const out = await command(body, item.nonce)
    await apply(item, out)
  } catch (e) {
    if (!current()) return
    if (e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429) {
      resetPending(item)
      await load()
      notice(e.message, true)
    } else if (pending.value) await resolve()
    else notice(e.message, true)
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const item = pending.value
  if (
    !current() ||
    !item ||
    item.owner !== p.owner ||
    !['disconnect_arm', 'disconnect_stop'].includes(item.body?.kind) ||
    !item.nonce
  )
    return
  busy.value = true
  try {
    const r = await request(base + '/resolve', 'POST', item.body, item.nonce)
    if (!current()) return
    if (r.owner !== p.owner || r.operation !== item.nonce) throw Error('原申请核对失败')
    if (r.status === 'posted') await apply(item, r.item)
    else if (r.status === 'abandoned') {
      resetPending(item)
      await load()
      notice('原申请未执行，迟到请求已作废。', true)
    } else throw Error('请刷新核对保护状态')
  } catch (e) {
    notice(e.message, true)
  } finally {
    busy.value = false
  }
}
async function resume() {
  if (!active.value || busy.value) return
  await load(null, active.value.id)
}
let checking = false
async function check() {
  if (!current() || !visible.value || busy.value || !active.value || review.value || checking) return
  checking = true
  const id = active.value.id
  const turn = version
  try {
    const r = await request(base + '?view=current')
    if (turn !== version || !current() || busy.value) return
    sync(r)
    if (r.active?.id !== id) {
      mode.value = 'history'
      await load()
      if (!busy.value) await open(id)
      await refresh(false)
    }
  } catch (e) {
    if (current() && !left.value) notice('正在等待服务端撤单回执，恢复连接后请刷新。', true)
  } finally {
    checking = false
  }
}
const timer = setInterval(() => {
  if (!visible.value || !current()) return
  now.value = Date.now()
  if (active.value && now.value >= checkAt) {
    checkAt = now.value + (left.value ? 5000 : 1800)
    void check()
  }
}, 500)
watch([market, pair, side], () => {
  rows.value = []
  picks.value = []
  next.value = null
  load()
})
watch(
  visible,
  async (shown) => {
    if (!shown || !current()) return
    const item = uni.getStorageSync(key)
    if (
      item?.owner === p.owner &&
      typeof item.nonce === 'string' &&
      ['disconnect_arm', 'disconnect_stop'].includes(item.body?.kind)
    )
      pending.value = item
    if (!busy.value) await load()
    if (first && guardId(p.reference)) await open(p.reference)
    first = false
  },
  { immediate: true }
)
onBeforeUnmount(() => {
  alive = false
  version++
  clearInterval(timer)
})
</script>
<style scoped>
.disconnect-page,
.dialog-body,
.dg-active {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
.line,
.heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px 8px;
  flex-wrap: wrap;
}
.heading {
  justify-content: flex-start;
}
.count {
  font-size: 30px;
  font-weight: 650;
  line-height: 1.15;
}
.warn {
  color: #975900;
}
.text-btn {
  margin: 0;
  min-height: 30px;
  padding: 0;
}
.progress {
  height: 5px;
  border-radius: 3px;
  overflow: hidden;
  background: #edf0f3;
}
.progress > view {
  height: 100%;
  background: #eeb811;
  transition: width 0.3s;
}
.windows,
.actions,
.filters {
  display: grid;
  gap: 5px;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  margin: 7px 0;
}
.actions {
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}
.filters {
  grid-template-columns: 1fr 1fr 0.95fr;
  margin: 12px 0 4px;
}
.filters :deep(.pick) {
  font-size: 12px;
  min-width: 0;
  padding: 8px 7px;
  min-height: 32px;
}
.duration,
.candidate {
  padding: 0;
  border: 0;
  border-radius: 5px;
  color: #242a34;
  background: #f5f6f8;
  margin: 0;
  font-size: 13px;
  text-align: center;
}
.duration {
  border: 1px solid transparent;
  font-weight: 500;
  line-height: 34px;
}
.duration.selected {
  border-color: #eab61a;
  background: #fff9e5;
  font-weight: 650;
}
.duration:after,
.candidate:after {
  border: none;
}
.attention,
.fine {
  padding: 9px 11px;
  background: #fff8df;
  border-radius: 5px;
  margin-top: 6px;
}
.fine {
  background: #f6f7fa;
  margin: 8px 0 12px;
}
.dg-message {
  margin-top: 8px;
}
.tabs {
  display: flex;
  gap: 21px;
  border-bottom: 1px solid #edf0f2;
}
.tab {
  font-size: 14px;
  padding: 6px 0 11px;
  margin: 0;
  color: #727c8a;
  background: transparent;
  line-height: 1.6;
}
.tab.on {
  color: #181a20;
  font-weight: 650;
  box-shadow: inset 0 -3px 0 #f6c622;
  border-radius: 0;
}
.tab:after {
  border: none;
}
.candidate {
  display: flex;
  width: 100%;
  align-items: center;
  background: white;
  gap: 10px;
  line-height: 1.65;
  text-align: left;
  border-radius: 0;
}
.details {
  flex: 1;
  min-width: 0;
}
.candidate,
.mini {
  border-bottom: 1px solid #eef0f3;
  padding: 10px 0;
  line-height: 1.7;
}
.mini {
  font-size: 13px;
  padding: 4px 0 9px;
}
.check {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 19px;
  height: 19px;
  flex: none;
  border-radius: 4px;
  border: 1px solid #c6cbd2;
  font-weight: 700;
}
.checked .check {
  background: #ffda32;
  border-color: #ffda32;
}
.empty {
  padding: 20px 6px;
  text-align: center;
}
.align-r {
  text-align: right;
}
</style>
