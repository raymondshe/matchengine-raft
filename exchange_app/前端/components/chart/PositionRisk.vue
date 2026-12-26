<template>
  <view class="risk-sheet">
    <view class="risk-head"
      ><text>{{ symbol }} · U 本位逐仓</text
      ><view class="risk-actions"
        ><button class="chip" @click="$emit('close-all')">市价全平</button>
        <button class="chip exit-history-link" @click="livePage('orders', { section: 'exits' })">
          条件记录
        </button>
        <button class="chip" :disabled="busy" @click="$emit('retry')">刷新</button></view
      ></view
    >
    <text v-if="error" class="risk-error">{{ error }}</text>
    <view v-if="info?.mark" class="risk-quote">
      <text
        >本站标记价 <text class="risk-number">{{ fmt(info.mark.price) }}</text> USDT</text
      >
      <text
        >{{ chartDate(info.mark.atMs, zone, 'MM-DD HH:mm:ss.SSS') }} {{ zoneOffsetLabel(info.mark.atMs, zone)
        }}{{ fresh ? '' : ' · 待更新' }}</text
      >
    </view>
    <text v-else class="risk-help">{{ busy ? '正在读取持仓…' : '等待本站标记价' }}</text>
    <template v-if="lot">
      <view class="risk-selected"
        ><text class="risk-direction" :class="lot.side === 'long' ? 'up' : 'down'">{{
          lot.side === 'long' ? '多仓' : '空仓'
        }}</text>
        <text>{{ fmt(lot.quantity) }} {{ base }}</text>
        <text class="risk-flag" v-if="valuation?.ownTriggered || valuation?.pairedTriggered">{{
          valuation.ownTriggered ? '本仓已触线' : '配对方已触线'
        }}</text></view
      >
      <view class="risk-grid">
        <view
          ><text>开仓价</text><text>{{ fmt(lot.entry) }}</text></view
        >
        <view
          ><text>逐仓保证金</text><text>{{ fmt(lot.margin) }}</text></view
        >
        <view
          ><text>本仓强平触发价</text><text class="own-bound">{{ boundary(lot.ownTrigger) }}</text></view
        >
        <view
          ><text>配对结算触发价</text
          ><text class="paired-bound">{{ boundary(lot.pairedTrigger) }}</text></view
        >
        <view
          ><text>风控权益</text><text>{{ fmt(valuation?.riskEquity) }}</text></view
        >
        <view
          ><text>维持保证金</text><text>{{ fmt(valuation?.maintenance) }}</text></view
        >
        <view
          ><text>可结算盈亏</text><text>{{ fmt(valuation?.pnl) }}</text></view
        >
        <view
          ><text>可平数量 · {{ base }}</text
          ><text>{{ fmt(lot.closeable) }}</text></view
        >
      </view>
      <text v-if="lot.pendingClose !== '0'" class="risk-help">
        当前平仓委托已占用 {{ fmt(lot.pendingClose) }} {{ base }}。
      </text>
      <AdlPriority :key="lot.id" :contract="lot.id" :symbol="base+'USDT'" :zone="zone" />
      <text class="risk-help"
        >标记价触及维持线时启动强平。盘口和保险基金无法承接的穿仓余量按破产价自动减仓。</text
      >
      <button
        class="btn primary wide risk-close"
        :disabled="
          !valuation ||
          !!error ||
          info.frozen ||
          lot.closeable === '0' ||
          valuation?.ownTriggered ||
          valuation?.pairedTriggered
        "
        @click="$emit('close-lot', lot)"
      >
        填写只减仓委托
      </button>
    </template>
    <text v-else-if="info" class="risk-help">{{
      info.count ? '所选仓位已结束，可选择其他持仓。' : '当前交易对暂无持仓'
    }}</text>
    <view v-if="lot" class="risk-actions">
      <button class="chip edit-margin" @click="$emit('edit-margin', lot.id)">调整保证金</button>
      <button class="chip chart-reverse" :disabled="!valuation || !!error || info.frozen || valuation?.ownTriggered || valuation?.pairedTriggered" @click="livePage('reverse',{order:lot.id,section:'new'})">反手试算</button>
    </view>
    <ExitPlanStatus v-if="info?.exitPlan" :key="info.exitPlan.id" :plan="info.exitPlan" :zone="zone" viewable @changed="$emit('plan-changed')" @view-lot="$emit('view-lot',$event)"/>
    <ExitPlanStatus v-if="info?.trailingPlan" :key="info.trailingPlan.id" :plan="info.trailingPlan" :zone="zone" viewable @changed="$emit('plan-changed')" @view-lot="$emit('view-lot',$event)"/>
    <button v-if="lot && info.exitContract===lot.id" class="chip edit-exit" @click="$emit('edit-exit','fixed')">
      {{ info.exitPlan?.state==='armed'?'修改止盈止损':'设置止盈止损' }}
    </button>
    <button v-if="lot && info.exitContract===lot.id" class="chip edit-trail" @click="$emit('edit-exit','trailing')">
      {{ info.trailingPlan?.state==='armed'?'修改跟踪止损':'设置跟踪止损' }}
    </button>
    <button v-if="lot && info.exitContract===lot.id" class="chip edit-ladder" @click="livePage('exitLadder',{order:lot.id,symbol:base})">
      分档止盈止损{{ info.exitLadder?.levels.length ? ' · '+info.exitLadder.levels.length+' 档待触发' : '' }} ›
    </button>
    <view v-if="info?.count || page > 1" class="risk-list">
      <text class="risk-head">当前持仓 · {{ info.count }} 笔</text>
      <button
        v-for="r in info.positions"
        :key="r.id"
        class="risk-lot"
        :aria-pressed="r.id === lot?.id"
        @click="$emit('select', r)"
      >
        <text :class="r.side === 'long' ? 'up' : 'down'">{{ r.side === 'long' ? '多仓' : '空仓' }}</text>
        <text>{{ fmt(r.quantity) }} {{ base }} · {{ fmt(r.entry) }}</text
        ><text>{{ r.id === lot?.id ? '已选' : '选择' }}</text>
      </button>
      <view v-if="info.next || page > 1" class="risk-head"
        ><button class="chip" :disabled="busy || page === 1" @click="$emit('previous')">上一页</button>
        <text>第 {{ page }} 页</text
        ><button class="chip" :disabled="busy || !info.next" @click="$emit('next')">下一页</button></view
      >
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import ExitPlanStatus from './ExitPlanStatus.vue'
import AdlPriority from './AdlPriority.vue'
import { livePage } from '../../services/platform.js'
import { zoneOffsetLabel, chartDate } from '../../utils/chart.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
const p = defineProps({
  info: Object,
  error: String,
  busy: Boolean,
  fresh: Boolean,
  page: Number,
  symbol: String,
  base: String,
  zone: String
})
defineEmits(['retry', 'select', 'next', 'previous', 'close-lot','close-all','plan-changed','edit-exit','edit-margin','view-lot'])
const lot = computed(() => p.info?.selected),
  valuation = computed(() => (p.fresh && !p.error ? lot.value?.valuation : null))
const boundary = (v) => (v == null ? '有效价格内无触发点' : fmt(v))
</script>
<style scoped>
.risk-sheet {
  font-size: 12px;
  color: #293944;
  font-variant-numeric: tabular-nums;
}
.risk-head,
.risk-selected,
.risk-lot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 9px;
}
.risk-head,
.risk-selected {
  flex-wrap: wrap;
}
.risk-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}
.risk-sheet > .risk-actions,
.risk-head > .risk-actions {
  flex: 1 0 auto;
  max-width: 100%;
}
.risk-actions > .chip {
  flex: 1;
  white-space: nowrap;
  min-width: max-content;
}
.risk-sheet > .risk-actions {
  margin-bottom: 8px;
}
@media (max-width: 389px) {
  .risk-head > .risk-actions {
    flex-basis: 100%;
  }
}
.risk-head,
.risk-selected {
  font-weight: 600;
}
.risk-selected {
  justify-content: flex-start;
  margin: 13px 0 6px;
  font-size: 14px;
}
.risk-quote,
.risk-help {
  display: block;
  font-size: 11px;
  color: #63737d;
  margin: 6px 0;
  line-height: 1.55;
}
.risk-quote {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}
.risk-number {
  font-weight: 650;
  color: #243845;
}
.risk-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px 12px;
  background: #f7f8fa;
  border-radius: 9px;
  padding: 12px;
}
.risk-grid > view {
  display: grid;
  gap: 3px;
  overflow-wrap: anywhere;
}
.risk-grid > view > :first-child {
  font-size: 10px;
  color: #61717b;
}
.own-bound,
.risk-flag,
.risk-error {
  color: #aa5010;
}
.paired-bound {
  color: #72519a;
}
.risk-close {
  margin: 10px 0;
}
.risk-list {
  padding-top: 8px;
}
.risk-lot {
  border-bottom: 1px solid #edf0f2;
  padding: 9px 0;
  width: 100%;
  text-align: left;
  font-size: 12px;
}
.risk-lot > :last-child {
  font-size: 10px;
  color: #6d7980;
}
</style>
