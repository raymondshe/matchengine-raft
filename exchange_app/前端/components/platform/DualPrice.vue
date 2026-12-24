<template>
  <view class="dual-entry">
    <button class="text-btn dual-open" @click="open">
      <text>{{ at ? '核对当时的双源报价' : '双源计价 · Bitget / MEXC' }}</text>
      <text class="dual-badge">{{ at ? '采样凭证' : status ? dualStatus(status) : '查看报价' }} ›</text>
    </button>
    <Sheet v-if="opened" :title="symbol + ' 永续 · 双源计价'" @close="close">
      <view class="stack dual-proof">
        <view class="dual-line small">
          <text class="muted">{{ at ? '原始采样 · 北京时间' : '已采纳报价 · 北京时间' }}</text>
          <button class="text-btn small dual-refresh" :disabled="busy" @click="read([])">
            {{ at ? '重新核对' : '刷新最新' }}
          </button>
        </view>
        <text v-if="error" class="small down" role="alert">{{ error }}</text>
        <text v-else-if="busy" class="muted small" role="status">正在核对两家原始报价…</text>
        <template v-if="page && !busy && !error">
          <text class="small muted" v-if="!at && page.feed.status !== 'ok'"
            >{{ dualStatus(page.feed.status) }}。{{
              picked ? '以下为此前已采纳的报价。' : '暂未发布有效报价。'
            }}</text
          >
          <text class="small muted" v-if="!picked">暂无可查记录</text>
          <template v-else>
            <view class="price-tile">
              <view class="dual-line">
                <text class="small strong">{{ time(picked.atMs) }}</text>
                <text class="tiny muted">USDT</text>
              </view>
              <view class="dual-prices">
                <view
                  ><text class="tiny muted block">合约标记价</text
                  ><text class="numeric h2">{{ picked.mark }}</text></view
                >
                <view
                  ><text class="tiny muted block">永续指数价</text
                  ><text class="numeric h2">{{ picked.index }}</text></view
                >
              </view>
              <view class="dual-line tiny muted">
                <text>两源时间差 {{ skew }} ms</text><text>收到 {{ time(picked.receivedMs).slice(11) }}</text>
              </view>
            </view>
            <view class="dual-data">
              <view v-for="k in ['bitget', 'mexc']" :key="k" class="source-block">
                <view class="dual-line"
                  ><text class="strong">{{ k === 'bitget' ? 'Bitget' : 'MEXC' }}</text>
                  <text class="tiny muted">{{ time(picked[k].atMs) }}</text></view
                >
                <view class="dual-line small"
                  ><text class="muted">标记价</text
                  ><text selectable class="numeric">{{ picked[k].mark }}</text></view
                >
                <view class="dual-line small"
                  ><text class="muted">指数价</text
                  ><text selectable class="numeric">{{ picked[k].index }}</text></view
                >
              </view>
              <view class="dual-line small"
                ><text>标记价偏差</text><text>{{ ppmText(picked.markPpm) }}</text></view
              >
              <view class="dual-line small"
                ><text>指数价偏差</text><text>{{ ppmText(picked.indexPpm) }}</text></view
              >
            </view>
          </template>
          <button class="text-btn dual-rules" @click="rules = !rules">
            查看计价与失效规则 {{ rules ? '−' : '+' }}
          </button>
          <view v-if="rules" class="fine-print small muted">
            <text
              >分别取两家的标记价和指数价，先四舍五入至 8
              位小数，再等权取平均并四舍五入。采样时间取两者较晚值。偏差以较低报价为基数，向上取到
              0.0001%。</text
            >
            <text
              >新报价需同时满足两源各自不超过 15 秒、相差不超过 5 秒、同类价格偏差不超过
              0.5%，且每家标记价和指数价偏差不超过 2%。</text
            >
            <text
              >单方缺报或超限时不采用新价格。最后一笔采样从报价时间算最多有效 90
              秒。过期后，开仓和依赖标记价的风控会等待有效行情。本站撮合价以实际成交为准。</text
            >
          </view>
          <template v-if="!at && page.items.length">
            <view class="dual-labels small muted"
              ><text>采样时间</text><text>标记价</text><text>指数价</text></view
            >
            <button
              v-for="v in page.items"
              :key="v.atMs"
              class="dual-item numeric"
              :class="{ selected: picked === v }"
              @click="select(v)"
            >
              <text>{{ time(v.atMs).slice(5, 19) }}</text
              ><text>{{ v.mark }}</text
              ><text>{{ v.index }}</text>
            </button>
            <view class="dual-line small">
              <button
                class="text-btn small dual-prev"
                :disabled="!trail.length"
                @click="read(trail.slice(0, -1))"
              >
                上一页
              </button>
              <text>第 {{ trail.length + 1 }} 页</text>
              <button
                class="text-btn small dual-next"
                :disabled="!page.next"
                @click="read([...trail, page.next])"
              >
                下一页
              </button>
            </view>
          </template>
        </template>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, onScopeDispose, watch, getCurrentInstance } from 'vue'
import Decimal from 'decimal.js'
import { proofReader, dualStatus, ppmText } from '../../../shared/security/dual-reference.js'
import { chartDate } from '../../utils/chart.js'
import { request } from '../../services/platform.js'
import Sheet from '../Sheet.vue'
const p = defineProps({ symbol: String, at: Number, mark: String, index: String, status: String })
const valid = proofReader(Decimal)
const opened = ref(false),
  error = ref(''),
  busy = ref(false),
  rules = ref(false),
  trail = ref([])
const page = shallowRef(null),
  picked = shallowRef(null)
const skew = computed(() => Math.abs(picked.value.bitget.atMs - picked.value.mexc.atMs))
const time = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS')
let version = 0
function close() {
  version++
  opened.value = busy.value = rules.value = false
  picked.value = page.value = null
}
const vm = getCurrentInstance()
function select(row) {
  picked.value = row
  // #ifdef H5
  vm?.proxy?.$el?.querySelector?.('.sheet-content')?.scrollTo?.({ top: 0, behavior: 'smooth' })
  // #endif
}
async function read(path) {
  const v = ++version
  const q = {
    symbol: p.symbol,
    limit: 8,
    before: path[path.length - 1],
    at: p.at,
    mark: p.mark,
    index: p.index
  }
  busy.value = true
  error.value = ''
  try {
    const data = await request(
      '/market/references?symbol=' +
        q.symbol +
        '&limit=8' +
        (q.at ? '&at=' + q.at : q.before ? '&before=' + q.before : '')
    )
    if (v !== version) return
    if (!valid(data, q)) throw Error('当前合约的原始报价与采样凭证不一致')
    page.value = data
    trail.value = path
    picked.value = data.items[0]
  } catch (e) {
    if (v === version) error.value = e.message || '读取采样失败，请重试'
  } finally {
    if (v === version) busy.value = false
  }
}
function open() {
  opened.value = true
  read([])
}
watch(() => [p.symbol, p.at], close)
onScopeDispose(close)
</script>
<style scoped>
.dual-entry {
  margin: 4px 0;
  min-width: 0;
}
.dual-open,
.dual-line {
  display: flex;
  gap: 8px;
  justify-content: space-between;
  align-items: center;
  width: 100%;
  text-align: left;
}
.dual-open {
  font-size: 12px;
  padding: 3px 0;
  line-height: 1.5;
  flex-wrap: wrap;
}
.dual-badge {
  color: #876322;
  font-weight: 600;
}
.dual-proof {
  font-variant-numeric: tabular-nums;
  gap: 10px;
  color: #1e2329;
  min-width: 0;
}
.dual-line > text:first-child {
  flex-shrink: 0;
}
.dual-line > text:last-child {
  text-align: right;
  min-width: 0;
  overflow-wrap: anywhere;
}
.price-tile,
.fine-print {
  background: #f5f6f8;
  border-radius: 7px;
  padding: 12px;
  display: grid;
  gap: 10px;
}
.dual-prices {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
  overflow-wrap: anywhere;
}
.dual-prices > view:last-child {
  text-align: right;
}
.dual-prices .h2 {
  font-size: 18px;
}
.dual-data {
  display: grid;
  min-width: 0;
  gap: 8px;
}
.source-block {
  border-bottom: 1px solid #eceef1;
  display: grid;
  gap: 6px;
  padding: 2px 0 10px;
  min-width: 0;
}
.dual-rules {
  align-self: flex-start;
  font-size: 13px;
}
.fine-print {
  line-height: 1.55;
}
.dual-labels, .dual-item {
  box-sizing: border-box;
  display: grid;
  width: 100%;
  grid-template-columns: 1.35fr 1fr 1fr;
  gap: 4px;
  align-items: center;
  background: white;
  color: #303846;
  border-radius: 5px;
  font-size: 12px;
  line-height: 1.35;
  padding: 9px 4px;
  text-align: right;
  overflow-wrap: anywhere;
  margin: -4px 0;
}
.dual-labels { color: #767e8d; margin: 0; padding: 3px 4px; }
.dual-labels > text:first-child, .dual-item > text:first-child { text-align: left; }
.dual-item.selected {
  background: #fff6dc;
  font-weight: 600;
}
@media (max-width: 360px) {
  .dual-item {
    font-size: 11px;
  }
  .dual-line {
    font-size: 12px;
  }
  .price-tile .tiny {
    font-size: 10px;
  }
}
</style>
