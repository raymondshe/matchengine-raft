<template>
  <view class="page trade-page">
    <view class="page-head">
      <view class="inline gap12">
        <text class="h1">{{ derivative ? 'U 本位合约' : '现货交易' }}</text>
        <text v-if="derivative" class="badge">永续</text>
      </view>
      <button
        class="text-btn"
        @click="derivative ? go('funds/index', { mode: 'transfer', to: 'futures' }) : go('orders/index')"
      >
        <Icon :name="derivative ? 'swap' : 'orders'" :size="15" />
        {{ derivative ? '划转保证金' : '订单' }}
      </button>
    </view>
    <view v-if="!derivative" class="tabs product-tabs">
      <text class="tab on">现货</text>
      <button class="tab" @click="go('margin/index')">杠杆</button>
      <button class="tab" @click="go('convert/index')">闪兑</button>
      <button class="tab" @click="go('p2p/index')">C2C</button>
    </view>
    <view class="pair-band">
      <button class="pair-select" @click="choose = true">
        <Coin :code="pair.base" :size="34" />
        <text>
          {{ pair.base }}
          <text class="slash">/</text>
          {{ pair.quote }}
        </text>
        <Icon name="down" :size="16" />
      </button>
      <view class="band-main">
        <text :class="['trade-price numeric', derivative ? '' : tone(pair.change)]">
          {{ price(last, pair.quote) }}
        </text>
        <text :class="['tiny', derivative ? 'muted' : tone(pair.change)]">
          {{ derivative ? '标记价格' : pct(pair.change) }}
        </text>
      </view>
      <template v-if="!derivative">
        <view
          v-for="m in [
            ['24h 最高', price(pair.high, pair.quote)],
            ['24h 最低', price(pair.low, pair.quote)],
            ['24h 成交额', volume(pair.volume) + ' ' + pair.quote]
          ]"
          :key="m[0]"
          class="band-stat"
        >
          <text class="label">{{ m[0] }}</text>
          <text class="numeric">{{ m[1] }}</text>
        </view>
      </template>
      <template v-else>
        <view class="band-stat">
          <text class="label">行情时间</text>
          <text class="numeric">{{ stamp(futures[symbol]?.at) }}</text>
        </view>
        <view class="band-stat">
          <text class="label">数据来源</text>
          <text>{{ futureStatus === 'live' ? '公开标记价格' : '历史标记价快照' }}</text>
        </view>
      </template>
      <button class="icon-btn pair-star" aria-label="切换自选" @click="toggleFavorite(symbol)">
        <Icon
          name="star"
          :filled="account.favorites.includes(symbol)"
          :color="account.favorites.includes(symbol) ? '#e4b228' : '#8c95a1'"
        />
      </button>
    </view>
    <view v-if="derivative" class="mobile-display tiny muted">
      标记价格{{ futureStatus === 'live' ? '更新' : '快照' }}于 {{ stamp(futures[symbol]?.at) }}
    </view>
    <button class="chart-toggle" @click="mobileChart = !mobileChart">
      <Icon name="candle" :size="15" />
      {{ mobileChart ? '收起 K 线' : '展开 K 线' }}
      <Icon name="down" :size="12" />
    </button>
    <view class="terminal">
      <view :class="['chart-area', { expanded: mobileChart }]">
        <ChartPanel :symbol="symbol" :unit="pair.quote" :derivative="derivative" />
      </view>
      <view class="depth-area">
        <OrderBook
          :symbol="symbol"
          :base="pair.base"
          :quote="pair.quote"
          :last="last"
          :change="derivative ? 0 : pair.change"
          :derivative="derivative"
          compact
          @price="form?.setPrice($event)"
        />
      </view>
      <view class="form-area">
        <TradeForm
          ref="form"
          :pair="pair"
          :last="last"
          :initial-side="initialSide"
          :derivative="derivative"
        />
      </view>
    </view>
    <view v-if="derivative" class="panel pad section-gap">
      <view class="section-head">
        <text class="h2">当前持仓 ({{ account.positions.length }})</text>
        <text class="small muted">逐仓 · 双向</text>
      </view>
      <view v-for="p in account.positions" :key="p.id" class="list-row">
        <view>
          <text :class="p.side === 'buy' ? 'up' : 'down'">
            {{ p.side === 'buy' ? '多' : '空' }} {{ p.leverage }}×
          </text>
          <text class="strong">{{ p.symbol }}</text>
          <text class="small muted block">
            开仓 {{ price(p.entry) }} · 保证金 {{ qty(p.margin) }} USDT
          </text>
        </view>
        <view class="align-r">
          <text :class="tone(pnl(p))">{{ signed(pnl(p)) }} USDT</text>
          <button class="chip" @click="closing = p">平仓</button>
        </view>
      </view>
      <Empty
        v-if="!account.positions.length"
        title="暂无合约持仓"
        note="模拟开仓后可查看保证金和未实现盈亏"
        icon="futures"
      />
    </view>
    <view class="section-gap"><OrderList :market="derivative ? 'futures' : 'spot'" compact /></view>
    <SearchSheet
      v-if="choose"
      only-pairs
      :allowed="derivative ? contractSymbols : undefined"
      @close="choose = false"
      @select="pick"
    />
    <Sheet v-if="closing" title="确认模拟平仓" @close="closing = null">
      <view class="list-row">
        <text>合约</text>
        <text class="strong">{{ closing.symbol }}</text>
      </view>
      <view class="list-row">
        <text>当前未实现盈亏</text>
        <text :class="tone(pnl(closing))">{{ signed(pnl(closing)) }} USDT</text>
      </view>
      <text class="form-tip block section-gap">
        按确认时的标记价格结算，扣除模拟平仓手续费后返还保证金。
      </text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="close">确认平仓</button>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch, onMounted, onBeforeUnmount } from 'vue'
import Coin from './Coin.vue'
import Icon from './Icon.vue'
import Sheet from './Sheet.vue'
import Empty from './Empty.vue'
import SearchSheet from './SearchSheet.vue'
import ChartPanel from './ChartPanel.vue'
import OrderBook from './OrderBook.vue'
import TradeForm from './TradeForm.vue'
import OrderList from './OrderList.vue'
import { quotes, futures, contractSymbols, futureStatus } from '../services/market.js'
import { account, action, toggleFavorite } from '../services/account.js'
import { watchContracts, unwatchContracts } from '../services/session.js'
import { closeFuture, positionPnl } from '../services/ledger.js'
import { price, pct, tone, volume, stamp, signed, qty } from '../utils/format.js'
import { go } from '../utils/navigation.js'
const props = defineProps({ derivative: Boolean, initialSymbol: String, initialSide: String })
const symbol = ref('BTCUSDT'),
  choose = ref(false),
  form = ref(null),
  closing = ref(null),
  busy = ref(false),
  mobileChart = ref(false)
watch(
  () => [props.initialSymbol, props.derivative],
  () => {
    const s = props.initialSymbol || 'BTCUSDT'
    symbol.value = quotes.value[s] && (!props.derivative || contractSymbols.includes(s)) ? s : 'BTCUSDT'
    mobileChart.value = false
  },
  { immediate: true }
)
onMounted(() => {
  if (props.derivative) watchContracts()
})
onBeforeUnmount(() => {
  if (props.derivative) unwatchContracts()
})
const pair = computed(() => quotes.value[symbol.value])
const last = computed(() => (props.derivative ? futures.value[symbol.value].price : pair.value.price))
function pick(s) {
  symbol.value = s
  choose.value = false
}
function pnl(p) {
  return positionPnl(p, futures.value[p.symbol]?.price || p.entry)
}
async function close() {
  if (busy.value || !closing.value) return
  busy.value = true
  const p = closing.value
  if (await action((b) => closeFuture(b, p.id, futures.value[p.symbol].price), '仓位已结算'))
    closing.value = null
  busy.value = false
}
</script>
<style scoped>
.product-tabs {
  margin: -6px 0 12px;
}
.pair-band {
  display: flex;
  align-items: center;
  gap: clamp(16px, 3vw, 55px);
  padding: 14px 0 21px;
  border-top: 1px solid var(--line);
}
.pair-select {
  display: flex;
  align-items: center;
  gap: 9px;
  font-size: 23px;
  font-weight: 700;
}
.slash {
  color: #a3aab3;
  font-weight: 450;
}
.band-main,
.band-stat {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.band-main .trade-price {
  font-size: 23px;
  line-height: 1.15;
  font-weight: 650;
}
.band-stat .numeric {
  font-size: 13px;
  font-weight: 550;
}
.pair-star {
  margin-left: auto;
}
.terminal {
  display: grid;
  grid-template-columns: minmax(0, 1.7fr) minmax(185px, 0.72fr) minmax(222px, 0.83fr);
  align-items: start;
  gap: 13px;
}
.terminal > view {
  min-width: 0;
}
.chart-toggle {
  display: none;
}
.list-row .chip {
  margin-left: 10px;
}
@media (min-width: 721px) and (max-width: 1050px) {
  .terminal {
    grid-template-columns: minmax(0, 1.3fr) minmax(154px, 0.64fr) minmax(193px, 0.72fr);
    gap: 8px;
  }
  .pair-band {
    gap: 20px;
  }
}
@media (max-width: 720px) {
  .pair-band {
    gap: 9px;
    flex-wrap: wrap;
    padding: 9px 0;
    border: 0;
  }
  .pair-select {
    font-size: 20px;
    gap: 6px;
  }
  .pair-select .coin {
    width: 27px !important;
    height: 27px !important;
  }
  .band-main {
    margin-left: auto;
    text-align: right;
  }
  .band-main .trade-price {
    font-size: 19px;
  }
  .band-stat,
  .pair-star {
    display: none;
  }
  .terminal {
    display: grid;
    grid-template-columns: minmax(0, 1.16fr) minmax(0, 1fr);
    gap: 8px;
  }
  .chart-area {
    display: none;
  }
  .chart-area.expanded {
    display: block;
    grid-column: 1/-1;
    grid-row: 1;
  }
  .form-area {
    grid-column: 1;
    grid-row: 2;
  }
  .depth-area {
    grid-column: 2;
    grid-row: 2;
  }
  .chart-toggle {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    color: #697480;
    padding: 6px 0;
  }
  .trade-page {
    padding-left: 10px;
    padding-right: 10px;
  }
  .trade-page > .page-head {
    margin-bottom: 4px;
  }
}
</style>
