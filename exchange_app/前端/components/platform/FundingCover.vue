<template>
  <view class="fc stack">
    <view class="panel pad stack">
      <view class="line">
        <view class="tabs">
          <button class="tab fc-current" :class="{ on: !history }" @click="switchTab(false)">本期补足</button>
          <button class="tab fc-log" :class="{ on: history }" @click="switchTab(true)">授权记录</button>
        </view>
        <button class="text-btn small" @click="rules = true">规则</button>
      </view>
      <view class="line" v-if="keyId"
        ><text class="small muted">指定授权 · {{ keyId.slice(-8) }}</text
        ><button class="text-btn small" @click="keyId = ''">查看全部</button></view
      >
      <view class="filters" v-else>
        <button v-if="history" :class="{ on: !symbol }" @click="choose('')">全部</button>
        <button v-for="s in markets" :key="s" :class="{ on: s === symbol }" @click="choose(s)">
          {{ s }}
        </button>
      </view>
      <view v-if="pending" class="inset stack pending-cover">
        <text class="small"
          >{{ pending.symbol }} 的{{
            pending.body.kind === 'funding_cover' ? '补足授权' : '撤销申请'
          }}等待核对。尚未提交成功的原请求将同时关闭。</text
        >
        <button class="btn primary fc-resolve" :disabled="busy" @click="resolve">核对原申请</button>
      </view>
      <text v-if="problem" class="small down" role="alert">{{ problem }}</text>
      <text v-if="note" class="small gold" role="status">{{ note }}</text>
      <template v-if="!history">
        <text v-if="!currentData" class="muted small">{{
          loading ? '正在读取仓位和余额…' : '暂时无法读取本期数据'
        }}</text>
        <button v-if="!currentData && !loading" class="text-btn" @click="reload">重试</button>
        <template v-if="currentData">
          <view class="line"
            ><text class="strong">{{ symbol }} / USDT 永续</text
            ><button class="text-btn small" :disabled="loading || busy" @click="reload">刷新</button></view
          >
          <view class="line small muted"
            ><text>本期结算 · 北京</text><text>{{ stamp(currentData.endsMs) }}</text></view
          >
          <view class="inset stack">
            <view class="line small"
              ><text class="muted">预估资金费率</text
              ><text class="strong">{{
                currentData.ratePercent == null ? '待更新' : currentData.ratePercent + '%'
              }}</text></view
            >
            <view class="line tiny muted"
              ><text>标记价 {{ currentData.mark || '待更新' }}</text
              ><text>有效采样 {{ currentData.samples }} · 至少 {{ currentData.required }}</text></view
            >
            <view class="line small"
              ><text>多仓 {{ currentData.long }} {{ symbol }}</text
              ><text>空仓 {{ currentData.short }} {{ symbol }}</text></view
            >
            <view v-if="currentData.estimate" class="line small">
              <text>预计应付 {{ currentData.estimate.due }}</text
              ><text>预计应收 {{ currentData.estimate.incoming }}</text>
            </view>
            <text v-else class="tiny muted">{{
              !currentData.possible
                ? '即使剩余时段全部采样成功，也达不到本期结算门槛。'
                : '盘口或标记价不足，暂不能估算应收付。'
            }}</text>
            <view class="line small"
              ><text>合约可用</text><text>{{ currentData.free.futures }} USDT</text></view
            >
            <view v-if="currentData.estimate" class="line small"
              ><text>预计缺口</text><text class="strong">{{ currentData.estimate.gap }} USDT</text></view
            >
            <view v-if="currentData.atCap !== null" class="line tiny muted"
              ><text>按 ±{{ currentData.capPercent }}% 估算应付上限</text
              ><text>{{ currentData.atCap }} USDT</text></view
            >
          </view>
          <text class="tiny muted"
            >按当前仓位逐笔估算，待收不抵应付。实际按结算时的仓位、标记价、费率和余额计算。</text
          >
        </template>
      </template>
      <template v-else>
        <view class="line small">
          <text class="muted">第 {{ trail.length + 1 }} 页 · 最新授权在前</text
          ><button class="text-btn small" :disabled="fetching" @click="log.read()">刷新</button>
        </view>
        <text v-if="logError" class="small down">{{ logError }}</text>
        <text v-else-if="!items.length" class="small muted">{{
          fetching ? '正在查询…' : '暂无补足授权'
        }}</text>
        <button class="fc-record stack" v-for="r in items" :key="r.id" @click="receipt = r">
          <view class="line"
            ><text class="strong">{{ r.symbol }} 永续 · {{ coverWallet(r.source) }}</text
            ><text>{{ coverName(r.state) }} ›</text></view
          >
          <view class="line small"
            ><text>上限 {{ r.cap }}</text
            ><text>{{ r.state === 'armed' ? '仅本期' : '补足 ' + r.amount + ' USDT' }}</text></view
          >
          <text class="tiny muted">结算 {{ stamp(r.endsMs) }} · 北京时间</text>
        </button>
        <view v-if="trail.length || next" class="line"
          ><button class="text-btn" :disabled="fetching || !trail.length" @click="log.back()">上一页</button
          ><button class="text-btn" :disabled="fetching || !next" @click="log.forward()">下一页</button></view
        >
      </template>
    </view>
    <view v-if="!history && currentData" class="panel pad stack">
      <view class="line"
        ><text class="h3">单期自动补足</text
        ><text class="small" :class="active ? 'gold' : 'muted'">{{
          active ? (active.deviceChanged ? '授权设备已变化' : '已开启') : '未开启'
        }}</text></view
      >
      <template v-if="active">
        <view class="line small"
          ><text>{{ coverWallet(active.source) }} · 最多划转</text><text>{{ active.cap }} USDT</text></view
        >
        <view class="line small"
          ><text>来源账户最低保留</text><text>{{ active.keep }} USDT</text></view
        >
        <text class="small muted">{{
          active.deviceChanged
            ? '设备绑定变化，结算时不会使用原授权。可撤销后重新设置。'
            : '仅在本期合约可用余额不足时尝试补足。余额不会提前冻结，结算后自动结束。'
        }}</text>
        <view class="actions"
          ><button class="btn outline fc-view" @click="receipt = active">查看授权</button
          ><button class="btn outline fc-stop" :disabled="disabled || !!pending" @click="stopping = active">
            撤销授权
          </button></view
        >
      </template>
      <text v-else-if="!currentData.possible" class="small muted fc-unavailable">
        本期将免收资金费，无需授权。下一期开始后可重新设置。
      </text>
      <template v-else>
        <text class="tiny muted"
          >从本人的资金或现货账户划入合约账户。只补本期 {{ symbol }} 永续资金费缺口，划转不收费。</text
        >
        <view class="filters">
          <button v-for="k in ['funding', 'spot']" :key="k" :class="{ on: k === source }" @click="source = k">
            {{ coverWallet(k) }}
          </button>
        </view>
        <view class="line small"
          ><text class="muted">来源账户可用</text><text>{{ currentData.free[source] }} USDT</text></view
        >
        <view class="field-row"
          ><text>划转上限</text
          ><input
            class="fc-cap"
            v-model="cap"
            type="digit"
            aria-label="划转上限"
            placeholder="请输入金额"
            maxlength="19"
          /><text>USDT</text></view
        >
        <view class="field-row"
          ><text>最低保留</text
          ><input
            class="fc-keep"
            v-model="keep"
            type="digit"
            aria-label="最低保留"
            placeholder="可填 0"
            maxlength="19"
          /><text>USDT</text></view
        >
        <text class="tiny muted"
          >保留额只限制本次划转，不会锁定来源账户的资金。若仍有缺口，会按原规则扣本笔逐仓保证金。</text
        >
        <button
          class="btn primary fc-preview"
          :disabled="disabled || !!pending || currentData.restricted"
          @click="preview"
        >
          {{ currentData.restricted ? '账户受限' : busy ? '正在核对…' : '核对本期授权' }}
        </button>
      </template>
    </view>
    <Sheet v-if="offer" title="确认本期授权" @close="dismiss">
      <view class="stack fc-review">
        <text class="h3">{{ terms.symbol }} 永续 · 仅本期</text>
        <view class="line small"
          ><text>结算时间 · 北京</text><text>{{ stamp(terms.endsMs) }}</text></view
        >
        <view class="line small"
          ><text>划转方向</text><text>{{ coverWallet(terms.source) }} → 合约账户</text></view
        >
        <view class="line small"
          ><text>本期上限</text><text class="strong">{{ terms.cap }} USDT</text></view
        >
        <view class="line small"
          ><text>最低保留</text><text>{{ terms.keep }} USDT</text></view
        >
        <view class="line small"
          ><text>按当前余额最多可划</text><text>{{ offer.usable }} USDT</text></view
        >
        <text class="small muted"
          >现在不扣款。授权覆盖结算前新增的同一合约仓位，届时新到账的可用 USDT 也可能划出，最多
          {{ terms.cap }} USDT。可在结算前撤销，结算后不续期。</text
        >
        <text class="tiny muted"
          >余额不足时仍可能扣保证金或触发强平。冻结、封禁、设备绑定变化或本期免收时不划转。</text
        >
        <button class="btn primary fc-confirm" :disabled="busy || !seconds" @click="commit(false)">
          {{ busy ? '提交中…' : seconds ? '确认授权 · ' + seconds + 's' : '已过期，请返回重新核对' }}
        </button>
        <button class="text-btn" @click="dismiss" :disabled="busy">返回修改</button>
      </view>
    </Sheet>
    <Sheet v-if="stopping" title="撤销本期授权" @close="dismiss">
      <view class="stack"
        ><text>{{ stopping.symbol }} 永续 · {{ stamp(stopping.endsMs) }} 北京时间</text>
        <text class="small muted"
          >撤销后不再从{{ coverWallet(stopping.source) }}自动补足，本期资金费仍按结算规则收付。</text
        >
        <button class="btn primary fc-cancel" :disabled="busy" @click="commit(true)">确认撤销</button>
        <button class="text-btn" :disabled="busy" @click="dismiss">保留授权</button>
      </view>
    </Sheet>
    <Sheet v-if="receipt" title="资金费补足回执" @close="receipt = null">
      <view class="stack fc-receipt">
        <view class="line"
          ><text class="h3">{{ receipt.symbol }} 永续 · USDT</text
          ><text class="strong">{{ coverName(receipt.state) }}</text></view
        >
        <view class="line small" v-for="f in receiptRows" :key="f[0]"
          ><text class="muted">{{ f[0] }}</text
          ><text>{{ f[1] }}</text></view
        >
        <text v-if="receipt.remaining && receipt.remaining !== '0'" class="small muted"
          >剩余缺口按各笔保证金结算，未收付部分可在资金费账单中核对。</text
        >
        <text class="tiny muted" selectable>授权号 {{ receipt.id }}</text>
        <view class="line" v-if="receipt.debit">
          <button class="text-btn small fc-debit" @click="flow(receipt.source, receipt.debit)">
            划出 #{{ receipt.debit }} ›
          </button>
          <button class="text-btn small fc-credit" @click="flow('futures', receipt.credit)">
            划入 #{{ receipt.credit }} ›
          </button>
        </view>
        <button
          v-if="receipt.period"
          class="text-btn small"
          @click="livePage('orders', { section: 'fundingFees' })"
        >
          查看资金费账单 ›
        </button>
        <button
          class="btn outline fc-help"
          @click="contactReceipt({ type: 'funding_cover', id: receipt.id })"
        >
          带此凭证咨询客服
        </button>
      </view>
    </Sheet>
    <Sheet v-if="rules" title="资金费补足规则" @close="rules = false">
      <view class="stack small"
        ><text
          >本期指页面标明的下一次结算。正费率多仓付、空仓收，负费率相反。按合约结算标记价、实际持仓和资金费率逐笔计算。挂单尚未成交的数量不产生资金费。</text
        >
        <text
          >先用合约可用
          USDT。补足额取资金费缺口、划转上限、来源账户扣除保留额后可用余额三者中的最小值，不低于零。只划转原币，不借款、不换币。</text
        >
        <text
          >不同合约共用可用余额，按结算时间和合约代码顺序处理。授权不会冻结资金，不保证避免强平。下期需要重新授权。</text
        ></view
      >
    </Sheet>
  </view>
</template>
<script setup>
import { ref, shallowRef, computed, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import {
  token,
  request,
  profile,
  livePage,
  contactReceipt,
  platformApiOrigin,
  rememberCommand,
  command,
  forgetCommand
} from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { venueSymbols } from '../../utils/venueMarkets.js'
import { chartDate } from '../../utils/chart.js'
import {
  coverName,
  coverWallet,
  coverAmount,
  validOverview,
  validOffer,
  validGrant,
  validAck,
  validPending
} from '../../utils/fundingCover.js'
const props = defineProps({ owner: String, initialSymbol: String, initial: String, reference: String })
const owner = props.owner,
  session = token.value,
  markets = venueSymbols.perp,
  visible = useChartVisibility()
const storage = 'funding-cover.v1.' + platformApiOrigin + '.' + owner,
  api = '/funding/cover'
const history = ref(!!props.reference || props.initial === 'history'),
  keyId = ref(props.reference || '')
const symbol = ref(
  markets.includes(props.initialSymbol) ? props.initialSymbol : history.value ? '' : markets[0]
)
const source = ref('funding'),
  cap = ref(''),
  keep = ref('0'),
  note = ref(''),
  problem = ref('')
const currentData = shallowRef(null),
  receipt = shallowRef(null),
  offer = shallowRef(null),
  stopping = shallowRef(null),
  pending = shallowRef(null)
const terms = computed(() => offer.value?.terms.spec)
const active = computed(() => currentData.value?.active)
const busy = ref(false),
  loading = ref(false),
  seconds = ref(0),
  rules = ref(false)
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
let alive = true,
  version = 0,
  deadline = 0,
  timer,
  atBoundary
const current = () => alive && session === token.value && owner === profile.value?.user?.id
const disabled = computed(
  () => busy.value || loading.value || currentData.value?.serverMs >= currentData.value?.endsMs
)
const path = computed(() =>
  current() && visible.value && history.value
    ? api +
      '/history?scope=mine' +
      (keyId.value
        ? '&reference=' + encodeURIComponent(keyId.value)
        : symbol.value
          ? '&symbol=' + symbol.value
          : '')
    : ''
)
const log = useExitPages(path, {
  token,
  request,
  validate: (r) =>
    r.owner === owner &&
    r.scope === 'mine' &&
    r.items.every(
      (x) => validGrant(x, owner, keyId.value ? '' : symbol.value) && (!keyId.value || x.id === keyId.value)
    )
})
const { items, trail, next, error: logError, busy: fetching } = log
const receiptRows = computed(() => {
  const r = receipt.value
  return !r
    ? []
    : [
        ['授权时间 · 北京', stamp(r.armedMs)],
        ['结算时间 · 北京', stamp(r.endsMs)],
        ['来源账户', coverWallet(r.source)],
        ['上限 / 最低保留', r.cap + ' / ' + r.keep],
        ...(r.closedMs && stamp(r.closedMs) !== stamp(r.endsMs)
          ? [[r.state === 'stopped' ? '撤销时间 · 北京' : '处理时间 · 北京', stamp(r.closedMs)]]
          : []),
        ...(r.period
          ? [
              ['结算期号', '#' + r.period],
              ...(r.mark ? [['结算标记价', r.mark]] : []),
              ['结算费率', r.ratePercent === null ? '免收' : r.ratePercent + '%'],
              ['结算前合约可用', r.futuresBefore],
              ['来源账户可用', r.sourceBefore],
              ['本期应付', r.expected],
              ['实际补足', r.amount],
              ['补足后剩余缺口', r.remaining]
            ]
          : [])
      ]
})
function flow(mode, movement) {
  livePage('orders', { section: 'flows', mode, symbol: 'USDT', movement, order: 'cover-' + receipt.value.id })
}
function choose(s) {
  if (busy.value) return
  symbol.value = s
  cap.value = note.value = problem.value = ''
  keep.value = '0'
  source.value = 'funding'
}
function switchTab(past) {
  if (busy.value) return
  if (!past && !symbol.value) symbol.value = markets[0]
  keyId.value = note.value = problem.value = ''
  history.value = past
}
function dismiss() {
  if (busy.value) return
  clearInterval(timer)
  offer.value = stopping.value = null
}
const overview = computed(() => current() && visible.value && !history.value && symbol.value)
async function reload() {
  const pair = overview.value
  const v = ++version
  clearTimeout(atBoundary)
  if (!pair) {
    loading.value = false
    return
  }
  loading.value = true
  try {
    const page = await request(api + '?symbol=' + pair)
    if (!current() || v !== version) return
    if (!validOverview(page, owner, pair)) throw Error('请核对资金费授权、结算时点或账户')
    if (currentData.value?.endsMs !== page.endsMs || (!page.possible && offer.value)) dismiss()
    currentData.value = page
    const delay = page.endsMs - page.serverMs
    atBoundary = setTimeout(
      () => {
        if (current() && v === version && !busy.value) reload()
      },
      delay > 0 ? Math.min(delay + 500, 30000) : 5000
    )
  } catch (e) {
    if (current() && v === version) {
      problem.value = e.message
      currentData.value = null
    }
  } finally {
    if (current() && v === version) loading.value = false
  }
}
function readPending() {
  const p = uni.getStorageSync(storage)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('待核对申请无效，请查看授权记录')
  return p
}
watch(
  overview,
  () => {
    currentData.value = null
    reload()
  },
  { immediate: true, flush: 'sync' }
)
watch(
  visible,
  (show) => {
    if (!show) {
      dismiss()
      receipt.value = null
      return
    }
    try {
      pending.value = readPending()
    } catch (e) {
      problem.value = e.message
    }
  },
  { immediate: true }
)
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
async function preview() {
  if (disabled.value || !current() || !currentData.value?.possible || pending.value) return
  note.value = problem.value = ''
  busy.value = true
  try {
    const d = currentData.value
    const spec = {
      symbol: symbol.value,
      endsMs: d.endsMs,
      previous: d.previous,
      source: source.value,
      cap: coverAmount(cap.value),
      keep: coverAmount(keep.value, true)
    }
    if (!spec.cap || !spec.keep) throw Error('请填写正数上限和非负保留额，最多 8 位小数')
    const started = Date.now()
    const q = await request(api + '/preview', 'POST', spec)
    if (!current() || !overview.value) return
    if (!validOffer(q, spec, owner)) throw Error('资金费补足试算与选项不一致')
    deadline = started + q.terms.expiresMs - q.serverMs
    offer.value = q
    clearInterval(timer)
    tick()
    timer = setInterval(tick, 300)
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    if (current()) busy.value = false
  }
}
function finish(p, r) {
  if (r && !validAck(r, p)) throw Error('回执与原授权不一致，请核对原申请')
  if (readPending()?.nonce !== p.nonce) throw Error('待核对申请已变化')
  uni.removeStorageSync(storage)
  forgetCommand(p.key, p.nonce)
  pending.value = null
  note.value = !r
    ? '原申请未入账，已作废'
    : r.operation === 'funding_cover'
      ? '已授权本期补足，当前未划转资金'
      : '已撤销本期授权'
}
async function commit(stop) {
  if (!current() || busy.value || pending.value) return
  const g = stop ? stopping.value : offer.value?.terms
  if (!g || (!stop && !seconds.value)) return
  busy.value = true
  note.value = problem.value = ''
  try {
    if (readPending()) throw Error('请先核对原申请')
    const body = stop
      ? { kind: 'stop_funding_cover', owner, cover: g.id }
      : { kind: 'funding_cover', terms: g, stamp: offer.value.stamp }
    const p = {
      owner,
      body,
      id: g.id,
      symbol: symbol.value,
      endsMs: stop ? g.endsMs : g.spec.endsMs,
      ...rememberCommand(body)
    }
    if (!validPending(p, owner)) throw Error('请核对原申请')
    uni.setStorageSync(storage, p)
    if (readPending()?.nonce !== p.nonce) throw Error('未能保存原申请，尚未提交')
    pending.value = p
    const reply = await command(body, p.nonce)
    if (current()) finish(p, reply)
  } catch (e) {
    if (current()) {
      problem.value = e.message
      try {
        pending.value = readPending()
      } catch {}
    }
  } finally {
    if (current()) {
      busy.value = false
      dismiss()
      reload()
    }
  }
}
async function resolve() {
  if (busy.value || !current()) return
  busy.value = true
  note.value = problem.value = ''
  try {
    const p = readPending()
    if (!p) throw Error('请刷新授权记录')
    const reply = await request(api + '/resolve', 'POST', p.body, p.nonce)
    if (!current()) return
    if (
      reply.owner !== owner ||
      reply.operation !== p.nonce ||
      !['posted', 'abandoned'].includes(reply.status) ||
      (reply.status === 'posted') !== !!reply.item
    )
      throw Error('原申请核对结果不一致')
    finish(p, reply.item)
    if (history.value) log.read()
    else if (symbol.value !== p.symbol) symbol.value = p.symbol
    else reload()
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    if (current()) busy.value = false
  }
}
onScopeDispose(() => {
  alive = false
  version++
  clearTimeout(atBoundary)
  clearInterval(timer)
})
</script>
<style scoped>
.fc,
.stack {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  min-width: 0;
  gap: 10px;
  overflow-wrap: anywhere;
  line-height: 1.5;
  font-variant-numeric: tabular-nums;
}
.line,
.actions,
.filters,
.field-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 7px;
  min-width: 0;
}
.actions button,
.filters button {
  flex: 1;
}
.filters,
.inset,
.field-row {
  border-radius: 6px;
  background: #f5f6f8;
}
.inset {
  padding: 10px;
}
.filters {
  gap: 3px;
  padding: 3px;
}
.filters button {
  padding: 6px 3px;
  font-size: 13px;
  background: transparent;
  color: #687488;
  text-align: center;
  line-height: 1.5;
  border-radius: 4px;
}
.filters button.on {
  font-weight: 600;
  background: white;
  color: #181a20;
  box-shadow: 0 1px 3px #0001;
}
.field-row {
  padding: 5px 9px;
  font-size: 13px;
}
.field-row input {
  flex: 1;
  width: 0;
  min-width: 0;
  height: 32px;
  text-align: right;
  font-weight: 600;
  font-size: 15px;
  background: transparent;
  padding: 0;
}
.fc-record {
  padding: 10px 0;
  border-top: 1px solid #e7ebef;
  background: white;
  line-height: 1.5;
  font-size: 14px;
  color: inherit;
  text-align: left;
  border-radius: 0;
  gap: 4px;
  width: 100%;
}
.line > text:last-child {
  text-align: right;
}
.fc-receipt .line > text:first-child {
  flex-shrink: 0;
}
@media (max-width: 355px) {
  .fc .small {
    font-size: 12px;
  }
  .fc-receipt .line > text:first-child {
    flex-shrink: 1;
  }
}
</style>
