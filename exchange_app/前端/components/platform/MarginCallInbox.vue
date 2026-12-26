<template>
  <view class="stack margin-call-inbox">
    <view class="call-markets"><button v-for="s in ['',...markets]" :key="s" class="chip" :class="{chosen:market===s}" @click="market=s">{{s || '全部逐仓'}}</button></view>
    <template v-if="market">
      <view class="row-between">
        <text class="strong">{{market}} / USDT 预警设置</text>
        <button class="text-btn call-edit" :disabled="!rule || cooling || saving" @click="edit">调整</button>
      </view>
      <text v-if="rule" class="small">资产负债比 ≤ {{callRatio(rule.thresholdPercent)}}× 时通知，持续触线每 {{rule.repeatHours}} 小时提醒。</text>
      <text v-if="cooling" class="small muted">{{date(rule.nextChangeMs)}} 后可再次调整</text>
      <view v-if="draft" class="call-editor stack">
        <text class="small">提醒比例（1.11–2.00）</text>
        <input class="ratio-input" type="digit" v-model="draft.ratio" :disabled="draft.confirm || saving" aria-label="资产负债比预警线"/>
        <text class="small">持续触线的提醒间隔</text>
        <view class="call-markets"><button v-for="h in callHours" :key="h" :disabled="draft.confirm||saving" class="chip" :class="{chosen:h===draft.hours}" @click="draft.hours=h">{{h}} 小时</button></view>
        <text v-if="draft.confirm" class="small">将 {{market}} / USDT 的风险通知设为 {{draft.ratio}}×，每 {{draft.hours}} 小时提醒一次。确认后 1 小时内锁定本设置。</text>
        <view class="row-between"><button class="chip" :disabled="saving" @click="draft=null">取消</button>
          <button class="btn primary" :disabled="saving" @click="save">{{draft.confirm?'确认预警设置':'核对设置'}}</button></view>
      </view>
    </template>
    <text v-if="actionError" class="warning-text">{{actionError}}</text>
    <view class="row-between"><text class="strong">风险通知</text>
      <button v-if="page?.unread && items.length && !market && !trail.length" class="text-btn" @click="mark(items[0],true)">截至本条全部已读</button></view>
    <text v-if="error || !items.length" class="small muted">{{error || (loading?'正在读取…':'暂无风险通知')}}</text>
    <view v-for="n in items" :key="n.id" class="call-record stack">
      <view class="row-between"><text class="strong">{{n.symbol}} / USDT · {{callLabel(n.severity)}}</text><text class="tiny" :class="n.read?'muted':'unread'">{{n.read?'已读':'未读'}}</text></view>
      <text class="small numeric">标记价 {{n.markPrice}} USDT · 资产负债比 {{n.ratio}}×</text>
      <text class="small muted">{{date(n.markTime)}} · {{n.outcome==='repaid'?'本轮已还清':n.outcome==='recovered'?'本轮风险已解除':'本轮风险监测中'}}</text>
      <text class="tiny muted">{{mailLabel(n.mail)}} · 提醒线 {{callRatio(n.thresholdPercent)}}×</text>
      <view class="call-actions"><button class="text-btn" @click="review(n)">查看触线 K 线</button>
        <button class="text-btn" @click="livePage('margin',{symbol:n.symbol})">打开逐仓</button>
        <button class="text-btn" @click="contactReceipt({type:'margin_call',id:n.id})">咨询此通知</button>
        <button v-if="!n.read" class="text-btn" @click="mark(n,false)">标为已读</button></view>
    </view>
    <view class="row-between"><button class="chip" :disabled="loading" @click="read">刷新通知</button>
      <button v-if="trail.length" class="chip" :disabled="loading" @click="back">上一页</button>
      <button v-if="next" class="chip" :disabled="loading" @click="forward">下一页</button></view>
  </view>
</template>
<script setup>
import {computed,ref,watch} from 'vue'
import Decimal from 'decimal.js'
import {profile,token,request,command,livePage,refresh,contactReceipt} from '../../services/platform.js'
import {useMarginAccount} from '../../services/marginRisk.js'
import {useExitPages} from '../../services/exitPages.js'
import {useChartVisibility} from '../chart/navigation.js'
import {venueSymbols} from '../../utils/venueMarkets.js'
import {chartDate} from '../../utils/chart.js'
import {callHours,callRatio,callThreshold,validCallSettings,validMarginCall,callLabel,mailLabel} from '../../utils/marginCalls.js'

const props=defineProps({initialSymbol:String}),markets=venueSymbols.margin
const market=ref(markets.includes(props.initialSymbol)?props.initialSymbol:'')
const owner=computed(()=>profile.value?.user.id), visible=useChartVisibility()
const {account,read:readRisk}=useMarginAccount(market,owner,visible)
const rule=computed(()=>validCallSettings(account.value?.callSettings)?account.value.callSettings:null)
const cooling=computed(()=>rule.value?.nextChangeMs>account.value?.risk?.asOfMs)
const date=t=>chartDate(t,'Asia/Shanghai','YYYY-MM-DD HH:mm:ss')+' UTC+8'
const draft=ref(null),saving=ref(false),actionError=ref('')
const scope=computed(()=>visible.value && owner.value ? '/margin/calls'+(market.value?'?symbol='+market.value:''):'')
const {items,page,trail,next,forward,back,read,busy:loading,error}=useExitPages(scope,{
  token,request,interval:5000,revision:computed(()=>profile.value?.accountStream?.cursor?.risk),
  validate:r=>r.owner===owner.value && r.scope==='mine' && r.symbol===(market.value||null) && r.items.every(n=>validMarginCall(n,owner.value,market.value))
})
watch([market,token,owner],()=>{draft.value=null;actionError.value=''})
function edit(){
  if(!rule.value || cooling.value)return
  actionError.value='';draft.value={ratio:callRatio(rule.value.thresholdPercent),hours:rule.value.repeatHours,revision:rule.value.revision,confirm:false}
}
async function save(){
  const d=draft.value, session=token.value, symbol=market.value, uid=owner.value
  if(!d || saving.value || !rule.value)return
  const percent=callThreshold(d.ratio)
  if(percent===null){actionError.value='提醒比例须为 1.11 至 2.00，最多两位小数';return}
  if(d.hours===rule.value.repeatHours && percent===rule.value.thresholdPercent){actionError.value='请选择需要修改的预警条件';return}
  actionError.value=''
  if(!d.confirm){d.ratio=callRatio(percent);d.confirm=true;return}
  saving.value=true
  try{
    const r=await command({kind:'margin_call_settings',symbol,expectedRevision:d.revision,thresholdPercent:percent,repeatHours:d.hours})
    if(token.value!==session || market.value!==symbol || uid!==owner.value)return
    if(r.owner!==uid || r.symbol!==symbol || !validCallSettings(r.callSettings) || r.callSettings.thresholdPercent!==percent ||
      r.callSettings.repeatHours!==d.hours || !new Decimal(r.callSettings.revision).eq(new Decimal(d.revision).plus(1))) throw Error('预警设置回执与本逐仓不符')
    draft.value=null;await Promise.all([readRisk(),refresh(false)])
  }catch(e){if(session===token.value && symbol===market.value){actionError.value=e.message;if(e.status===409){draft.value=null;await readRisk()}}}
  finally{saving.value=false}
}
async function mark(n,through){
  const session=token.value,uid=owner.value
  try{
    const r=await command({kind:'read_margin_call',id:n.id,through})
    if(session!==token.value || owner.value!==uid)return false
    if(r.owner!==uid || r.id!==n.id || r.seq!==n.seq || r.through!==through)throw Error('风险通知已读回执不符')
    await Promise.all([read(),refresh(false)]);return session===token.value && uid===owner.value
  }catch(e){if(session===token.value)actionError.value=e.message;return false}
}
async function review(n){if(n.read || await mark(n,false))livePage('marginCallChart',{order:n.id})}
</script>
<style scoped>
.call-markets,.call-actions{display:flex;gap:6px;flex-wrap:wrap}.call-markets .chosen{background:#fff2c6;color:#765700}
.call-record{border-top:1px solid var(--line);padding:12px 0;gap:5px}.call-editor{background:#f7f8fa;padding:12px;border-radius:10px}
.ratio-input{font-size:18px;background:#fff;border:1px solid var(--line);border-radius:8px;padding:8px}.unread{color:#8a620a}
</style>
