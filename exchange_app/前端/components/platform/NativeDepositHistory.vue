<template>
  <view class="native-deposits section-gap">
    <view class="section-head"
      ><text class="h3">{{ asset }} 链上回执</text
      ><button class="chip" :disabled="busy" @click="read">刷新</button></view
    >
    <text v-if="error" class="warning-text block">{{ error }}</text>
    <text v-else-if="!items.length" class="small muted">{{
      busy ? '正在读取…' : '暂无该币种在此网络的充值记录'
    }}</text>
    <view v-for="r in items" :key="r.seq" class="native-entry">
      <view class="row-between"
        ><text class="strong">{{ r.amount==='0'?'尾数已记录':'到账 '+r.amount+' '+asset }}</text
        ><text class="tiny muted">{{ when(r.created) }}</text></view
      >
      <text class="small block"
        > <template v-if="r.native!==null">链上转入 {{ r.native }} {{ asset }} · </template>{{ network === 'SOL' ? '槽位' : '区块' }} {{ r.height }}</text
      >
      <text v-if="r.remainder && r.remainder !== '0'" class="small muted block"
        >累计尾数 {{ r.remainder }} {{ asset }}</text
      >
      <text v-if="r.carried!=='0'" class="small muted block">其中 {{ r.carried }} {{ asset }} 来自历史尾数结转</text>
      <text selectable class="tiny muted block native-hash">{{ r.txid }}</text>
      <view v-if="r.blockHash || r.solidStatus" class="proof-row">
        <text v-if="r.solidStatus" class="tiny" :class="r.solidStatus==='review'?'warning-text':'muted'">{{solidStatusLabel[r.solidStatus]}}</text>
        <button class="text-btn" :aria-expanded="expanded===r.seq" @click="expanded=expanded===r.seq?'':r.seq">{{expanded===r.seq?'收起凭证':'查看区块凭证'}}</button>
      </view>
      <view v-if="expanded===r.seq" class="proof-detail">
        <text v-if="r.blockHash" class="small block native-hash" selectable>区块哈希 {{r.blockHash}}</text>
        <text v-if="r.blockTime" class="tiny muted block">链上时间 {{when(r.blockTime)}}</text>
        <text v-if="r.solidStatus==='pending'" class="tiny muted block">平台正在核对原交易及收款日志。</text>
        <text v-if="r.solidStatus==='review'" class="tiny warning-text block">区块或转账凭证存在差异，可联系下方客服核对原记录。</text>
      </view>
      <button class="text-btn fund-support" @click="contactReceipt({type:'deposit',id:r.txid,network,index:r.index})">咨询这笔充值</button>
    </view>
    <view v-if="trail.length || next" class="row-between section-gap"
      ><button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button
      ><button class="chip" :disabled="busy || !next" @click="forward">下一页</button></view
    >
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import { when, token, request, contactReceipt } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { validDepositPage, solidStatusLabel } from '../../utils/depositReceipts.js'
const emit = defineEmits(['balance-changed'])
const p = defineProps({ owner: String, network: String, asset:String, revision: Number }),
  visible = useChartVisibility()
const scope = computed(() =>
  visible.value && p.owner && p.asset
    ? '/deposits/history?network=' + encodeURIComponent(p.network) + '&asset=' + encodeURIComponent(p.asset)
    : ''
)
const { items, next, trail, busy, error, read, back, forward } = useExitPages(scope, {
  token,
  request,
  revision: computed(() => p.revision),
  interval: 10000,
  validate: r => validDepositPage(r,p.owner,p.asset,p.network)
})
let lastReceipt = ''
const expanded=ref('')
watch([scope,token],()=>{expanded.value=''})
watch(items, (rows) => {
  if (trail.value.length || !rows.length) return
  const current = [p.owner, p.network, p.asset, rows[0].seq].join('/')
  if (current !== lastReceipt) {
    lastReceipt = current
    emit('balance-changed')
  }
})
</script>
<style scoped>
.native-entry {
  padding: 10px 0;
  border-bottom: 1px solid var(--line);
}
.native-hash {
  overflow-wrap: anywhere;
}
.proof-row {display:flex;align-items:center;gap:10px}
.proof-detail {padding:6px 0}
</style>
