<template>
  <AppShell :active="tab" @tab="changeTab">
    <LiveHome v-if="liveMode && tab === 'home'" />
    <HomePanel v-else-if="tab === 'home'" />
    <view v-else-if="tab === 'markets'" class="page">
      <view class="page-head">
        <text class="h1">行情</text>
        <FeedStatus v-if="marketSource==='spot'" with-time />
      </view>
      <view v-if="liveMode" class="market-sources">
        <button v-for="[id,label] in marketSources" :key="id" :class="{on:marketSource===id}"
          :aria-pressed="marketSource===id" @click="marketSource=id">{{ label }}</button>
      </view>
      <TickerCards v-if="marketSource==='spot'" />
      <view class="section-gap"><MarketTable full :initial="group" :source="marketSource" /></view>
    </view>
    <view v-else-if="liveMode" class="page">
      <view class="page-head">
        <text class="h1">
          {{ tab === 'assets' ? '我的资产' : tab === 'futures' ? '合约交易' : '现货交易' }}
        </text>
        <button class="text-btn" @click="contact()">联系客服</button>
      </view>
      <view v-if="!token" class="stack">
        <template v-if="tab !== 'assets'">
          <view v-if="!guestSupported" class="panel pad">
            <text class="small block">{{ symbol }} 尚未开放该站内市场</text>
            <button class="chip" @click="symbol=guestSymbols[0]+'USDT'">切换至 {{ guestSymbols[0] }}/USDT</button>
          </view>
          <view v-else class="guest-pair">
            <Coin :code="guestBase" :size="25" />
            <picker
              v-if="guestSymbols.length > 1"
              :range="guestSymbols"
              :value="guestSymbols.indexOf(guestBase)"
              @change="symbol = guestSymbols[$event.detail.value] + 'USDT'"
            >
              <view class="inline gap6">
                <text class="h3">{{ guestBase }} / USDT</text>
                <Icon name="down" :size="13" />
              </view>
            </picker>
            <text v-else class="h3">{{ guestBase }} / USDT</text>
          </view>
          <DualPrice v-if="guestSupported && guestVenue==='perp' && perpetualSource===dualSource" :symbol="guestBase" />
          <text v-else-if="guestSupported && guestVenue==='perp' && perpetualSource==='bitget-usdt-futures'" class="tiny muted block">隔离联调 · Bitget 永续行情</text>
          <ChartPanel v-if="guestSupported" :key="guestVenue" :symbol="guestBase + 'USDT'" :venue="guestVenue" />
          <view class="guest-market-actions">
            <button v-if="guestSupported" class="chip" :aria-expanded="guestPanel==='book'" @click="toggleGuestPanel('book')">盘口</button>
            <button v-if="guestSupported && guestVenue==='perp'" class="chip" :aria-expanded="guestPanel==='funding'" @click="toggleGuestPanel('funding')">资金费率</button>
            <button class="btn primary guest-login" @click="guestPanel='login'">登录交易</button>
          </view>
          <TradingBook v-if="guestPanel==='book' && guestSupported" :base="guestBase" :venue="guestVenue" />
          <FundingPanel v-if="guestPanel==='funding' && guestSupported && guestVenue==='perp'" class="panel pad" :symbol="guestBase" :dual="perpetualSource===dualSource" />
          <Sheet v-if="guestPanel==='login'" title="交易账户" @close="guestPanel=''"><AuthBox /></Sheet>
        </template>
        <AuthBox v-else />
      </view>
      <view v-else-if="!profile" class="panel pad">
        {{ syncError || '正在同步账户…' }}
        <button class="text-btn" @click="refresh">重试</button>
      </view>
      <template v-else>
        <text v-if="syncError" class="warning-text">{{ syncError }}</text>
        <view v-if="profile.user.frozen" class="summary-box">账户资金已冻结，可联系客服查询。</view>
        <WalletView v-if="tab === 'assets'" :data="profile" summary />
        <LiveTrade
          v-else
          :key="tab"
          :data="profile"
          :perp="tab === 'futures'"
          :initial-symbol="symbol"
          :initial-draft="draft"
          :initial-side="side"
        />
      </template>
    </view>
    <TradePanel
      v-else-if="tab === 'trade' || tab === 'futures'"
      :key="tab"
      :derivative="tab === 'futures'"
      :initial-symbol="symbol"
      :initial-side="side"
    />
    <AssetsPanel v-else />
  </AppShell>
</template>
<script setup>
import { ref, computed, watch } from 'vue'
import { onBackPress } from '@dcloudio/uni-app'
import AppShell from '../../components/AppShell.vue'
import ChartPanel from '../../components/ChartPanel.vue'
import { provideChartBack } from '../../components/chart/navigation.js'
import Coin from '../../components/Coin.vue'
import Icon from '../../components/Icon.vue'
import LiveHome from '../../components/platform/LiveHome.vue'
import AuthBox from '../../components/platform/AuthBox.vue'
import Sheet from '../../components/Sheet.vue'
import LiveTrade from '../../components/platform/LiveTrade.vue'
import TradingBook from '../../components/platform/TradingBook.vue'
import FundingPanel from '../../components/platform/FundingPanel.vue'
import DualPrice from '../../components/platform/DualPrice.vue'
import {dualSource} from '../../../shared/security/dual-reference.js'
import WalletView from '../../components/platform/WalletView.vue'
import {
  liveMode,
  perpetualSource,
  token,
  profile,
  syncError,
  refresh,
  contact,
  venueSymbols
} from '../../services/platform.js'
import HomePanel from '../../components/HomePanel.vue'
import TradePanel from '../../components/TradePanel.vue'
import MarketTable from '../../components/MarketTable.vue'
import TickerCards from '../../components/TickerCards.vue'
import AssetsPanel from '../../components/AssetsPanel.vue'
import FeedStatus from '../../components/FeedStatus.vue'
import { marketSources } from '../../utils/marketTickers.js'
import { tabs, queryPath, usePageQuery } from '../../utils/navigation.js'
const tab = ref('home'),
  draft = ref(''),
  symbol = ref('BTCUSDT'),
  side = ref('buy'),
  group = ref('热门')
const marketSource = ref(liveMode.value?'venue-spot':'spot')
watch(liveMode, live=>{marketSource.value=live?'venue-spot':'spot'})
const guestVenue = computed(() => (tab.value === 'futures' ? 'perp' : 'spot'))
const guestPanel = ref('')
const toggleGuestPanel = panel => { guestPanel.value = guestPanel.value === panel ? '' : panel }
watch(token, () => { guestPanel.value = '' })
const guestSymbols = computed(() => venueSymbols[guestVenue.value])
const guestSupported = computed(() => guestSymbols.value.some(s => s+'USDT'===symbol.value))
const guestBase = computed(() => {
  const base = symbol.value.replace(/USDT$/, '')
  return guestSymbols.value.includes(base) ? base : guestSymbols.value[0]
})
const dismissChart = provideChartBack()
usePageQuery('main/main', (o = {}) => {
  guestPanel.value = ''
  tab.value = tabs.some((t) => t.id === o.tab) ? o.tab : 'home'
  symbol.value = o.symbol || (liveMode.value && o.tab === 'trade' ? 'ETHUSDT' : 'BTCUSDT')
  side.value = o.side || 'buy'
  draft.value = typeof o.draft==='string' ? o.draft : ''
  group.value = o.group || '热门'
  if(liveMode.value && marketSources.some(([id])=>id===o.source))marketSource.value=o.source
})
function changeTab(id) {
  if (tab.value === id) {
    uni.pageScrollTo({ scrollTop: 0, duration: 0 })
    return
  }
  uni.redirectTo({ url: queryPath('main/main', { tab: id }), animationType: 'none' })
}
onBackPress((e) => {
  if (dismissChart(e)) return true
  if (!token.value && guestPanel.value) {
    guestPanel.value = ''
    return true
  }
  if (e.from === 'backbutton' && tab.value !== 'home') {
    changeTab('home')
    return true
  }
  return false
})
</script>
<style scoped>
.market-sources { display:flex; gap:4px; margin:0 0 9px; }
.market-sources button { margin:0; min-height:32px; padding:4px 10px; border-radius:5px; background:#fff; color:#65737d; font-size:13px; }
.market-sources .on { background:#fff2c4; color:#745813; font-weight:600; }
.guest-pair {
  display: flex;
  align-items: center;
  gap: 8px;
}
.guest-market-actions { display: flex; align-items: center; gap: 7px; }
.guest-market-actions .chip, .guest-login { min-height: 34px; padding: 5px 12px; font-size: 13px; }
.guest-market-actions .chip[aria-expanded='true'] { background: #fff2c4; color: #6e5210; }
.guest-login { margin-left: auto; }
</style>
