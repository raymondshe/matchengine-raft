<template>
  <view class="small-exchange stack">
    <view v-if="pending" class="panel pad grid small-pending">
      <text class="strong">上次兑换结果待核对</text>
      <text class="small muted">核对已成交的回执，或终止尚未入账的原请求。请勿重复提交。</text>
      <button class="btn primary wide resolve-small" :disabled="busy" @click="resolve">核对原请求</button>
    </view>
    <view class="panel pad grid">
      <view class="tabs">
        <button
          v-for="w in ['spot', 'funding']"
          :key="w"
          class="tab small-wallet"
          :class="{ on: wallet === w }"
          :disabled="busy"
          @click="wallet = w"
        >
          {{ walletName(w) }}
        </button>
        <button class="text-btn small-refresh" @click="load" :disabled="busy || loading">刷新</button>
      </view>
      <view class="row-between"
        ><text class="label">兑换为</text><text class="tiny muted">统一到账至现货账户</text></view
      >
      <view class="target-list">
        <button
          v-for="coin in targets"
          :key="coin"
          class="target"
          :class="{ picked: target === coin }"
          :aria-pressed="target === coin"
          :disabled="busy"
          @click="target = coin"
        >
          <Coin :code="coin" :size="17" />{{ coin }}
        </button>
      </view>
      <view class="row-between">
        <text class="small muted">折合低于 · USDT</text>
        <view class="group"
          ><button
            v-for="n in ceilings"
            :key="n"
            :disabled="busy"
            class="chip small-cap"
            :class="{ active: ceiling === n }"
            :aria-pressed="ceiling === n"
            @click="ceiling = n"
          >
            {{ n }}
          </button></view
        >
      </view>
      <view class="small-pair xs">
        <button
          class="check-row all"
          :aria-pressed="all"
          :disabled="disabled || !available.length"
          @click="chooseAll"
        >
          <text class="mark" :class="{ yes: all }">{{ all ? '✓' : '' }}</text
          >全选 {{ chosen.length }}/{{ available.length }}
        </button>
        <text class="muted">可用余额 / 预计到账</text>
      </view>
      <view v-if="loading" class="empty muted">正在读取可用余额…</view>
      <template v-else-if="options">
        <button
          v-for="r in available"
          :key="r.asset"
          class="asset-row small-pair"
          :disabled="disabled"
          :aria-pressed="chosen.includes(r.asset)"
          @click="toggle(r.asset)"
        >
          <view class="check-row"
            ><text class="mark" :class="{ yes: chosen.includes(r.asset) }">{{
              chosen.includes(r.asset) ? '✓' : ''
            }}</text
            ><Coin :code="r.asset" :size="25" />
            <view class="left"
              ><text class="strong block">{{ r.asset }}</text
              ><text class="xs muted block">≈ {{ r.value }} USDT</text></view
            ></view
          >
          <view class="right"
            ><text class="strong block">{{ r.free }}</text
            ><text class="muted xs block">{{ r.estimate }} {{ target }}</text
            ><text v-if="r.held !== '0'" class="xs muted block">另冻结 {{ r.held }}</text></view
          >
        </button>
        <view v-if="!available.length" class="empty"
          ><text class="strong">暂无符合条件的余额</text>
          <text class="small muted block">可查看另一账户或调整上限。大额资产可使用普通闪兑。</text>
          <button class="text-btn" @click="livePage('convert')">去闪兑 ›</button>
        </view>
        <button v-if="excluded.length" class="text-btn xs unavailable" @click="expanded = !expanded">
          {{ expanded ? '收起' : '查看' }}不可兑换资产（{{ excluded.length }}）{{ expanded ? '⌃' : '⌄' }}
        </button>
        <template v-if="expanded">
          <view v-for="x in excluded" :key="x.asset" class="small-pair xs muted"
            ><text>{{ x.asset }} · {{ x.free }}</text
            ><text class="right">{{ x.reason }}</text></view
          >
        </template>
      </template>
      <view class="estimate">
        <view class="row-between"
          ><text class="small muted">预计到账</text><text class="xs muted">已扣除 2% 服务费</text></view
        >
        <view class="check-row"
          ><Coin :code="target" :size="22" /><text class="amount"
            >{{ sumSmall(selected, 'estimate') }} {{ target }}</text
          ></view
        >
      </view>
      <text class="small muted"
        >按单币总余额筛选，只兑可用部分。两个账户合计每小时可兑换一次。</text
      >
      <text v-if="cooldown" class="small cool">下次可兑换 {{ stamp(options.nextMs) }}</text>
      <text v-if="problem" class="small down" role="alert">{{ problem }}</text>
      <text v-if="note" class="small" role="status">{{ note }}</text>
      <button class="btn primary wide preview-small" :disabled="disabled || !chosen.length" @click="preview">
        {{ busy ? '核对中…' : chosen.length ? '获取报价 · ' + chosen.length + ' 种资产' : '请选择资产' }}
      </button>
    </view>
    <view class="panel pad grid small-history">
      <view class="row-between"
        ><text class="h3">兑换记录</text
        ><button v-if="reference" class="text-btn" @click="reference = ''">全部记录</button
        ><button v-else class="text-btn" @click="read">刷新记录</button></view
      >
      <view v-if="!reference" class="filters"
        ><button
          v-for="a in ['', ...targets]"
          :key="a"
          class="chip"
          :class="{ active: filter === a }"
          :aria-pressed="filter === a"
          :disabled="loading || reading || busy"
          @click="filter = a"
        >
          {{ a || '全部' }}
        </button></view
      >
      <text v-if="historyError" class="down small">{{ historyError }}</text>
      <text v-else-if="!items.length" class="muted small">{{ reading ? '正在读取…' : '暂无兑换记录' }}</text>
      <button v-for="r in items" :key="r.id" class="batch-row small-pair" :disabled="loading || busy" @click="receipt = r">
        <view class="left"
          ><text class="strong">{{ walletName(r.wallet) }} · {{ r.items.length }} 种资产</text
          ><text class="xs muted block">{{ stamp(r.atMs) }}</text></view
        >
        <view class="right"
          ><text class="up strong block">+{{ r.receive }} {{ r.target }}</text
          ><text class="muted xs">现货已到账 ›</text></view
        >
      </button>
      <view v-if="next || trail.length" class="row-between"
        ><button class="chip" :disabled="!trail.length || reading" @click="back">上一页</button
        ><button class="chip" :disabled="!next || reading" @click="forward">下一页</button></view
      >
    </view>
    <Sheet v-if="shown" :key="receipt ? receipt.id : 'preview'" :title="receipt ? '小额兑换回执' : '确认小额兑换'" @close="close">
      <view class="grid small-detail">
        <text class="small muted"
          >{{ shown.wallet==='spot'?'现货账户兑换':'资金账户 → 现货账户' }} · {{ receipt ? '已到账' : '预计到账' }}</text
        >
        <view class="check-row"
          ><Coin :code="shown.target" :size="25" /><text class="amount"
            >{{ shown.receive }} {{ shown.target }}</text
          ></view
        >
        <view v-for="r in shown.items" :key="r.asset" class="line">
          <view class="small-pair"
            ><text class="strong">{{ r.pay }} {{ r.asset }}</text
            ><text class="strong right">{{ r.receive }} {{ shown.target }}</text></view
          >
          <view class="small-pair muted xs"
            ><text>参考价 {{ r.fromPrice }} USDT</text
            ><text class="right">费用 {{ r.fee }} {{ shown.target }}</text></view
          >
          <button v-if="r.fill" class="text-btn xs fill-link" @click="livePage('convert', { order: r.fill })">
            查看成交与流水 · {{ r.fill.slice(-8) }} ›
          </button>
        </view>
        <view class="small-pair small"
          ><text class="muted">兑换前折合</text><text>{{ shown.gross }} {{ shown.target }}</text></view
        >
        <view class="small-pair small"
          ><text class="muted">服务费 · 2%</text><text>{{ shown.fee }} {{ shown.target }}</text></view
        >
        <text class="xs muted"
          >{{ shown.target }} 参考价 {{ shown.items[0].toPrice }} USDT · {{ stamp(shown.issuedMs) }}</text
        >
        <template v-if="receipt">
          <text class="xs muted" selectable>批次 {{ shown.id }}</text>
          <text class="xs muted">成交于 {{ stamp(shown.atMs) }} · 北京时间</text>
          <button class="btn primary wide small-transfer" @click="transfer">
            {{ ['BNB', 'USDT'].includes(shown.target) ? '划入合约账户' : '划入资金账户' }}
          </button>
          <view class="row-between">
            <button v-if="shown.target === 'BNB'" class="text-btn" @click="livePage('bnbFees')">
              BNB 手续费抵扣
            </button>
            <button v-else class="text-btn" @click="livePage('orders', { section: 'flows' })">
              查看资金流水
            </button>
            <button
              class="text-btn small-support"
              @click="contactReceipt({ type: 'convert_small', id: receipt.id })"
            >
              咨询这笔兑换
            </button>
          </view>
        </template>
        <template v-else>
          <text class="xs caution"
            >到账数量逐币向下取整至八位小数。余额、库存或价格保护条件不满足时，整批不成交。</text
          >
          <button
            v-if="seconds > 0"
            class="btn primary wide submit-small"
            :disabled="busy || frozen || !!pending"
            @click="submit"
          >
            {{ busy ? '提交中…' : '确认兑换 · ' + seconds + ' 秒' }}
          </button>
          <button v-else class="btn primary wide requote-small" :disabled="busy" @click="preview">
            重新获取报价
          </button>
          <button class="text-btn" :disabled="busy" @click="close">返回修改</button>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import Coin from '../Coin.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import {
  request,
  profile,
  token,
  refresh,
  command,
  rememberCommand,
  forgetCommand,
  livePage,
  contactReceipt,
  platformApiOrigin,
  walletName
} from '../../services/platform.js'
import { chartDate } from '../../utils/chartTime.js'
import {
  targets,
  ceilings,
  sumSmall,
  validOptions,
  validSmallQuote,
  validBatch,
  validSmallHistory,
  validPending,
  smallCommand
} from '../../utils/smallExchange.js'

const props = defineProps({ owner: String, reference: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const storage = 'exchange.small.v1.' + platformApiOrigin + '.' + owner
let live = true,
  version = 0,
  timer,
  until = 0,
  anchor = 0
const current = () => live && session === token.value && profile.value?.user?.id === owner
const wallet = ref('spot'),
  target = ref('BNB'),
  ceiling = ref(20),
  chosen = ref([]),
  expanded = ref(false)
const busy = ref(false),
  loading = ref(false),
  seconds = ref(0),
  now = ref(0),
  problem = ref(''),
  note = ref(''),
  locked = ref(false)
const options = shallowRef(null),
  review = shallowRef(null),
  receipt = shallowRef(null),
  pending = shallowRef(null)
const reference = ref(props.reference || ''),
  filter = ref('')
const config = computed(() => ({ wallet: wallet.value, target: target.value, ceiling: ceiling.value }))
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
const frozen = computed(() => !!profile.value?.user.frozen)
const available = computed(() => options.value?.items.filter((x) => !x.reason) || [])
const excluded = computed(() => options.value?.items.filter((x) => x.reason) || [])
const selected = computed(() => available.value.filter((r) => chosen.value.includes(r.asset)))
const all = computed(() => available.value.length > 0 && selected.value.length === available.value.length)
const cooldown = computed(() => options.value && options.value.nextMs > now.value)
const disabled = computed(
  () =>
    busy.value || loading.value || frozen.value || pending.value !== null || locked.value || !!cooldown.value
)
const shown = computed(() => receipt.value || review.value?.quote)
const scope = computed(() =>
  current() && visible.value
    ? '/convert/small/history?scope=mine' +
      (reference.value
        ? '&reference=' + encodeURIComponent(reference.value)
        : filter.value
          ? '&target=' + filter.value
          : '')
    : ''
)
const {
  items,
  next,
  trail,
  back,
  forward,
  read,
  busy: reading,
  error: historyError
} = useExitPages(scope, {
  token,
  request,
  validate: (p) => validSmallHistory(p, owner, reference.value, filter.value)
})
function chooseAll() {
  if (disabled.value) return
  chosen.value = all.value ? [] : available.value.map((r) => r.asset)
}
function toggle(coin) {
  if (disabled.value) return
  chosen.value = chosen.value.includes(coin)
    ? chosen.value.filter((x) => x !== coin)
    : [...chosen.value, coin]
}
function close() {
  if (busy.value) return
  receipt.value = review.value = null
}
function transfer() {
  const r = receipt.value
  livePage('funds', {
    mode: 'transfer',
    section: 'small',
    from: 'spot',
    to: ['BNB', 'USDT'].includes(r.target) ? 'futures' : 'funding',
    asset: r.target,
    order: r.id
  })
}
function tick() {
  seconds.value = Math.max(0, Math.ceil((until - Date.now()) / 1000))
  if (options.value) now.value = options.value.serverMs + Math.max(0, Date.now() - anchor)
}
function pulse() {
  clearInterval(timer)
  tick()
  if (!visible.value) return
  if (review.value || cooldown.value)
    timer = setInterval(
      () => {
        tick()
        if (!review.value && !cooldown.value) clearInterval(timer)
      },
      review.value ? 200 : 1000
    )
}
watch(review, pulse)
async function load() {
  const v = ++version
  options.value = null
  loading.value = false
  chosen.value = []
  expanded.value = false
  problem.value = ''
  if (!current() || !visible.value || frozen.value) return
  loading.value = true
  const params = config.value
  try {
    const data = await request(
      '/convert/small?wallet=' + params.wallet + '&target=' + params.target + '&ceiling=' + params.ceiling
    )
    if (!current() || !visible.value || v !== version) return
    if (!validOptions(data, owner, params)) throw Error('资产清单与当前筛选不符，请刷新')
    anchor = Date.now()
    options.value = data
    pulse()
  } catch (e) {
    if (current() && v === version) problem.value = e.message
  } finally {
    if (v === version) loading.value = false
  }
}
async function preview() {
  if (disabled.value || !current() || !chosen.value.length || !visible.value) return
  busy.value = true
  problem.value = note.value = ''
  review.value = null
  const selection = {
    ...config.value,
    items: selected.value.map(({ asset, free, held }) => ({ asset, free, held }))
  }
  const start = Date.now(),
    v = version
  try {
    const quote = await request('/convert/small/quote', 'POST', selection)
    if (!current() || !visible.value || v !== version) return
    if (!validSmallQuote(quote, owner, selection)) throw Error('报价与选中资产不一致，请刷新后重新选择')
    until = start + quote.expiresMs - quote.issuedMs
    tick()
    review.value = { selection, quote }
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
function stored() {
  const p = uni.getStorageSync(storage)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('待核对记录不完整，请先在兑换记录中核对到账情况')
  return p
}
function release(p) {
  if (uni.getStorageSync(storage)?.nonce === p.nonce) uni.removeStorageSync(storage)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
async function posted(p, r) {
  if (!current()) return
  if (!validBatch(r, owner, p.quote)) throw Error('回执与已确认的报价不一致，请核对原请求')
  release(p)
  review.value = null
  receipt.value = r
  reference.value = filter.value = ''
  await Promise.all([load(), read(), refresh(false).catch(() => {})])
}
async function submit() {
  if (disabled.value || !current() || !visible.value || !review.value || Date.now() >= until) return
  busy.value = true
  let p,
    sent = false
  try {
    const old = stored()
    if (old) {
      pending.value = old
      review.value = null
      return
    }
    const body = smallCommand(review.value.quote)
    p = { ...rememberCommand(body), owner, ...review.value, body }
    uni.setStorageSync(storage, p)
    if (stored()?.nonce !== p.nonce) throw Error('无法保存核对信息，未提交兑换')
    sent = true
    await posted(p, await command(body, p.nonce))
  } catch (e) {
    if (!current()) return
    review.value = null
    if (p && sent && (!e.status || e.commandNonce || e.status >= 500 || [401, 408, 409].includes(e.status)))
      pending.value = p
    else if (p) release(p)
    else locked.value = true
    problem.value = e.message
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const p = pending.value
  if (!p || !current() || busy.value) return
  busy.value = true
  problem.value = ''
  try {
    const r = await request('/convert/requests/abandon', 'POST', p.body, p.nonce)
    if (!current()) return
    if (r.owner !== owner || r.operation !== p.nonce) throw Error('原请求与账户不符')
    if (r.status === 'posted') await posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原请求未入账，已终止。可以重新选择。'
      await load()
    } else throw Error('兑换结果尚未确定，请继续核对')
  } catch (e) {
    if (current()) problem.value = e.message
  } finally {
    busy.value = false
  }
}
watch(
  [visible, config, frozen],
  () => {
    version++
    clearInterval(timer)
    review.value = null
    if (!visible.value || !current()) return
    if (!busy.value) {
      try {
        pending.value = stored()
        locked.value = false
      } catch (e) {
        problem.value = e.message
        locked.value = true
        return
      }
      load()
    }
  },
  { immediate: true }
)
onScopeDispose(() => {
  live = false
  version++
  clearInterval(timer)
})
</script>
<style scoped>
.small-exchange,
.small-detail {
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 12px;
}
.small-refresh {
  margin-left: auto;
}
.xs {
  font-size: 11px;
  line-height: 1.55;
}
.target-list,
.filters {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 5px;
}
.filters {
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.filters .chip {
  min-width: 0;
  min-height: 30px;
  padding: 4px 3px;
}
.group,
.check-row,
.target {
  display: flex;
  align-items: center;
  gap: 7px;
}
.target {
  justify-content: center;
  padding: 10px 1px;
  gap: 4px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: #f5f6f8;
  font-size: 12px;
  font-weight: 600;
}
.target.picked,
.chip.active {
  border-color: #e0ac00;
  background: #fff9e2;
  color: #322807;
}
.small-pair {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
  width: 100%;
  text-align: left;
}
.left,
.right {
  min-width: 0;
  line-height: 1.55;
}
.right {
  text-align: right;
}
.asset-row,
.batch-row,
.line {
  border-bottom: 1px solid #eef0f2;
  padding-bottom: 11px;
  font-size: 14px;
}
.asset-row .check-row {
  min-width: 0;
}
.mark {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  border: 1px solid #b8bfc9;
  border-radius: 4px;
  font-size: 12px;
  font-weight: 700;
  color: #191e25;
}
.mark.yes {
  background: #fcd535;
  border-color: #fcd535;
}
.estimate {
  border-radius: 7px;
  padding: 12px;
  background: #f7f8fa;
  display: grid;
  gap: 6px;
}
.amount {
  font-size: 22px;
  font-weight: 650;
  line-height: 1.35;
}
.empty {
  display: grid;
  gap: 5px;
  text-align: center;
  padding: 12px 0;
}
.small-history .chip.active,
.small-cap.active {
  box-shadow: inset 0 0 0 1px #efbc0e;
}
.small-detail .line {
  display: grid;
  gap: 4px;
}
.unavailable,
.fill-link {
  justify-self: start;
}
.caution,
.cool {
  background: #fff9e8;
  padding: 9px;
  border-radius: 6px;
  color: #72500e;
}
@media (max-width: 359px) {
  .target {
    font-size: 11px;
    gap: 2px;
  }
  .asset-row,
  .batch-row,
  .small-detail .line {
    font-size: 12px;
  }
  .group {
    gap: 4px;
  }
  .amount {
    font-size: 19px;
  }
  .xs {
    font-size: 10px;
  }
}
</style>
