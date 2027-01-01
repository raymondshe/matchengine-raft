<template>
  <view class="launch-page">
    <view class="panel pad stack launch-balance">
      <view class="line">
        <view class="row gap8"><Coin code="XLAN" :size="25" /><text class="h3">星澜币 XLAN</text></view>
        <button class="text-btn small launch-rules" @click="rules = true">参与规则</button>
      </view>
      <view class="split">
        <view
          ><text class="small muted">可用</text
          ><text class="big block">{{ page?.available ?? '—' }}</text></view
        >
        <view
          ><text class="small muted">奖励池冻结</text
          ><text class="big block">{{ page?.locked ?? '—' }}</text></view
        >
      </view>
      <view class="line small">
        <button class="text-btn" @click="livePage('xlan')">获得 XLAN ›</button>
        <button
          v-if="page?.locked && page.locked !== '0'"
          class="text-btn launch-held"
          @click="livePage('portfolio', { section: 'reserve', mode: 'funding', asset: 'XLAN' })"
        >
          冻结明细 ›
        </button>
        <button v-else class="text-btn" @click="livePage('drops')">持币空投 ›</button>
      </view>
    </view>
    <view v-if="pending" class="panel pad stack launch-pending">
      <text class="strong"
        >{{ actions[pending.body.terms.action] }} {{ pending.body.terms.amount }} XLAN 待核对</text
      >
      <text class="small muted">查询原申请的回执。若未入账，会同时终止原申请，避免重复操作。</text>
      <button class="btn primary wide launch-resolve" :disabled="busy" @click="resolve">核对原申请</button>
    </view>
    <view v-if="problem || note" class="panel pad small" :class="{ down: !!problem }">{{
      problem || note
    }}</view>
    <view class="panel pad stack">
      <view class="tabs">
        <button class="tab" :class="{ on: !records }" @click="choose(false)">奖励池</button>
        <button class="tab launch-events" :class="{ on: records }" @click="choose(true)">我的记录</button>
        <button class="text-btn small launch-refresh" :disabled="loading || eventLoading" @click="reload">
          刷新
        </button>
      </view>
      <view v-if="reference || poolId" class="line small">
        <text>{{ reference ? '关联业务回执' : '指定活动 · ' + poolId.slice(-8) }}</text>
        <button class="text-btn" @click="choose(records)">显示全部</button>
      </view>
      <view v-if="!records && !poolId" class="coins">
        <button
          v-for="s in ['', ...dropCoins]"
          :key="s || 'all'"
          class="chip"
          :class="{ on: asset === s }"
          @click="asset = s"
        >
          {{ s || '全部' }}
        </button>
      </view>
      <template v-if="!records">
        <text v-if="error" class="down small">{{ error }}</text>
        <text v-else-if="!items.length" class="muted small blank">{{
          loading ? '正在读取活动…' : '暂时没有奖励池'
        }}</text>
        <view v-for="p in items" :key="p.id" class="stack pool-item">
          <view class="line">
            <view class="row gap8"
              ><Coin :code="p.asset" :size="24" /><text class="h3">{{ p.asset }} 奖励</text></view
            >
            <text class="small strong" :class="p.state === 'open' ? 'up' : 'muted'">{{
              states[p.state]
            }}</text>
          </view>
          <view class="split">
            <view
              ><text class="tiny muted">本期奖励（{{ p.asset }}）</text
              ><text class="strong block metric">{{ p.budget }}</text></view
            >
            <view
              ><text class="tiny muted">全池冻结（XLAN）</text
              ><text class="strong block metric">{{ p.locked }}</text></view
            >
          </view>
          <view class="line small"
            ><text class="muted">每人投入上限</text><text>{{ p.cap }} XLAN</text></view
          >
          <view class="line small"
            ><text class="muted">参与人数</text><text>{{ p.participants }} 人</text></view
          >
          <view class="line small"
            ><text class="muted">截止（北京）</text><text>{{ stamp(p.endMs) }}</text></view
          >
          <view class="track"><view :style="{ width: progress(p) + '%' }" /></view>
          <view class="line tiny muted"
            ><text>活动 #{{ p.seq }}</text
            ><text>{{ countdown(p) }}</text></view
          >
          <view class="mine stack">
            <view class="line"
              ><text class="strong">我的投入</text
              ><text class="strong">{{ p.mine.position }} XLAN</text></view
            >
            <view class="line small"
              ><text class="muted">累计权重占比</text
              ><text>{{ percent(p.mine.weight, p.totalWeight) }}</text></view
            >
            <view class="line small"
              ><text class="muted">{{ estimateLabel(p) }}</text
              ><text :class="{ up: p.mine.settled && p.mine.estimate !== '0' }"
                >{{ p.mine.estimate }} {{ p.asset }}</text
              ></view
            >
            <text v-if="p.mine.member && !p.mine.settled" class="tiny muted"
              >按投入数量与时间计算。活动结束前，个人占比和奖励会变化。</text
            >
            <button v-if="p.mine.member" class="text-btn small launch-trace" @click="choose(true, p.id)">
              本期明细 ›
            </button>
          </view>
          <view v-if="['open', 'paused'].includes(p.state)" class="acts">
            <button
              class="btn launch-redeem"
              :disabled="!!pending || busy || frozen || p.mine.position === '0' || now >= p.endMs"
              @click="edit(p, 'redeem')"
            >
              赎回
            </button>
            <button
              class="btn primary launch-stake"
              :disabled="
                !!pending ||
                busy ||
                frozen ||
                p.state !== 'open' ||
                maxAmount(p, page.available, 'stake') === '0' ||
                now >= p.endMs
              "
              @click="edit(p, 'stake')"
            >
              {{ p.state === 'paused' ? '暂停投入' : '投入 XLAN' }}
            </button>
          </view>
          <text v-if="frozen" class="small down">账户已冻结，暂时无法操作。</text>
          <text v-else-if="p.state === 'open' && page.available === '0'" class="tiny muted"
            >暂无可用 XLAN，可在平台币权益查看累积规则。</text
          >
          <text v-else-if="p.state === 'open' && p.cap === p.mine.position" class="tiny muted"
            >已达到本期个人上限。</text
          >
          <text v-else-if="p.state === 'completed'" class="tiny muted"
            >本期向 {{ p.done }} 人结算，实际发放 {{ p.paid }} {{ p.asset }}。</text
          >
        </view>
      </template>
      <template v-else>
        <text v-if="eventError" class="small down">{{ eventError }}</text>
        <text v-else-if="!events.length" class="muted small blank">{{
          eventLoading ? '正在读取…' : '暂无参与记录'
        }}</text>
        <button v-for="r in events" :key="r.id" class="stack launch-row" @click="receipt = r">
          <view class="line"
            ><text class="strong">{{ r.asset }} · {{ actions[r.action] }}</text>
            <text class="strong" :class="{ up: r.action === 'settle' }"
              >{{ r.action === 'settle' ? r.paid + ' ' + r.asset : absolute(r.delta) + ' XLAN' }} ›</text
            ></view
          >
          <view class="line tiny muted"
            ><text>{{ stamp(r.atMs) }}</text
            ><text>剩余 {{ r.position }} XLAN</text></view
          >
        </button>
      </template>
      <view class="line" v-if="pages.next || pages.depth">
        <button class="text-btn" :disabled="pages.busy || !pages.depth" @click="pages.back()">上一页</button>
        <text class="tiny muted">第 {{ pages.depth + 1 }} 页</text>
        <button class="text-btn" :disabled="pages.busy || !pages.next" @click="pages.forward()">
          下一页
        </button>
      </view>
    </view>
    <Sheet v-if="rules" title="参与规则" @close="rules = false">
      <view class="stack small">
        <text
          >活动发布时，平台已将本期奖励转入专户。每个池单独结算。每人上限按当前投入计算，赎回后可再次投入。</text
        >
        <text
          >每段权重等于投入数量乘以持续毫秒数。到期奖励等于本期预算乘以个人累计权重占比，向下取到 8
          位小数。无人参与或分配后的尾差退回出资方。</text
        >
        <text
          >活动期间可部分或全部赎回，已积累的权重保留。投入部分冻结在资金账户，仍计入
          VIP、邀请返佣和持币空投，期间无法抵扣手续费。</text
        >
        <text
          >截止后停止操作，系统逐批解锁并将奖励计入现货账户。账户受限时原有转出限制仍有效。预估奖励可能变化，也可能为零。</text
        >
      </view>
    </Sheet>
    <Sheet v-if="editing" :title="(review ? '确认' : '') + actions[editing.action] + ' XLAN'" @close="close">
      <view class="stack launch-edit">
        <view class="line"
          ><text class="strong">{{ editing.pool.asset }} 奖励池</text
          ><text class="small muted">#{{ editing.pool.seq }}</text></view
        >
        <view class="line small"
          ><text class="muted">截止（北京）</text><text>{{ stamp(editing.pool.endMs) }}</text></view
        >
        <view class="line small"
          ><text class="muted">当前投入</text><text>{{ editing.pool.mine.position }} XLAN</text></view
        >
        <template v-if="!review">
          <view class="line small"
            ><text class="muted">本次最多{{ actions[editing.action] }}</text
            ><text>{{ limit }} XLAN</text></view
          >
          <view class="field-qty"
            ><input
              type="digit"
              v-model="qty"
              :disabled="busy"
              :maxlength="18"
              placeholder="输入数量，最多 8 位小数"
            /><button class="text-btn" :disabled="busy" @click="qty = limit">全部</button></view
          >
          <text v-if="qty && !amount" class="tiny down">请核对数量、小数位和额度</text>
        </template>
        <template v-else>
          <view class="line"
            ><text>本次{{ actions[editing.action] }}</text
            ><text class="strong metric">{{ review.terms.amount }} XLAN</text></view
          >
          <view class="line"
            ><text>操作后投入</text><text class="strong">{{ review.terms.remaining }} XLAN</text></view
          >
        </template>
        <text class="small muted">{{
          editing.action === 'stake'
            ? '投入后暂停该部分手续费抵扣，可提前赎回。奖励取决于本期所有参与者累计权重。'
            : '赎回后立即恢复可用，累积的权重保留。奖励在活动结束后统一结算。'
        }}</text>
        <text v-if="problem" class="small down">{{ problem }}</text>
        <button
          v-if="!review"
          class="btn wide primary launch-preview"
          :disabled="!amount || busy || frozen"
          @click="preview"
        >
          核对{{ actions[editing.action] }}
        </button>
        <button
          v-else
          class="btn wide primary launch-confirm"
          :disabled="busy || !seconds || frozen"
          @click="submit"
        >
          {{ seconds ? '确认' + actions[editing.action] + ' · ' + seconds + 's' : '试算已过期' }}
        </button>
        <button class="text-btn" :disabled="busy" @click="close">返回</button>
      </view>
    </Sheet>
    <Sheet v-if="receipt" title="奖励池回执" @close="receipt = null">
      <view class="stack launch-receipt">
        <view class="line"
          ><text class="h3">{{ receipt.asset }} · {{ actions[receipt.action] }}</text
          ><text class="small up">{{ receipt.action === 'settle' ? '已结算' : '已完成' }}</text></view
        >
        <view class="line small"
          ><text class="muted">操作时间</text><text>{{ stamp(receipt.atMs) }}</text></view
        >
        <view class="line"
          ><text>{{ receipt.action === 'stake' ? '新增冻结' : '解除冻结' }}</text
          ><text class="strong">{{ absolute(receipt.delta) }} XLAN</text></view
        >
        <view class="line"
          ><text>剩余投入</text><text>{{ receipt.position }} XLAN</text></view
        >
        <view v-if="receipt.action === 'settle'" class="line"
          ><text>现货奖励</text><text class="strong up">{{ receipt.paid }} {{ receipt.asset }}</text></view
        >
        <text class="tiny muted" selectable>活动编号 {{ receipt.pool }}</text>
        <text class="tiny muted" selectable>回执编号 {{ receipt.id }}</text>
        <button class="text-btn small" @click="choose(false, receipt.pool)">查看本期活动 ›</button>
        <button
          v-if="receipt.lockMove"
          class="text-btn small launch-principal"
          @click="flows('funding', 'XLAN')"
        >
          资金流水 #{{ receipt.lockMove }} ›
        </button>
        <button
          v-if="receipt.credit"
          class="text-btn small launch-reward"
          @click="flows('spot', receipt.asset)"
        >
          现货流水 #{{ receipt.credit }} ›
        </button>
        <button
          class="btn wide primary launch-support"
          @click="contactReceipt({ type: 'launchpool', id: receipt.id })"
        >
          带凭证咨询客服
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, shallowRef, computed, watch, onScopeDispose } from 'vue'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { chartDate } from '../../utils/chartTime.js'
import { dropCoins } from '../../utils/xlanDrops.js'
import {
  states,
  actions,
  validPools,
  validEvent,
  validPending,
  validHistory,
  validPreview,
  commandBody,
  maxAmount,
  normalize,
  estimateLabel,
  percent
} from '../../utils/launchpool.js'
import {
  platformApiOrigin,
  token,
  profile,
  livePage,
  contactReceipt,
  refresh,
  command,
  request,
  rememberCommand,
  forgetCommand
} from '../../services/platform.js'
const props = defineProps({ owner: String, reference: String, initial: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const slot = 'exchange.launch.v1.' + platformApiOrigin + '.' + owner
const asset = ref(''),
  reference = ref(props.reference || ''),
  poolId = ref(''),
  records = ref(!!reference.value || props.initial === 'history')
const busy = ref(false),
  problem = ref(''),
  note = ref(''),
  rules = ref(false),
  qty = ref('')
const receipt = shallowRef(null),
  pending = shallowRef(null),
  review = shallowRef(null),
  editing = shallowRef(null)
let live = true,
  timer,
  deadline = 0,
  drift = 0
const current = () => live && session === token.value && owner === profile.value?.user?.id
const frozen = computed(() => !!profile.value?.user?.frozen)
const readable = computed(() => visible.value && current())
const focus = computed(() => (poolId.value ? '&pool=' + encodeURIComponent(poolId.value) : ''))
const path = computed(() =>
  readable.value
    ? '/launchpool?scope=mine' +
      (!records.value ? focus.value + (asset.value ? '&asset=' + asset.value : '') : '')
    : ''
)
const logPath = computed(() =>
  readable.value && records.value
    ? '/launchpool/events?scope=mine' +
      focus.value +
      (reference.value ? '&reference=' + encodeURIComponent(reference.value) : '')
    : ''
)
const pools = useExitPages(path, {
  token,
  request,
  interval: 10000,
  validate: (x) => validPools(x, owner, records.value ? '' : asset.value, records.value ? '' : poolId.value)
})
const history = useExitPages(logPath, {
  token,
  request,
  interval: 15000,
  validate: (x) => validHistory(x, owner, reference.value, poolId.value)
})
const { page, items, busy: loading, error } = pools
const { items: events, busy: eventLoading, error: eventError } = history
const pages = computed(() => {
  const p = records.value ? history : pools
  return {
    busy: p.busy.value,
    depth: p.trail.value.length,
    next: p.next.value,
    back: p.back,
    forward: p.forward
  }
})
const seconds = ref(0),
  now = ref(Date.now())
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const absolute = (x) => x.replace(/^-/, '')
const flows = (wallet, symbol) => livePage('orders', { section: 'flows', mode: wallet, symbol })
const progress = (p) => Math.max(0, Math.min(100, ((now.value - p.startMs) * 100) / (p.endMs - p.startMs)))
function countdown(p) {
  if (p.state === 'completed') return '已完成'
  if (now.value >= p.endMs || p.state === 'paying') return '结算 ' + p.done + ' / ' + p.participants
  const s = Math.ceil((p.endMs - now.value) / 1000)
  const pad = (n) => String(n).padStart(2, '0')
  return (
    '剩余 ' +
    (s >= 86400 ? Math.floor(s / 86400) + ' 天 ' : '') +
    pad(Math.floor(s / 3600) % 24) +
    ':' +
    pad(Math.floor(s / 60) % 60) +
    ':' +
    pad(s % 60)
  )
}
function tick() {
  now.value = Date.now() + drift
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
watch(page, (p) => {
  if (p) {
    drift = p.serverMs - Date.now()
    tick()
  }
})
function reload() {
  if (!readable.value) return
  pools.read()
  if (records.value) history.read()
}
function choose(value, id = '') {
  if (busy.value) return
  receipt.value = null
  reference.value = asset.value = ''
  poolId.value = id
  records.value = value
}
const limit = computed(() =>
  editing.value ? maxAmount(editing.value.pool, editing.value.available, editing.value.action) : '0'
)
const amount = computed(() => normalize(qty.value, limit.value))
function edit(pool, action) {
  if (busy.value || pending.value || frozen.value || !readable.value || now.value >= pool.endMs) return
  qty.value = problem.value = note.value = ''
  editing.value = { pool, action, available: page.value.available, locked: page.value.locked }
}
function close() {
  if (busy.value) return
  editing.value = review.value = null
  problem.value = ''
  reload()
}
async function preview() {
  if (busy.value || pending.value || !readable.value || !editing.value || !amount.value || frozen.value)
    return
  const record = editing.value
  const start = Date.now(),
    input = { action: record.action, pool: record.pool.id, amount: amount.value }
  busy.value = true
  problem.value = ''
  try {
    const q = await request('/launchpool/preview', 'POST', input)
    if (!readable.value || editing.value !== record) return
    if (!validPreview(q, owner, input, record.pool, record))
      throw Error('持仓、金额或活动已变化，请返回后刷新')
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
  if (!validPending(p, owner)) throw Error('本机待核对记录异常，请在奖励池记录中核实结果')
  return p
}
function release(q) {
  if (uni.getStorageSync(slot)?.nonce === q.nonce) uni.removeStorageSync(slot)
  forgetCommand(q.key, q.nonce)
  pending.value = null
}
async function posted(q, r) {
  if (!current()) return
  if (!validEvent(r, owner, q.body.terms)) throw Error('奖励池回执与确认不一致，请核对原请求')
  review.value = null
  release(q)
  qty.value = ''
  editing.value = null
  history.trail.value = []
  pools.trail.value = []
  receipt.value = r
  reference.value = asset.value = ''
  reload()
  await refresh(false).catch(() => {})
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
      editing.value = review.value = null
      return
    }
    const body = commandBody(review.value)
    q = { ...rememberCommand(body), owner, body }
    uni.setStorageSync(slot, q)
    if (stored()?.nonce !== q.nonce) throw Error('无法存下原请求，本次未提交')
    sent = true
    await posted(q, await command(body, q.nonce))
  } catch (e) {
    if (!current()) return
    editing.value = review.value = null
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
    const r = await request('/launchpool/resolve', 'POST', q.body, q.nonce)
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
    if (!pending.value) reload()
  }
}
watch(
  visible,
  (v) => {
    clearInterval(timer)
    if (!v) {
      review.value = editing.value = null
      return
    }
    timer = setInterval(tick, 500)
    if (!current() || busy.value) return
    try {
      pending.value = stored()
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
.launch-page,
.stack {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 12px;
  font-size: 14px;
  line-height: 1.45;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.line {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-wrap: wrap;
  min-width: 0;
}
.line > text:last-child {
  margin-left: auto;
  text-align: right;
}
.split,
.acts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}
.split > view + view {
  padding-left: 12px;
  border-left: 1px solid #e9ebee;
}
.big,
.metric {
  font-weight: 650;
  font-size: 21px;
  letter-spacing: -0.4px;
  margin-top: 2px;
}
.metric {
  font-size: 17px;
}
.tabs,
.field-qty {
  display: flex;
  align-items: center;
  gap: 14px;
}
.tabs > .text-btn {
  margin-left: auto;
}
.tab {
  font-size: 15px;
  line-height: 31px;
  color: #707889;
  border-bottom: 3px solid transparent;
}
.tab.on {
  color: #20242d;
  font-weight: 600;
  border-color: #f8d33a;
}
.coins {
  display: grid;
  grid-template-columns: repeat(6, minmax(0, 1fr));
  gap: 5px;
}
.coins .chip {
  font-size: 12px;
  padding: 7px 0;
  width: 100%;
  justify-content: center;
  text-align: center;
}
.coins .on {
  background: #252a32;
  color: white;
}
.pool-item,
.launch-row {
  border-top: 1px solid #eaedf0;
  padding: 14px 0 4px;
  gap: 10px;
}
.launch-row {
  width: 100%;
  text-align: left;
  gap: 6px;
}
.track {
  height: 5px;
  border-radius: 3px;
  background: #eff1f4;
  overflow: hidden;
}
.track > view {
  height: 100%;
  background: #fcd535;
}
.mine,
.field-qty,
.launch-redeem {
  background: #f6f7f9;
  border-radius: 6px;
}
.mine {
  padding: 11px;
  gap: 8px;
}
.mine .text-btn {
  align-self: flex-end;
}
.acts {
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.5fr);
  gap: 8px;
}
.acts .btn {
  width: 100%;
}
.field-qty {
  padding: 12px;
}
.field-qty input {
  min-width: 0;
  flex: 1;
  font-size: 17px;
}
.blank {
  padding: 20px;
  text-align: center;
}
@media (max-width: 360px) {
  .coins {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
  .big {
    font-size: 18px;
  }
  .metric {
    font-size: 15px;
  }
}
</style>
