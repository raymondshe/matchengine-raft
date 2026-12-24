<template>
  <view class="cooling-page">
    <view class="panel pad break-overview">
      <view class="break-head">
        <text class="h3">交易限制</text>
        <button class="text-btn" @click="read()" :disabled="busy || loading">刷新</button>
      </view>
      <view class="break-tabs">
        <button
          v-for="(name, key) in coolingMarkets"
          :key="key"
          :class="['break-' + key, { picked: market === key }]"
          :disabled="busy"
          @click="market = key"
        >
          <text>{{ name }}</text
          ><text v-if="active(key)" class="active-dot" />
        </button>
      </view>
      <view v-if="pending" class="break-note">
        <text class="strong">有一笔冷静期申请待核对</text>
        <text>核对会找回已生效的回执，或终止尚未提交的申请。</text>
        <button class="btn primary wide resolve-break" :disabled="busy" @click="resolve">核对原申请</button>
      </view>
      <template v-else-if="page">
        <view v-if="lock" class="break-live">
          <view class="break-head">
            <text class="strong">{{ coolingMarkets[market] }}冷静期生效中</text>
            <text class="duration">{{ lock.days }} 天</text>
          </view>
          <text class="countdown">{{ remaining(lock.untilMs - now) }}</text>
          <text class="muted small">至 {{ beijing(lock.untilMs) }} 北京时间</text>
          <text class="small">期满自动结束，期间无法提前解除。</text>
          <button class="text-btn break-record" @click="openActive">查看本次回执 ›</button>
        </view>
        <view v-else class="start-break">
          <text class="muted small">暂停时长</text>
          <view class="break-length">
            <button
              v-for="n in periods"
              :key="n"
              :disabled="busy"
              :class="['duration-' + n, { picked: days === n }]"
              @click="days = n"
            >
              {{ n }} 天
            </button>
          </view>
          <view class="break-head small"
            ><text class="muted">预计结束</text
            ><text>{{ beijing(now + days * 86400000) }} 北京时间</text></view
          >
        </view>
        <view class="policy">
          <view v-for="r in rules" :key="r[0]" class="policy-line">
            <text class="strong">{{ r[0] }}</text
            ><text>{{ r[1] }}</text>
          </view>
        </view>
        <template v-if="!lock">
          <text class="muted small"
            >从服务器确认时起算，每天 24 小时。生效后本人、客服和管理员都无法提前解除。</text
          >
          <button
            class="btn primary wide preview-break"
            @click="preview"
            :disabled="busy || loading || !!historyError || frozen"
          >
            查看影响并确认
          </button>
        </template>
        <view v-else class="break-links">
          <button v-if="isPerp" class="text-btn" @click="main('futures')">查看持仓与平仓</button>
          <button v-else class="text-btn" @click="livePage('margin')">查看负债与还款</button>
          <button class="text-btn" @click="livePage(isPerp ? 'pnl' : 'marginCalls')">
            {{ isPerp ? '合约盈亏' : '风险通知' }}
          </button>
        </view>
      </template>
      <text v-else-if="loading" class="small muted">正在读取账户状态…</text>
      <text v-if="problem || historyError" role="alert" class="down small">{{
        problem || historyError
      }}</text>
      <text v-if="note" class="small">{{ note }}</text>
    </view>
    <view class="panel pad history-box">
      <view class="break-head"
        ><text class="h3">冷静期记录</text><text class="small muted">北京时间</text></view
      >
      <button v-for="v in history" :key="v.id" class="break-log" @click="open(v)">
        <view class="break-head"
          ><text class="strong">{{ coolingMarkets[v.market] }} · {{ v.days }} 天</text
          ><text :class="v.untilMs > now ? 'gold' : 'muted'"
            >{{ v.untilMs > now ? '生效中' : '已结束' }} ›</text
          ></view
        >
        <view class="break-head small muted"
          ><text>{{ beijing(v.startedMs) }} 开始</text
          ><text v-if="v.market === 'futures'"
            >撤回 {{ v.impact.orders + v.impact.conditions }} 笔</text
          ></view
        >
      </button>
      <text v-if="!loading && !history.length && !historyError" class="muted small"
        >还没有设置过交易冷静期</text
      >
      <view v-if="trail.length || next" class="break-head"
        ><button class="chip" :disabled="!trail.length || loading" @click="back">上一页</button
        ><button class="chip" :disabled="!next || loading" @click="forward">下一页</button></view
      >
    </view>
    <Sheet v-if="shown" :title="receipt ? '冷静期回执' : '确认交易冷静期'" @close="close">
      <view class="break-sheet">
        <view class="break-head"
          ><text class="h3">{{ coolingMarkets[shown.market] }}</text
          ><text class="strong">{{ shown.days }} 天</text></view
        >
        <text class="small muted">以下时间均为北京时间</text>
        <template v-if="receipt">
          <view class="break-head"
            ><text>开始</text><text>{{ beijing(receipt.startedMs) }}</text></view
          >
          <view class="break-head"
            ><text>结束</text><text>{{ beijing(receipt.untilMs) }}</text></view
          >
          <text class="small muted ref" selectable>回执 {{ receipt.id }}</text>
        </template>
        <view v-else class="break-head"
          ><text>预计结束</text><text>{{ beijing(now + shown.days * 86400000) }}</text></view
        >
        <template v-if="shown.market === 'futures'">
          <view class="break-head"
            ><text>{{ receipt ? '已撤开仓单' : '将撤开仓单' }}</text
            ><text>{{ shown.impact.orders }} 笔</text></view
          >
          <view class="break-head"
            ><text>{{ receipt ? '已撤开仓条件' : '将撤开仓条件' }}</text
            ><text>{{ shown.impact.conditions }} 笔</text></view
          >
          <view class="break-head"
            ><text>{{ receipt ? '已解冻' : '预计解冻' }}</text
            ><text class="strong">{{ shown.impact.release }} USDT</text></view
          >
          <template v-if="shown.impact.twap?.length">
            <text class="small strong">{{receipt?'已结束':'将结束'}} {{shown.impact.twap.length}} 个 TWAP 开仓计划</text>
            <text v-for="p in shown.impact.twap" :key="p[0]" class="tiny muted ref" selectable>{{p[1]}} {{p[2]==='buy'?'开多':'开空'}} · {{p[0]}}</text>
          </template>
          <text v-if="receipt?.movement" class="small muted ref" selectable
            >合约账户流水 #{{ receipt.movement }}</text
          >
          <text class="small"
            >保留已有仓位和只减仓委托。未成交的开仓余量会撤回，未生效的附带保护随主单结束。已生效的止盈止损继续执行。</text
          >
          <view v-if="listed.length" class="affected-list">
            <view v-for="v in listed.slice(0, shownCount)" :key="v.id" class="affected-entry">
              <view class="break-head">
                <text class="strong">{{ v.symbol }}/USDT · {{ v.side === 'buy' ? '开多' : '开空' }}</text>
                <text>{{ v.kind === 'order' ? '限价' : '触发价' }} {{ v.price }}</text>
              </view>
              <view class="break-head small"
                ><text>余量 {{ v.quantity }} {{ v.symbol }}</text
                ><text>{{ v.kind === 'order' ? '冻结 ' + v.held + ' USDT' : '条件开仓' }}</text></view
              >
              <text class="ref muted" selectable>{{ v.id }}</text>
            </view>
          </view>
          <button
            v-if="more || listed.length > shownCount"
            class="text-btn"
            :disabled="paging"
            @click="moreRows"
          >
            查看更多
          </button>
          <text v-if="paging" class="small muted">正在读取撤单记录…</text>
          <button v-if="detailError" class="text-btn" @click="open(receipt)">{{ detailError }} · 重试</button>
        </template>
        <text v-else class="small"
          >暂停全部逐仓账户的新增借款，包括自动借款。原委托和负债保留，原借款继续计息。后续委托需要新借款时将无法生效。</text
        >
        <template v-if="!receipt">
          <text class="break-warning">确认后不能提前解除。已有仓位和借款仍有强平风险。</text>
          <button
            role="checkbox"
            :aria-checked="agreed"
            class="break-consent"
            :disabled="busy"
            @click="agreed = !agreed"
          >
            <text :class="['tick', { ticked: agreed }]">{{ agreed ? '✓' : '' }}</text
            ><text>我已核对期限和影响，同意立即生效</text>
          </button>
          <button
            class="btn primary wide confirm-break"
            :disabled="!agreed || frozen || busy || !seconds"
            @click="confirm"
          >
            {{
              busy
                ? '正在处理'
                : seconds
                  ? '确认暂停 ' + shown.days + ' 天（' + seconds + 's）'
                  : '确认已过期，请重新预览'
            }}
          </button>
        </template>
        <template v-else>
          <button
            class="btn outline wide ask-break"
            @click="contactReceipt({ type: 'trade_cooling', id: receipt.id })"
          >
            凭此回执联系客服
          </button>
          <text class="small muted">客服可核对期限和撤单数量，无法缩短期限。</text>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, watch, onBeforeUnmount } from 'vue'
import Sheet from '../Sheet.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import { main } from '../../utils/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import {
  token,
  profile,
  livePage,
  request,
  refresh,
  rememberCommand,
  command,
  forgetCommand,
  platformApiOrigin,
  contactReceipt
} from '../../services/platform.js'
import {
  beijing,
  remaining,
  periods,
  coolingMarkets,
  validPreview,
  validReceipt,
  validPage,
  validLine,
  validPending,
  coolingBody,
  matches
} from '../../utils/tradeCooling.js'

const props = defineProps({ owner: String, initial: String })
const root = '/trading/cooling',
  owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const slot = 'exchange.cooling.v1.' + platformApiOrigin + '.' + owner
let live = true,
  version = 0,
  deadline = 0,
  localOffset = 0,
  timer
const current = () => live && token.value === session && profile.value?.user?.id === owner
const busy = ref(false),
  problem = ref(''),
  note = ref(''),
  agreed = ref(false),
  review = ref(null),
  receipt = ref(null),
  pending = ref(null)
const listed = ref([]),
  more = ref(null),
  shownCount = ref(5),
  detailError = ref(''),
  paging = ref(false)
const market = ref(props.initial === 'margin' ? 'margin' : 'futures'),
  days = ref(1),
  seconds = ref(0),
  now = ref(Date.now())
const isPerp = computed(() => market.value === 'futures')
const frozen = computed(() => !!profile.value?.user?.frozen)
const scope = computed(() => (visible.value && current() ? root : ''))
const {
  page,
  items: history,
  next,
  trail,
  forward,
  back,
  busy: loading,
  read,
  error: historyError
} = useExitPages(scope, { token, request, validate: (p) => validPage(p, owner), interval: 30000 })
const active = (m) => page.value?.active?.[m]
const lock = computed(() => active(market.value))
const shown = computed(() => receipt.value || review.value?.terms)
const rules = computed(() =>
  isPerp.value
    ? [
        ['暂停', '全部永续合约开仓、条件开仓、反手、提高杠杆和取回持仓保证金。'],
        ['保留', '当前仓位、止盈止损、平仓委托和自动追加。可主动平仓、追加保证金及降低杠杆。'],
        ['留意', '已有仓位继续计算资金费，仍可能强平。冷静期结束后不会自动恢复撤单。']
      ]
    : [
        ['暂停', '所有逐仓交易对的手动和自动借款。后续委托需借款时可能无法生效。'],
        ['保留', '已有委托、原负债和还款功能。可用自有余额交易，也可以划入保证金。'],
        ['留意', '借款继续计息，原有负债仍有清算风险。不会自动还款。']
      ]
)
function tick() {
  now.value = Date.now() + localOffset
  if (review.value) seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
watch(page, (p) => {
  if (p) {
    localOffset = p.serverMs - Date.now()
    tick()
  }
})
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机申请记录不完整，请先核对历史回执')
  return p
}
function release(p) {
  if (uni.getStorageSync(slot)?.nonce === p.nonce) uni.removeStorageSync(slot)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
function close(force = false) {
  if (busy.value && force !== true) return
  ++version
  review.value = receipt.value = null
  listed.value = []
  more.value = null
  shownCount.value = 5
  detailError.value = ''
  paging.value = false
  agreed.value = false
}
async function preview() {
  if (!current() || busy.value || lock.value || frozen.value || pending.value) return
  busy.value = true
  problem.value = note.value = ''
  const m = market.value,
    d = days.value,
    sent = Date.now()
  try {
    const q = await request(root + '/preview', 'POST', { market: m, days: d })
    if (!visible.value || !current() || market.value !== m || d !== days.value) return
    if (!validPreview(q, owner, m, d)) throw Error('撤单或解冻信息不一致，请刷新后重试')
    close(true)
    deadline = sent + q.terms.expiresMs - q.serverMs
    localOffset = q.serverMs - sent
    review.value = q
    listed.value = q.items
    tick()
  } catch (e) {
    if (current()) {
      problem.value = e.message
      read()
    }
  } finally {
    busy.value = false
  }
}
async function openActive() {
  if (!lock.value || busy.value) return
  const key = lock.value.id
  const found = history.value.find((x) => x.id === key)
  if (found) return open(found)
  busy.value = true
  try {
    const r = await request(root + '?reference=' + encodeURIComponent(key))
    if (!current() || lock.value?.id !== key) return
    if (!validPage(r, owner) || r.items.length !== 1 || r.items[0].id !== key) throw Error('请刷新冷静期记录')
    open(r.items[0])
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
function open(r) {
  if (!current() || !validReceipt(r, owner)) return
  close(true)
  receipt.value = r
  if (r.impact.orders + r.impact.conditions) loadItems()
}
function moreRows() {
  if (shownCount.value < listed.value.length) shownCount.value += 10
  else if (more.value) loadItems()
}
async function loadItems() {
  const v = ++version,
    r = receipt.value
  if (!r || !current()) return
  paging.value = true
  try {
    const data = await request(
      root +
        '/items?reference=' +
        encodeURIComponent(r.id) +
        '&limit=10' +
        (more.value ? '&after=' + more.value : '')
    )
    if (!current() || version !== v) return
    if (
      data.owner !== owner ||
      data.reference !== r.id ||
      !Array.isArray(data.items) ||
      data.items.length > 10 ||
      !data.items.every(validLine) ||
      !(data.next === null || (/^[1-9]\d{0,18}$/.test(data.next) && data.next !== more.value))
    )
      throw Error('记录与当前冷静期不符')
    const entries = listed.value.concat(data.items)
    if (!data.next && !matches(entries, r.impact)) throw Error('撤单明细与回执不一致')
    listed.value = entries
    shownCount.value = entries.length
    more.value = data.next
  } catch (e) {
    if (current() && version === v) detailError.value = e.message
  } finally {
    if (version === v) paging.value = false
  }
}
async function posted(p, r) {
  if (!current()) return
  if (!validReceipt(r, owner, p.body.terms)) throw Error('设置回执与原申请不符，请重新核对')
  release(p)
  market.value = r.market
  localOffset = Math.max(localOffset, r.startedMs - Date.now())
  tick()
  if (visible.value) open(r)
  await Promise.all([read(), refresh(false).catch(() => {})])
}
async function confirm() {
  if (
    !review.value ||
    !current() ||
    !agreed.value ||
    !visible.value ||
    busy.value ||
    Date.now() >= deadline ||
    frozen.value
  )
    return
  busy.value = true
  let p,
    sent = false
  try {
    const old = stored()
    if (old) {
      pending.value = old
      close(true)
      return
    }
    const body = coolingBody(review.value)
    p = { ...rememberCommand(body), owner, body }
    uni.setStorageSync(slot, p)
    if (stored()?.nonce !== p.nonce) throw Error('无法保存操作编号，未提交')
    sent = true
    const result = await command(body, p.nonce)
    await posted(p, result)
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
    if (r.operation !== p.nonce || r.owner !== owner) throw Error('请在原账户核对')
    if (r.status === 'posted') await posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原申请未生效，已终止。可以重新预览。'
      await read()
    } else throw Error('请重新核对原申请')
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
      if (review.value) close(true)
      return
    }
    if (!current()) return
    try {
      pending.value = stored()
    } catch (e) {
      problem.value = e.message
    }
    tick()
    timer = setInterval(() => {
      const before = now.value
      tick()
      if (
        Object.keys(coolingMarkets).some(
          (k) => active(k) && before < active(k).untilMs && now.value >= active(k).untilMs
        )
      ) {
        read()
        refresh(false).catch(() => {})
      }
    }, 1000)
  },
  { immediate: true }
)
registerChartBack(() => {
  if (!shown.value) return false
  close()
  return true
})
onBeforeUnmount(() => {
  live = false
  clearInterval(timer)
  ++version
})
</script>
<style scoped>
.cooling-page,
.break-overview,
.history-box,
.break-sheet,
.start-break,
.break-live,
.break-note,
.policy,
.affected-entry {
  display: flex;
  flex-direction: column;
  gap: 11px;
  min-width: 0;
  font-size: 14px;
  line-height: 1.55;
  font-variant-numeric: tabular-nums;
}
.break-sheet {
  gap: 7px;
  line-height: 1.42;
}
.cooling-page {
  gap: 10px;
}
.cooling-page .panel {
  background: white;
  padding: 14px;
  border-radius: 8px;
}
.break-head,
.break-links,
.break-tabs,
.break-length,
.break-consent {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 7px;
}
.break-head > text {
  min-width: 0;
  overflow-wrap: anywhere;
}
.break-head > text:last-child {
  text-align: right;
}
.break-tabs {
  gap: 3px;
  background: var(--soft);
  padding: 3px;
  border-radius: 6px;
}
.break-tabs button,
.break-length button {
  flex: 1;
  text-align: center;
  padding: 9px 0;
  line-height: 1.4;
  font-size: 13px;
  color: #5d6775;
  border-radius: 5px;
}
.break-tabs button.picked {
  background: white;
  box-shadow: 0 1px 4px #18253513;
  color: var(--ink);
  font-weight: 650;
}
.active-dot {
  display: inline-block;
  vertical-align: middle;
  margin-left: 5px;
  height: 6px;
  width: 6px;
  border-radius: 50%;
  background: #d49d00;
}
.break-length button {
  border: 1px solid var(--line);
}
.break-length .picked {
  border-color: #dbab13;
  color: var(--ink);
  background: #fff9e5;
  font-weight: 650;
}
.break-live,
.break-note,
.break-warning {
  background: #fff9e8;
  padding: 12px;
  border-radius: 6px;
  color: #61490e;
  gap: 6px;
}
.countdown {
  font-size: 27px;
  font-weight: 650;
  line-height: 1.3;
  letter-spacing: -0.4px;
  color: var(--ink);
}
.duration {
  font-size: 13px;
}
.policy {
  background: var(--soft);
  padding: 11px;
  border-radius: 6px;
}
.policy-line {
  display: grid;
  grid-template-columns: 30px minmax(0, 1fr);
  gap: 8px;
  font-size: 13px;
  color: #505b69;
}
.policy-line .strong {
  color: var(--ink);
}
.break-log {
  display: flex;
  flex-direction: column;
  width: 100%;
  gap: 6px;
  text-align: left;
  font-size: 14px;
  padding: 11px 0;
  border-top: 1px solid var(--line);
}
.break-log .break-head {
  width: 100%;
}
.affected-entry {
  padding: 9px 0;
  gap: 4px;
  border-top: 1px solid var(--line);
  font-size: 13px;
}
.ref {
  display: block;
  word-break: break-all;
  font-size: 11px;
}
.break-consent {
  justify-content: flex-start;
  min-height: 38px;
  text-align: left;
  font-size: 13px;
}
.tick {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 19px;
  height: 19px;
  border-radius: 4px;
  border: 1px solid #afb7c2;
  flex-shrink: 0;
  color: var(--ink);
}
.tick.ticked {
  background: var(--yellow);
  border-color: var(--yellow);
  font-weight: 700;
}
@media (max-width: 350px) {
  .cooling-page .panel {
    padding: 10px;
  }
  .break-head,
  .break-log,
  .break-consent {
    font-size: 12px;
  }
  .policy-line {
    font-size: 12px;
  }
  .break-tabs button,
  .break-length button {
    font-size: 12px;
  }
}
</style>
