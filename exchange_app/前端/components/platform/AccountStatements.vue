<template>
  <Sheet title="导出账单" @close="$emit('close')">
    <view class="export-tabs tabs">
      <button :class="['tab',{on:!history}]" @click="history=false">申请导出</button>
      <button :class="['tab',{on:history}]" @click="showHistory">导出记录</button>
    </view>
    <view v-if="!history" class="export-form">
      <view class="export-options">
        <button v-for="(label,k) in kinds" :key="k" :class="['chip',{selected:kind===k}]" @click="changeKind(k)">{{label}}</button>
      </view>
      <view class="statement-zone">
        <text class="small muted">日期范围</text>
        <view class="export-options">
          <button v-for="z in ['UTC+8','UTC']" :key="z" :class="['chip',{selected:zone===z}]" :disabled="busy" @click="setZone(z)">{{z==='UTC+8'?'北京时间':'UTC'}}</button>
        </view>
      </view>
      <view class="export-options">
        <button v-for="days in [7,30,90,180]" :key="days" :class="['chip',{selected:span===days}]" @click="preset(days)">近 {{days}} 天</button>
      </view>
      <view class="export-dates">
        <picker mode="date" :value="start" :end="end||today" @change="custom('start',$event)"><view class="pick">{{start}}</view></picker>
        <text class="muted">至</text>
        <picker mode="date" :value="end" :start="start" :end="today" @change="custom('end',$event)"><view class="pick">{{end}}</view></picker>
      </view>
      <view class="export-pair">
        <view><text class="small muted">账户</text><SelectBox v-model="account" :options="accounts" :names="names"/></view>
        <view><text class="small muted">{{kind==='ledger'?'币种':'交易对'}}</text><SelectBox v-model="asset" :options="assets" :names="assetNames"/></view>
      </view>
      <checkbox-group @change="notify=$event.detail.value.includes('mail')">
        <label class="export-mail"><checkbox value="mail" :checked="notify" color="#ad8200"/>完成后通知绑定邮箱</label>
      </checkbox-group>
      <text class="tiny muted">CSV 按申请时的账本生成，包含上次刷新以来的新流水。每份最多 366 天，生成后 7 天内可下载。</text>
      <text v-if="quota" class="small muted">本月已申请 {{quota.used}} / {{quota.limit}} 份 · 按北京时间重置</text>
      <button class="btn primary generate-statement" :disabled="busy || !quota || quota.used>=quota.limit" @click="generate">{{busy?'正在申请…':'生成账单'}}</button>
      <button v-if="!quota && problem" class="text-btn" @click="read">重新读取额度</button>
    </view>
    <view v-else class="export-history">
      <view class="section-head"><text class="small muted">下载有效期 7 天</text><button class="text-btn" @click="read">刷新</button></view>
      <view v-for="r in rows" :key="r.id" :data-report-id="r.id" class="export-record">
        <view class="section-head"><text class="strong">{{kinds[r.terms.kind]}}</text><text class="small">{{states[r.state]}}</text></view>
        <text class="small">{{r.terms.startDate}} 至 {{r.terms.endDate}} · {{r.terms.zone === 'UTC' ? 'UTC' : '北京时间'}}</text>
        <text class="tiny muted">{{accountLabel(r.terms.account)}} · {{assetLabel(r.terms)}} · {{r.rows}} 条</text>
        <text v-if="r.state==='ready'" class="tiny muted">{{dateTime(r.expiresMs)}} 到期 · 北京时间</text>
        <text v-if="r.state==='failed'" class="small down">生成时遇到数据异常，请联系客服核对账单编号。</text>
        <text class="tiny muted export-id" selectable>账单编号 {{r.id}}</text>
        <view class="export-options">
          <button v-if="r.state==='ready'" class="chip save-statement" :disabled="!!saving" @click="save(r)">{{saving===r.id?'正在保存…':'保存 CSV'}}</button>
          <button class="text-btn statement-support" @click="contactReceipt({type:'statement',id:r.id})">咨询这份账单</button>
        </view>
      </view>
      <text v-if="!rows.length && !problem" class="small muted">{{loading?'正在读取…':'暂无导出记录'}}</text>
      <view v-if="trail.length || next" class="export-options">
        <button class="chip" :disabled="!trail.length || loading" @click="turn(false)">上一页</button>
        <button class="chip" :disabled="!next || loading" @click="turn(true)">下一页</button>
      </view>
    </view>
    <text v-if="message" class="small block export-feedback" role="status">{{message}}</text>
    <text v-if="problem" class="small down block export-feedback" role="alert">{{problem}}</text>
  </Sheet>
</template>
<script setup>
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import Sheet from '../Sheet.vue'
import SelectBox from './SelectBox.vue'
import { chartDate, shiftDay } from '../../utils/chartTime.js'
import { request, token, profile, walletName, saveStatement, rememberCommand, forgetCommand, contactReceipt } from '../../services/platform.js'
import { validStatement, matchesTerms } from '../../utils/statements.js'
const p=defineProps({owner:String,initialKind:String,initialAccount:String,initialAsset:String,initialRange:Object})
defineEmits(['close'])
const kinds={ledger:'资产流水',trades:'成交明细'}, states={generating:'生成中',ready:'可下载',expired:'已过期',failed:'生成失败'}
const kind=ref(p.initialKind||'ledger'), history=ref(false), account=ref(p.initialAccount||'all'),asset=ref(p.initialAsset||'all')
const coins=['BTC','ETH','BNB','SOL']
const accounts=computed(()=>['all',...(kind.value==='ledger'?['funding','spot','earn','futures','merchant_bond','withdrawal']:['spot','futures']),'margin',...coins.map(c=>'margin:'+c)])
const accountLabel = account => !account || account === 'all' ? '全部账户' : walletName(account)
const names = computed(() => Object.fromEntries(accounts.value.map(k => [k, accountLabel(k)])))
const assets=computed(()=>['all',...(kind.value==='ledger'?['USDT','XLAN']:[]),...coins])
const assetLabel=t=>t.asset?(t.kind==='trades'?t.asset+'/USDT':t.asset):t.kind==='ledger'?'全部币种':'全部交易对'
const assetNames=computed(()=>Object.fromEntries(assets.value.map(k=>[k,assetLabel({kind:kind.value,asset:k==='all'?null:k})])))
const zone=ref(p.initialRange?.zone==='UTC'?'UTC':'UTC+8')
const beijing=ref(chartDate(Date.now(),'Asia/Shanghai','YYYY-MM-DD'))
const utc=ref(new Date().toISOString().slice(0,10))
const today=computed(()=>zone.value==='UTC'?utc.value:beijing.value)
const end=ref(p.initialRange?.end || today.value), start=ref(p.initialRange?.start || shiftDay(end.value,-29)), span=ref(p.initialRange?0:30), notify=ref(false)
function setZone(z) {
  if(zone.value===z)return
  zone.value=z
  if(span.value)preset(span.value)
  else if(end.value>today.value){
    end.value=today.value
    if(start.value>end.value)start.value=end.value
  }
}
const dateTime=ms=>chartDate(ms,'Asia/Shanghai','YYYY-MM-DD HH:mm')
const quota=ref(null), rows=ref([]),trail=ref([]),next=ref(''),loading=ref(false),busy=ref(false),saving=ref('')
const problem=ref(''),message=ref('')
let revision=0,timer,alive=true
function current(session){return alive && !!session && token.value===session && profile.value?.user?.id===p.owner}
function preset(n){span.value=n;end.value=today.value;start.value=shiftDay(end.value,1-n)}
function custom(key,e){span.value=0;if(key==='start')start.value=e.detail.value;else end.value=e.detail.value}
function changeKind(k){kind.value=k;if(!accounts.value.includes(account.value))account.value='all';if(!assets.value.includes(asset.value))asset.value='all'}
function showHistory(){history.value=true;trail.value=[];next.value='';message.value='';void read()}
function turn(forward){trail.value=forward?[...trail.value,next.value]:trail.value.slice(0,-1); next.value='';rows.value=[];void read()}
async function read(){
  const session=token.value,v=++revision,cursor=trail.value[trail.value.length-1]
  loading.value=true
  try{
    const r=await request('/statements?limit=6'+(cursor?'&before='+encodeURIComponent(cursor):''))
    if(v!==revision || !current(session))return
    if(r.owner!==p.owner || !Array.isArray(r.items) || !r.items.every(validStatement) || !Number.isInteger(r.monthlyLimit) ||
      !Number.isInteger(r.used) || !/^\d{4}-\d\d-\d\d$/.test(r.today) || (r.next!==null && !/^[1-9]\d*$/.test(r.next)))throw Error('导出记录与当前账户不符')
    const was=today.value
    beijing.value=r.today
    if(/^\d{4}-\d\d-\d\d$/.test(r.utcToday))utc.value=r.utcToday
    if(today.value!==was&&span.value)preset(span.value)
    quota.value={used:r.used,limit:r.monthlyLimit};rows.value=r.items;next.value=r.next||'';problem.value=''
  }catch(e){if(v===revision && current(session))problem.value=e.message}
  finally{if(v===revision)loading.value=false}
}
async function generate(){
  if(busy.value)return
  const session=token.value
  const terms={kind:kind.value,startDate:start.value,endDate:end.value,account:account.value==='all'?null:account.value,
    asset:asset.value==='all'?null:asset.value,notifyEmail:notify.value,...(zone.value==='UTC'?{zone:'UTC'}:{})}
  if(start.value>end.value || shiftDay(start.value,365)<end.value || end.value>today.value){problem.value='请选择截至今天的 1 至 366 天';return}
  busy.value=true;problem.value='';message.value=''
  try{
    const pending=rememberCommand({kind:'account_statement',terms})
    const r=await request('/statements','POST',terms,pending.nonce)
    if(!current(session))return
    if(r.owner!==p.owner || !validStatement(r.item) || !matchesTerms(r.item.terms,terms))throw Error('未收到本账户的账单回执，请从导出记录核对')
    forgetCommand(pending.key,pending.nonce);showHistory()
  }catch(e){if(current(session))problem.value=e.message}
  finally{busy.value=false}
}
async function save(item){
  if(saving.value)return
  const session=token.value
  saving.value=item.id;problem.value='';message.value=''
  try{
    const r=await saveStatement(item,p.owner)
    if(current(session))message.value=r==='saved'?'账单已保存到所选位置':r==='browser'?'请在浏览器下载中查看账单':'已取消保存'
  }catch(e){if(current(session))problem.value=e.message||'账单保存失败'}
  finally{saving.value=''}
}
watch([token,()=>p.owner],()=>{revision++;quota.value=null;rows.value=[];trail.value=[];next.value='';message.value='';problem.value=''})
onMounted(()=>{changeKind(kind.value);void read();timer=setInterval(()=>{if(history.value && !loading.value && rows.value.some(r=>r.state==='generating'))void read()},1500)})
onUnmounted(()=>{alive=false;revision++;clearInterval(timer)})
</script>
<style scoped>
.export-form .btn.generate-statement{display:flex;justify-content:center;align-items:center;width:100%;min-height:42px;margin:0}
.statement-zone{display:flex;justify-content:space-between;align-items:center;gap:6px}.export-tabs{margin-bottom:12px}.export-form,.export-history,.export-record{display:grid;gap:9px}
.export-options,.export-dates{display:flex;gap:6px;align-items:center;flex-wrap:wrap}.export-dates picker{flex:1;min-width:100px}
.export-pair{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1fr);gap:8px}.export-mail{display:flex;align-items:center;gap:4px;font-size:13px}
.export-record{border-top:1px solid #eceef1;padding:10px 0 4px;gap:5px}.export-record .chip{justify-self:start}.export-id{overflow-wrap:anywhere}
.export-feedback{margin-top:10px}.selected{background:#fff5cb;color:#6c5100}
</style>
