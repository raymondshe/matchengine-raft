<template>
  <view class="merchant-ads">
    <view class="section-head"><text class="h3">我的广告</text>
      <button v-if="eligible && !frozen" class="btn primary" :disabled="busy || pending.length>0" @click="start">发布广告</button></view>
    <text v-if="cleaning" class="small block">广告已停止接单，未售库存正在分批退回。</text>
    <view class="ad-filters">
      <button v-for="(name,k) in filters" :key="k" :class="['chip',{on:state===k}]" @click="state=k">{{ name }}</button>
      <button class="text-btn" @click="read">刷新</button>
    </view>
    <view v-for="op in pending" :key="op.nonce" class="summary-box">
      <text class="small block">{{ adActions[op.action] }}广告的提交结果待核对</text>
      <button class="text-btn" :disabled="busy" @click="resolve(op,false)">查询原操作</button>
      <button class="text-btn" :disabled="busy" @click="resolve(op,true)">结束未提交操作</button>
    </view>
    <text v-if="error || notice" class="small block" role="status">{{ error || notice }}</text>
    <view v-for="a in displayed" :key="a.id" class="ad-card">
      <view class="row-between"><text class="strong">{{ a.side==='sell'?'出售':'收购' }} USDT · ¥{{ num(a.price) }}</text><text class="chip">{{ statusText(a) }}</text></view>
      <text v-if="a.floatingPrice" class="tiny muted block">{{ floatLabel(a.floatingPrice) }}</text>
      <text class="small block">{{ a.method }} · {{ a.paymentMinutes }} 分钟付款</text>
      <text v-if="a.orderLimits" class="small block">{{ limitsLabel(a.orderLimits) }}</text>
      <text class="small muted block">{{ a.status==='paused'?'计划数量':'可用数量' }} {{ a.quantity }} USDT · 单笔 {{ a.minimum }}–{{ a.maximum }}</text>
      <view class="ad-filters">
        <button v-if="eligible && a.status!=='closed' && !frozen" class="chip" :disabled="locked || (a.status==='online' && !accepting)" @click="open(a,'edit')">编辑</button>
        <button v-if="a.status==='online' && !frozen && !exit" class="chip" :disabled="locked" @click="open(a,'pause')">暂停</button>
        <button v-if="a.status==='paused' && eligible && !frozen" class="chip" :disabled="locked || !accepting" @click="open(a,'resume')">上线</button>
        <button v-if="a.status!=='closed' && !frozen && !exit" class="chip" :disabled="locked" @click="open(a,'close')">关闭广告</button>
        <button class="text-btn" @click="open(a,'history')">变更记录</button>
      </view>
    </view>
    <text v-if="!displayed.length && !error" class="muted small block">{{ reading || items.length?'正在读取广告…':'当前没有广告' }}</text>
    <view v-if="trail.length || next" class="ad-filters"><button v-if="trail.length" class="chip" @click="back">上一页</button><button v-if="next" class="chip" @click="forward">下一页</button></view>
    <Sheet v-if="mode" :title="titles[mode]" @close="close">
      <view v-if="mode==='history'" class="ad-history">
        <text v-if="current" class="small block" selectable>广告编号 {{ current.listing }}</text>
        <view v-for="e in history" :key="e.revision" class="ad-card">
          <view class="row-between"><text class="strong">第 {{ e.revision }} 版 · {{ adActions[e.action] }}</text><text class="small">{{ adStates[e.status] }}</text></view>
          <text class="small block">¥{{ num(e.price) }} · {{ e.quantity }} USDT · {{ e.paymentMinutes }} 分钟</text>
          <text v-if="e.floatingPrice" class="tiny muted block">{{ floatLabel(e.floatingPrice) }} · {{ when(e.floatingPrice.asOf) }}</text>
          <MerchantRemarks :remarks="e.remarks" compact />
          <text v-if="e.autoReply" selectable class="small block saved-reply">自动回复 · {{ e.autoReply }}</text>
          <text class="small block">交易对手条件 · {{ limitsLabel(e.orderLimits) }}</text>
          <text class="tiny muted block">{{ deltaText(e.holdDelta) }} · {{ when(e.at / 1000) }}</text>
        </view>
        <text v-if="!history.length" class="small muted block">旧广告的变更记录从首次管理起保存。</text>
        <button v-if="more" class="chip" :disabled="busy" @click="older">更早的记录</button>
      </view>
      <view v-else class="ad-editor">
        <template v-if="mode==='publish' || mode==='edit'">
          <view v-if="mode==='publish'" class="ad-filters"><button v-for="(label,k) in {sell:'出售 USDT',buy:'收购 USDT'}" :key="k" :class="['chip',{on:form.side===k}]" :disabled="busy" @click="form.side=k">{{ label }}</button></view>
          <text v-else class="small muted block">{{ form.side==='sell'?'出售':'收购' }} USDT · 第 {{ current.revision }} 版 · {{ adStates[current.status] }}</text>
          <view class="form-row"><text class="label">广告定价</text>
            <view class="ad-filters pricing-modes">
              <button v-for="(name,key) in {fixed:'固定价',floating:'浮动价'}" :key="key" :class="['chip',{on:form.pricingMode===key}]"
                :aria-pressed="form.pricingMode===key" :disabled="busy" @click="form.pricingMode=key">{{ name }}</button>
            </view>
          </view>
          <view v-if="form.pricingMode==='floating'" class="form-row">
            <text class="label">浮动比例</text><view class="field"><input placeholder="0.01–1000.00" v-model="form.margin" aria-label="浮动比例" type="digit" maxlength="7" :disabled="busy" />%</view>
          </view>
        </template>
        <view v-if="useReference" class="floating-preview form-row">
          <view class="row-between"><text class="label">USDT/CNY 参考价</text><button class="text-btn" :disabled="fetching || busy" @click="loadReference">{{ fetching?'读取中…':'刷新参考价' }}</button></view>
          <text v-if="form.reference" class="small block">{{ sourceLabel(form.reference.source) }} · ¥{{ form.reference.rate }} · {{ when(form.reference.asOf) }}</text>
          <text v-if="mode==='resume'" class="small block">浮动比例 {{ form.margin }}%</text>
          <text v-if="previewPrice" class="strong block numeric">当前广告单价 ¥{{ previewPrice }} / USDT</text>
          <text v-if="referenceIssue || estimate.error" class="small warning-text block" role="status">{{ referenceIssue || estimate.error }}</text>
        </view>
        <template v-if="mode==='publish' || mode==='edit'">
          <view v-for="f in (form.pricingMode==='floating'?fields.slice(1):fields)" :key="f[0]" class="form-row"><text class="label">{{ f[1] }}</text>
            <view class="field"><input v-model="form[f[0]]" type="digit" maxlength="20" :aria-label="f[1]" :placeholder="f[2]" :disabled="busy"/></view></view>
          <view class="form-row"><text class="label">交易对手条件</text>
            <view class="ad-filters"><button v-for="(label,k) in limitModes" :key="k" :class="['chip',{on:form.limitMode===k}]" :aria-pressed="form.limitMode===k" :disabled="busy" @click="form.limitMode=k">{{ label }}</button></view>
            <view v-if="form.limitMode==='range'" class="count-range">
              <view class="field"><input v-model="form.minCompleted" type="number" maxlength="10" aria-label="最低成交单数" placeholder="最低 0 单" :disabled="busy"/></view>
              <text>至</text><view class="field"><input v-model="form.maxCompleted" type="number" maxlength="10" aria-label="最高成交单数" placeholder="上限可留空" :disabled="busy"/></view>
            </view>
            <text v-if="form.limitMode!=='all'" class="tiny muted block">{{ form.limitMode==='beginner'?'仅接受累计成交 0 单的用户。':'按用户买入和卖出后已放币的总单数核验。' }}</text>
          </view>
          <view class="form-row ad-notes">
            <button class="text-btn" :aria-expanded="showNotes" @click="showNotes = !showNotes">{{ showNotes ? '收起交易说明' : '交易条款与自动回复' }}</button>
            <template v-if="showNotes">
              <text class="label">公开交易条款</text>
              <view class="field"><textarea v-model="form.remarks" :maxlength="2400" :disabled="busy" aria-label="公开交易条款" placeholder="下单前公开展示，最多 1200 字" /></view>
              <text class="label">下单自动回复</text>
              <view class="field"><textarea v-model="form.autoReply" :maxlength="2400" :disabled="busy" aria-label="下单自动回复" placeholder="订单建立后发送至双方聊天室，最多 1200 字" /></view>
            </template>
          </view>
          <view class="form-row"><text class="label">付款时限</text><view class="ad-filters">
            <button v-for="n in paymentWindows" :key="n" :class="['chip',{on:form.paymentMinutes===n}]" :disabled="busy" @click="form.paymentMinutes=n">{{ n }} 分钟</button></view></view>
          <view class="form-row"><text class="label">支付方式</text><view class="ad-filters">
            <button v-for="(name,k) in channelNames" :key="k" :class="['chip',{on:form.methods.includes(k)}]" :disabled="busy" @click="toggle(k)">{{ name }}</button></view></view>
          <text v-if="current && !form.methods.length && !current.methods.length" class="small muted block">沿用原广告的转账说明。</text>
          <template v-if="!sandbox && form.side==='sell'"><view v-for="k in form.methods" :key="k" class="form-row"><text class="label">{{ channelNames[k] }}收款说明</text>
            <PayeePicker v-model="form.payMethods[k]" :owner="owner" :channel="k" :disabled="busy" />
            <view v-if="!form.payMethods[k]" class="field"><input v-model="form.payAccounts[k]" maxlength="360" :aria-label="channelNames[k]+'收款说明'" :disabled="busy" placeholder="仅在途订单交易对方可见"/></view></view></template>
          <view v-if="mode==='publish'" class="form-row"><text class="label">发布状态</text><view class="ad-filters"><button v-for="(label,k) in {online:'立即上线',paused:'保存为暂停'}" :key="k" :class="['chip',{on:form.status===k}]" :disabled="busy || (k==='online' && !accepting)" @click="form.status=k">{{ label }}</button></view></view>
        </template>
        <template v-else>
          <view class="list-row"><text>{{ mode==='resume' && current.floatingPrice ? '暂停时单价' : (current.side==='sell'?'出售 USDT':'收购 USDT') }}</text><text class="strong">¥{{ num(current.price) }}</text></view>
          <view class="list-row"><text>{{ current.status==='paused'?'计划数量':'可用数量' }}</text><text>{{ current.quantity }} USDT</text></view>
        </template>
        <text v-if="delta!==''" class="strong small block">{{ deltaText(delta) }}</text>
        <text class="tiny muted block">{{ explanations[mode] }}</text>
        <text v-if="issue" class="warning-text small block" role="alert">{{ issue }}</text>
        <button v-if="stale && current" class="btn outline wide" :disabled="busy" @click="open(current,mode)">重新读取广告</button>
        <button v-else class="btn primary wide" :disabled="locked || (needsOpenShop && !accepting) || (useReference && (!previewPrice || fetching))" @click="save">{{ buttons[mode] }}</button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { adNotesHash, validMerchantNote } from '../../utils/merchantAdNotes.js'
import MerchantRemarks from './MerchantRemarks.vue'
import {computed,ref,shallowRef,watch,onScopeDispose} from 'vue'
import Sheet from '../Sheet.vue'
import PayeePicker from './PayeePicker.vue'
import {useChartVisibility} from '../chart/navigation.js'
import {useExitPages} from '../../services/exitPages.js'
import {request,token,newKey,when,platformApiOrigin} from '../../services/platform.js'
import {channelNames} from '../../utils/p2pQuote.js'
import {num} from '../../utils/format.js'
import {floatLabel,sourceLabel,publicFloat,floatingDraft,sameFloat} from '../../utils/floatingPrice.js'
import {elapsed} from '../../services/c2cClock.js'
import {adStates,adActions,paymentWindows,adForm,adCommand,adHoldChange} from '../../utils/merchantAds.js'
import {limitsLabel,validLimits} from '../../utils/c2cExperience.js'
const limitModes={all:'不限',beginner:'新手专享',range:'按成交单数'}
const p=defineProps({owner:String,eligible:Boolean,frozen:Boolean,sandbox:Boolean,cleaning:Boolean,exit:Object,business:Object})
const emit=defineEmits(['updated'])
const filters={all:'全部',...adStates}
const titles={publish:'发布 U 商广告',edit:'编辑广告',pause:'暂停广告',resume:'重新上线',close:'关闭广告',history:'广告变更记录'}
const buttons={publish:'确认发布',edit:'保存修改',pause:'确认暂停',resume:'确认上线',close:'永久关闭'}
const explanations={publish:'上线后，顾客即可按本广告的单价、限额与通道下单。',edit:'新报价按本次发布时间排序。已有订单保留原价，旧版订单取消后托管款退回卖方可用余额。',pause:'暂停后大厅收起此广告。已有订单继续履约。',resume:'上线时按当前可用余额核验库存，顾客可重新下单。',close:'关闭后本广告不能重新上线。已有订单继续按原条件结算。'}
const fields=[['price','单价 CNY','0.00'],['quantity','可用数量 USDT','输入要提供的数量'],['minimum','单笔最少 USDT','输入下限'],['maximum','单笔最多 USDT','输入上限']]
const visible=useChartVisibility(),state=ref('all'),current=shallowRef(null),form=ref(adForm()),mode=ref('')
const history=shallowRef([]),more=ref(null),issue=ref(''),notice=ref(''),busy=ref(false),stale=ref(false),pending=shallowRef([])
let generation=0,screenRequest=0,referenceRead=0
const fetching=ref(false),referenceIssue=ref(''),referenceEnd=ref(0)
const useReference=computed(()=>['publish','edit','resume'].includes(mode.value) && form.value.pricingMode==='floating')
const estimate=computed(()=>{
  if(!useReference.value || !form.value.reference)return {}
  try{return floatingDraft(form.value.margin,form.value.reference)}catch(e){return {error:e.message}}
})
const previewPrice=computed(()=>estimate.value.price || '')
async function loadReference(){
  const version=++referenceRead,target=form.value
  target.reference=null;referenceIssue.value='';referenceEnd.value=0;fetching.value=false
  if(!useReference.value || !visible.value || !p.owner)return
  fetching.value=true
  try{
    const start=elapsed(),r=await request('/c2c/reference')
    if(version!==referenceRead || form.value!==target)return
    if(!r.available || r.asset!=='USDT' || r.fiat!=='CNY' || r.validFor!==180)throw Error(r.message || '暂无有效参考价')
    publicFloat({...r.reference,basisPoints:10000},undefined,r.serverTime*1000)
    referenceEnd.value=start+(r.reference.asOf+180-r.serverTime)*1000
    target.reference=r.reference;issue.value=''
  }catch(e){if(version===referenceRead)referenceIssue.value=e.message}
  finally{if(version===referenceRead)fetching.value=false}
}
watch([useReference,()=>form.value,()=>p.owner,visible],loadReference)
const path=computed(()=>visible.value && p.owner ? '/c2c/merchant/ads?state='+state.value : '')
const revision=computed(()=>[p.cleaning,p.exit?.reference,p.exit?.status,p.exit?.closedAds,p.business?.revision,p.business?.processing].join('/'))
const {items,error,busy:reading,trail,next,read,back,forward}=useExitPages(path,{token,request,interval:6500,revision,validate:r=>r.owner===p.owner&&r.items.every(a=>a.owner===p.owner && adStates[a.status] && (a.orderLimits===undefined || validLimits(a.orderLimits)))})
const showNotes=ref(false)
const displayed=computed(()=>p.exit && p.exit.status!=='closing' ? items.value.filter(a=>a.status==='closed') : items.value)
const accepting=computed(()=>!p.business || (p.business.mode==='open' && !p.business.processing))
const needsOpenShop=computed(()=>mode.value==='resume' || (mode.value==='edit' && current.value?.status==='online') || (mode.value==='publish' && form.value.status==='online'))
function statusText(ad){
  if((ad.cleanupPending || p.cleaning || p.exit) && ad.status!=='closed')return '下架处理中'
  if(ad.status==='online' && !accepting.value)return p.business?.mode==='break'?'休息中 · 保留排位':'打烊下架中'
  return adStates[ad.status]
}
const locked=computed(()=>busy.value || pending.value.length>0 || p.frozen || p.cleaning || !!p.exit)
const delta=computed(()=>adHoldChange(mode.value,current.value,form.value))
function deltaText(n){return n==='0'?'资金冻结额不变':(n.startsWith('-')?'退回可用 '+n.slice(1):'新增冻结 '+n)+' USDT'}
function close(){if(busy.value)return;showNotes.value=false;screenRequest++;mode.value='';current.value=null;form.value=adForm();issue.value='';stale.value=false;history.value=[];more.value=null}
function start(){close();if(!accepting.value)form.value.status='paused';mode.value='publish'}
watch(accepting,ok=>{if(!ok && mode.value==='publish' && !busy.value) form.value.status='paused'})
function toggle(k){form.value.methods=form.value.methods.includes(k)?form.value.methods.filter(x=>x!==k):[...form.value.methods,k]}
function storagePrefix(){return 'exchange.c2c.ad.v1.'+platformApiOrigin+'.'+p.owner+'.'}
function loadPending(){
  if(!p.owner || !token.value){pending.value=[];return}
  const prefix=storagePrefix()
  pending.value=(uni.getStorageInfoSync().keys || []).filter(k=>k.startsWith(prefix)).map(k=>uni.getStorageSync(k))
    .filter(v=>v && typeof v.nonce==='string' && v.owner===p.owner && ['publish','edit','pause','resume','close'].includes(v.action))
}
function refreshAll(){read();emit('updated')}
async function open(row,action,before=null){
  if(!row||busy.value)return
  const version=++screenRequest,epoch=generation
  busy.value=true;notice.value='';issue.value=''
  try{
    const r=await request('/c2c/merchant/ads/'+encodeURIComponent(row.id)+(before?'?before='+before:''))
    if(version!==screenRequest || epoch!==generation)return
    if(r.owner!==p.owner || r.current?.listing!==row.listing || r.current.owner!==p.owner || !validMerchantNote(r.current.remarks) || !validMerchantNote(r.current.autoReply))throw Error('广告与当前商家不符')
    if(before){history.value=[...history.value,...r.history];more.value=r.next;return}
    if(action!=='history' && (r.current.status==='closed' || (action==='pause' && r.current.status!=='online') || (action==='resume' && r.current.status!=='paused')))throw Error('广告状态已变化，请刷新')
    current.value=r.current;form.value=adForm(r.current);showNotes.value=!!(r.current.remarks || r.current.autoReply);history.value=r.history;more.value=r.next;stale.value=false;mode.value=action
  }catch(e){if(epoch===generation && version===screenRequest){notice.value=e.message;issue.value=e.message}}
  finally{if(epoch===generation && version===screenRequest)busy.value=false}
}
function older(){if(more.value)open(current.value,'history',more.value)}
async function resolve(op,end){
  if(busy.value)return
  const epoch=generation,k=storagePrefix()+op.nonce
  busy.value=true;notice.value=''
  try{
    const r=await request('/c2c/merchant/receipt','POST',{action:op.action,target:op.target,end},op.nonce)
    if(epoch!==generation)return
    if(r.owner!==p.owner || r.nonce!==op.nonce || r.action!==op.action || r.target!==op.target)throw Error('原操作回执不符')
    if(r.status==='unknown'){notice.value='服务尚未确认，可稍后核对或结束未提交操作。';return}
    if(r.status!=='ended' && !(r.status==='posted' && r.entry?.listing && r.entry.adAction===op.action && (!op.notesHash || r.entry.adNotesHash===op.notesHash) && (!op.floatingPrice || sameFloat(r.entry.floatingPrice,op.floatingPrice))))throw Error('回执无效')
    uni.removeStorageSync(k);loadPending()
    notice.value=r.status==='ended'?'已结束未提交的操作':'已查到'+adActions[op.action]+'回执 · 第 '+r.entry.revision+' 版'
    refreshAll()
  }catch(e){if(epoch===generation)notice.value=e.message}
  finally{if(epoch===generation)busy.value=false}
}
async function save(){
  if(locked.value||stale.value)return
  if(needsOpenShop.value && !accepting.value){issue.value='请先恢复店铺营业';return}
  const epoch=generation,action=mode.value
  let body
  if(useReference.value && (!form.value.reference || elapsed()>=referenceEnd.value)){issue.value='参考价已过期，请刷新后核对单价';return}
  try{body=adCommand(action,current.value,form.value,p.sandbox)}catch(e){issue.value=e.message;return}
  const op={owner:p.owner,action,target:body.id||'',nonce:newKey()},k=storagePrefix()+op.nonce
  if(body.remarks!==undefined)op.notesHash=adNotesHash(body.remarks,body.autoReply)
  if(body.pricing?.type==='floating')op.floatingPrice=publicFloat({...form.value.reference,basisPoints:body.pricing.basisPoints})
  busy.value=true;issue.value=''
  try{
    uni.setStorageSync(k,op);loadPending()
    const ack=await request('/command','POST',body,op.nonce)
    if(ack?.adAction!==action || ack.target!==op.target || (op.notesHash && ack.adNotesHash!==op.notesHash) || (op.floatingPrice && !sameFloat(ack.floatingPrice,op.floatingPrice)) || !ack.listing || !ack.revision)throw Error('未收到有效广告回执')
    uni.removeStorageSync(k)
    if(epoch!==generation)return
    busy.value=false;close();notice.value='广告已'+adActions[action]+' · 第 '+ack.revision+' 版';refreshAll()
  }catch(e){
    if(e.status>=400 && e.status<500)uni.removeStorageSync(k)
    if(epoch!==generation)return
    if(!e.status || e.status>=500){busy.value=false;close();notice.value='提交结果待核对，可查询原操作。'}
    else{issue.value=e.message;stale.value=!!current.value && e.status===409}
  }finally{if(epoch===generation){busy.value=false;loadPending()}}
}
watch([()=>p.owner,token,visible],()=>{generation++;busy.value=false;close();notice.value='';loadPending()},{immediate:true,flush:'sync'})
onScopeDispose(()=>{generation++;screenRequest++})
</script>
<style scoped>
.ad-notes .text-btn { align-self: flex-start; padding-left: 0; }
.ad-notes textarea { width: 100%; height: 64px; padding: 6px 0; font-size: 14px; line-height: 1.4; }
.saved-reply { white-space: pre-wrap; overflow-wrap: anywhere; }
.merchant-ads { margin-top:18px; }
.count-range { display:grid; grid-template-columns:minmax(0,1fr) auto minmax(0,1fr); align-items:center; gap:8px; }
.count-range input { min-width:0; }
.ad-filters { display:flex; flex-wrap:wrap; align-items:center; gap:6px; margin:8px 0; }
.ad-filters .on { background:#fff1c0; color:#735508; }
.ad-card { padding:12px 0; border-bottom:1px solid var(--line); }
.ad-card > .small,.ad-card > .tiny { margin-top:5px; }
.ad-editor,.ad-history { display:grid; gap:12px; min-width:0; }
.ad-editor .form-row,.ad-editor .ad-filters { margin:0; }
.ad-editor .form-row { min-width:0; }
</style>
