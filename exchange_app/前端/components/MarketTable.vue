<template>
  <view class="panel market-panel">
    <view class="table-heading">
      <view class="section-head">
        <text class="h2">{{ full ? (source==='venue-perp'?'永续合约市场':'现货市场') : '市场行情' }}</text>
        <button v-if="!full" class="text-btn" @click="main('markets',{source})">
          全部行情
          <Icon name="right" :size="13" />
        </button>
        <view v-else class="searchbox mini-search">
          <Icon name="search" :size="15" />
          <input v-model="query" placeholder="搜索币种" />
        </view>
      </view>
      <view class="row-between filters">
        <view class="tabs">
          <button
            v-for="g in groups"
            :key="g"
            :class="['tab', { on: group === g }]"
            @click="setGroup(g)"
          >
            {{ g }}
          </button>
        </view>
        <picker v-if="full && !local" :range="units" @change="unit = units[$event.detail.value]">
          <view class="unit-pick">
            {{ unit }}
            <Icon name="down" :size="12" />
          </view>
        </picker>
      </view>
    </view>
    <view v-if="local" class="venue-update" role="status">
      <text>{{ venueError ? (venueBatch?'行情快照':'行情暂不可用') : venueBatch ? '撮合账本' : '正在读取' }}<template v-if="venueBatch"> · {{ clock(venueBatch.checkedAt) }}</template></text>
      <button v-if="venueError" class="text-btn" @click="retry">重试</button>
    </view>
    <view class="market-line column-label">
      <text>币种 / 交易对</text>
      <button class="head-sort" @click="flipPrice">
        最新价
        <Icon name="sort" :size="12" />
      </button>
      <button class="head-sort" @click="changeSort">
        24h 涨跌
        <Icon name="sort" :size="12" />
      </button>
      <text class="vol-col">24h 成交额</text>
      <text class="spark-col">7日走势</text>
      <text class="star-col"></text>
    </view>
    <view v-for="r in rows" :key="r.symbol" class="market-line data-line" @click="detail(r.symbol, source)">
      <view class="row gap8 pair">
        <Coin :code="r.base" :size="31" />
        <view class="pair-copy">
          <view class="inline gap4">
            <text class="symbol">{{ r.base }}</text>
            <text class="unit">/ {{ r.quote }}</text>
          </view>
          <text class="coin-name">{{ local ? (r.count==null ? '等待读取' : r.price==null ? '暂无成交' : r.count==='0' ? '24h 无成交' : r.count+' 笔成交') : (statusForQuote(r.symbol)==='live' ? coins[r.base]?.name : '行情快照') }}</text>
        </view>
      </view>
      <text class="cell-price numeric">{{ r.price==null ? '—' : price(r.price, r.quote) }}</text>
      <view class="align-r">
        <text :class="r.change==null?'muted':tone(r.change)+'-bg'">{{ r.change==null?'—':pct(r.change) }}</text>
      </view>
      <text class="vol-col numeric">{{ r.volume==null?'—':volume(r.volume) }}</text>
      <view class="spark-col table-spark">
        <Spark v-if="r.spark.some(Number.isFinite)"
          :values="r.spark"
          :color="trendUp(r.spark) ? '#10a778' : '#df5569'"
        />
      </view>
      <button
        class="star-col star-button"
        :aria-label="account.favorites.includes(r.symbol) ? '移出自选' : '加入自选'"
        @click.stop="toggleFavorite(r.symbol)"
      >
        <Icon
          name="star"
          :size="15"
          :color="account.favorites.includes(r.symbol) ? '#e4b228' : '#a3aab3'"
          :filled="account.favorites.includes(r.symbol)"
        />
      </button>
    </view>
    <Empty
      v-if="!rows.length"
      :title="group === '自选' ? '暂无匹配的自选交易对' : '未找到交易对'"
      note="可在行情详情页收藏币种，或更改筛选条件"
      icon="star"
    />
    <button v-if="!full && rows.length" class="table-more" @click="main('markets',{source})">
      查看全部交易对
      <Icon name="arrow" :size="15" />
    </button>
  </view>
</template>
<script setup>
import { ref, computed } from 'vue'
import Icon from './Icon.vue'
import Coin from './Coin.vue'
import Spark from './Spark.vue'
import Empty from './Empty.vue'
import { coins } from '../data/coins.js'
import { marketRows, statusForQuote } from '../services/market.js'
import { isVenueTicker, rankedMarkets } from '../utils/marketTickers.js'
import { useVenueTickers } from '../services/venueTickers.js'
import { account, toggleFavorite } from '../services/account.js'
import { price, pct, tone, volume, clock } from '../utils/format.js'
import { main, detail } from '../utils/navigation.js'
const props = defineProps({ full: Boolean, source:{type:String,default:'spot'}, initial: { type: String, default: '热门' } })
const groups = ['热门', '自选', '涨幅榜', '跌幅榜', '成交额'],
  units = ['USDT', 'USDC', 'BTC']
const group = ref(groups.includes(props.initial) ? props.initial : '热门'),
  unit = ref('USDT'),
  query = ref(''),
  sort = ref('')
const local = computed(()=>isVenueTicker(props.source))
const { rows: venueRows, batch: venueBatch, error: venueError, retry }=useVenueTickers(computed(()=>props.source))
function trendUp(points) {
  const values = points.filter(Number.isFinite)
  return values[values.length-1] >= values[0]
}
const rows = computed(() => {
  const all = local.value
    ? rankedMarkets(venueRows.value.filter(r=>group.value!=='自选'||account.value.favorites.includes(r.symbol)),sort.value || group.value)
    : marketRows({
    group: group.value,
    quote: !props.full && group.value === '自选' ? '' : unit.value,
    favorites: account.value.favorites,
    sort: sort.value
  })
  const q = query.value.toLowerCase().trim().replace(/[\s/]/g, '')
  const filtered = all.filter(
    (r) => !q || r.symbol.toLowerCase().includes(q) || coins[r.base]?.name.toLowerCase().includes(q)
  )
  return props.full ? filtered : filtered.slice(0, 7)
})
function flipPrice() {
  sort.value = sort.value === '价格↓' ? '价格↑' : '价格↓'
}
function changeSort() {
  sort.value = sort.value === '涨幅榜' ? '跌幅榜' : '涨幅榜'
}

function setGroup(value) {
  group.value = value
  sort.value = ''
}
</script>
<style scoped>
.venue-update { display:flex; align-items:center; gap:8px; padding:0 12px 5px; font-size:11px; color:var(--muted); }
.market-panel {
  overflow: hidden;
}
.table-heading {
  padding: 22px 22px 15px;
}
.market-line {
  display: grid;
  grid-template-columns:
    minmax(120px, 1.35fr) minmax(85px, 1fr) minmax(76px, 0.9fr) minmax(68px, 0.9fr)
    minmax(56px, 0.75fr) 24px;
  align-items: center;
  column-gap: 10px;
  text-align: right;
  padding: 0 21px;
}
.market-line > :first-child {
  text-align: left;
}
.pair, .pair-copy { min-width: 0; }
.pair-copy .inline, .cell-price, .vol-col, .head-sort { white-space: nowrap; }
.pair .coin, .pair .unit { flex: none; }
.pair .symbol, .coin-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.column-label {
  background: #f8f9fa;
  border-top: 1px solid #f0f1f3;
  border-bottom: 1px solid #f0f1f3;
  color: #808995;
  font-size: 11px;
  height: 33px;
}
.head-sort {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  justify-content: flex-end;
  font-size: inherit;
}
.data-line {
  min-height: 59px;
  border-bottom: 1px solid #eff0f2;
  cursor: pointer;
}
.data-line:hover {
  background: #fafbfc;
}
.symbol {
  font-size: 15px;
  font-weight: 680;
  letter-spacing: -0.15px;
}
.unit,
.coin-name {
  font-size: 11px;
  color: #848d98;
}
.coin-name {
  display: block;
  margin-top: 1px;
}
.cell-price {
  font-size: 15px;
  font-weight: 620;
}
.table-spark {
  justify-self: end;
  width: 80px;
  max-width: 100%;
  height: 27px;
}
.star-button {
  width: 100%;
  min-width: 0;
  height: 32px;
  text-align: right;
}
.vol-col {
  justify-self: end;
}
.table-more {
  display: flex;
  width: 100%;
  justify-content: center;
  align-items: center;
  gap: 7px;
  color: #697381;
  font-size: 12px;
  padding: 13px;
}
.mini-search {
  min-height: 31px;
  height: 31px;
  width: 152px;
  font-size: 12px;
}
.mini-search input {
  font-size: 12px;
}
.unit-pick {
  display: flex;
  align-items: center;
  gap: 4px;
  border-radius: 6px;
  border: 1px solid var(--line);
  font-size: 12px;
  padding: 5px 9px;
}
.filters {
  flex-wrap: wrap;
}
@media (min-width: 721px) and (max-width: 1110px) {
  .market-line {
    grid-template-columns:
      minmax(100px, 1.4fr) minmax(70px, 1fr) minmax(64px, 0.85fr) minmax(64px, 0.85fr)
      18px;
    padding: 0 15px;
    gap: 7px;
  }
  .spark-col {
    display: none;
  }
  .table-heading {
    padding: 17px 15px 13px;
  }
}
@media (max-width: 720px) {
  .venue-update { display:flex; align-items:center; gap:8px; padding:0 12px 5px; font-size:11px; color:var(--muted); }
.market-panel {
    border: none !important;
  }
  .table-heading {
    padding: 4px 0 10px;
  }
  .market-line {
    grid-template-columns: minmax(0, 1.25fr) minmax(0, 1fr) clamp(69px, 20vw, 86px);
    padding: 0;
    column-gap: 7px;
  }
  .market-line .vol-col,
  .market-line .spark-col,
  .market-line .star-col {
    display: none;
  }
  .column-label {
    background: white;
    height: 29px;
    border-top: 0;
  }
  .data-line {
    min-height: 51px;
  }
  .data-line .align-r > * {
    display: inline-block;
    min-width: 61px;
    text-align: center;
    font-variant-numeric: tabular-nums;
  }
  .mini-search {
    width: 133px;
  }
  .cell-price {
    font-size: 15px;
  }
  .table-heading .tab {
    font-size: 12px;
  }
  .table-more {
    margin-top: 4px;
  }
  .filters {
    gap: 4px;
  }
  .unit-pick {
    padding: 4px 6px;
  }
}
</style>
