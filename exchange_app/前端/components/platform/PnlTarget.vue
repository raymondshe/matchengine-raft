<template>
  <view class="target-page stack">
    <view class="top-tabs">
      <button
        v-for="(name, key) in { current: '当前计划', history: '历史记录' }"
        :key="key"
        :class="{ chosen: view === key }"
        :disabled="busy"
        @click="go(key)"
      >
        {{ name }}
      </button>
      <button class="text-btn" :disabled="busy || loading" @click="read()">刷新</button>
    </view>

    <view v-if="pending" class="notice stack">
      <text class="strong">上次{{ pending.body.kind === 'pnl_target' ? '设置' : '取消' }}的结果待确认</text>
      <text class="small">核对原编号。尚未到达服务器的申请会作废，不会重复提交。</text>
      <button class="btn outline target-resolve" :disabled="busy" @click="resolve">核对原申请</button>
    </view>
    <text v-if="problem || loadError" class="small down block" role="alert">{{ problem || loadError }}</text>
    <text v-if="note" class="small muted block" role="status">{{ note }}</text>
    <view v-if="!page" class="panel slab small muted">{{
      loading ? '正在核对合约仓位…' : '计划数据暂不可用，请刷新'
    }}</view>
    <template v-else-if="view === 'history'">
      <view v-if="!page.items.length" class="panel slab small muted">暂无盈亏全平记录</view>
      <view v-else class="panel records">
        <button v-for="r in page.items" :key="r.id" class="target-row" @click="open(r.id)">
          <view class="row-between"
            ><text class="strong">{{ summary(r) }} USDT</text
            ><text class="status">{{ targetStates[r.state] }} ›</text></view
          >
          <view class="row-between small muted"
            ><text>{{ sources[r.source] }} · {{ r.days }} 天</text
            ><text>{{ beijing(r.createdMs).slice(5) }}</text></view
          >
          <text v-if="r.trigger" class="small block"
            >触发 {{ signed(r.trigger.total) }} USDT · {{ executionStates[r.execution] }} ·
            {{ r.residual }} 笔有余仓</text
          >
          <text v-else-if="r.reason" class="small block muted">{{ r.reason }}</text>
        </button>
      </view>
      <view v-if="page.next || trail.length" class="row-between">
        <button class="chip" :disabled="!trail.length || loading" @click="move(false)">上一页</button>
        <text class="small muted">第 {{ trail.length + 1 }} 页</text>
        <button class="chip" :disabled="!page.next || loading" @click="move(true)">下一页</button>
      </view>
    </template>
    <template v-else-if="view === 'detail'">
      <button class="text-btn back-list" @click="go('history', true)">‹ 返回历史记录</button>
      <view v-if="!plan" class="panel slab muted">未找到本账户的计划</view>
    </template>
    <button
      v-if="view === 'current' && !plan && page?.items.length"
      class="panel slab last-result"
      @click="open(page.items[0].id)"
    >
      <view class="row-between">
        <text class="strong">最近计划 · {{ targetStates[page.items[0].state] }}</text>
        <text class="small muted">查看详情 ›</text>
      </view>
      <text class="small block muted">{{ page.items[0].reason }}</text>
    </button>
    <template v-if="page && view !== 'history'">
      <view v-if="plan && !editing" class="panel slab stack plan-card">
        <view class="row-between">
          <text class="strong">U 本位永续 · {{ sources[plan.source] }}</text>
          <text :class="['status', plan.state === 'armed' && liveFrame ? 'up' : '']">{{
            plan.state === 'armed' && !liveFrame ? '报价待更新' : targetStates[plan.state]
          }}</text>
        </view>
        <view class="pair">
          <view v-for="(label, key) in fieldNames" :key="key">
            <text class="small muted block">{{ label }} (USDT)</text>
            <text :class="['metric', plan[key] ? (key === 'profit' ? 'up' : 'down') : '']">{{
              plan[key] ? (key === 'profit' ? '+' : '−') + plan[key] : '—'
            }}</text>
            <text v-if="plan.state === 'armed' && gaps[key]" class="small muted block"
              >相差 {{ gaps[key] }}</text
            >
          </view>
        </view>
        <text class="small muted"
          >{{
            plan.finishedMs ? '结束于 ' + beijing(plan.finishedMs) : '有效至 ' + beijing(plan.expiresMs)
          }}
          · 北京时间</text
        >
        <text v-if="plan.reason" class="small">{{ plan.reason }}</text>
        <view v-if="plan.state === 'armed'" class="pair">
          <button class="btn outline target-cancel" :disabled="locked" @click="cancelId = plan.id">
            取消计划
          </button>
          <button class="btn primary target-edit" :disabled="locked" @click="edit(plan)">修改条件</button>
        </view>
        <view v-if="plan.batch" class="batch-result stack">
          <view class="row-between"
            ><text>平仓批次</text><text class="strong">{{ executionStates[plan.execution] }}</text></view
          >
          <text class="small"
            >撤销 {{ plan.orders }} 笔委托、{{ plan.conditions }} 笔条件 · 解冻 {{ plan.release }} USDT</text
          >
          <text v-if="plan.residual" class="small down"
            >{{ plan.residual }} 笔有未平余量，请核对当前持仓与保护。</text
          >
          <text v-if="plan.executionNote" class="small muted">{{ plan.executionNote }}</text>
          <button class="btn outline target-batch" @click="batch = plan.batch">查看成交与余仓</button>
        </view>
        <button v-if="view === 'current'" class="text-btn show-target" @click="open(plan.id)">
          查看计划详情与凭证 ›
        </button>
      </view>

      <template v-if="(view === 'current' || plan?.state === 'armed') && page.status.lots">
        <view class="panel slab stack">
          <view class="row-between small muted"
            ><text>总浮动盈亏 (USDT)</text
            ><text>{{ page.status.lots }} 笔持仓 · {{ sources[source] }}</text></view
          >
          <view class="row-between">
            <text :class="['total', color(liveFrame?.total)]">{{ signed(liveFrame?.total) }}</text>
            <button v-if="liveFrame" class="text-btn target-more" @click="expanded = !expanded">
              {{ expanded ? '收起' : '持仓明细' }} {{ expanded ? '−' : '+' }}
            </button>
          </view>
          <PnlFrame v-if="liveFrame && expanded" :frame="liveFrame" />
          <text v-else-if="!liveFrame" class="small down"
            >{{ missing }} 报价缺失或超过 90 秒，暂停盈亏判断。{{
              source === 'contract' ? '需同时有标记价和本站成交。' : ''
            }}</text
          >
        </view>
        <view v-if="!plan || editing" class="panel slab stack">
          <view class="row-between">
            <text class="strong">{{ editing ? '修改条件' : '触发条件' }}</text>
            <button v-if="editing" class="text-btn" :disabled="busy" @click="reset">放弃修改</button>
          </view>
          <text v-if="editing" class="small muted">修改确认前，原计划继续有效。</text>
          <view class="seg">
            <button
              v-for="(name, key) in sources"
              :key="key"
              :class="['source-' + key, { selected: draft.source === key }]"
              @click="draft.source = key"
            >
              {{ name }}
            </button>
          </view>
          <view v-for="(name, key) in fieldNames" :key="key" class="target-field">
            <text :class="key === 'profit' ? 'up' : 'down'">{{ name }}</text>
            <view class="entry">
              <text class="muted">{{ key === 'profit' ? '+' : '−' }}</text>
              <input
                v-model="draft[key]"
                :class="'target-' + key"
                :aria-label="name + '金额'"
                type="digit"
                maxlength="19"
                placeholder="输入正数"
              />
              <text class="small">USDT</text>
            </view>
          </view>
          <text class="small muted">至少填写一项。总浮盈或总浮亏达到对应金额时，触发市价全平。</text>
          <view class="duration"
            ><text>有效期</text>
            <button
              v-for="n in durations"
              :key="n"
              :class="['days-' + n, { selected: draft.days === n }]"
              @click="draft.days = n"
            >
              {{ n }} 天
            </button>
          </view>
          <text v-if="previewError" class="down small">{{ previewError }}</text>
          <button
            class="btn primary target-preview"
            :disabled="locked || !liveFrame || !!loadError"
            @click="preview"
          >
            {{ busy ? '核对中…' : '预览全平计划' }}
          </button>
        </view>
        <view class="panel slab stack">
          <view class="row-between"
            ><text class="strong">触发时的影响</text><text class="muted small">按当前委托估算</text></view
          >
          <text class="small">{{ impact(page.status.pending) }}</text>
          <text class="small muted">{{ scopeText }}</text>
          <text class="small muted">{{ executionText }}</text>
          <text class="small muted">{{ endText }}</text>
        </view>
      </template>
      <view v-else-if="view === 'current' && !plan" class="panel slab stack">
        <text class="strong">暂无 U 本位合约持仓</text>
        <text class="small muted">持有永续合约后可设置总止盈或总止损。已有计划可在历史记录中查看。</text>
        <button class="btn outline" @click="main('futures')">查看合约</button>
      </view>

      <template v-if="view === 'detail' && plan && !editing">
        <view
          v-for="stage in plan.trigger ? ['trigger', 'initial'] : ['initial']"
          :key="stage"
          class="panel slab stack"
        >
          <view class="row-between">
            <text class="strong">{{ stage === 'trigger' ? '触发时' : '生效时' }}总盈亏</text>
            <text :class="['strong', color(plan[stage].total)]">{{ signed(plan[stage].total) }} USDT</text>
          </view>
          <text class="small muted"
            >{{ beijing(plan[stage].atMs) }} 北京时间 · {{ plan[stage].lots }} 笔</text
          >
          <PnlFrame :frame="plan[stage]" details :fees="plan.fees" />
          <text v-if="stage === 'trigger'" class="small muted"
            >触发时的估算盈亏不含成交费用。请按实际成交与合约收支核对。</text
          >
        </view>
        <view class="panel slab stack">
          <text class="small muted">创建于 {{ beijing(plan.createdMs) }} · {{ plan.days }} 天</text>
          <text class="small" selectable>计划编号 {{ plan.id }}</text>
          <button v-if="plan.previous" class="text-btn" @click="open(plan.previous)">
            查看修改前的条件 ›
          </button>
          <button v-if="plan.replacement" class="text-btn" @click="open(plan.replacement)">
            查看修改后的条件 ›
          </button>
          <view class="pair">
            <button class="btn outline" @click="livePage('pnl')">合约盈亏</button>
            <button
              class="btn outline target-help"
              @click="contactReceipt({ type: 'pnl_target', id: plan.id })"
            >
              咨询此计划
            </button>
          </view>
        </view>
      </template>
    </template>

    <Sheet v-if="batch" title="市价全平回执" @close="batch = ''">
      <PositionCloseAll :owner="owner" :batch-id="batch" @changed="refreshBatch" @protect="protect" />
    </Sheet>
    <Sheet v-if="cancelId" title="取消盈亏全平" @close="close">
      <view class="stack">
        <text>{{ summary(plan) }} USDT</text>
        <text class="small muted">取消后停止监控，保留持仓和委托。已经触发的平仓批次需另行核对。</text>
        <button
          class="btn primary confirm-cancel"
          :disabled="busy"
          @click="send({ kind: 'pnl_target_cancel', id: cancelId })"
        >
          确认取消计划
        </button>
      </view>
    </Sheet>
    <Sheet v-if="review" title="确认盈亏全平" @close="close">
      <view class="target-confirm stack">
        <view class="row-between"
          ><text class="strong">{{ sources[terms.spec.source] }}</text
          ><text>{{ terms.spec.days }} 天</text></view
        >
        <text class="strong">{{ summary(terms.spec) }} USDT</text>
        <text class="small"
          >试算总盈亏 {{ signed(snapshot.frame.total) }} USDT ·
          {{ beijing(terms.previewMs).slice(11) }} 北京时间</text
        >
        <PnlFrame :frame="snapshot.frame" details :fees="snapshot.fees" />
        <text class="small">{{ impact(snapshot.pending) }}</text>
        <text class="small muted">{{ scopeText }} {{ endText }}</text>
        <text class="small muted">{{ executionText }} 上方价格按当前标记价试算，触发时重新计算。</text>
        <text v-if="terms.spec.previous" class="small">确认后替换原计划并重新计算有效期。</text>
        <button v-if="seconds > 0" class="btn primary confirm-target" :disabled="busy" @click="confirm">
          确认{{ terms.spec.previous ? '修改' : '开启' }} · {{ seconds }}s
        </button>
        <button v-else class="btn outline" :disabled="busy" @click="close">试算已过期，返回重新预览</button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, reactive, watch, onBeforeUnmount } from 'vue'
import Sheet from '../Sheet.vue'
import PnlFrame from './PnlFrame.vue'
import PositionCloseAll from './PositionCloseAll.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import {
  request,
  command,
  refresh,
  token,
  profile,
  platformApiOrigin,
  rememberCommand,
  forgetCommand,
  contactReceipt,
  livePage
} from '../../services/platform.js'
import { main } from '../../utils/navigation.js'
import { beijing } from '../../utils/tradeCooling.js'
import { uid } from '../../utils/twap.js'
import {
  sources,
  durations,
  targetStates,
  executionStates,
  summary,
  color,
  signed,
  normalize,
  threshold,
  distance,
  validList,
  validReview,
  validReply,
  validPending
} from '../../utils/pnlTarget.js'

const props = defineProps({ owner: String, reference: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const root = '/positions/pnl-targets'
const slot = 'exchange.pnlTarget.v1.' + platformApiOrigin + '.' + owner
const fieldNames = { profit: '总止盈', loss: '总止损' }
const scopeText = '触发时撤销全部合约挂单和条件单，停止合约 TWAP，含此后新增的委托。只平本次确认的持仓。'
const executionText =
  '逐仓保证金限制每笔浮盈亏，估算不含手续费。平多最低卖价和平空最高买价按标记价上下 10% 计算，取触发与执行时更严格的价格。最多执行 120 秒，可能留有余仓。'
const endText = '开仓、减仓、换手、合约费率变更或账户受限会停止计划。取消和到期均不平仓。'
const impact = (r) =>
  '合约挂单 ' +
  r.orders +
  ' 笔 · 条件 ' +
  r.conditions +
  ' 笔 · TWAP ' +
  r.twap +
  ' 组，预计解冻 ' +
  r.reserve +
  ' USDT。'
const view = ref(props.reference ? 'detail' : 'current'),
  reference = ref(props.reference || ''),
  trail = ref([])
const page = shallowRef(null),
  review = shallowRef(null),
  pending = shallowRef(null)
const busy = ref(false),
  loading = ref(false),
  problem = ref(''),
  loadError = ref(''),
  note = ref('')
const draft = reactive({ source: 'mark', profit: '', loss: '', days: 7, previous: null })
const expanded = ref(false),
  editing = computed(() => !!draft.previous)
const batch = ref(''),
  cancelId = ref(''),
  seconds = ref(0)
const terms = computed(() => review.value?.terms),
  snapshot = computed(() => terms.value?.snapshot)
const plan = computed(() =>
  view.value === 'detail' ? page.value?.items[0] : page.value?.items.find((x) => x.state === 'armed')
)
const source = computed(() => (!editing.value && plan.value ? plan.value.source : draft.source))
const liveFrame = computed(() => page.value?.status[source.value])
const missing = computed(() =>
  page.value?.status[source.value === 'mark' ? 'missingMark' : 'missingContract'].join('、')
)
const gaps = computed(() => distance(plan.value, liveFrame.value?.total))
const locked = computed(() => busy.value || !!pending.value || !!profile.value?.user?.frozen)
const previewError = computed(() => {
  if (!draft.profit && !draft.loss) return ''
  try {
    const s = normalize(draft)
    return liveFrame.value && threshold(s, liveFrame.value.total)
      ? '当前总盈亏已达到目标，请调整条件或使用市价全平。'
      : ''
  } catch (e) {
    return e.message
  }
})
let alive = true,
  version = 0,
  timer,
  deadline = 0
const current = () => alive && token.value === session && profile.value?.user?.id === owner
function reset() {
  Object.assign(draft, { source: 'mark', profit: '', loss: '', previous: null, days: 7 })
  problem.value = ''
}
function edit(r) {
  Object.assign(draft, {
    source: r.source,
    profit: r.profit || '',
    loss: r.loss || '',
    days: r.days,
    previous: r.id
  })
  problem.value = note.value = ''
}
function close() {
  if (busy.value) return
  review.value = null
  cancelId.value = batch.value = ''
}
function refreshBatch() {
  read()
  refresh(false).catch(() => {})
}
function protect(r) {
  batch.value = ''
  livePage('guard', { order: r.id })
}
function go(mode, keep = false, id = '') {
  if (busy.value) return
  close()
  reset()
  view.value = mode
  page.value = null
  expanded.value = false
  note.value = ''
  if (!keep) trail.value = []
  reference.value = id
  uni.pageScrollTo({ scrollTop: 0, duration: 0 })
  read()
}
function open(id) {
  if (uid(id)) go('detail', true, id)
}
function move(next) {
  if (loading.value) return
  trail.value = next ? [...trail.value, page.value.next] : trail.value.slice(0, -1)
  go('history', true)
}
async function read() {
  if (!current() || !visible.value) return
  const v = ++version,
    id = reference.value,
    before = trail.value[trail.value.length - 1]
  loading.value = true
  try {
    if (id && !uid(id)) throw Error('计划编号无效')
    const q = id
      ? '?id=' + encodeURIComponent(id)
      : view.value === 'current'
        ? '?limit=1'
        : '?limit=12' + (before ? '&before=' + encodeURIComponent(before) : '')
    const r = await request(root + q)
    if (!current() || v !== version || !visible.value) return
    if (
      !validList(r, owner, id) ||
      (view.value === 'current' && r.status.active && r.items[0]?.id !== r.status.active)
    )
      throw Error('计划与当前账户或仓位信息不符，请刷新')
    if (draft.previous && r.status.active !== draft.previous) {
      reset()
      note.value = '原计划已结束，请核对最新状态。'
    }
    page.value = r
    loadError.value = ''
  } catch (e) {
    if (current() && v === version) {
      loadError.value = e.message + '。请刷新后核对最新状态。'
      page.value = null
    }
  } finally {
    if (v === version) loading.value = false
  }
}
async function preview() {
  if (!current() || !visible.value || locked.value || loadError.value || !liveFrame.value) return
  busy.value = true
  problem.value = note.value = ''
  const start = Date.now(),
    v = ++version
  loading.value = false
  try {
    const spec = normalize(draft)
    if (threshold(spec, liveFrame.value.total)) throw Error('总盈亏已达到设定值，请调整条件')
    const r = await request(root + '/preview', 'POST', spec)
    if (!current() || !visible.value || v !== version) return
    if (!validReview(r, owner, spec)) throw Error('试算结果与申请不符，请刷新核对')
    if (JSON.stringify(spec) !== JSON.stringify(normalize(draft))) throw Error('条件已变化，请重新预览')
    deadline = start + r.terms.expiresMs - r.serverMs
    tick()
    review.value = r
  } catch (e) {
    if (current() && v === version) {
      problem.value = e.message
      read()
    }
  } finally {
    busy.value = false
  }
}
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
function confirm() {
  tick()
  if (seconds.value && review.value)
    send({ kind: 'pnl_target', terms: terms.value, stamp: review.value.stamp })
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机待核对数据异常，请先检查计划历史')
  return p
}
function release(p) {
  if (uni.getStorageSync(slot)?.nonce === p.nonce) uni.removeStorageSync(slot)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
function posted(p, r) {
  if (!validReply(r, p)) throw Error('回执与申请不一致，请核对原申请')
  release(p)
  reset()
  view.value = 'detail'
  reference.value = r.id
  page.value = null
  trail.value = []
  note.value = ''
  if (visible.value) uni.pageScrollTo({ scrollTop: 0, duration: 0 })
  refresh(false).catch(() => {})
}
async function send(body) {
  if (locked.value || !current() || !visible.value) return
  let p,
    sent = false
  busy.value = true
  note.value = problem.value = ''
  version++
  loading.value = false
  try {
    pending.value = stored()
    if (pending.value) return
    p = { ...rememberCommand(body), body, owner }
    uni.setStorageSync(slot, p)
    if (stored()?.nonce !== p.nonce) throw Error('未保存请求编号，操作已中止')
    sent = true
    const r = await command(body, p.nonce)
    if (current()) posted(p, r)
  } catch (e) {
    if (!current()) return
    if (sent && (!e.status || e.status >= 500 || e.commandNonce || [401, 408, 409].includes(e.status)))
      pending.value = p
    else if (p) release(p)
    problem.value = e.message
  } finally {
    busy.value = false
    close()
    read()
  }
}
async function resolve() {
  const p = pending.value
  if (!p || busy.value || !current() || !visible.value) return
  busy.value = true
  note.value = problem.value = ''
  try {
    const r = await request(root + '/resolve', 'POST', p.body, p.nonce)
    if (!current()) return
    if (r.owner !== owner || r.operation !== p.nonce) throw Error('原申请编号或账户不符')
    if (r.status === 'posted') posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原申请未提交，已作废。'
    } else throw Error('回执暂不可用，请稍后再查')
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
    read()
  }
}
watch(
  visible,
  (on) => {
    clearInterval(timer)
    version++
    loading.value = false
    if (!on) {
      review.value = null
      cancelId.value = batch.value = ''
      return
    }
    if (!current()) return
    try {
      pending.value = stored()
    } catch (e) {
      problem.value = e.message
    }
    read()
    let rounds = 0
    timer = setInterval(() => {
      tick()
      if (
        ++rounds % 4 === 0 &&
        view.value !== 'history' &&
        !busy.value &&
        !loading.value &&
        !review.value &&
        !cancelId.value &&
        !batch.value
      )
        read()
    }, 1000)
  },
  { immediate: true }
)
registerChartBack(() => {
  if (busy.value) return true
  if (review.value || cancelId.value || batch.value) {
    close()
    return true
  }
  if (editing.value) {
    reset()
    return true
  }
  if (view.value === 'detail' && !props.reference) {
    go('history', true)
    return true
  }
  return false
})
onBeforeUnmount(() => {
  alive = false
  version++
  clearInterval(timer)
})
</script>
<style scoped>
.target-page,
.target-confirm {
  font-size: 14px;
  line-height: 1.5;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  gap: 10px;
}
.target-page {
  max-width: 640px;
  margin: 0 auto;
}
.target-page .stack {
  gap: 10px;
}
.target-page .panel {
  border-radius: 8px;
}
.target-page .slab {
  padding: 13px 14px;
}
.target-page .row-between {
  gap: 8px;
}
.target-page button,
.target-confirm button {
  margin: 0;
  line-height: 1.45;
}
.target-page .btn {
  min-height: 39px;
  border-radius: 6px;
}
.target-page .text-btn {
  font-size: 13px;
}
.target-page button[disabled] {
  opacity: 0.52;
  cursor: default;
}
.top-tabs {
  display: flex;
  align-items: center;
  gap: 20px;
  border-bottom: 1px solid var(--line);
}
.top-tabs button {
  color: var(--muted);
  font-size: 15px;
  padding: 8px 0 10px;
  border-bottom: 3px solid transparent;
}
.top-tabs .chosen {
  color: #1e2329;
  font-weight: 650;
  border-color: #f0b90b;
}
.top-tabs .text-btn {
  margin-left: auto;
}
.total {
  font-size: 28px;
  line-height: 1.15;
  font-weight: 680;
  letter-spacing: -0.5px;
}
.metric {
  font-size: 19px;
  font-weight: 650;
}
.status {
  font-size: 12px;
  padding: 3px 7px;
  border-radius: 4px;
  background: #f5f6f7;
  flex-shrink: 0;
}
.notice,
.batch-result {
  padding: 10px 12px;
  border-radius: 6px;
  background: #fff8de;
}
.batch-result {
  background: #f7f8fa;
}
.pair,
.seg {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}
.seg {
  padding: 3px;
  background: #f0f2f4;
  border-radius: 7px;
  gap: 3px;
}
.seg button,
.duration button {
  text-align: center;
  display: flex;
  justify-content: center;
  align-items: center;
  color: #626d7c;
  font-size: 13px;
  border-radius: 5px;
  padding: 7px 2px;
  background: transparent;
}
.seg .selected {
  color: #161a20;
  font-weight: 620;
  background: white;
  box-shadow: 0 1px 4px #15213710;
}
.target-field,
.duration {
  display: grid;
  gap: 6px;
  align-items: center;
  grid-template-columns: 62px minmax(0, 1fr);
  font-size: 13px;
}
.target-field > text {
  font-weight: 600;
}
.duration {
  grid-template-columns: 62px repeat(4, minmax(0, 1fr));
}
.duration button {
  background: #f5f6f7;
}
.duration .selected {
  color: #161a20;
  background: #fff8df;
  box-shadow: inset 0 0 0 1px #eebc26;
}
.entry {
  display: flex;
  align-items: center;
  gap: 7px;
  background: #f5f6f7;
  padding: 0 10px;
  border-radius: 6px;
  min-width: 0;
  min-height: 42px;
}
.entry:focus-within {
  box-shadow: inset 0 0 0 1px #eab300;
}
.entry input {
  flex: 1;
  min-width: 0;
  width: 0;
  height: 38px;
  font-size: 16px;
}
.target-page .target-row,
.target-page .last-result {
  display: grid;
  gap: 6px;
  width: 100%;
  padding: 13px 14px;
  font-size: 14px;
  text-align: left;
}
.target-row + .target-row {
  border-top: 1px solid var(--line);
}
.target-page .back-list {
  align-self: flex-start;
}
@media (max-width: 375px) {
  .target-page .slab,
  .target-page .target-row {
    padding: 11px 10px;
  }
  .target-field,
  .duration {
    column-gap: 4px;
  }
  .duration button {
    font-size: 12px;
  }
  .target-page .small {
    font-size: 11.5px;
  }
  .target-page .btn {
    font-size: 13px;
    padding: 8px;
  }
}
</style>
