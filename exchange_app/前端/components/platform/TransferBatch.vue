<template>
  <view class="batch-page stack">
    <view class="batch-tabs">
      <button :class="{ chosen: !history }" :disabled="busy" @click="edit">批量划转</button>
      <button :class="{ chosen: history }" :disabled="busy" @click="records">划转记录</button>
    </view>
    <view v-if="pending" class="panel pad batch-pending">
      <text class="strong">有一批划转待核对</text>
      <text class="small muted block"
        >尾号 {{ pending.slice(-8) }} · 已入账时取回原回执，未入账时终止这次申请。</text
      >
      <button class="btn primary wide section-gap batch-resolve" :disabled="busy" @click="resolve">
        核对原申请
      </button>
    </view>
    <text v-if="error && !quote" class="warning-text small">{{ error }}</text>
    <text v-if="message" class="small">{{ message }}</text>
    <template v-if="!history && !pending">
      <view class="row-between">
        <text class="h3">划转明细 · {{ rows.length }} / 12</text>
        <button class="text-btn" :disabled="busy" @click="reload">刷新余额</button>
      </view>
      <view v-for="(r, index) in rows" :key="r.key" class="panel pad batch-row">
        <view class="row-between">
          <text class="small strong">第 {{ index + 1 }} 笔</text>
          <button class="text-btn small" :disabled="busy" @click="remove(index)">
            {{ rows.length === 1 ? '清空' : '删除' }}
          </button>
        </view>
        <view class="route">
          <view>
            <text class="tiny muted">从</text>
            <SelectBox
              :model-value="r.from"
              :options="transferWallets"
              :names="names"
              @update:model-value="setWallet(r, 'from', $event)"
            />
          </view>
          <button class="flip" aria-label="对调账户" :disabled="busy" @click="flip(r)">⇄</button>
          <view>
            <text class="tiny muted">到</text>
            <SelectBox
              :model-value="r.to"
              :options="transferWallets.filter((w) => w !== r.from)"
              :names="names"
              @update:model-value="setWallet(r, 'to', $event)"
            />
          </view>
        </view>
        <view class="quantity">
          <SelectBox
            :model-value="r.asset"
            :options="transferAssets(r.from, r.to)"
            @update:model-value="chooseCoin(r, $event)"
          />
          <view class="field">
            <input v-model="r.amount" type="digit" :disabled="busy" placeholder="数量" maxlength="20" />
            <button class="text-btn small use-free" :disabled="busy" @click="r.amount = remaining(r, index)">
              全部
            </button>
          </view>
        </view>
        <view class="batch-meta">
          <text class="tiny muted">本笔可用 {{ remaining(r, index) }} {{ r.asset }}</text>
          <button
            v-if="rows.length === 1 && !r.amount"
            class="text-btn tiny batch-all"
            :disabled="busy"
            @click="fill"
          >
            填入全部币种
          </button>
        </view>
      </view>
      <button class="btn secondary wide add-leg" :disabled="rows.length >= 12 || busy" @click="add">
        ＋ 添加一笔
      </button>
      <text class="small muted"
        >仅限本人账户。冻结金额不参与划转。同一账户的同一币种只能选择划入或划出。逐仓有负债时，按合计划出后、计入本批转入前的资产核对
        150% 保证金要求。</text
      >
      <button
        class="btn primary wide batch-preview"
        :disabled="busy || !ready || !!profile?.user?.frozen"
        @click="preview"
      >
        预览整批划转
      </button>
      <text v-if="profile?.user?.frozen" class="small warning-text">账户已冻结，仍可查看记录。</text>
    </template>
    <template v-if="history">
      <view class="panel pad">
        <view class="row-between">
          <text class="h3">已入账批次</text>
          <button class="text-btn small" :disabled="busy" @click="records">查看全部</button>
        </view>
        <view class="query">
          <input
            v-model="query"
            placeholder="批次编号或单笔划转编号"
            maxlength="64"
            class="field"
            @confirm="search"
          />
          <button class="btn secondary" :disabled="busy" @click="search">查询</button>
        </view>
        <view class="coin-filter">
          <button
            v-for="c in ['全部', ...transferCoins]"
            :key="c"
            :class="['chip', { selected: c === coin }]"
            :disabled="busy"
            @click="filter(c)"
          >
            {{ c }}
          </button>
        </view>
        <text v-if="!page.length" class="small muted block section-gap">{{
          busy ? '读取中…' : '没有符合条件的批次'
        }}</text>
        <button v-for="r in page" :key="r.id" class="batch-record" @click="receipt = r">
          <view class="row-between"
            ><text class="strong">{{ r.terms.items.length }} 笔 · {{ coins(r) }}</text
            ><text class="small">已划转 ›</text></view
          >
          <view class="row-between tiny muted"
            ><text>{{ stamp(r.atMs) }}</text
            ><text>尾号 {{ r.id.slice(-8) }}</text></view
          >
        </button>
        <view v-if="next || trail.length" class="row-between">
          <button class="text-btn" :disabled="busy || !trail.length" @click="load(trail.slice(0, -1))">
            上一页
          </button>
          <text class="small">{{ trail.length + 1 }}</text>
          <button class="text-btn" :disabled="busy || !next" @click="load([...trail, next])">下一页</button>
        </view>
      </view>
    </template>
    <Sheet v-if="terms" :title="receipt ? '批量划转回执' : '确认整批划转'" @close="close">
      <view class="batch-sheet stack">
        <view v-if="receipt" class="batch-done">
          <text class="strong">全部 {{ terms.items.length }} 笔已入账</text>
          <text class="small muted block">{{ stamp(receipt.atMs) }}</text>
          <button class="text-btn small batch-id" @click="copy(receipt.id)">
            复制批次号 · {{ receipt.id.slice(-8) }}
          </button>
        </view>
        <text v-else class="small muted"
          >共 {{ terms.items.length }} 笔 · 免手续费 · 任一笔失败则整批不入账</text
        >
        <view>
          <view v-for="(s, i) in terms.items" :key="i" class="batch-line">
            <text class="small">{{ i + 1 }}. {{ names[s.from] }} → {{ names[s.to] }}</text>
            <text class="strong">{{ s.amount }} {{ s.asset }}</text>
            <view v-if="receipt" class="leg-proof">
              <button class="text-btn small" @click="copy(receipt.postings[i].reference)">复制单号</button>
              <button class="text-btn small batch-support" @click="consult(i)">咨询此笔 ›</button>
              <view class="row-between">
                <button class="text-btn small batch-debit" @click="journal(i, 'debit')">
                  划出 #{{ receipt.postings[i].debit }} ›
                </button>
                <button class="text-btn small batch-credit" @click="journal(i, 'credit')">
                  划入 #{{ receipt.postings[i].credit }} ›
                </button>
              </view>
            </view>
          </view>
        </view>
        <view>
          <text class="h3">{{ receipt ? '入账时可用余额' : '预计可用余额' }}</text>
          <view v-for="p in terms.balances" :key="p.wallet + p.asset" class="batch-balance">
            <view class="row-between"
              ><text class="small strong">{{ names[p.wallet] }} · {{ p.asset }}</text
              ><text v-if="p.held !== '0'" class="tiny muted">冻结 {{ p.held }}</text></view
            >
            <text class="small">{{ p.free }} → {{ p.after }}</text>
          </view>
        </view>
        <button v-if="receipt" class="btn secondary wide" @click="close">完成</button>
        <template v-else>
          <text v-if="error" class="warning-text small">{{ error }}</text>
          <text class="tiny muted"
            >将按提交时的逐仓负债与行情重新核对。相关余额或流水发生变化时需要重新预览。</text
          >
          <button class="btn primary wide batch-confirm" :disabled="busy || !seconds" @click="submit">
            {{ seconds ? '确认划转 · ' + seconds + 's' : '预览已过期' }}
          </button>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, shallowRef, onScopeDispose, watch } from 'vue'
import Sheet from '../Sheet.vue'
import SelectBox from './SelectBox.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { transferWallets, transferCoins, transferId } from '../../../shared/security/transfer-batch.js'
import { available, instruction, collect, checks } from '../../utils/transferBatch.js'
import { transferAssets } from '../../utils/venueMarkets.js'
import { stamp, toast } from '../../utils/format.js'
import {
  request,
  token,
  profile,
  platformApiOrigin,
  walletName,
  contactReceipt,
  livePage,
  refresh
} from '../../services/platform.js'

const props = defineProps({ owner: String, reference: String, from: String, to: String, asset: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const base = '/wallets/transfers',
  slot = 'exchange.batch.v1.' + platformApiOrigin + '.' + owner
const names = Object.fromEntries(transferWallets.map((w) => [w, walletName(w)]))
const wallets = computed(() => profile.value?.wallets || [])
const history = ref(!!props.reference),
  pending = ref(''),
  busy = ref(false),
  error = ref(''),
  message = ref('')
const receipt = shallowRef(null),
  quote = shallowRef(null),
  seconds = ref(0)
const terms = computed(() => receipt.value?.terms || quote.value?.terms)
const page = shallowRef([]),
  trail = ref([]),
  next = ref(''),
  query = ref(props.reference || ''),
  coin = ref('全部')
let active = true,
  timer,
  expiry = 0,
  key = 0,
  first = true,
  applied = {}
const current = () => active && session && token.value === session && profile.value?.user?.id === owner
const nonce = (id) => 'bt-' + id
function initial() {
  const from = transferWallets.includes(props.from) ? props.from : 'funding'
  const to =
    transferWallets.includes(props.to) && props.to !== from ? props.to : from === 'spot' ? 'funding' : 'spot'
  return {
    from,
    to,
    asset: transferAssets(from, to).includes(props.asset) ? props.asset : 'USDT',
    amount: '',
    key: ++key
  }
}
const rows = ref([initial()])
const ready = computed(() => rows.value.every((r) => r.amount !== ''))
const remaining = (r, i) => available(wallets.value, rows.value, r.from, r.asset, i)
function clear() {
  message.value = error.value = ''
}
function setWallet(r, k, value) {
  if (busy.value) return
  if (k === 'from' && value === r.to) return flip(r)
  r[k] = value
  if (!transferAssets(r.from, r.to).includes(r.asset)) r.asset = 'USDT'
  r.amount = ''
  clear()
}
function flip(r) {
  ;[r.from, r.to] = [r.to, r.from]
  r.amount = ''
  clear()
}
function chooseCoin(r, value) {
  if (!busy.value) {
    r.asset = value
    r.amount = ''
    clear()
  }
}
function fill() {
  const { from, to } = rows.value[0]
  const all = collect(wallets.value, from, to)
  if (!all.length) return toast('当前方向没有可划出的资产')
  rows.value = all.map((r) => ({ ...r, key: ++key }))
  clear()
}
function add() {
  const { from, to } = rows.value[rows.value.length - 1]
  const distinct = transferAssets(from, to).filter(
    (a) => !rows.value.some((x) => x.from === from && x.to === to && x.asset === a)
  )
  const asset =
    distinct.find((a) => available(wallets.value, rows.value, from, a) !== '0') || distinct[0] || 'USDT'
  rows.value.push({ key: ++key, from, to, asset, amount: '' })
  clear()
}
function remove(i) {
  if (rows.value.length > 1) rows.value.splice(i, 1)
  else rows.value = [initial()]
  clear()
}
function close() {
  if (busy.value) return
  quote.value = receipt.value = null
}
function copy(data) {
  uni.setClipboardData({ data })
}
function consult(i) {
  contactReceipt({ type: 'transfer', id: receipt.value.postings[i].reference })
}
function journal(i, k) {
  const p = receipt.value.postings[i],
    r = receipt.value.terms.items[i]
  livePage('orders', {
    section: 'flows',
    mode: k === 'debit' ? r.from : r.to,
    symbol: r.asset,
    movement: p[k],
    order: k + '-' + p.reference
  })
}
function coins(r) {
  return [...new Set(r.terms.items.map((x) => x.asset))].join(' / ')
}
function edit() {
  history.value = false
  clear()
}
function records() {
  history.value = true
  coin.value = '全部'
  query.value = ''
  search()
}
function filter(c) {
  coin.value = c
  search()
}
function search() {
  applied = { asset: coin.value === '全部' ? '' : coin.value, reference: query.value.trim() }
  load([])
}
async function run(fn) {
  if (!current() || busy.value) return
  busy.value = true
  clear()
  try {
    await fn()
  } catch (e) {
    if (current()) {
      error.value = e.message
      toast(e.message)
    }
  } finally {
    busy.value = false
  }
}
function load(cursors, open = false) {
  return run(async () => {
    const f = { ...applied, before: cursors[cursors.length - 1] || '' }
    const params = Object.entries(f)
      .filter(([, v]) => v)
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
    page.value = []
    trail.value = []
    next.value = ''
    const p = await request(base + '?limit=15&' + params)
    if (!current()) return
    if (!checks.page(p, owner, 'mine', f)) throw Error('划转记录与账户不符')
    page.value = p.items
    trail.value = cursors
    next.value = p.next
    if (open && page.value.length === 1) receipt.value = page.value[0]
  })
}
const reload = () => run(() => refresh())
function tick() {
  seconds.value = Math.max(0, Math.ceil((expiry - Date.now()) / 1000))
}
function preview() {
  run(async () => {
    const spec = instruction(wallets.value, rows.value)
    const start = Date.now()
    const q = await request(base + '/preview', 'POST', spec)
    if (!current() || !visible.value) return
    if (
      !checks.preview(q, owner, spec.items) ||
      JSON.stringify(spec) !== JSON.stringify(instruction(wallets.value, rows.value))
    )
      throw Error('划转明细已变更，请重新预览')
    expiry = start + q.terms.expiresMs - q.serverMs
    tick()
    quote.value = q
  })
}
function restore() {
  const p = uni.getStorageSync(slot)
  if (p && !transferId(p)) throw Error('待核对编号异常，请先查划转记录')
  pending.value = p || ''
}
function release(id) {
  if (uni.getStorageSync(slot) === id) uni.removeStorageSync(slot)
  restore()
}
function posted(r, id, expected) {
  if (!checks.receipt(r, owner, expected) || r.id !== id) throw Error('请核对原批次回执')
  release(id)
  rows.value = [initial()]
  receipt.value = r
  refresh().catch(() => {
    if (current()) message.value = '已入账，请刷新余额'
  })
}
async function resolveId(id) {
  const r = await request(base + '/resolve', 'POST', { id, owner }, nonce(id))
  if (!current()) return
  if (r.owner !== owner || r.id !== id) throw Error('核对的账户或编号不符')
  if (r.status === 'posted') posted(r.item, id)
  else if (r.status === 'abandoned' && r.item === null) {
    release(id)
    message.value = '原批次未入账，申请已终止。可重新预览。'
    refresh().catch(() => {})
  } else throw Error('未能确认结果，请重新核对')
}
function resolve() {
  run(() => resolveId(pending.value))
}
function submit() {
  const q = quote.value
  if (!q || busy.value || !visible.value || expiry <= Date.now()) return
  run(async () => {
    restore()
    if (pending.value) {
      quote.value = null
      throw Error('请先核对原批次')
    }
    const spec = instruction(wallets.value, rows.value)
    if (!checks.preview(q, owner, spec.items)) throw Error('划转内容已变更，请重新预览')
    const id = q.terms.id
    uni.setStorageSync(slot, id)
    restore()
    if (pending.value !== id) throw Error('无法保存待核对编号，尚未提交')
    quote.value = null
    try {
      const r = await request(
        '/command',
        'POST',
        { kind: 'transfer_batch', terms: q.terms, stamp: q.stamp },
        nonce(id)
      )
      if (current()) posted(r, id, q.terms)
    } catch (e) {
      if (!current()) return
      if (e.status >= 400 && e.status < 500 && e.status !== 401 && e.status !== 428) {
        await resolveId(id)
        if (!receipt.value) throw e
      } else throw Error('未收到完整回执，请核对原申请')
    }
  })
}
watch(
  visible,
  (v) => {
    clearInterval(timer)
    if (!v) {
      quote.value = null
      return
    }
    if (!current()) return
    timer = setInterval(tick, 500)
    try {
      restore()
    } catch (e) {
      error.value = e.message
    }
    if (first && history.value && !pending.value) {
      applied = { reference: query.value }
      load([], true)
    }
    first = false
  },
  { immediate: true }
)
onScopeDispose(() => {
  active = false
  clearInterval(timer)
})
</script>
<style scoped>
.batch-page,
.batch-sheet {
  gap: 12px;
  overflow-wrap: anywhere;
}
.batch-tabs,
.coin-filter,
.batch-meta,
.batch-line,
.leg-proof,
.query {
  display: flex;
  align-items: center;
  gap: 8px;
}
.batch-tabs {
  border-bottom: 1px solid var(--line);
  gap: 22px;
}
.batch-tabs button {
  font-size: 15px;
  color: #737d8c;
  padding: 9px 0;
  background: transparent;
  border-radius: 0;
}
.batch-tabs .chosen {
  color: #141a23;
  border-bottom: 3px solid #f4c800;
  font-weight: 650;
}
.batch-row,
.batch-pending {
  padding: 12px;
}
.route,
.quantity {
  display: grid;
  align-items: end;
  gap: 8px;
  grid-template-columns: minmax(0, 1fr) 29px minmax(0, 1fr);
  margin-top: 9px;
}
.route .tiny {
  display: block;
  margin-bottom: 4px;
}
.route :deep(.pick),
.quantity :deep(.pick) {
  padding: 8px;
  gap: 3px;
  white-space: nowrap;
  font-size: 13px;
}
.flip {
  font-size: 21px;
  height: 42px;
  background: transparent;
}
.quantity {
  grid-template-columns: 90px minmax(0, 1fr);
}
.quantity .field {
  min-width: 0;
  padding: 8px;
}
.quantity input {
  min-width: 0;
  width: 0;
}
.batch-meta,
.batch-line {
  justify-content: space-between;
  flex-wrap: wrap;
}
.batch-meta {
  margin-top: 9px;
}
.batch-sheet .batch-line,
.batch-balance,
.batch-record {
  padding: 11px 0;
  border-bottom: 1px solid var(--line);
}
.batch-line .leg-proof {
  width: 100%;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px;
}
.leg-proof .row-between {
  width: 100%;
  gap: 6px;
  flex-wrap: wrap;
}
.batch-balance .row-between {
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 4px;
}
.batch-balance,
.batch-line {
  font-variant-numeric: tabular-nums;
}
.batch-done {
  padding: 12px;
  background: #f5f7f9;
  border-radius: 7px;
}
.batch-done .muted {
  margin: 5px 0;
}
.query {
  margin: 14px 0;
}
.query input {
  min-width: 0;
  flex: 1;
  font-size: 13px;
}
.coin-filter {
  flex-wrap: wrap;
  gap: 5px;
}
.coin-filter .chip {
  font-size: 12px;
  padding: 0 7px;
}
.coin-filter .selected {
  background: #fff3c5;
  color: #473b10;
}
.batch-record {
  display: block;
  background: white;
  width: 100%;
  border-radius: 0;
  text-align: left;
}
.batch-record .row-between {
  flex-wrap: wrap;
  gap: 6px;
}
.batch-record .tiny {
  margin-top: 5px;
}
</style>
