<template>
  <view class="position-leverage">
    <view v-if="pending" class="pending">
      <text class="strong">正在核对上次的调整</text>
      <text class="small muted block">查询只读取该笔回执。确认结果前请勿重复调杠杆。</text>
      <button class="btn outline wide" :disabled="busy" @click="load">查询原回执</button>
    </view>
    <view v-else-if="info">
      <view class="row-between">
        <text class="h3">{{info.symbol}}/USDT · {{info.side==='long'?'多仓':'空仓'}}</text>
        <text class="badge">{{info.leverage?info.leverage+'× 逐仓':'逐仓'}}</text>
      </view>
      <text class="small muted block">持仓 {{info.quantity}} {{info.symbol}} · 标记价 {{info.mark?.price || '—'}}</text>
      <view class="row-between small balance"><text>本仓保证金</text><text class="numeric">{{info.margin}} USDT</text></view>
      <view class="row-between small"><text>合约可用</text><text class="numeric">{{info.free}} USDT</text></view>
      <text v-if="info.blocked || !info.leverage" class="warning-text small block section-gap">{{info.blocked || '旧仓位未记录开仓倍数，只支持调整保证金。'}}</text>
      <template v-else>
        <view class="section-head level-head">
          <text class="strong">目标杠杆</text>
          <text v-if="target!==info.leverage" class="strong numeric">{{info.leverage}}× → {{target}}×</text>
        </view>
        <text v-if="cooling" class="small gold leverage-cooling">开仓冷静期内仅可降低杠杆。</text>
        <view class="levels">
          <button v-for="n in levels" :key="n" :disabled="busy || (!!cooling && n>info.leverage)" :class="['chip','level-'+n,{on:target===n}]" :aria-pressed="target===n" @click="choose(n)">{{n}}×</button>
        </view>
        <button v-if="target>info.leverage" class="release-choice" role="checkbox" :aria-checked="release" :disabled="busy" @click="toggle">
          <view class="check" :class="{checked:release}"><Icon v-if="release" name="check" :size="15" color="#202630"/></view>
          <text>同时取回多余保证金到合约账户</text>
        </button>
        <text class="tiny block muted rules">{{target>info.leverage?(release?'取回后可能更接近强平触发价，请核对下方试算。':'保留当前保证金。调高倍数后可取回额度会重新计算。'):'只调整这一笔持仓。降低杠杆时，如保证金不足，将从合约可用余额追加。'}}</text>
        <view v-if="preview" class="lever-preview">
          <view class="row-between"><text>目标初始保证金</text><text class="numeric">{{preview.initial}} USDT</text></view>
          <view class="row-between strong"><text>保证金{{deltaLabel[preview.direction]}}</text>
            <text v-if="preview.direction!=='keep'" class="numeric">{{preview.amount}} USDT</text></view>
          <view class="row-between"><text>本仓保证金</text><text class="numeric">{{info.margin}} → {{preview.marginAfter}}</text></view>
          <view v-if="preview.freeAfter!==null" class="row-between"><text>合约可用</text><text class="numeric">{{info.free}} → {{preview.freeAfter}}</text></view>
          <view class="row-between"><text>本方强平触发价</text><text class="numeric" :class="{down:release}">{{info.ownTrigger || '—'}} → {{preview.triggerAfter || '—'}}</text></view>
          <text v-if="preview.blocked" class="warning-text">{{preview.blocked}}</text>
          <text v-else class="tiny muted">{{seconds?'试算剩余 '+seconds+' 秒，行情或仓位变化需重算':'试算已过期，请重新核对'}}</text>
        </view>
        <button v-if="preview?.quote && seconds" class="btn primary wide lever-confirm" :disabled="busy" @click="submit">
          确认调整至 {{target}}×{{release?' 并取回保证金':''}}
        </button>
        <button v-else class="btn primary wide lever-quote" :disabled="busy || target===info.leverage" @click="estimate">{{preview?'重新试算':'试算保证金与强平价'}}</button>
      </template>
    </view>
    <view v-if="receipt" class="small success" role="status">
      <text class="strong">已调整至 {{receipt.target}}×</text>
      <text class="block" selectable>回执 {{receipt.id}}</text>
    </view>
    <text v-if="error" class="small down block" role="alert">{{error}}</text>
    <button v-if="!pending" class="text-btn small" :disabled="busy" @click="load">刷新持仓</button>
    <LeverageHistory :owner="owner" :contract="contract" :revision="revision"/>
  </view>
</template>
<script setup>
import {computed, onBeforeUnmount, onMounted, ref} from 'vue'
import Icon from '../Icon.vue'
import {useCooling} from '../../services/cooling.js'
import LeverageHistory from './LeverageHistory.vue'
import {command,request,token,platformApiOrigin,profile} from '../../services/platform.js'
import {pendingFingerprint} from '../../utils/pending.js'
import {levels,deltaLabel,verifyLeverageQuote,leverageAction,leverageReceipt} from '../../utils/positionLeverage.js'
const cooling=useCooling('futures')
const props=defineProps({owner:String,contract:String})
const emit=defineEmits(['changed'])
const owner=props.owner,contract=props.contract,session=token.value
const storage='exchange.leverage.'+pendingFingerprint(JSON.stringify([platformApiOrigin,owner,contract]))
const info=ref(null),target=ref(0),release=ref(false),receipt=ref(null),pending=ref(''),revision=ref(0)
const busy=ref(false),error=ref(''),seconds=ref(0)
const preview=computed(()=>info.value?.proposal)
let alive=true,clock
const current=()=>alive && session===token.value && profile.value?.user?.id===owner && props.contract===contract
function clear(){
  clearInterval(clock)
  seconds.value=0
  if(info.value)delete info.value.proposal
  receipt.value=null
  error.value=''
}
function choose(n){clear();target.value=n;release.value=false}
function toggle(){clear();release.value=!release.value}
async function run(task){
  if(!current() || busy.value)return
  busy.value=true
  error.value=''
  try{await task()}catch(e){if(current())error.value=e.message || '请刷新后重试'}
  finally{busy.value=false}
}
async function snapshot(){
  const data=await request('/positions/margin?contract='+encodeURIComponent(contract))
  if(!current())return
  if(data.owner!==owner || data.contract!==contract)throw Error('持仓归属已变化')
  info.value=data
  target.value=data.leverage
  release.value=false
}
function forget(){
  if(uni.getStorageSync(storage)===pending.value)uni.removeStorageSync(storage)
  pending.value=''
}
function accept(item,expected){
  if(!leverageReceipt(item,owner,contract,expected))throw Error('调整结果与原试算不符，请核对回执')
  forget()
  clear()
  info.value=null
  receipt.value=item
  revision.value++
  emit('changed')
}
function load(){
  return run(async()=>{
    clear()
    if(pending.value){
      const r=await request('/positions/leverage/receipt','POST',{contract,quote:pending.value})
      if(!current())return
      if(r.owner!==owner || r.contract!==contract)throw Error('调整回执与原持仓不符')
      if(r.item)accept(r.item,null)
      else if(r.item===null){
        forget()
        error.value='暂未查到已生效的调整，请核对持仓和历史记录。'
      }else throw Error('尚未核实调整结果')
    }
    await snapshot()
  })
}
function estimate(){
  run(async()=>{
    clear()
    const start=Date.now()
    const q=await request('/positions/leverage?contract='+encodeURIComponent(contract)+'&target='+target.value+'&release='+release.value)
    if(!current())return
    if(!verifyLeverageQuote(q,owner,contract,target.value,release.value))throw Error('试算与目标杠杆不一致，请刷新')
    info.value=q
    const deadline=start+q.proposal.expiresMs-q.serverMs
    const tick=()=>{seconds.value=Math.max(0,Math.ceil((deadline-Date.now())/1000));if(!seconds.value)clearInterval(clock)}
    clock=setInterval(tick,500)
    tick()
  })
}
function submit(){
  if(!seconds.value || !preview.value?.quote || pending.value)return
  run(async()=>{
    const q=info.value,body=leverageAction(q)
    uni.setStorageSync(storage,body.quote)
    pending.value=body.quote
    try{
      const result=await command(body,body.quote)
      if(!current())return
      accept(result,q)
    }catch(e){
      if(current() && e.status>=400 && e.status<500 && !e.tradeBusy){
        forget();clear()
        try{await snapshot()}catch{info.value=null}
      }
      throw e
    }
    await snapshot()
  })
}
onMounted(()=>{
  const saved=uni.getStorageSync(storage)
  if(typeof saved==='string' && /^[0-9a-f]{64}$/.test(saved))pending.value=saved
  load()
})
onBeforeUnmount(()=>{alive=false;clearInterval(clock)})
</script>
<style scoped>
.position-leverage{display:grid;gap:9px;overflow-wrap:anywhere;min-width:0;line-height:1.55}
.balance,.level-head{margin-top:13px}
.levels{display:grid;grid-template-columns:repeat(5,minmax(0,1fr));gap:6px}
.levels .chip{min-width:0;padding:6px 0;justify-content:center;font-size:14px}
.release-choice{font-size:13px;display:flex;align-items:center;gap:8px;line-height:1.6;padding:10px 0 0;text-align:left}
.check{width:16px;height:16px;border-radius:4px;border:1px solid #acb4bf;display:grid;place-items:center;flex-shrink:0}
.checked{border-color:#f3bd14;background:#ffda45}
.rules{margin:10px 0}
.lever-preview,.success,.pending{padding:10px;border-radius:6px;background:#f7f8fa;display:grid;gap:6px;margin-bottom:10px;font-size:13px}
.lever-preview .row-between{gap:8px}
.lever-preview .numeric{text-align:right}
.lever-preview .row-between>:first-child{flex-shrink:0}
.success{background:#f0faf5}
</style>
