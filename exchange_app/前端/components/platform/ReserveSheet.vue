<template>
  <Sheet v-if="order" title="委托回报" @close="order = ''"><OrderFills :order-id="order" /></Sheet>
  <Sheet v-else title="冻结明细" @close="emit('close')">
    <view class="reserves">
      <view class="pair">
        <view class="asset-title"
          ><Coin :code="pocket.asset" :size="23" /><text class="h3">{{ pocket.asset }}</text
          ><text>{{ walletName(pocket.wallet) }}</text></view
        >
        <button class="text-btn reload-locks" :disabled="busy" @click="read([])">刷新</button>
      </view>
      <text class="warning-text" v-if="error" role="alert">{{ error }}</text>
      <text v-else-if="!report" class="muted">正在核对业务占用…</text>
      <template v-else>
        <view class="reserve-stat">
          <view class="pair"
            ><text class="muted">钱包冻结</text
            ><text class="strong">{{ report.held }} {{ report.asset }}</text></view
          >
          <view class="pair"
            ><text class="muted">业务占用 · {{ report.count }} 笔</text
            ><text>{{ report.explained }} {{ report.asset }}</text></view
          >
        </view>
        <text v-if="report.explained !== report.held" class="alert"
          >冻结金额与业务明细不一致，请刷新或联系客服核对。</text
        >
        <text class="muted" v-else-if="report.count === 0">当前没有业务冻结。结算情况请查看资金流水。</text>
        <view class="pair tools">
          <text class="muted small">北京 {{ beijing(report.serverMs) }}</text>
          <button class="text-btn reserve-flows" @click="flows">核对流水 ›</button>
        </view>
        <view class="reserve-entry" v-for="r in report.items" :key="r.id">
          <view class="pair">
            <text class="strong">{{ reserveLabels[r.source] }}</text>
            <text class="amount">{{ r.amount }} {{ r.asset }}</text>
          </view>
          <view class="pair small muted">
            <text>{{ title(r) }}{{ beijing(r.created * 1000) }}</text>
            <button class="text-btn copy-id" @click="copy(r.reference)">{{ short(r.reference) }} ⧉</button>
          </view>
          <text class="desc">{{ hints[r.source] }}</text>
          <view class="pair actions">
            <button class="text-btn ask-reserve" @click="contactReceipt({ type: 'reserve', id: r.id })">
              咨询这笔冻结
            </button>
            <button class="chip reserve-origin" @click="open(r)">{{ origin[r.source] }} ›</button>
          </view>
        </view>
        <view v-if="trail.length || report.next" class="pair">
          <button class="chip prev-locks" :disabled="busy || !trail.length" @click="read(trail.slice(0, -1))">
            上一页
          </button>
          <text class="muted">第 {{ trail.length + 1 }} 页</text>
          <button
            class="chip next-locks"
            :disabled="busy || !report.next"
            @click="read([...trail, report.next])"
          >
            下一页
          </button>
        </view>
      </template>
    </view>
  </Sheet>
</template>
<script setup>
import { ref, shallowRef, watch, onScopeDispose } from 'vue'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
import OrderFills from '../chart/OrderFills.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { request, token, profile, contactReceipt, livePage, walletName } from '../../services/platform.js'
import { beijing } from '../../utils/tradeCooling.js'
import { hints, reserveLabels, validReserves } from '../../utils/portfolio.js'
const p = defineProps({ pocket: Object, owner: String })
const emit = defineEmits(['close', 'changed'])
const visible = useChartVisibility(),
  report = shallowRef(null),
  trail = ref([]),
  order = ref(''),
  busy = ref(false),
  error = ref('')
const origin = {
  order: '委托回报',
  condition: '条件单详情',
  proceeds: '组合委托',
  position: '持仓保护',
  convert: '闪兑计划',
  withdrawal: '提币记录',
  escrow: '查看订单',
  ad: '广告管理',
  launch:'奖励池记录',
  bond: 'U 商中心'
}
const title = (r) =>
  [r.symbol, { long: '多仓', short: '空仓', buy: '买入', sell: '卖出' }[r.side]]
    .filter(Boolean)
    .map((v) => v + ' · ')
    .join('')
const copy = (data) => uni.setClipboardData({ data })
const short = (r) => (r.length > 13 ? r.slice(0, 6) + '…' + r.slice(-4) : r)
const flows = () => livePage('orders', { section: 'flows', mode: p.pocket.wallet, symbol: p.pocket.asset })
function open(r) {
  const id = r.reference
  switch (r.source) {
    case 'order':
      order.value = id
      break
    case 'condition':
      livePage('orders', { section: 'conditions', order: id })
      break
    case 'proceeds':
      livePage('orders', { section: 'orderLists', order: id })
      break
    case 'position':
      livePage('guard', { order: id })
      break
    case 'convert':
      livePage('convert', { mode: 'plan', order: id })
      break
    case 'withdrawal':
      livePage('funds', { mode: 'withdraw', order: id, asset: r.asset })
      break
    case 'escrow':
      livePage('p2p', { mode: 'orders', order: id })
      break
    case 'ad':
    case 'launch':
      livePage('launch',{order:id})
      break
    case 'bond':
      livePage('p2p', { mode: 'merchant', order: id })
      break
  }
}
let generation = 0,
  timer
async function read(path, quiet = false) {
  clearTimeout(timer)
  if (!visible.value || !token.value || profile.value?.user?.id !== p.owner) return
  const version = ++generation,
    session = token.value
  const current = () =>
    generation === version && visible.value && token.value === session && profile.value?.user?.id === p.owner
  const b = p.pocket
  busy.value = true
  if (!quiet) {
    report.value = null
    error.value = ''
  }
  try {
    const url =
      '/wallets/reserves?wallet=' +
      encodeURIComponent(b.wallet) +
      '&asset=' +
      encodeURIComponent(b.asset) +
      '&limit=20' +
      (path.length ? '&before=' + encodeURIComponent(path.at(-1)) : '')
    const r = await request(url)
    if (!current()) return
    if (!validReserves(r, p.owner, b, path.length * 20)) throw Error('冻结记录与所选钱包不符，请刷新')
    if (b.held !== r.held && report.value?.held !== r.held) emit('changed')
    report.value = r
    trail.value = path
    error.value = ''
  } catch (e) {
    if (current()) {
      error.value = e.message || '暂时无法读取'
      report.value = null
    }
  } finally {
    if (current()) {
      busy.value = false
      if (report.value) timer = setTimeout(() => read(path, true), 10000)
    }
  }
}
watch(
  [visible, token, () => profile.value?.user?.id],
  () => {
    generation++
    clearTimeout(timer)
    report.value = null
    trail.value = []
    order.value = ''
    if (visible.value) read([])
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  generation++
  clearTimeout(timer)
})
defineExpose({
  goBack() {
    if (!order.value) return false
    order.value = ''
    return true
  }
})
</script>
<style scoped>
.reserves,
.reserve-stat,
.reserve-entry {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.reserve-stat {
  background: #f5f6f8;
  padding: 12px;
  border-radius: 7px;
}
.pair,
.asset-title {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.pair {
  justify-content: space-between;
}
.pair > text:last-child {
  text-align: right;
}
.pair .amount {
  font-weight: 650;
  font-size: 15px;
}
.reserve-entry {
  padding: 13px 0;
  border-top: 1px solid #edf0f4;
}
.reserve-entry .desc {
  font-size: 12px;
  color: #6c7584;
  line-height: 1.6;
}
.reserve-entry .small,
.tools {
  flex-wrap: wrap;
}
.reserves button {
  margin: 0;
  font-size: 13px;
}
.reserve-entry .copy-id {
  font-size: 12px;
  color: #656e7c;
}
.alert {
  color: #ad6100;
  line-height: 1.6;
}
</style>
