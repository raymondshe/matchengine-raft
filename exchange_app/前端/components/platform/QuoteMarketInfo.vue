<template>
  <view :class="['quote-market-info','summary-box',{compact}]">
    <button v-if="compact" class="quote-summary" :aria-expanded="showAmounts" @click="showAmounts=!showAmounts">
      <text>整笔成交 {{item.gross}} / {{item.requested}} USDT</text><text class="small">{{showAmounts?'收起':'展开'}}整笔金额</text>
    </button>
    <template v-if="!compact || showAmounts">
    <text class="strong block">{{ preview ? '按金额市价试算' : '整笔按金额市价回执' }}</text>
    <view class="amount-line"><text>{{side==='buy'?'最多花费':'目标成交额'}}</text><text>{{ item.requested }} USDT</text></view>
    <view v-if="!preview && item.sizedBase!==item.baseFilled" class="amount-line"><text>撮合前估算币量</text><text>{{item.sizedBase}} {{symbol}}</text></view>
    <view class="amount-line"><text>{{preview?'预计成交数量':'成交数量'}}</text><text>{{ preview ? item.base : item.baseFilled }} {{symbol}}</text></view>
    <view class="amount-line"><text>{{preview?'预计成交额':'实际成交额'}}</text><text>{{ item.gross }} USDT</text></view>
    <view class="amount-line"><text>{{preview?'预计所得币扣费':'交割时所得币扣费'}}</text><text>{{item.fee}} {{item.feeAsset}}</text></view>
    <view v-if="item.paidByAsset?.length" class="amount-line"><text>实际手续费</text><text>{{item.paidByAsset.map(x=>x.amount+' '+x.asset).join(' + ')}}</text></view>
    <view class="amount-line net"><text>{{preview?'预计扣费后所得':'扣费后所得'}}</text><text>{{item.net}} {{item.feeAsset}}</text></view>
    <view v-if="item.unfilled!=='0'" class="amount-line"><text>{{preview?'预计未成交金额':'未成交金额'}}</text><text>{{item.unfilled}} USDT</text></view>
    <text v-if="item.preventedQuote!=='0'" class="small block">自成交保护抵减 {{item.preventedQuote}} USDT</text>
    <text v-if="side==='sell' && (preview || item.maxSellQuantity)" class="small block">最多卖出 {{preview?item.sizedBase:item.maxSellQuantity}} {{symbol}}</text>
    <text v-if="!preview && item.returnMovement" class="small block">委托结束解冻 {{item.returned}} {{side==='buy'?'USDT':symbol}} · 流水 #{{item.returnMovement}}</text>
    <text class="small muted block">{{ preview ? '预计结果' : '成交结果' }} · {{quoteOutcomes[item.outcome]}}</text>
    <template v-if="preview">
      <button v-if="item.levelCount" class="text-btn levels-toggle" :aria-expanded="expanded" @click="expanded=!expanded">{{expanded?'收起':'查看'}} {{item.levelCount}} 档盘口</button>
      <view v-if="expanded" class="quote-levels">
        <view class="amount-line tiny muted"><text>价格（USDT）</text><text>数量（{{symbol}}）</text></view>
        <view v-for="row in item.levels" :key="row.price" class="amount-line small"><text>{{row.price}}</text><text>{{row.quantity}}</text></view>
        <text v-if="item.levelCount>item.levels.length" class="tiny muted">显示最优 {{item.levels.length}} 档</text>
      </view>
      <text class="tiny muted block">{{chartDate(item.atMs,zone,'YYYY-MM-DD HH:mm:ss.SSS')}} {{zoneOffsetLabel(item.atMs, zone)}} · 提交时按保护价内的实时盘口成交。</text>
      <text class="tiny muted block">试算按当前可见数量计算。冰山委托补量后，实际成交量可能增加，仍受{{side==='buy'?'最高花费':'卖出上限'}}和保护价限制。</text>
    </template>
    </template>
  </view>
</template>
<script setup>
import {ref} from 'vue'
import {quoteOutcomes} from '../../utils/quoteMarket.js'
import {zoneOffsetLabel, chartDate} from '../../utils/chart.js'
defineProps({item:{type:Object,required:true},side:String,symbol:String,preview:Boolean,compact:Boolean,zone:{type:String,default:'Asia/Shanghai'}})
const expanded=ref(false),showAmounts=ref(false)
</script>
<style scoped>
.quote-market-info{border:1px solid #e5e9ed;border-radius:12px;background:#fff;padding:12px;margin:8px 0;color:#252b32}
.compact{padding:5px 10px}.quote-summary{display:flex;justify-content:space-between;align-items:center;gap:6px;width:100%;background:#fff;color:#303742;text-align:left;padding:5px 0;font-size:13px}.quote-summary .small{color:#78600d}.quote-summary::after{border:0}
.amount-line{display:flex;justify-content:space-between;align-items:baseline;gap:8px;padding:3px 0;font-variant-numeric:tabular-nums}
.amount-line>text:last-child{text-align:right;overflow-wrap:anywhere}
.net{font-weight:600}.quote-levels{border-top:1px solid #e5e9ed;padding-top:4px}.levels-toggle{margin:4px 0}
</style>
