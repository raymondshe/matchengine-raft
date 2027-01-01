<template>
  <view class="pnl-frame">
    <view v-for="r in frame.items" :key="r.symbol + r.side" class="pnl-line">
      <view class="row-between">
        <view class="asset-name"
          ><Coin :code="r.symbol" :size="19" /><text class="strong">{{ r.symbol }}USDT</text>
          <text :class="r.side === 'long' ? 'up-bg' : 'down-bg'">{{ r.side === 'long' ? '多' : '空' }}</text>
        </view>
        <text :class="['strong', color(r.pnl)]">{{ signed(r.pnl) }}</text>
      </view>
      <view class="row-between muted small">
        <text>{{ r.quantity }} {{ r.symbol }} · {{ r.lots }} 笔</text>
        <text>{{ r.fill ? '成交价' : '标记价' }} {{ r.price }}</text>
      </view>
      <template v-if="details">
        <view class="row-between muted small">
          <text>保证金 {{ r.margin }}</text
          ><text>{{ r.side === 'long' ? '最低卖价' : '最高买价' }} {{ r.bound }}</text>
        </view>
        <view class="row-between muted small">
          <text>吃单费率 {{ feePercent(fees?.[r.symbol]?.takerPpm) }}</text
          ><text>{{ beijing(r.atMs).slice(5) }}</text>
        </view>
        <text v-if="r.fill" class="block muted small"
          >成交序号 {{ r.fill }} · 标记价 {{ r.mark }} · {{ beijing(r.markMs).slice(11) }}</text
        >
      </template>
    </view>
  </view>
</template>
<script setup>
import Coin from '../Coin.vue'
import { feePercent } from '../../utils/tradeFees.js'
import { beijing } from '../../utils/tradeCooling.js'
import { color, signed } from '../../utils/pnlTarget.js'
defineProps({ frame: Object, details: Boolean, fees: Object })
</script>
<style scoped>
.pnl-frame {
  font-size: 14px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.pnl-line {
  display: grid;
  gap: 5px;
  padding: 10px 0;
  border-top: 1px solid var(--line);
}
.pnl-line:last-child {
  padding-bottom: 0;
}
.pnl-line .row-between {
  gap: 6px;
  align-items: baseline;
}
.pnl-line .row-between > text:last-child {
  text-align: right;
}
.asset-name {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}
.asset-name text:last-child {
  font-size: 11px;
  padding: 1px 5px;
  border-radius: 3px;
}
</style>
