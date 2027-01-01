<template>
  <view class="repay-page stack">
    <view class="panel pad stack">
      <view class="line">
        <view class="tabs">
          <button class="plain" :class="{ active: !history }" @click="switchView(false)">多账户还款</button>
          <button class="plain repay-log" :class="{ active: history }" @click="switchView(true)">
            还款记录
          </button>
        </view>
        <button class="text-btn small" @click="rules = true">规则</button>
      </view>
      <view v-if="pending" class="stack inset repay-pending">
        <text class="strong">{{ pending.body.terms.rows.length }} 笔逐仓还款待核对</text>
        <text class="muted small">核对已提交的回执。未入账的原申请会同时关闭，防止重复扣款。</text>
        <button class="btn primary wide repay-resolve" :disabled="busy" @click="resolve">核对原申请</button>
      </view>
      <text v-if="error" role="alert" class="down small">{{ error }}</text>
      <text v-if="note" class="small muted">{{ note }}</text>
      <template v-if="!history">
        <view class="line">
          <text class="h3">选择负债 · {{ chosen.length }} / {{ debts.length }}</text>
          <view class="row gap12"
            ><button v-if="debts.length" class="text-btn small repay-all" @click="selectAll">
              {{ chosen.length === debts.length ? '清空' : '全选' }}
            </button>
            <button class="text-btn small" :disabled="busy" @click="reload">刷新</button></view
          >
        </view>
        <text v-if="!debts.length" class="small muted no-debts">当前没有待还的逐仓借款</text>
        <view v-for="d in debts" :key="loanKey(d)" class="debt" :class="{ marked: picked(d) }">
          <button class="plain line pick-debt" :aria-pressed="picked(d)" @click="toggle(d)">
            <view class="row gap8"
              ><text class="check">{{ picked(d) ? '✓' : '' }}</text
              ><Coin :code="d.asset" :size="21" /><text class="strong">{{ d.symbol }} 逐仓</text></view
            >
            <text class="strong">{{ d.owed }} {{ d.asset }}</text>
          </button>
          <view class="line small muted"
            ><text>本金 {{ d.principal }}</text
            ><button class="text-btn small debt-interest" @click="statement(d)">利息 {{ d.interest }} ›</button></view
          >
          <view v-if="picked(d)" class="line repay-mode">
            <button class="plain small" :class="{selected: !interestOnly(d)}" @click="setMode(d, false)">本金和利息</button>
            <button class="plain small interest-only" :class="{selected:interestOnly(d)}" @click="setMode(d,true)">仅还利息</button>
          </view>
          <view v-if="picked(d) && !interestOnly(d)" class="repay-amount">
            <input
              type="digit"
              inputmode="decimal"
              v-model="amounts[loanKey(d)]"
              :maxlength="19"
              :placeholder="'全部本息 · ' + d.asset"
              :aria-label="d.symbol + '逐仓还款 ' + d.asset"
            />
            <button class="text-btn small" @click="amounts[loanKey(d)] = ''">全还</button>
          </view>
          <text v-if="picked(d) && interestOnly(d)" class="tiny muted">确认时付清利息，保留 {{d.principal}} {{d.asset}} 本金并继续计息。</text>
          <text v-else-if="picked(d) && !target(d)" class="down tiny"
            >请输入大于零且不超过本息的数量，最多 8 位小数</text
          >
        </view>
        <text v-if="debts.length" class="tiny muted"
          >选择本金和利息时，留空则全还，输入数量则优先支付利息。</text
        >
        <button v-else class="btn outline wide" @click="livePage('margin')">返回杠杆交易</button>
      </template>
      <template v-else>
        <view v-if="reference" class="line"
          ><text class="small muted">指定还款 · {{ reference.slice(-8) }}</text
          ><button class="text-btn small" @click="reference = ''">显示全部</button></view
        >
        <view v-else class="filters"
          ><button
            v-for="s in ['', ...markets]"
            :key="s"
            class="plain"
            :class="{ on: s === filter }"
            @click="filter = s"
          >
            {{ s || '全部' }}
          </button></view
        >
        <view class="line"
          ><text class="small muted">第 {{ trail.length + 1 }} 页 · 按提交时间</text
          ><button class="text-btn small" :disabled="loading" @click="log.read()">刷新</button></view
        >
        <text v-if="fetchError" class="down small">{{ fetchError }}</text>
        <text v-else-if="!records.length" class="small muted">{{
          loading ? '读取中…' : '没有匹配的还款记录'
        }}</text>
        <button v-for="r in records" :key="r.id" class="plain repay-entry stack" @click="receipt = r">
          <view class="line"
            ><text class="strong">{{ r.items.length }} 笔还款</text
            ><text class="up">{{ r.cleared }} 笔已还清 ›</text></view
          >
          <view v-for="p in r.items" :key="p.repayment" class="line small"
            ><text>{{ p.symbol }} 逐仓</text><text>{{ p.paid }} {{ p.asset }}</text></view
          >
          <view class="line tiny muted"
            ><text>{{ stamp(r.atMs) }}</text
            ><text>编号 {{ r.id.slice(-8) }}</text></view
          >
        </button>
        <view v-if="next || trail.length" class="line"
          ><button class="text-btn" :disabled="!trail.length || loading" @click="log.back()">上一页</button
          ><button class="text-btn" :disabled="!next || loading" @click="log.forward()">下一页</button></view
        >
      </template>
    </view>
    <view v-if="!history && debts.length" class="panel pad stack">
      <view class="line"
        ><text class="h3">还款账户</text
        ><button class="text-btn small" @click="sources = ['margin']">重置</button></view
      >
      <text class="small muted">按选择顺序使用可用余额。再次点选可移除账户。</text>
      <view class="sources">
        <button
          v-for="(label, k) in accountNames"
          :key="k"
          class="plain"
          :class="['source-' + k, { on: sources.includes(k) }]"
          @click="toggleSource(k)"
        >
          <text>{{ sources.includes(k) ? sources.indexOf(k) + 1 : '+' }}</text> {{ label }}
        </button>
      </view>
      <view v-if="chosen.length && sources.length" class="funds">
        <view v-for="p in balances" :key="p.wallet + p.asset" class="line small"
          ><text class="muted">{{ walletName(p.wallet) }}可用</text
          ><text>{{ p.free }} {{ p.asset }}</text></view
        >
      </view>
      <text class="tiny muted">只用负债原币，不换币、不撤单。其他逐仓和冻结余额不会被动用。</text>
      <text v-if="frozen" class="small down">当前账户资金操作受限，可查询已有回执。</text>
      <button class="btn primary wide repay-preview" :disabled="!canPreview" @click="preview">
        {{
          !sources.length
            ? '请选择还款账户'
            : !chosen.length
              ? '请选择负债'
              : '试算 ' + chosen.length + ' 笔还款'
        }}
      </button>
    </view>
    <Sheet v-if="review" :title="terms.covered ? '确认多账户还款' : '可用余额不足'" @close="dismiss">
      <view class="stack repay-review">
        <view class="line"
          ><text class="strong">{{ terms.rows.length }} 笔负债</text
          ><text class="small muted">{{
            terms.spec.sources.map((k) => accountNames[k]).join(' → ')
          }}</text></view
        >
        <view v-if="!terms.covered" class="inset stack">
          <template v-for="row in terms.rows" :key="loanKey(row)">
            <view v-if="row.shortfall !== '0'" class="line small down"
              ><text>{{ row.symbol }} 逐仓尚缺</text><text>{{ row.shortfall }} {{ row.asset }}</text></view
            >
          </template>
          <text class="small"
            >差额含确认期内可能新增的利息。可增加还款账户，或输入较小的固定数量。整批尚未扣款。</text
          >
        </view>
        <view v-if="terms.covered" class="inset stack">
          <text class="strong">各账户扣款上限</text>
          <view v-for="d in accountTotals(terms.rows)" :key="d.wallet + d.asset" class="line small">
            <text class="muted">{{ walletName(d.wallet) }}</text
            ><text class="strong">{{ d.limit }} {{ d.asset }}</text>
          </view>
        </view>
        <view v-for="(row, i) in terms.rows" :key="loanKey(row)" class="stack section-row">
          <view class="line"
            ><text class="strong"
              >{{ row.symbol }} 逐仓 · {{ terms.spec.items[i].amount === 'all' ? '全还' : terms.spec.items[i].amount === 'interest' ? '仅还利息' : '固定数量' }}</text
            ><text class="strong">{{ row.amount }} {{ row.asset }}</text></view
          >
          <view class="line small muted"
            ><text>当前本金 {{ row.principal }}</text
            ><text>当前利息 {{ row.interest }}</text></view
          >
          <view class="line small"
            ><text>{{terms.spec.items[i].amount==='interest'?'仅付息上限':'本笔最多偿还'}}</text><text>{{ row.limit }} {{ row.asset }}</text></view
          >
          <view v-for="d in row.draws" :key="d.wallet" v-show="d.limit !== '0'" class="line tiny muted">
            <text>{{ walletName(d.wallet) }}最多使用</text><text>{{ d.limit }} {{ row.asset }}</text>
          </view>
        </view>
        <text class="tiny muted"
          >利息计至确认时刻，未用额度不扣取。{{terms.spec.items.some(s=>s.amount==='interest')?'仅还利息的借款保留本金，继续计息。':'全还仅针对所选借款。'}}现有挂单继续有效。</text
        >
        <button
          v-if="terms.covered"
          class="btn primary wide repay-confirm"
          :disabled="busy || !seconds || frozen"
          @click="submit"
        >
          {{ busy ? '提交中…' : seconds ? '确认还款 · ' + seconds + 's' : '试算已过期，请返回刷新' }}
        </button>
        <button class="text-btn" :disabled="busy" @click="dismiss">返回调整</button>
      </view>
    </Sheet>
    <Sheet v-if="receipt" title="多账户还款回执" @close="receipt = null">
      <view class="stack repay-receipt">
        <view class="line"
          ><text class="h3">已还款 {{ receipt.items.length }} 笔</text
          ><text v-if="receipt.items.every(p=>p.target==='interest')" class="up strong">已付息 · 本金保留</text><text v-else class="up strong">还清 {{ receipt.cleared }} 笔</text></view
        >
        <text class="small muted">北京 {{ stamp(receipt.atMs) }}</text>
        <view v-for="row in receipt.items" :key="row.repayment" class="section-row stack">
          <view class="line"
            ><text class="strong">{{ row.symbol }} 逐仓 · {{ row.target==='interest'?'仅还利息':row.asset }}</text
            ><text class="strong">{{ row.paid }} {{ row.asset }}</text></view
          >
          <view class="line small"
            ><text class="muted">偿还本金</text><text>{{ row.principal }}</text></view
          >
          <view class="line small"
            ><text class="muted">偿还利息</text><text>{{ row.interest }}</text></view
          >
          <view class="line small"
            ><text class="muted">还款后本金 / 利息</text
            ><text>{{ row.principalAfter }} / {{ row.interestAfter }}</text></view
          >
          <view class="inset stack">
            <template v-for="d in row.parts" :key="d.wallet">
              <view v-if="d.amount !== '0'" class="line small">
                <text>{{ walletName(d.wallet) }}扣款</text>
                <button v-if="d.debit" class="text-btn repay-debit small" @click="flows(d.wallet, row.asset, d.debit)">
                  {{ d.amount }} · #{{ d.debit }} ›
                </button>
                <text v-else>{{ d.amount }}</text>
              </view>
            </template>
            <button class="text-btn small repay-movement" @click="flows('margin:' + row.symbol, row.asset, row.movement)">
              逐仓还款流水 #{{ row.movement }} ›
            </button>
          </view>
          <button class="text-btn small interest-proof" @click="statement(row, row.repayment)">核对本笔利息 ›</button>
          <text class="tiny muted" selectable>还款号 {{ row.repayment }}</text>
        </view>
        <text class="tiny muted" selectable>批次号 {{ receipt.id }}</text>
        <button
          class="btn primary wide repay-support"
          @click="contactReceipt({ type: 'wallet_repay', id: receipt.id })"
        >
          带凭证咨询客服
        </button>
        <button class="text-btn" @click="switchView(true)">查看还款记录</button>
      </view>
    </Sheet>
    <Sheet v-if="rules" title="还款规则" @close="rules = false">
      <view class="stack info">
        <text
          >每个交易对有独立的 USDT 和基础币借款。一次可选最多 8
          笔。每笔可全还、按数量还款，或仅还利息并保留本金。</text
        >
        <text
          >还款时按页面从上到下的顺序，优先分配已选账户的当前可用余额。先覆盖各笔当前应还金额，再预留全还或仅还利息的计息增量。</text
        >
        <text
          >“本逐仓”只使用该交易对自己的可用余额。资金和现货余额按币种共用。全程不卖币、不借新款、不动冻结资金，也不使用合约余额。</text
        >
        <text
          >试算有效 60
          秒。确认时统一计息，先还利息再按借款先后归还本金。余额或借款变化需重新试算。任意一笔失败，整批回滚。</text
        >
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, shallowRef, onScopeDispose, watch } from 'vue'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { chartDate } from '../../utils/chart.js'
import { venueSymbols } from '../../utils/venueMarkets.js'
import {
  accountNames,
  loanKey,
  amountInput,
  outstanding,
  accountTotals,
  validPreview,
  validReceipt,
  validPage,
  validPending,
  commandBody
} from '../../utils/walletRepay.js'
import {
  platformApiOrigin,
  token,
  profile,
  livePage,
  walletName,
  contactReceipt,
  refresh,
  command,
  request,
  rememberCommand,
  forgetCommand
} from '../../services/platform.js'
const props = defineProps({
  owner: String,
  initialSymbol: String,
  initialAsset: String,
  initial: String,
  reference: String
})
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility(),
  markets = venueSymbols.margin
const api = '/margin/repayments',
  slot = 'exchange.repay.v1.' + platformApiOrigin + '.' + owner
let alive = true,
  timer,
  deadline = 0,
  initialized = false
const current = () => alive && token.value === session && profile.value?.user?.id === owner
const frozen = computed(() => !!profile.value?.user?.frozen)
const reference = ref(props.reference || ''),
  history = ref(!!reference.value || props.initial === 'history'),
  filter = ref('')
const busy = ref(false),
  error = ref(''),
  note = ref(''),
  rules = ref(false),
  seconds = ref(0)
const pending = shallowRef(null),
  review = shallowRef(null),
  receipt = shallowRef(null)
const terms = computed(() => review.value?.terms)
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const selected = ref([]),
  amounts = ref({}),
  sources = ref(['margin'])
const debts = computed(() => outstanding(profile.value?.marginAccounts, props.initialSymbol))
const picked = (d) => selected.value.includes(loanKey(d))
const chosen = computed(() => debts.value.filter(picked))
const interestKeys = ref([])
const interestOnly = (d) => interestKeys.value.includes(loanKey(d))
function setMode(d, only) {
  if (busy.value || interestOnly(d) === only) return
  interestKeys.value = only ? [...interestKeys.value,loanKey(d)] : interestKeys.value.filter(k=>k!==loanKey(d))
}
const statement = (d, order = '') => livePage('marginInterest',{symbol:d.symbol,asset:d.asset,order})
const target = (d) => interestOnly(d) ? 'interest' :
  String(amounts.value[loanKey(d)] ?? '').trim() ? amountInput(amounts.value[loanKey(d)], d.owed) : 'all'
const canPreview = computed(
  () =>
    !frozen.value &&
    !busy.value &&
    !pending.value &&
    sources.value.length > 0 &&
    chosen.value.length > 0 &&
    chosen.value.every(target)
)
const balances = computed(() => {
  const seen = new Map()
  for (const k of sources.value)
    for (const d of chosen.value) {
      const wallet = k === 'margin' ? 'margin:' + d.symbol : k
      const free =
        k === 'margin'
          ? d.free
          : profile.value?.wallets?.find((x) => x.wallet === wallet && x.asset === d.asset)?.free || '0'
      seen.set(wallet + '/' + d.asset, { wallet, asset: d.asset, free })
    }
  return Array.from(seen.values())
})
watch(
  debts,
  (rows) => {
    const keys = rows.map(loanKey)
    selected.value = selected.value.filter((k) => keys.includes(k))
    if (!initialized && rows.length) {
      initialized = true
      const linked = rows.filter(
        (d) => d.symbol === props.initialSymbol && (!props.initialAsset || d.asset === props.initialAsset)
      )
      if (props.initial === 'interest') interestKeys.value = linked.map(loanKey)
      selected.value = linked.map(loanKey)
    }
  },
  { immediate: true }
)
const scope = computed(() =>
  history.value && visible.value && current()
    ? api +
      '?scope=mine' +
      (reference.value
        ? '&reference=' + encodeURIComponent(reference.value)
        : filter.value
          ? '&symbol=' + filter.value
          : '')
    : ''
)
const log = useExitPages(scope, {
  token,
  request,
  validate: (p) => validPage(p, owner, reference.value, filter.value)
})
const { items: records, trail, next, busy: loading, error: fetchError } = log
function toggle(d) {
  if (busy.value) return
  const k = loanKey(d)
  selected.value = picked(d) ? selected.value.filter((x) => x !== k) : [...selected.value, k]
}
function selectAll() {
  if (!busy.value) selected.value = chosen.value.length === debts.value.length ? [] : debts.value.map(loanKey)
}
function toggleSource(k) {
  if (!busy.value)
    sources.value = sources.value.includes(k) ? sources.value.filter((x) => x !== k) : [...sources.value, k]
}
function switchView(v) {
  if (busy.value) return
  receipt.value = null
  reference.value = filter.value = error.value = note.value = ''
  history.value = v
  if (v) log.read()
}
const flows = (mode, symbol, movement) =>
  livePage('orders', { section: 'flows', mode, symbol, movement, order: receipt.value.id })
function tick() {
  seconds.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
}
function dismiss() {
  if (!busy.value) review.value = null
}
async function reload() {
  if (!current() || busy.value) return
  busy.value = true
  try {
    await refresh()
  } finally {
    busy.value = false
  }
}
async function preview() {
  if (!canPreview.value || !current() || !visible.value) return
  const spec = {
    sources: [...sources.value],
    items: chosen.value.map((d) => ({ symbol: d.symbol, asset: d.asset, amount: target(d) }))
  }
  const start = Date.now()
  busy.value = true
  error.value = note.value = ''
  try {
    const q = await request(api + '/preview', 'POST', spec)
    if (!current() || !visible.value) return
    if (!validPreview(q, owner, spec)) throw Error('还款明细与所选账户、金额不一致，请重新试算')
    if (
      q.terms.rows.some(
        (row) => debts.value.find((d) => loanKey(d) === loanKey(row))?.principal !== row.principal
      )
    ) {
      await refresh()
      throw Error('借款本金发生变化，请核对新余额后再试算')
    }
    deadline = start + q.terms.expiresMs - q.serverMs
    tick()
    review.value = q
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    busy.value = false
  }
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机待核对的还款申请异常，请先查看还款记录')
  return p
}
function release(p) {
  if (uni.getStorageSync(slot)?.nonce === p.nonce) uni.removeStorageSync(slot)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
async function posted(p, result) {
  if (!current()) return
  if (!validReceipt(result, owner, p.body.terms)) throw Error('回执与还款试算不符，请核对原申请')
  release(p)
  receipt.value = result
  review.value = null
  selected.value = []
  interestKeys.value = []
  amounts.value = {}
  error.value = ''
  history.value = false
  await refresh().catch(() => {})
}
async function submit() {
  if (
    busy.value ||
    pending.value ||
    !current() ||
    !visible.value ||
    frozen.value ||
    !terms.value?.covered ||
    deadline <= Date.now()
  )
    return
  let p,
    sent = false
  busy.value = true
  try {
    const old = stored()
    if (old) {
      pending.value = old
      review.value = null
      return
    }
    const body = commandBody(review.value)
    p = { owner, body, ...rememberCommand(body) }
    uni.setStorageSync(slot, p)
    if (stored()?.nonce !== p.nonce) throw Error('保存还款申请失败，尚未扣款')
    sent = true
    await posted(p, await command(body, p.nonce))
  } catch (e) {
    if (!current()) return
    review.value = null
    if (p && sent && (!e.status || e.commandNonce || e.status >= 500 || [401, 408, 409].includes(e.status)))
      pending.value = p
    else if (p) release(p)
    error.value = e.message
    await refresh().catch(() => {})
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const p = pending.value
  if (!p || busy.value || !current()) return
  busy.value = true
  error.value = ''
  try {
    const r = await request(api + '/resolve', 'POST', p.body, p.nonce)
    if (!current()) return
    if (r.owner !== owner || r.operation !== p.nonce) throw Error('请核对原还款账户')
    if (r.status === 'posted') await posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原申请未入账，已终止。可重新试算。'
    } else throw Error('原申请结果待核对')
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    busy.value = false
  }
}
watch(
  visible,
  (v) => {
    clearInterval(timer)
    if (!v) {
      review.value = null
      return
    }
    timer = setInterval(tick, 500)
    if (!current() || busy.value) return
    try {
      pending.value = stored()
    } catch (e) {
      error.value = e.message
    }
  },
  { immediate: true }
)
onScopeDispose(() => {
  alive = false
  clearInterval(timer)
})
</script>
<style scoped>
.repay-page,
.stack {
  display: grid;
  gap: 10px;
  grid-template-columns: minmax(0, 1fr);
  min-width: 0;
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
}
.repay-page {
  line-height: 1.52;
}
.plain {
  font-size: inherit;
  background: transparent;
  text-align: left;
  color: inherit;
  font-weight: inherit;
  line-height: inherit;
  padding: 0;
  margin: 0;
  border: 0;
  border-radius: 0;
}
.plain:after {
  border: 0;
}
.line,
.tabs {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px;
}
.line > text:last-child {
  text-align: right;
  margin-left: auto;
}
.text-btn {
  margin: 0;
  padding: 0;
  line-height: 1.6;
  min-height: 26px;
}
.tabs {
  gap: 16px;
}
.tabs .plain {
  padding: 6px 0;
  color: #6a7482;
  border-bottom: 3px solid transparent;
  font-weight: 600;
}
.tabs .active {
  border-color: #fcd535;
  color: #181a20;
}
.tabs .plain:after {
  border: none;
}
.debt,
.inset {
  padding: 10px;
  border-radius: 7px;
}
.debt {
  border: 1px solid #e2e6ed;
}
.debt.marked {
  border-color: #e1b632;
}
.pick-debt {
  width: 100%;
  display: flex;
  min-height: 34px;
  white-space: normal;
  overflow-wrap: anywhere;
  margin-bottom: 4px;
}
.check {
  width: 17px;
  height: 17px;
  text-align: center;
  border: 1px solid #bfc7d1;
  line-height: 16px;
  border-radius: 4px;
  font-weight: 700;
  font-size: 13px;
}
.marked .check {
  border-color: #f3c724;
  background: #fcd535;
}
.repay-mode {
  background: #f3f5f7;
  border-radius: 6px;
  padding: 3px;
}
.repay-mode .plain {
  text-align:center;
  padding:6px 2px;
  flex:1;
  font-size:13px;
  color:#687487;
}
.repay-mode .selected {
  background:white;
  color:#181a20;
  font-weight:600;
  border-radius:4px;
  box-shadow:0 1px 3px #0001;
}
.repay-amount {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 8px;
  padding: 6px 10px;
  border-radius: 5px;
  background: #f5f6f8;
}
.repay-amount input {
  flex: 1;
  min-width: 0;
  font-size: 15px;
  height: 30px;
}
.sources,
.filters {
  display: grid;
  gap: 5px;
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.filters {
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.sources .plain,
.filters .plain {
  font-size: 13px;
  border-radius: 5px;
  background: #f4f6f8;
  line-height: 35px;
  white-space: nowrap;
  text-align: center;
}
.sources .on {
  background: #fff9e3;
  box-shadow: inset 0 0 0 1px #e7bf2e;
  color: #674e0a;
  font-weight: 600;
}
.filters .on {
  background: #232a34;
  color: white;
}
.inset {
  background: #f6f7fa;
}
.funds .line + .line {
  margin-top: 5px;
}
.section-row,
.repay-entry {
  border-top: 1px solid #e8ebef;
  padding-top: 10px;
  gap: 6px;
}
.repay-entry {
  width: 100%;
  white-space: normal;
}
.info {
  font-size: 14px;
  line-height: 1.65;
}
.repay-receipt.stack,
.repay-receipt .inset.stack {
  gap: 6px;
}
.repay-receipt .section-row {
  padding-top: 8px;
  gap: 5px;
}
.repay-receipt .inset {
  padding: 6px 10px;
}
</style>
