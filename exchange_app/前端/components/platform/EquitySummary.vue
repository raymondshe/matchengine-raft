<template>
  <view class="equity-summary">
    <view class="row-between">
      <button class="visibility" :aria-label="hidden ? '显示估值' : '隐藏估值'" @click="toggleBalances">
        <text>净资产估值 · USDT</text><Icon :name="hidden ? 'eyeoff' : 'eye'" :size="16" />
      </button>
      <button class="text-btn portfolio-open" @click="livePage('portfolio')">资产分析 ›</button>
    </view>
    <view class="eq-total numeric">{{ hidden ? '••••••' : formatValue(wallet?.total.net) }}</view>
    <view v-if="!hidden" class="caption">
      <button v-if="error" class="text-btn small" @click="read">{{ error }} · 重试</button>
      <text v-else-if="!wallet">正在核对钱包与持仓</text>
      <text v-else-if="wallet.total.net === null" class="notice">部分报价未更新，在资产分析查看明细</text>
      <text v-else>已计浮盈亏与负债，不含 XLAN · {{ beijing(wallet.asOfMs).slice(-8) }}</text>
    </view>
  </view>
</template>
<script setup>
import Icon from '../Icon.vue'
import { livePage } from '../../services/platform.js'
import { balancesHidden as hidden, toggleBalances, usePortfolio } from '../../services/portfolio.js'
import { beijing } from '../../utils/tradeCooling.js'
import { formatValue } from '../../utils/portfolio.js'
const { wallet, error, read } = usePortfolio()
</script>
<style scoped>
.equity-summary {
  width: 100%;
  min-width: 0;
}
.visibility {
  display: flex;
  align-items: center;
  gap: 6px;
  margin: 0;
  padding: 0;
  line-height: 26px;
  color: #666f7e;
  font-size: 13px;
}
.eq-total {
  font-size: 28px;
  font-weight: 680;
  line-height: 1.3;
  margin: 5px 0;
  overflow-wrap: anywhere;
  letter-spacing: -0.5px;
}
.caption {
  color: #757e8e;
  font-size: 12px;
  line-height: 1.6;
  overflow-wrap: anywhere;
}
.notice {
  color: #af6500;
}
</style>
