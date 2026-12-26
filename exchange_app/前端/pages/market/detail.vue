<template>
  <AppShell active="markets" secondary="行情详情" :back-action="returnFromMarket">
    <view class="page">
      <button class="crumb" @click="returnFromMarket">
        <Icon name="left" :size="13" />
        返回行情
      </button>
      <view v-if="!pair" class="panel pad" role="status">该交易对暂未开放。</view>
      <template v-else>
      <view class="pair-header">
        <button class="pair-title" @click="choose = true">
          <Coin :code="pair.base" :size="36" />
          <view>
            <text class="h2">{{ pair.base }} / {{ pair.quote }}</text>
            <text class="small muted">{{ coins[pair.base]?.name || pair.base }} · {{ marketName(source) }}</text>
          </view>
          <Icon name="down" :size="16" />
        </button>
        <view class="inline gap6">
          <button class="icon-btn" aria-label="价格提醒" @click="alerts = true">
            <Icon name="bell" :size="18" />
          </button>
          <button class="btn outline" @click="toggleFavorite(symbol)">
            <Icon name="star" :size="16" :filled="fav" :color="fav ? '#d5a51e' : '#757e8a'" />
            {{ fav ? '已自选' : '加入自选' }}
          </button>
        </view>
      </view>
      <view class="quote-top">
        <view class="headline-price">
          <text :class="['metric numeric', pair.change==null?'':tone(pair.change)]">{{ pair.price==null ? '—' : price(pair.price, pair.quote) }}</text>
          <text v-if="pair.change!=null" :class="tone(pair.change) + '-bg'">{{ pct(pair.change) }}</text>
          <text v-else class="tiny muted">{{ venueError && !venueBatch?'行情暂不可用':!venueBatch && local?'正在读取':pair.price==null?'暂无成交':'24h 无成交' }}</text>
        </view>
        <view class="stats">
          <view v-for="item in stats" :key="item[0]">
            <text class="label">{{ item[0] }}</text>
            <text class="strong numeric block">{{ item[1] }}</text>
          </view>
        </view>
      </view>
      <button v-if="local && pair.lastTrade" class="last-trade-link" @click="locateLast">
        最近成交 #{{ pair.lastTrade.seq }} · {{ chartDate(pair.lastTrade.atMs,'Asia/Shanghai',pair.lastTrade.precision==='ms'?'HH:mm:ss.SSS':'HH:mm:ss') }} 北京时间 ›
      </button>
      <ChartPanel :key="source+symbol+seekVersion" :symbol="symbol" :unit="pair.quote" :venue="chartVenue"
        :initial-feed="source" :initial-reference="tradePoint" :price-account="tradeAccount"
        :owner="profile?.user?.id" @chart-price="fromChart" />
      <view class="detail-actions">
        <button class="detail-action-link" @click="drawer='book'"><Icon name="sliders" :size="15"/>盘口</button>
        <button class="detail-action-link" @click="drawer='info'">资料</button>
        <template v-if="!liveMode || tradeAccount">
          <button class="btn buy" @click="trade('buy')">{{ source==='venue-perp'?'开多':'买入' }} {{ pair.base }}</button>
          <button class="btn sell" @click="trade('sell')">{{ source==='venue-perp'?'开空':'卖出' }} {{ pair.base }}</button>
        </template>
        <text v-else class="small muted detail-unavailable">尚未开放本站现货交易</text>
      </view>
      <Sheet v-if="drawer==='book'" :title="marketName(source)+' · '+pair.base+'/'+pair.quote" @close="drawer=''">
        <TradingBook v-if="local" :base="pair.base" :venue="chartVenue" />
        <OrderBook v-else :symbol="symbol" :base="pair.base" :quote="pair.quote" :last="pair.price" :change="pair.change" />
      </Sheet>
      <Sheet v-if="drawer==='info'" title="行情资料" @close="drawer=''">
        <view class="list-row"><text>交易对</text><text>{{ pair.base }} / {{ pair.quote }}</text></view>
        <view class="list-row"><text>来源</text><text>{{ marketName(source) }}</text></view>
        <template v-if="local">
          <view v-if="venueBatch" class="list-row"><text>行情核对</text><text>{{ stamp(venueBatch.checkedAt) }}</text></view>
          <view v-if="pair.count!==null" class="list-row"><text>24h 成交</text><text>{{ pair.count }} 笔 · {{ pair.baseVolumeText }} {{ pair.base }}</text></view>
          <view v-if="pair.lastTrade" class="list-row"><text>最近成交</text><button class="text-btn" @click="locateLast">#{{ pair.lastTrade.seq }} · 查看 K 线</button></view>
          <button v-if="venueError" class="text-btn" @click="retry">{{ venueError }} · 重试</button>
        </template>
        <template v-else>
          <view class="list-row"><text>行情时间</text><text>{{ stamp(pair.at) }}</text></view>
          <FeedStatus :symbol="symbol" />
        </template>
      </Sheet>
      <PriceAlerts v-if="alerts" :pair="pair" :source="source" @close="alerts = false" />
      <SearchSheet v-if="choose" :pairs="local?venueRows:undefined" only-pairs @close="choose = false" @select="pick" />
      </template>
    </view>
  </AppShell>
</template>
<script setup>
import { ref, computed } from 'vue'
import Sheet from '../../components/Sheet.vue'
import { onBackPress } from '@dcloudio/uni-app'
import { provideChartBack } from '../../components/chart/navigation.js'
import AppShell from '../../components/AppShell.vue'
import Icon from '../../components/Icon.vue'
import Coin from '../../components/Coin.vue'
import ChartPanel from '../../components/ChartPanel.vue'
import OrderBook from '../../components/OrderBook.vue'
import FeedStatus from '../../components/FeedStatus.vue'
import PriceAlerts from '../../components/PriceAlerts.vue'
import SearchSheet from '../../components/SearchSheet.vue'
import { quotes } from '../../services/market.js'
import { account, toggleFavorite } from '../../services/account.js'
import { coins } from '../../data/coins.js'
import { price, pct, tone, volume, stamp } from '../../utils/format.js'
import { marketName,isVenueTicker,venuePairs } from '../../utils/marketTickers.js'
import { useVenueTickers } from '../../services/venueTickers.js'
import { executionOrigin } from '../../utils/orderTicket.js'
import { chartDate } from '../../utils/chartTime.js'
import TradingBook from '../../components/platform/TradingBook.vue'
import { main, back, queryPath, usePageQuery } from '../../utils/navigation.js'
import { liveMode, venueSymbols, profile, stageChartDraft } from '../../services/platform.js'
const pageVisible = ref(true)
const dismissChart = provideChartBack(pageVisible)
onBackPress(e=>{
  if(dismissChart(e))return true
  if(e.from==='backbutton' && drawer.value){drawer.value='';return true}
  return false
})
const symbol = ref('BTCUSDT'), source = ref('spot'), choose = ref(false), alerts = ref(false)
const seekVersion = ref(0), tradePoint = ref(null), drawer = ref('')
const local = computed(()=>isVenueTicker(source.value))
const {rows:venueRows, batch:venueBatch, error:venueError, retry}=useVenueTickers(source,pageVisible)
usePageQuery('market/detail', (o={})=>{
  const market=liveMode.value && isVenueTicker(o.source) ? o.source : 'spot'
  const next=typeof o.symbol==='string' ? o.symbol : 'BTCUSDT'
  if(next!==symbol.value || market!==source.value){tradePoint.value=null;seekVersion.value=0;choose.value=false;alerts.value=false;drawer.value=''}
  source.value=market;symbol.value=next
})
const pair=computed(()=>local.value ? venueRows.value.find(r=>r.symbol===symbol.value) : quotes.value[symbol.value])
const fav=computed(()=>account.value.favorites.includes(symbol.value))
const spotAllowed=computed(()=>pair.value?.quote==='USDT' && venueSymbols.spot.includes(pair.value.base))
const chartVenue=computed(()=>source.value==='venue-perp' ? 'perp' : liveMode.value && spotAllowed.value ? 'spot' : '')
const tradeAccount=computed(()=>chartVenue.value==='perp' ? 'futures' : chartVenue.value==='spot' ? 'spot' : '')
const stats=computed(()=>{
  const row=pair.value
  if (!row) return []
  return [['24h 最高',row.high==null?'—':price(row.high,row.quote)],['24h 最低',row.low==null?'—':price(row.low,row.quote)],
    ['24h 成交额',row.volume==null?'—':volume(row.volume)+' '+row.quote]]
})
function locateLast() {
  const row=pair.value
  if(!row?.lastTrade || !local.value)return
  const point=executionOrigin({...row.lastTrade,price:row.priceText},row.symbol,source.value,'1m')
  if(point){drawer.value='';tradePoint.value=point;seekVersion.value++}
}
function fromChart(q) {
  if(!liveMode.value || !tradeAccount.value || q.account!==tradeAccount.value || q.venue!==chartVenue.value ||
    q.origin.symbol!==symbol.value || !['buy','sell'].includes(q.side)) return
  const draft=stageChartDraft(q)
  if(draft)main(tradeAccount.value==='futures'?'futures':'trade',{symbol:symbol.value,side:q.side,draft})
}
function pick(s) {
  choose.value=false
  if(s===symbol.value || (local.value && !venuePairs(source.value).includes(s)))return
  uni.redirectTo({url:queryPath('market/detail',{symbol:s,source:source.value}),animationType:'none'})
}
function returnFromMarket() {
  if(getCurrentPages().length > 1) back()
  else main('markets', { source:source.value })
}
function trade(side) { main(tradeAccount.value==='futures'?'futures':'trade',{symbol:symbol.value,side}) }
</script>
<style scoped>
.detail-actions { display:flex; align-items:center; gap:8px; margin:8px 0; }
.detail-actions .btn {flex:1; min-width:0; min-height:38px; font-size:14px;}
.detail-action-link {display:flex; align-items:center; gap:4px; flex:none; min-height:38px; padding:0 6px; color:#4b5560; background:#fff; font-size:13px;}
.detail-unavailable {margin-left:auto;}
.last-trade-link { margin:0 0 5px; padding:3px 0; text-align:left; background:#fff; color:#765b19; font-size:12px; line-height:1.5; }
.pair-header,
.pair-title,
.quote-top,
.stats,
.headline-price {
  display: flex;
  align-items: center;
  gap: 13px;
}
.pair-header,
.quote-top {
  justify-content: space-between;
}
.pair-title {
  text-align: left;
}
.quote-top {
  margin: 21px 0;
}
.stats {
  gap: 25px;
  flex-wrap: wrap;
}
@media (max-width: 720px) {
  .crumb { display: none; }
  .quote-top {
    align-items: flex-start;
    flex-direction: column;
    gap: 6px;
    margin: 10px 0;
  }
  .stats {
    gap: 15px;
  }
  .stats .label {
    font-size: 10px;
  }
  .stats .strong {
    font-size: 12px;
  }
  .trade-actions {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 52;
    background: white;
    border-top: 1px solid var(--line);
    padding: 9px var(--mobile-inset) calc(9px + env(safe-area-inset-bottom, 0px));
    padding-left: max(var(--mobile-inset), env(safe-area-inset-left, 0px));
    padding-right: max(var(--mobile-inset), env(safe-area-inset-right, 0px));
  }
  .pair-header .btn {
    padding: 4px 9px;
    min-height: 30px;
    font-size: 11px;
  }
}
</style>
