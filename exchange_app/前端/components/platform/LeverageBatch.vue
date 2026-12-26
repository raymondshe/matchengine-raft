<template>
  <view class="lv-batch stack">
    <view v-if="pending" class="panel pad stack lv-recovery">
      <text class="strong">有一批调整待核对</text>
      <text class="small muted"
        >尾号 {{ pending.slice(-8) }} · 已完成时取回原回执，未入账时关闭这次申请。</text
      >
      <button class="btn primary wide lv-resolve" :disabled="busy" @click="run(() => resolve(pending))">
        核对原申请
      </button>
    </view>
    <text v-if="error" class="small warning-text lv-message" role="alert">{{ error }}</text>
    <text v-if="message" class="small">{{ message }}</text>
    <template v-if="!pending && !detail">
      <view class="lv-segment">
        <button :disabled="busy" :class="{ selected: !history }" @click="mode(false)">调整杠杆</button>
        <button :disabled="busy" :class="{ selected: history }" @click="mode(true)">批次记录</button>
      </view>
      <template v-if="history">
        <view class="lv-search">
          <input
            class="lv-lookup"
            v-model="lookup"
            placeholder="批次号、已调仓位号或回执号"
            :maxlength="64"
            @confirm="search"
          />
          <button class="chip" :disabled="busy" @click="search">查询</button>
          <button class="text-btn small" :disabled="busy" @click="mode(true)">重置</button>
        </view>
        <button v-for="r in rows" :key="r.id" class="panel pad lv-receipt" @click="view(r)">
          <view class="row-between"
            ><text class="strong"
              >{{ r.request.symbol }} / USDT ·
              {{ r.request.contracts.length ? '指定仓位' : sides[r.request.side] }}</text
            ><text class="strong">{{ r.request.target }}× ›</text></view
          >
          <view class="row-between small"
            ><text>已调 {{ r.lines.length }} 笔</text
            ><text>追加 {{ r.add }} · 取回 {{ r.remove }} USDT</text></view
          >
          <view class="row-between tiny muted"
            ><text>{{ stamp(r.createdMs) }}</text
            ><text>尾号 {{ r.id.slice(-8) }}</text></view
          >
        </button>
        <text v-if="!busy && !error && !rows.length" class="small muted">暂无匹配的批次</text>
      </template>
      <template v-else>
        <view class="panel pad lv-settings">
          <view class="row-between">
            <picker
              :range="markets"
              :value="markets.indexOf(symbol)"
              @change="change(markets[Number($event.detail.value)], side)"
            >
              <view class="inline gap6"
                ><text class="h2">{{ symbol }} / USDT</text><Icon name="down" :size="14"
              /></view>
            </picker>
            <text class="tiny muted">U 本位 · 逐仓</text>
          </view>
          <view class="lv-segment lv-sides">
            <button
              v-for="k in ['all', 'long', 'short']"
              :key="k"
              :class="{ selected: side === k }"
              :disabled="busy"
              @click="change(symbol, k)"
            >
              {{ sides[k] }}
            </button>
          </view>
          <text class="small muted">目标杠杆</text>
          <view class="lv-levels">
            <button
              v-for="l in levels"
              :key="l"
              :disabled="busy"
              :class="{ active: level === l }"
              :aria-pressed="level === l"
              @click="setLevel(l)"
            >
              {{ l }}×
            </button>
          </view>
          <button
            class="lv-release"
            :disabled="busy || level === 1"
            :aria-pressed="release"
            @click="release = !release"
          >
            <text class="lv-check" :class="{ on: release }">{{ release ? '✓' : '' }}</text>
            <text>升杠杆时取回多余保证金</text>
          </button>
          <text class="tiny" :class="release ? 'warning-text' : 'muted'">{{
            release
              ? '仅取回可释放部分，先取回再追加。取回后可能更接近强平价。'
              : '保留原保证金，不足部分从合约可用 USDT 追加。'
          }}</text>
        </view>
        <view class="panel pad">
          <view class="row-between">
            <text class="strong">仓位范围</text>
            <button class="text-btn small" :disabled="busy" @click="reload">刷新仓位</button>
          </view>
          <view class="lv-segment lv-choice">
            <button :disabled="busy" :class="{ selected: !custom }" @click="choose(false)">全部匹配</button>
            <button :disabled="busy" :class="{ selected: custom }" @click="choose(true)">
              指定仓位{{ custom ? ' · ' + selected.length : '' }}
            </button>
          </view>
          <text class="tiny muted"
            >{{
              custom ? '跨页勾选，最多 32 笔。' : '包含该范围的所有分页，超过 32 笔请改用指定仓位。'
            }}已是目标倍数的仓位保持不变。</text
          >
          <view class="lv-grid tiny muted"
            ><text>方向 / 数量</text><text>开仓价</text><text>保证金</text></view
          >
          <button
            v-for="r in rows"
            :key="r.contract"
            class="lv-lot"
            :aria-pressed="!custom || selected.includes(r.contract)"
            :disabled="busy"
            @click="select(r)"
          >
            <view class="lv-grid">
              <view
                ><text v-if="custom" class="lv-check" :class="{ on: selected.includes(r.contract) }">{{
                  selected.includes(r.contract) ? '✓' : ''
                }}</text>
                <text :class="r.side === 'long' ? 'up' : 'down'" class="strong">{{ sides[r.side] }}</text>
                {{ r.previous ? r.previous + '×' : '旧仓' }}</view
              >
              <text>{{ r.entry }}</text
              ><text>{{ r.margin }}</text>
            </view>
            <view class="row-between tiny muted"
              ><text>{{ r.quantity }} {{ symbol }}</text
              ><text
                >尾号 {{ r.contract.slice(-8) }}{{ r.previous === level ? ' · 无需调整' : '' }}</text
              ></view
            >
          </button>
          <text v-if="!rows.length && !busy && !error" class="small muted block">当前方向没有未平仓位</text>
        </view>
      </template>
      <view v-if="trail.length || next" class="row-between">
        <button class="chip" :disabled="busy || !trail.length" @click="load(trail.slice(0, -1))">
          上一页
        </button>
        <text class="small muted">第 {{ trail.length + 1 }} 页</text>
        <button class="chip" :disabled="busy || !next" @click="load([...trail, next])">下一页</button>
      </view>
      <button
        v-if="!history"
        class="btn primary wide lv-preview"
        :disabled="busy || !level || !rows.length || (custom && !selected.length)"
        @click="preview"
      >
        {{ level ? '试算调整至 ' + level + '×' : '请选择目标倍数' }}
      </button>
    </template>
    <template v-if="detail && !pending">
      <view class="panel pad lv-summary">
        <view class="row-between"
          ><text class="h3"
            >{{ detail.request.symbol }} ·
            {{ detail.request.contracts.length ? '指定仓位' : sides[detail.request.side] }} →
            {{ detail.request.target }}×</text
          ><text class="small" :class="receipt ? 'up' : 'muted'">{{
            receipt ? '已调整' : '试算结果'
          }}</text></view
        >
        <text class="small muted block"
          >{{ detail.lines.length }} 笔调整 · {{ detail.skipped.length }} 笔不变 · 标记价
          {{ detail.mark }}</text
        >
        <view class="lv-totals">
          <view
            ><text class="tiny muted block">追加保证金</text><text class="h3">{{ detail.add }}</text></view
          >
          <view
            ><text class="tiny muted block">取回保证金</text><text class="h3">{{ detail.remove }}</text></view
          >
        </view>
        <view class="row-between small"
          ><text>合约可用</text
          ><text class="strong">{{ detail.freeBefore }} → {{ detail.freeAfter ?? '不足' }}</text></view
        >
        <text class="tiny muted block">单位 USDT · 采样 {{ stamp(detail.markAt) }}（北京）</text>
        <text v-if="receipt" class="tiny muted block" selectable
          >批次 {{ detail.id }} · {{ stamp(detail.createdMs) }}</text
        >
        <text v-else-if="detail.missing !== '0'" class="small warning-text"
          >可用余额还差 {{ detail.missing }} USDT，本批未提交。</text
        >
        <text v-else class="tiny warning-text"
          >保证金变化会影响强平触发价。已有挂单和保护设置不变，按原规则继续执行。</text
        >
      </view>
      <view class="panel pad">
        <view class="row-between"
          ><text class="strong">逐仓明细</text><text class="tiny muted">调整前 → 调整后</text></view
        >
        <view v-for="x in detail.lines" :key="x.contract" class="lv-line">
          <view class="row-between"
            ><text class="strong">{{ sides[x.side] }} · {{ x.previous }}× → {{ x.target }}×</text
            ><text class="small strong">{{
              x.direction === 'keep' ? '保证金不变' : (x.release ? '取回 ' : '追加 ') + x.amount
            }}</text></view
          >
          <text class="tiny muted block"
            >{{ x.quantity }} {{ detail.request.symbol }} · 开仓 {{ x.entry }} · 尾号
            {{ x.contract.slice(-8) }}</text
          >
          <view class="row-between small"
            ><text class="muted">保证金</text><text>{{ x.marginBefore }} → {{ x.marginAfter }}</text></view
          >
          <view class="row-between small"
            ><text class="muted">本方强平触发价</text
            ><text>{{ x.triggerBefore || '—' }} → {{ x.triggerAfter || '—' }}</text></view
          >
          <view v-if="receipt" class="row-between tiny"
            ><text class="muted">{{ x.movement ? '流水 #' + x.movement : '未动用余额' }}</text
            ><button
              class="text-btn small lv-contact"
              @click="contactReceipt({ type: 'position_leverage', id: x.id })"
            >
              咨询这一笔
            </button></view
          >
        </view>
        <view v-for="s in detail.skipped" :key="s.contract" class="lv-skip small muted"
          >{{ sides[s.side] }} {{ s.quantity }} {{ detail.request.symbol }} · 尾号
          {{ s.contract.slice(-8) }} · 已是 {{ s.previous }}×</view
        >
      </view>
      <view class="lv-actions">
        <button class="btn" :disabled="busy" @click="back">{{ receipt ? '返回' : '修改' }}</button>
        <button v-if="receipt" class="btn primary" @click="mode(true)">查看批次记录</button>
        <button v-else-if="detail.missing !== '0'" class="btn primary" @click="funds">划入 USDT</button>
        <button v-else-if="!seconds" class="btn primary" @click="preview">重新试算</button>
        <button v-else class="btn primary lv-confirm" :disabled="busy" @click="submit">
          确认调整 · {{ seconds }} 秒
        </button>
      </view>
    </template>
  </view>
</template>
<script setup>
import { ref, computed, shallowRef, onScopeDispose, watch } from 'vue'
import Decimal from 'decimal.js'
import Icon from '../Icon.vue'
import { useChartVisibility } from '../chart/navigation.js'
import {
  request,
  profile,
  token,
  platformApiOrigin,
  livePage,
  refresh,
  contactReceipt
} from '../../services/platform.js'
import { beijing as stamp } from '../../utils/tradeCooling.js'
import {
  batchId,
  batchVerifier,
  leverageCommand,
  leverageLevels as levels,
  leverageSides as sides,
  leverageMarkets as markets
} from '../../../shared/security/leverage-batch.js'

const props = defineProps({ owner: String, initialSymbol: String, initialMode: String, reference: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const base = '/positions/leverage/batches',
  slot = 'exchange.leverage-batch.v1.' + platformApiOrigin + '.' + owner
const check = batchVerifier(Decimal),
  nonce = (id) => 'lv-' + id
const symbol = ref(markets.includes(props.initialSymbol) ? props.initialSymbol : 'BTC'),
  side = ref(['long', 'short'].includes(props.initialMode) ? props.initialMode : 'all'),
  level = ref(0),
  release = ref(false)
const custom = ref(false),
  selected = ref([]),
  rows = shallowRef([]),
  trail = ref([]),
  next = ref('')
const busy = ref(false),
  error = ref(''),
  message = ref(''),
  pending = ref(''),
  lookup = ref(props.reference || '')
const history = ref(!!props.reference || props.initialMode === 'history'),
  quote = shallowRef(null),
  receipt = shallowRef(null),
  seconds = ref(0)
const detail = computed(() => receipt.value || quote.value?.terms)
let active = true,
  expiry = 0,
  timer,
  filter = props.reference || '',
  epoch = 0
const current = () => active && session === token.value && owner === profile.value?.user.id
const top = () => uni.pageScrollTo({ scrollTop: 0, duration: 0 })
const spec = () => ({
  symbol: symbol.value,
  side: side.value,
  target: level.value,
  release: release.value,
  contracts: custom.value ? [...selected.value] : []
})
const fresh = () => !busy.value && current() && visible.value
async function run(task) {
  if (!fresh()) return
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    await task()
  } catch (e) {
    if (current()) {
      error.value = e.message || '请稍后重试'
      top()
    }
  } finally {
    if (active) busy.value = false
  }
}
function restore() {
  const id = uni.getStorageSync(slot)
  if (id && !batchId(id)) throw Error('待核对编号异常，请先核对调整记录')
  pending.value = id || ''
}
function clear(id) {
  if (uni.getStorageSync(slot) === id) uni.removeStorageSync(slot)
  restore()
}
function load(cursors) {
  run(async () => {
    const point = epoch
    const path = history.value
      ? base + '?limit=8' + (filter ? '&reference=' + encodeURIComponent(filter) : '')
      : base + '/lots?symbol=' + symbol.value + '&side=' + side.value
    const anchor = cursors[cursors.length - 1]
    const r = await request(path + (anchor ? '&before=' + encodeURIComponent(anchor) : ''))
    if (!current() || point !== epoch) return
    if (
      !Array.isArray(r.items) ||
      (history.value
        ? r.scope !== 'mine' ||
          r.owner !== owner ||
          !r.items.every((v) => check.receipt(v, owner)) ||
          !(r.next === null || /^[1-9]\d*$/.test(r.next))
        : !check.lots(r, owner, symbol.value, side.value))
    )
      throw Error('未能核对当前账户和仓位')
    rows.value = r.items
    next.value = r.next
    trail.value = cursors
  })
}
function reload() {
  if (!fresh()) return
  rows.value = []
  trail.value = []
  next.value = ''
  selected.value = []
  load([])
}
function mode(log) {
  if (!fresh()) return
  history.value = log
  quote.value = null
  receipt.value = null
  filter = ''
  lookup.value = ''
  custom.value = false
  reload()
  top()
}
function search() {
  if (!fresh()) return
  filter = lookup.value.trim()
  reload()
}
function change(s, d) {
  if (!fresh()) return
  symbol.value = s
  side.value = d
  release.value = false
  custom.value = false
  level.value = 0
  reload()
}
function choose(on) {
  custom.value = on
  selected.value = []
  error.value = ''
}
function setLevel(l) {
  level.value = l
  release.value = false
  error.value = ''
}
function select(r) {
  if (!fresh()) return
  error.value = ''
  if (!r.previous) {
    error.value = '旧仓位只支持单独调整保证金'
    top()
    return
  }
  custom.value = true
  if (selected.value.includes(r.contract)) selected.value = selected.value.filter((id) => id !== r.contract)
  else if (selected.value.length < 32) selected.value = [...selected.value, r.contract]
  else {
    error.value = '每批最多选择 32 笔'
    top()
  }
}
function tick() {
  seconds.value = Math.max(0, Math.ceil((expiry - Date.now()) / 1000))
}
function view(r) {
  if (fresh()) {
    receipt.value = r
    top()
  }
}
function back() {
  if (!fresh()) return
  const done = !!receipt.value
  receipt.value = null
  quote.value = null
  error.value = ''
  message.value = ''
  if (done && !history.value) mode(false)
  top()
}
function funds() {
  quote.value = null
  livePage('funds', { mode: 'transfer', to: 'futures', asset: 'USDT' })
}
function preview() {
  if (!fresh() || !level.value || pending.value || (custom.value && !selected.value.length)) return
  run(async () => {
    const start = Date.now(),
      input = spec(),
      from = epoch
    const q = await request(base + '/preview', 'POST', input)
    if (!current() || !visible.value || from !== epoch) return
    if (JSON.stringify(input) !== JSON.stringify(spec()) || !check.preview(q, owner, input))
      throw Error('金额、强平触发价或所选范围不一致，请重新试算')
    expiry = start + Math.min(q.terms.expiresMs, q.terms.markAt + 90000) - q.serverMs
    tick()
    quote.value = q
    top()
  })
}
function posted(item, id, expected) {
  if (!check.receipt(item, owner, expected) || item.id !== id) throw Error('请重新核对原批次')
  clear(id)
  receipt.value = item
  quote.value = null
  selected.value = []
  release.value = false
  level.value = 0
  custom.value = false
  top()
  refresh().catch(() => {})
}
async function resolve(id) {
  const r = await request(base + '/resolve', 'POST', { owner, id }, nonce(id))
  if (!current()) return
  if (r.id !== id || r.owner !== owner) throw Error('申请人与批次不符')
  if (r.status === 'posted') posted(r.item, id)
  else if (r.status === 'abandoned' && r.item === null) {
    clear(id)
    message.value = '原申请已终止，没有调整仓位。请刷新后重新试算。'
    if (!rows.value.length) await refresh()
  } else throw Error('尚未核对原申请')
}
function submit() {
  const q = quote.value
  if (!fresh() || !q?.stamp || Date.now() >= expiry) return
  run(async () => {
    restore()
    if (pending.value) {
      quote.value = null
      throw Error('请核对原申请')
    }
    if (!check.preview(q, owner, spec())) throw Error('调整范围或金额不一致，请重新试算')
    const id = q.terms.id
    uni.setStorageSync(slot, id)
    restore()
    if (pending.value !== id) throw Error('无法保存申请编号，本次未提交')
    quote.value = null
    top()
    try {
      const r = await request('/command', 'POST', leverageCommand(q), nonce(id))
      if (current()) posted(r, id, q.terms)
    } catch (e) {
      if (!current()) return
      if (e.status >= 400 && e.status < 500 && e.status !== 401 && e.status !== 428) {
        await resolve(id)
        if (!receipt.value) throw e
      } else throw Error('未收到完整回执，请先核对原申请')
    }
  })
}
watch(
  visible,
  (show) => {
    epoch++
    clearInterval(timer)
    if (!show) {
      quote.value = null
      return
    }
    if (!current()) return
    try {
      restore()
    } catch (e) {
      error.value = e.message
      return
    }
    timer = setInterval(tick, 500)
    if (!pending.value && !receipt.value && !busy.value) load(trail.value)
  },
  { immediate: true }
)
onScopeDispose(() => {
  active = false
  clearInterval(timer)
})
</script>
<style scoped>
.lv-batch {
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  line-height: 1.5;
  gap: 10px;
  padding-bottom: 16px;
}
.lv-batch .panel {
  border-radius: 7px;
  padding: 12px;
  min-width: 0;
}
.lv-segment,
.lv-levels,
.lv-actions,
.lv-totals,
.lv-search {
  display: grid;
  gap: 6px;
  grid-template-columns: repeat(2, minmax(0, 1fr));
}
.lv-segment {
  padding: 3px;
  background: #f4f5f6;
  border-radius: 6px;
}
.lv-batch button {
  font-size: 13px;
  line-height: 1.4;
  margin: 0;
}
.lv-segment button,
.lv-levels button {
  text-align: center;
  padding: 8px 2px;
  background: transparent;
  color: #626b77;
  border-radius: 5px;
  font-weight: 600;
}
.lv-segment .selected {
  background: white;
  color: #181a20;
  box-shadow: 0 1px 3px #1112;
}
.lv-settings,
.lv-receipt,
.lv-summary,
.lv-line {
  display: grid;
  gap: 8px;
}
.lv-settings,
.lv-receipt {
  width: 100%;
  text-align: left;
}
.lv-settings .h2 {
  font-size: 19px;
}
.lv-sides {
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.lv-levels {
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.lv-levels button {
  font-size: 15px;
  border: 1px solid #e4e7ea;
  color: #222b34;
}
.lv-levels .active {
  background: #fff8dd;
  border-color: #e8b516;
  color: #654d08;
}
.lv-release,
.lv-lot {
  text-align: left;
  background: white;
  width: 100%;
  padding: 0;
}
.lv-release {
  padding-top: 6px;
  display: flex;
  align-items: center;
  font-weight: 600;
}
.lv-check {
  display: inline-flex;
  vertical-align: middle;
  align-items: center;
  justify-content: center;
  margin-right: 6px;
  font-size: 12px;
  line-height: 1;
  width: 16px;
  height: 16px;
  border-radius: 4px;
  border: 1px solid #abb2bc;
}
.lv-check.on {
  color: #191c22;
  border-color: #f3c120;
  background: #fcd535;
}
.lv-choice {
  margin: 9px 0;
}
.lv-grid {
  display: grid;
  grid-template-columns: 1.28fr 1fr 1fr;
  gap: 5px;
  align-items: center;
  text-align: right;
}
.lv-grid > :first-child {
  text-align: left;
}
.lv-grid.muted {
  margin-top: 9px;
}
.lv-lot,
.lv-line,
.lv-skip {
  border-top: 1px solid #eef0f2;
  padding: 11px 0;
}
.lv-lot .row-between {
  margin-top: 5px;
}
.lv-line {
  gap: 4px;
}
.lv-line:last-child,
.lv-lot:last-child {
  padding-bottom: 1px;
}
.lv-actions {
  grid-template-columns: 1fr 2fr;
  position: sticky;
  bottom: 0;
  padding: 8px 0;
  background: white;
}
.lv-batch .btn {
  font-size: 14px;
  min-height: 42px;
  border-radius: 6px;
}
.lv-search {
  grid-template-columns: 1fr auto auto;
  gap: 9px;
  align-items: center;
}
.lv-lookup {
  font-size: 12px;
  background: #f4f5f6;
  height: 38px;
  padding: 0 8px;
  border-radius: 5px;
  min-width: 0;
}
.lv-totals {
  background: #f7f8fa;
  border-radius: 5px;
  padding: 10px;
}
.lv-totals .h3 {
  font-size: 17px;
}
.lv-batch .row-between {
  gap: 8px;
}
.lv-line .row-between > :last-child,
.lv-summary .row-between > :last-child {
  text-align: right;
}
.lv-receipt {
  border: 1px solid #eceef1;
  background: white;
}
@media (max-width: 350px) {
  .lv-batch .small,
  .lv-lot .lv-grid {
    font-size: 12px;
  }
  .lv-batch .panel {
    padding: 10px;
  }
  .lv-batch .tiny {
    font-size: 11px;
  }
  .lv-batch .row-between {
    gap: 5px;
  }
}
</style>
