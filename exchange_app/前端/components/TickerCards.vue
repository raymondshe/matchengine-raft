<template>
  <view class="tickers">
    <button v-for="r in rows" :key="r.symbol" class="panel ticker" @click="detail(r.symbol)">
      <view class="row-between">
        <view class="inline gap8">
          <Coin :code="r.base" :size="26" />
          <text class="ticker-symbol">{{ r.base }}</text>
          <text class="ticker-name">{{ coins[r.base].name }}</text>
        </view>
        <Icon name="northeast" :size="13" color="#a1a8b2" />
      </view>
      <view class="ticker-bottom">
        <view>
          <text class="ticker-price numeric">{{ r.price==null?'—':price(r.price,r.quote) }}</text>
          <text :class="['ticker-change numeric', r.change==null?'muted':tone(r.change)]">{{ r.change==null?'—':pct(r.change) }}</text>
        </view>
        <view class="ticker-chart">
          <Spark
            :values="r.spark"
            :color="r.spark[r.spark.length - 1] >= r.spark[0] ? '#13a77b' : '#e0566e'"
          />
        </view>
      </view>
    </button>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { featured, coins } from '../data/coins.js'
import { quotes } from '../services/market.js'
import { price, pct, tone } from '../utils/format.js'
import { detail } from '../utils/navigation.js'
import Coin from './Coin.vue'
import Spark from './Spark.vue'
import Icon from './Icon.vue'
const rows = computed(() => featured.map((s) => quotes.value[s]).filter(Boolean))
</script>
<style scoped>
.tickers {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 14px;
}
.ticker {
  padding: 15px 16px;
  min-width: 0;
  display: block;
  text-align: left;
  overflow: hidden;
  transition: border-color 0.15s;
}
.ticker:hover {
  border-color: #c9c9c4;
}
.ticker-symbol {
  font-size: 14px;
  font-weight: 720;
}
.ticker-name {
  font-size: 11px;
  color: var(--muted);
  overflow: hidden;
  text-overflow: ellipsis;
}
.ticker-bottom {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 8px;
  margin-top: 10px;
}
.ticker-price {
  display: block;
  font-size: 23px;
  font-weight: 650;
  line-height: 1.2;
  letter-spacing: -0.8px;
}
.ticker-change {
  display: block;
  font-size: 12px;
  font-weight: 620;
  margin-top: 2px;
}
.ticker-chart {
  width: 38%;
  height: 34px;
  margin-bottom: 2px;
  min-width: 0;
  flex-shrink: 1;
}
.ticker-bottom > :first-child { flex: none; }
.ticker-price { white-space: nowrap; }
@media (max-width: 950px) {
  .tickers {
    gap: 9px;
  }
  .ticker {
    padding: 12px;
  }
  .ticker-name {
    display: none;
  }
  .ticker-price {
    font-size: 21px;
  }
}
@media (max-width: 720px) {
  .tickers {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 8px;
  }
  .ticker {
    padding: 10px 12px;
  }
  .ticker .coin {
    width: 21px !important;
    height: 21px !important;
  }
  .ticker-bottom {
    margin-top: 7px;
  }
  .ticker-price {
    font-size: 19px;
  }
  .ticker-chart {
    height: 27px;
    width: 35%;
  }
  .ticker-change {
    font-size: 10px;
  }
  .ticker-symbol {
    font-size: 13px;
  }
}
</style>
