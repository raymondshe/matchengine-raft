<template>
  <button class="text-btn insurance-open" @click="opened=true">合约保险基金</button>
  <Sheet v-if="opened" title="合约保险基金" @close="opened=false">
    <view v-if="page" class="fund-detail">
      <text class="small muted">可用余额 · USDT</text>
      <text class="fund-total numeric">{{ page.balance }}</text>
      <text class="small">覆盖合约　{{ page.symbols.join('、') }} / USDT</text>
      <button v-if="validClearing(page.riskSettlement,symbol)" class="list-row clearing-link" @click="livePage('riskClearing',{symbol,order:page.riskSettlement.id})">
        <text>最近风控结算 #{{ page.riskSettlement.id }}</text><text class="muted">{{ clearingStages[page.riskSettlement.stage] }} ›</text>
      </button>
      <view class="divider" />
      <text class="strong">基金流水</text>
      <text v-if="!items.length" class="muted small">暂无注资或赔付流水</text>
      <view v-for="entry in items" :key="entry.seq" class="list-row">
        <view><text class="strong">{{ entry.kind==='capital'?'平台注资':'强平赔付' }}</text>
          <text class="tiny muted block">{{ when(entry.atMs/1000) }}</text></view>
        <view class="align-r"><text class="numeric">{{ entry.amount }} USDT</text>
          <text class="tiny muted block">余额 {{ entry.balance }}</text></view>
      </view>
    </view>
    <text v-if="error" class="down small" role="alert">{{ error }}</text>
    <text v-if="busy && !page" class="muted small">正在读取基金余额…</text>
    <view class="row gap8">
      <button class="chip" @click="read" :disabled="busy">刷新</button>
      <button v-if="trail.length" class="chip" @click="back" :disabled="busy">上一页</button>
      <button v-if="next" class="chip" @click="forward" :disabled="busy">下一页</button>
    </view>
  </Sheet>
</template>
<script setup>
import {computed,ref} from 'vue'
import Sheet from '../Sheet.vue'
import {useChartVisibility} from '../chart/navigation.js'
import {useExitPages} from '../../services/exitPages.js'
import {request,token,when,livePage} from '../../services/platform.js'
import {validFund,validClearing,clearingStages} from '../../utils/liquidations.js'
const p=defineProps({symbol:String}),opened=ref(false),visible=useChartVisibility()
const path=computed(()=>opened.value && visible.value?'/insurance/fund?symbol='+encodeURIComponent(p.symbol):'')
const {page,items,error,busy,trail,next,read,forward,back}=useExitPages(path,{
  token,request,requiresAuth:false,interval:5000,validate:r=>validFund(r,p.symbol)
})
</script>
<style scoped>
.insurance-open{padding:5px 0;font-size:12px}.fund-detail{display:grid;gap:10px;margin-bottom:15px}.fund-total{font-size:28px;font-weight:650}
.clearing-link{width:100%;gap:10px;font-size:13px;min-height:44px;text-align:left}</style>
