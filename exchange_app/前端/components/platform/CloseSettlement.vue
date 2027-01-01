<template>
  <ExitReview v-if="total && info.exitReview" :info="info" :symbol="symbol" :order="order" />
  <view class="close-settlement">
    <text class="strong">{{ total ? (info.complete?'平仓资金结算':'已关联平仓结算') : '逐笔平仓结算' }}</text>
    <text v-if="total && !hideVolume" class="small">{{ info.count }} 笔 · {{ info.quantity }} {{ symbol }}<template v-if="info.averagePrice"> · 均价 {{ info.averagePrice }} USDT</template></text>
    <text v-if="!total" class="small">{{ info.side==='long'?'平多':'平空' }} · 入场 {{ info.entry }} → 成交 {{ info.price }} USDT</text>
    <view class="close-cash"><text>已实现盈亏</text><text :class="{down:info.realizedPnl.startsWith('-')}">{{ info.realizedPnl }} USDT</text></view>
    <view class="close-cash"><text>释放保证金</text><text>{{ info.margin }} USDT</text></view>
    <view class="close-cash"><text>已扣手续费</text><text>{{ info.bnbFee ? (info.fee==='0'?'':info.fee+' USDT + ') + info.bnbFee + ' BNB' : info.fee+' USDT' }}</text></view>
    <view v-if="info.waived!=='0'" class="close-cash"><text>手续费减免</text><text>{{ info.waived }} USDT</text></view>
    <view v-if="info.insurance!=='0'" class="close-cash"><text>保险基金到账</text><text>{{ info.insurance }} USDT</text></view>
    <view class="close-cash"><text>合约 USDT 可用变动</text><text class="strong">{{ info.walletChange }} USDT</text></view>
    <text v-if="total && !info.complete" class="tiny muted">另有 {{ info.unlinked }} {{ symbol }} 历史成交早于逐笔凭证启用时间。</text>
    <text v-if="!total" class="tiny muted" selectable>结算 #{{ info.seq }}<template v-if="info.pnlMovement"> · 盈亏流水 #{{ info.pnlMovement }}</template><template v-if="info.returnMovement"> · 返还流水 #{{ info.returnMovement }}</template></text>
  </view>
</template>
<script setup>
import ExitReview from './ExitReview.vue'
defineProps({ order:String, info: Object, symbol: String, total: Boolean, hideVolume: Boolean })
</script>
<style scoped>
.close-settlement { display:flex; flex-direction:column; gap:3px; background:#f7f9fa; border-radius:6px; padding:8px 10px; margin:4px 0; font-size:12px; color:var(--ink); font-variant-numeric:tabular-nums; }
.close-cash { display:flex; justify-content:space-between; align-items:baseline; gap:8px; }
</style>
