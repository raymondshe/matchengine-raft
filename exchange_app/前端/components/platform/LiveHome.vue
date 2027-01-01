<template>
  <view class="page live-home">
    <view class="page-head">
      <text class="h1">交易所总览</text>
      <FeedStatus with-time />
    </view>
    <view class="hero">
      <view class="panel pad">
        <EquitySummary v-if="profile" />
        <template v-else>
          <text class="label">净资产估值 · USDT</text>
          <text class="metric block">—</text>
          <text class="small muted">登录后查看余额、委托和资金流水</text>
        </template>
        <view class="actions section-gap">
          <button class="btn primary" @click="livePage(profile ? 'funds' : 'account')">
            {{ profile ? (profile.sandbox?'联调余额':'充币') : '登录 / 注册' }}
          </button>
          <button class="btn outline" @click="livePage('p2p')">C2C 买币</button>
          <button v-if="profile?.accountStream?.c2cActivity?.unreadChats" class="text-btn" @click="livePage('p2p',{mode:'unreadChats'})">{{profile.accountStream.c2cActivity.unreadChats}} 个 C2C 会话有未读消息</button>
          <button v-if="profile?.releaseAttention" class="text-btn" @click="livePage('p2p',{mode:'releaseInbox'})">待我核收的 C2C 订单</button>
          <button v-if="profile?.cancellation?.waitingForMe" class="text-btn" @click="livePage('p2p',{mode:'cancelInbox'})">待我确认的 C2C 取消申请</button>
          <button v-if="profile?.appealAttention" class="text-btn" @click="livePage('p2p',{mode:'appeals'})">待我回应的申诉与退款</button>
        </view>
      </view>
      <view class="panel pad">
        <view class="section-head">
          <text class="h3">交易服务</text>
          <button class="text-btn" @click="livePage('services')">全部服务</button>
        </view>
        <view class="shortcuts">
          <button v-for="s in shortcuts" :key="s.title" @click="open(s)">
            <view><Icon :name="s.icon" :size="22" color="#74601f" /></view>
            <text>{{s.title}}</text>
          </button>
        </view>
      </view>
    </view>
    <text v-if="syncError" class="warning-text">{{ syncError }}</text>
    <TickerCards />
    <MarketTable />
  </view>
</template>
<script setup>
import { computed } from 'vue'
import FeedStatus from '../FeedStatus.vue'
import Icon from '../Icon.vue'
import TickerCards from '../TickerCards.vue'
import MarketTable from '../MarketTable.vue'
import { profile, syncError, livePage, contact } from '../../services/platform.js'
import { main } from '../../utils/navigation.js'
import EquitySummary from './EquitySummary.vue'
const shortcuts = computed(()=>[
  { title: '买币', icon: 'people', screen: 'p2p', mode: 'express' },
  { title: profile.value?.sandbox ? '联调余额' : '充币', icon: 'deposit', screen: 'funds' },
  profile.value?.sandbox ? {title:'平台币',icon:'wallet',screen:'xlan'} : { title: '提币', icon: 'withdraw', screen: 'funds', mode: 'withdraw' },
  { title: '划转', icon: 'swap', screen: 'funds', mode: 'transfer' },
  { title: '闪兑', icon: 'convert', screen: 'convert' },
  { title: '杠杆', icon: 'layers', screen: 'margin' },
  { title: '合约', icon: 'futures', screen: 'futures' },
  { title: '客服', icon: 'chat', screen: 'support' }
])
function open(s) {
  if (s.screen === 'support') contact()
  else if (s.screen === 'futures') main('futures')
  else livePage(s.screen, s.mode ? { mode: s.mode } : {})
}
</script>
<style scoped>
.live-home {
  display: flex;
  flex-direction: column;
  gap: 18px;
}
.live-home > .page-head {
  margin-bottom: 0;
}
.hero {
  display: grid;
  grid-template-columns: minmax(0,1.25fr) minmax(0,1fr);
  gap: 16px;
}
.shortcuts {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 8px 4px;
}
.shortcuts button {
  display: grid;
  justify-items: center;
  min-height: 46px;
  align-content: center;
  gap: 4px;
  font-weight: 600;
}
.shortcuts button > view {
  display: grid;
  place-items: center;
  background: #fff8de;
  border-radius: 7px;
  width: 42px;
  height: 42px;
}
@media (min-width: 1200px) {
  .shortcuts { grid-template-columns: repeat(8, minmax(0, 1fr)); }
}
@media (max-width: 720px) {
  .live-home { gap: 14px; }
  .hero {
    grid-template-columns: 1fr;
    gap: 10px;
  }
  .live-home > .tickers {
    display: none;
  }
  .shortcuts button {
    font-size: 12px;
  }
  .shortcuts button > view {
    width: 34px;
    height: 34px;
  }
}
</style>
