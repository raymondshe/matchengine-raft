<template>
  <view class="margin-risk-details stack">
    <view class="row-between"><text class="h3">{{ symbol }} / USDT</text><text class="small muted">逐仓 · 3×</text></view>
    <view class="risk-prices">
      <view class="list-row"><text>当前标记价</text><text class="numeric">{{ account?.markPrice || '—' }} USDT</text></view>
      <view class="list-row"><text>补仓预警价 · 1.22×</text><text class="numeric">{{ boundaryText(account?.risk?.call) }}</text></view>
      <view v-if="account?.callSettings && account.callSettings.thresholdPercent!==122" class="list-row"><text>自定通知线 · {{(account.callSettings.thresholdPercent/100).toFixed(2)}}×</text><text class="numeric">{{boundaryText(account.noticeBoundary)}}</text></view>
      <view class="list-row"><text>预估强平价 · 1.10×</text><text class="numeric">{{ boundaryText(account?.risk?.liquidation) }}</text></view>
    </view>
    <text class="small muted">{{ fresh ? '按当前逐仓资产和应还本息计算，成交、划转和计息会改变触发价。' : '标记价待更新，自动补仓等待新行情。' }}</text>
    <view class="row-between"><text class="strong">现货自动补仓</text><text class="topup-state">{{ policy?.enabled ? '已开启' : '已关闭' }}</text></view>
    <text class="small muted">触及 1.22× 时，先用现货可用 USDT，再用可用 {{ symbol }}，补到 1.50×。两币合计不足时保留原余额。行情急变仍可能触发强平。</text>
    <button v-if="!draft" class="btn outline toggle-topup" :disabled="!policy || (frozen && !policy.enabled)" @click="review">{{ policy?.enabled ? '关闭自动补仓' : '开启自动补仓' }}</button>
    <view v-else class="topup-review stack">
      <text class="strong">{{ draft.enabled ? '授权从现货账户划入' : '关闭本交易对自动补仓' }}</text>
      <text class="small">{{ draft.enabled ? '触线时自动使用现货可用的 USDT 和 '+symbol+' 划入本逐仓，授权持续至关闭。' : '关闭后可在资金页手动划入保证金。' }}</text>
      <view class="row-between"><button class="chip" :disabled="busy" @click="draft=null">返回</button>
        <button class="btn primary confirm-topup" :disabled="busy || (frozen && draft.enabled)" @click="save">{{ draft.enabled ? '确认开启' : '确认关闭' }}</button></view>
    </view>
    <text v-if="actionError" class="warning-text">{{ actionError }}</text>
    <button class="text-btn call-entry" @click="livePage('marginCalls',{symbol})">预警设置与风险通知</button>
    <button class="text-btn" @click="livePage('funds',{mode:'transfer',from:'spot',to:'margin:'+symbol})">手动划入保证金</button>
    <view class="row-between"><text class="strong">自动补仓记录</text><button class="text-btn" :disabled="loading" @click="read">刷新记录</button></view>
    <text v-if="error" class="warning-text">{{ error }}</text>
    <text v-else-if="!items.length" class="small muted">{{ loading?'正在读取…':'暂无自动补仓记录' }}</text>
    <view v-for="r in items" :key="r.id" class="topup-record">
      <view class="row-between"><text class="strong">{{ r.status==='applied'?'已补仓':'现货可用不足' }}</text><text class="tiny muted">{{ when(r.createdMs/1000) }}</text></view>
      <text v-if="r.status==='applied'" class="block small">现货划入 {{ r.quotePaid }} USDT · {{ r.basePaid }} {{ symbol }}</text>
      <text class="block small">资产负债比 {{ r.beforeRatio }}× → {{ r.afterRatio }}×</text>
      <text class="block tiny muted">标记价 {{ r.markPrice }} USDT · 授权版本 {{ r.policyRevision }}</text>
      <text selectable class="block tiny muted">{{ r.id }}</text>
      <button class="text-btn" @click="contactReceipt({type:'margin_topup',id:r.id})">咨询这笔补仓</button>
    </view>
    <view v-if="trail.length || next" class="row-between"><button class="chip" :disabled="loading||!trail.length" @click="back">上一页</button><button class="chip" :disabled="loading||!next" @click="forward">下一页</button></view>
  </view>
</template>
<script setup>
import {ref,computed,watch} from 'vue'
import {command,request,refresh,token,livePage,contactReceipt,when} from '../../services/platform.js'
import {useExitPages} from '../../services/exitPages.js'
import {useChartVisibility} from '../chart/navigation.js'
import {useMarginAccount} from '../../services/marginRisk.js'
import {validPolicy,matchesPolicy,validTopUp,boundaryText} from '../../utils/isolatedRisk.js'
const p=defineProps({account:Object,owner:String,symbol:String,frozen:Boolean})
const visible=useChartVisibility()
const {account,fresh,read:readRisk}=useMarginAccount(computed(()=>p.symbol),computed(()=>p.owner),visible)
const accepted=ref(null)
const policy=computed(()=>{
  const current=account.value?.symbol===p.symbol && validPolicy(account.value.autoTopUp) ? account.value.autoTopUp : null
  const pending=accepted.value
  if(!pending || !current)return current
  return pending.revision.length>current.revision.length || (pending.revision.length===current.revision.length && pending.revision>current.revision) ? pending : current
})
const draft=ref(null),busy=ref(false),actionError=ref('')
const scope=computed(()=>visible.value && p.owner && token.value && p.account?.symbol===p.symbol ? '/margin/topups?symbol='+p.symbol : '')
const {items,next,trail,read,forward,back,error,busy:loading}=useExitPages(scope,{
  token,request,interval:5000,validate:r=>r.owner===p.owner && r.scope==='mine' && r.symbol===p.symbol && r.items.every(v=>validTopUp(v,p.owner,p.symbol))
})
function review(){
  if(!policy.value || busy.value)return
  actionError.value=''
  draft.value={kind:'margin_auto_topup',symbol:p.symbol,enabled:!policy.value.enabled,expectedRevision:policy.value.revision,ruleRevision:policy.value.ruleRevision}
}
async function save(){
  if(!draft.value || busy.value)return
  const body=draft.value,owner=p.owner,session=token.value
  const current=()=>owner===p.owner && session===token.value && body.symbol===p.symbol
  busy.value=true
  try{
    const receipt=await command(body)
    if(!current())return
    if(!matchesPolicy(receipt,owner,body.symbol,body))throw Error('授权回执与本逐仓不符')
    accepted.value=receipt.topUpPolicy
    draft.value=null
    await Promise.all([refresh(false),readRisk()])
    if(current())await read()
  }catch(e){if(current()){actionError.value=e.message;if(e.status===409){draft.value=null;await refresh(false)}}}
  finally{busy.value=false}
}
watch([()=>p.symbol,()=>p.owner,token],()=>{accepted.value=null;draft.value=null;actionError.value=''})
</script>
<style scoped>
.risk-prices,.topup-review{background:#f7f8fa;border-radius:10px;padding:8px 12px}
.risk-prices .list-row{padding:8px 0;gap:10px}.risk-prices .numeric{text-align:right}
.topup-state{font-size:13px;font-weight:600}.topup-record{border-top:1px solid #eceef0;padding:10px 0;line-height:1.6;overflow-wrap:anywhere}
</style>
