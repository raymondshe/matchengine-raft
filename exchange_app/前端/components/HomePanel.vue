<template>
  <view class="page home-page">
    <view class="page-head">
      <text class="h1">交易所总览</text>
      <FeedStatus with-time />
    </view>
    <view class="hero-row">
      <view class="panel balance-card">
        <view class="balance-copy">
          <view class="inline gap8">
            <text class="balance-label">总资产估值</text>
            <button class="eye" aria-label="切换余额可见性" @click="toggleHidden">
              <Icon :name="account.hidden ? 'eyeoff' : 'eye'" :size="15" color="#8d95a0" />
            </button>
          </view>
          <view class="balance-number">
            <text class="numeric">{{ account.hidden ? '••••••' : num(netValue) }}</text>
            <text class="balance-unit">USDT</text>
          </view>
          <view class="change-line">
            <text>持仓 24h 变动</text>
            <text :class="['numeric', tone(dailyChange)]">
              {{
                account.hidden
                  ? '••••'
                  : signed(dailyChange) +
                    ' (' +
                    pct(netValue > dailyChange ? (dailyChange / (netValue - dailyChange)) * 100 : 0) +
                    ')'
              }}
            </text>
          </view>
          <view class="actions">
            <button class="btn primary" @click="openService('deposit')">
              <Icon name="plus" :size="15" color="#2c2717" />
              添加资金
            </button>
            <button class="btn outline" @click="openService('transfer')">
              <Icon name="swap" :size="15" />
              划转
            </button>
          </view>
        </view>
        <view v-if="!account.hidden" class="balance-chart">
          <view class="chart-caption">
            <view class="gold-mark" />
            持仓参考走势 · 7日
          </view>
          <view class="balance-plot"><Spark :values="portfolioLine" large color="#d9a811" /></view>
        </view>
      </view>
      <button class="panel academy-card" @click="go('academy/index', { lesson: 'candles' })">
        <image class="academy-art" src="/static/academy.webp" mode="aspectFill" />
        <view class="academy-copy">
          <view class="academy-label">
            <Icon name="book" :size="14" color="#8c721c" />
            交易学院
          </view>
          <text class="academy-title">读懂 K 线图</text>
          <text class="academy-sub">价格、趋势与成交量</text>
          <view class="academy-link">
            阅读课程
            <Icon name="arrow" :size="14" color="#292d34" />
          </view>
        </view>
      </button>
    </view>
    <view class="mobile-services">
      <button v-for="s in quick.slice(0, 4)" :key="s.id" @click="openService(s.id)">
        <view class="service-icon"><Icon :name="s.icon" :size="22" color="#4d4837" /></view>
        <text>{{ s.title }}</text>
      </button>
      <button @click="go('services/index')">
        <view class="service-icon"><Icon name="grid" :size="20" color="#4d4837" /></view>
        <text>更多</text>
      </button>
    </view>
    <TickerCards />
    <view class="home-lower">
      <MarketTable />
      <view class="stack side">
        <view class="panel pad">
          <view class="section-head">
            <text class="h2">快捷服务</text>
            <button class="text-btn" @click="go('services/index')">
              更多
              <Icon name="right" :size="13" />
            </button>
          </view>
          <view class="services-grid">
            <button v-for="s in quick" :key="s.id" @click="openService(s.id)">
              <view class="service-icon"><Icon :name="s.icon" :size="21" color="#514931" /></view>
              <text>{{ s.title }}</text>
            </button>
          </view>
        </view>
        <view class="panel pad">
          <view class="section-head">
            <text class="h2">市场动态</text>
            <Icon name="pulse" :size="19" color="#959ca5" />
          </view>
          <button v-for="(s, i) in signals" :key="s.title" class="signal" @click="detail(s.row.symbol)">
            <view :class="['signal-dot', 'dot-' + i]" />
            <view class="grow">
              <view class="row-between">
                <text class="signal-title">{{ s.title }}</text>
                <text class="tiny muted numeric">{{ clock(s.row.at).slice(0, 5) }}</text>
              </view>
              <text class="signal-value">
                {{ s.row.base }}
                <text class="muted">/ USDT</text>
                <text :class="s.cls">· {{ s.value }}</text>
              </text>
            </view>
          </button>
        </view>
      </view>
    </view>
    <view class="panel pad home-square">
      <view class="section-head">
        <text class="h2">广场</text>
        <button class="text-btn" @click="go('square/index')">
          进入广场
          <Icon name="right" :size="13" />
        </button>
      </view>
      <view class="square-lessons">
        <button
          v-for="l in lessons.slice(1, 3)"
          :key="l.id"
          class="square-lesson"
          @click="go('academy/index', { lesson: l.id })"
        >
          <Icon :name="l.icon" :size="19" color="#9b7c22" />
          <view class="grow">
            <text class="strong">{{ l.title }}</text>
            <text class="tiny muted block">{{ l.subtitle }}</text>
          </view>
          <Icon name="right" :size="13" />
        </button>
      </view>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { lessons } from '../data/lessons.js'
import Icon from './Icon.vue'
import Spark from './Spark.vue'
import TickerCards from './TickerCards.vue'
import MarketTable from './MarketTable.vue'
import FeedStatus from './FeedStatus.vue'
import { account, toggleHidden, netValue, dailyChange, portfolioLine } from '../services/account.js'
import { marketRows } from '../services/market.js'
import { num, pct, tone, signed, volume, clock } from '../utils/format.js'
import { openService, go, detail, serviceList } from '../utils/navigation.js'
const quick = ['deposit', 'convert', 'transfer', 'p2p', 'earn', 'orders'].map((id) =>
  serviceList.find((s) => s.id === id)
)
const signals = computed(() =>
  ['涨幅榜', '跌幅榜', '成交额'].map((g, i) => {
    const row = marketRows({ group: g })[0]
    return {
      row,
      title: ['24h 涨幅领先', '24h 跌幅领先', '24h 成交额领先'][i],
      value: i < 2 ? pct(row.change) : volume(row.volume) + ' USDT',
      cls: i < 2 ? tone(row.change) : 'muted'
    }
  })
)
</script>
<style scoped>
.home-page {
  display: flex;
  flex-direction: column;
  gap: 19px;
}
.home-page > .page-head {
  margin: 0;
}
.hero-row {
  display: grid;
  grid-template-columns: minmax(0, 1.68fr) minmax(0, 1fr);
  gap: 16px;
}
.balance-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 22px 25px;
  gap: 14px;
}
.balance-copy {
  flex: none;
  min-width: 0;
}
.balance-label {
  font-size: 14px;
  font-weight: 570;
}
.eye {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 25px;
  height: 24px;
}
.balance-number {
  display: flex;
  align-items: baseline;
  gap: 9px;
  white-space: nowrap;
  margin: 4px 0 3px;
}
.balance-number > .numeric {
  font-size: clamp(32px, 3vw, 48px);
  font-weight: 670;
  line-height: 1.15;
  letter-spacing: -1.9px;
}
.balance-unit {
  font-size: 15px;
  font-weight: 640;
}
.change-line {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--muted);
  margin: 4px 0 19px;
}
.change-line .numeric {
  font-weight: 600;
}
.balance-chart {
  flex: 1;
  max-width: 45%;
  align-self: center;
  min-width: 0;
}
.chart-caption {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 5px;
  font-size: 10px;
  color: var(--muted);
  margin-bottom: 10px;
}
.gold-mark {
  height: 2px;
  width: 11px;
  background: #e3b520;
}
.balance-plot {
  height: 68px;
}
.academy-card {
  position: relative;
  overflow: hidden;
  display: flex;
  align-items: center;
  padding: 21px 24px;
  text-align: left;
  min-height: 170px;
}
.academy-art {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
}
.academy-copy {
  z-index: 1;
  position: relative;
}
.academy-label {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: #7a682a;
  font-weight: 600;
}
.academy-title {
  display: block;
  font-size: clamp(23px, 2.2vw, 34px);
  letter-spacing: -1.3px;
  font-weight: 730;
  margin: 8px 0 1px;
}
.academy-sub {
  display: block;
  font-size: 12px;
  color: #737982;
}
.academy-link {
  margin-top: 16px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  font-weight: 650;
}
.home-lower {
  display: grid;
  grid-template-columns: minmax(0, 2.18fr) minmax(244px, 0.85fr);
  gap: 17px;
  align-items: start;
}
.services-grid {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  row-gap: 15px;
}
.services-grid button,
.mobile-services button {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  font-weight: 550;
}
.service-icon {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 39px;
  height: 39px;
  border-radius: 12px;
  background: #fbf7e9;
}
.services-grid button:hover .service-icon {
  background: #fff1be;
}
.signal {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  width: 100%;
  padding: 10px 0;
  border-bottom: 1px solid #eff0f2;
}
.signal:last-child {
  border: 0;
  padding-bottom: 0;
}
.signal-dot {
  width: 7px;
  height: 7px;
  background: #29ab83;
  border-radius: 50%;
  margin-top: 6px;
  flex: none;
}
.dot-1 {
  background: #e16a79;
}
.dot-2 {
  background: #d7ac34;
}
.signal-title {
  font-size: 12px;
  font-weight: 600;
}
.signal-value {
  display: block;
  font-size: 12px;
  margin: 4px 0 1px;
}
.mobile-services {
  display: none;
}
@media (min-width: 721px) and (max-width: 1000px) {
  .balance-card {
    padding: 17px;
  }
  .balance-chart {
    max-width: 32%;
  }
  .home-lower {
    grid-template-columns: minmax(0, 2fr) minmax(217px, 0.8fr);
    gap: 12px;
  }
  .academy-card {
    padding: 16px;
  }
  .side .pad {
    padding: 16px;
  }
}
@media (max-width: 720px) {
  .home-page {
    gap: 16px;
  }
  .home-page > .page-head .h1 {
    font-size: 22px;
  }
  .home-page > .page-head .status {
    font-size: 10px;
  }
  .hero-row {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .balance-card {
    padding: 0;
    border: 0;
    gap: 8px;
  }
  .balance-number > .numeric {
    font-size: 36px;
  }
  .balance-unit {
    font-size: 13px;
  }
  .balance-label {
    font-size: 12px;
    color: var(--muted);
  }
  .change-line {
    font-size: 10px;
    gap: 5px;
    margin: 3px 0 13px;
  }
  .balance-chart {
    max-width: 31%;
    margin-right: 1px;
  }
  .balance-plot {
    height: 47px;
  }
  .chart-caption {
    font-size: 8px;
    gap: 3px;
  }
  .academy-card {
    min-height: 86px;
    max-height: 92px;
    padding: 12px 15px;
  }
  .academy-art {
    object-position: right;
  }
  .academy-copy {
    display: grid;
    grid-template-columns: 1fr auto;
    align-items: center;
    column-gap: 8px;
  }
  .academy-label {
    grid-column: 1/-1;
    font-size: 10px;
  }
  .academy-title {
    font-size: 19px;
    margin: 2px 0;
  }
  .academy-sub {
    display: none;
  }
  .academy-link {
    font-size: 10px;
    margin-top: 2px;
  }
  .mobile-services {
    display: flex;
    justify-content: space-around;
  }
  .service-icon {
    height: 35px;
    width: 35px;
    border-radius: 10px;
  }
  .mobile-services button {
    font-size: 11px;
    gap: 5px;
    flex: 1;
  }
  .home-lower {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .home-lower > * {
    width: 100%;
  }
  .side > .panel:first-child {
    display: none;
  }
  .home-page > .tickers {
    margin: 0;
  }
  .balance-copy .btn {
    min-height: 31px;
    padding: 5px 12px;
    font-size: 12px;
  }
}
@media (max-width: 720px) {
  .home-page > .page-head {
    order: 0;
  }
  .home-page > .hero-row {
    display: contents;
  }
  .home-page .balance-card {
    order: 1;
  }
  .home-page > .mobile-services {
    order: 2;
  }
  .home-page .academy-card {
    order: 3;
  }
  .home-page > .tickers {
    display: none;
  }
  .home-page > .home-lower {
    order: 4;
  }
}
.home-square {
  order: 5;
}
.square-lessons {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 12px;
}
.square-lesson {
  display: flex;
  align-items: center;
  gap: 10px;
  background: #fafbfc;
  padding: 12px;
  border-radius: 8px;
  text-align: left;
}
@media (max-width: 720px) {
  .square-lessons {
    grid-template-columns: 1fr;
  }
}
</style>
