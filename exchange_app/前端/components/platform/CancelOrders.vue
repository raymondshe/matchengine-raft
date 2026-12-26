<template>
  <view class="panel pad bulk-cancel">
    <view class="tabs">
      <button :class="['tab',{on:screen==='quote'}]" @click="screen='quote'">批量撤单</button>
      <button :class="['tab',{on:screen!=='quote'}]" @click="screen='history'">撤单记录</button>
    </view>
    <button class="text-btn small dg-link" @click="livePage('disconnect',{mode:scope.wallet,symbol:scope.symbol})">设置断线自动撤单 ›</button>
    <view v-if="pending" class="summary-box">
      <text class="strong">有一笔撤单结果待核对</text>
      <view class="actions">
        <button class="chip" :disabled="sending" @click="lookup(false)">查询提交结果</button>
        <button v-if="missing" class="chip" :disabled="sending" @click="lookup(true)">结束未提交申请</button>
      </view>
    </view>
    <template v-if="screen==='quote'">
      <view class="bulk-fields">
        <view><text class="label">交易账户</text><SelectBox v-model="scope.wallet" :options="Object.keys(cancelWallets)" :names="cancelWallets"/></view>
        <view><text class="label">交易对</text><SelectBox v-model="scope.symbol" :options="symbols" :names="symbolNames"/></view>
        <view><text class="label">委托方向</text><SelectBox v-model="scope.side" :options="Object.keys(cancelSides)" :names="cancelSides"/></view>
        <view><text class="label">委托类型</text><SelectBox v-model="scope.category" :options="Object.keys(cancelCategories)" :names="cancelCategories"/></view>
      </view>
      <view class="small muted">批量撤单不会停止后续 TWAP 子单。<button class="text-btn small twap-review" @click="livePage('twap',{section:'open'})">管理分时计划 ›</button></view>
      <view v-if="scope.wallet==='spot'" class="small muted">撤销网格子单会结束该格，其他格仍可补单。<button class="text-btn small grid-review" @click="livePage('grid',{section:'open'})">管理现货网格 ›</button></view>
      <view v-if="quote" class="summary-box bulk-review">
        <text class="h3">普通委托 {{ quote.orders }} 笔 · 条件单 {{ quote.conditions }} 组</text>
        <view v-for="a in quote.assets" :key="a.asset" class="list-row"><text>预计解冻</text><view class="align-r"><text>{{ a.reserved }} {{ a.asset }}</text><text v-if="a.repayCap!=='0'" class="tiny muted block">其中最多 {{ a.repayCap }} {{ a.asset }} 可用于自动还款</text></view></view>
        <text class="small muted block">{{ quote.count?'已配对的条件与子单按一组计数。确认后只撤尚未成交的余量，新下或已改单的委托保留。':'此范围当前没有可撤委托。' }}</text>
        <text v-if="scope.wallet==='futures' && quote.conditions" class="small muted block">撤销止盈止损会解除对应的价格保护，当前持仓继续持有。</text>
        <text v-if="quote.count" class="tiny muted block">{{ secondsLeft ? '剩余 '+secondsLeft+' 秒 · 本机时间 '+clock(quote.expiresMs)+' 截止' : '核对已过期，请刷新撤单范围' }}</text>
      </view>
      <view class="actions"><button class="btn outline" :disabled="reading || sending" @click="readQuote">{{ reading?'正在核对…':'刷新撤单范围' }}</button>
        <button v-if="quote?.count" class="btn primary confirm-bulk" :disabled="!!pending || sending || !secondsLeft" @click="confirmQuote">确认批量撤单</button></view>
      <text v-if="quoteError" class="small down" role="alert">{{ quoteError }}</text>
    </template>
    <template v-else-if="screen==='history'">
      <button v-for="b in batches" :key="b.id" class="list-row bulk-entry" @click="openDetail(b.id)">
        <view><text class="strong">{{ cancelWallets[b.scope.wallet] }} · {{ symbolNames[b.scope.symbol] }}</text>
          <text class="small muted block">{{ when(b.createdMs/1000) }} · {{ cancelCategories[b.scope.category] }}</text></view>
        <text>核对 {{ b.reviewed }} 笔　›</text>
      </button>
      <text v-if="!batches.length && !historyBusy && !historyError" class="muted">暂无批量撤单记录</text>
      <view class="actions"><button v-if="historyTrail.length" class="chip" @click="historyBack">上一页</button><button class="chip" @click="readHistory">刷新记录</button><button v-if="historyNext" class="chip" @click="historyForward">下一页</button></view>
      <text v-if="historyError" class="down small">{{ historyError }}</text>
    </template>
    <template v-else>
      <view class="row-between"><text class="h3">批量撤单回执</text><button class="text-btn" @click="screen='history'">返回记录</button></view>
      <template v-if="detail">
        <view class="summary-box"><text class="strong">{{ cancelWallets[detail.batch.scope.wallet] }} · {{ symbolNames[detail.batch.scope.symbol] }} · {{ cancelSides[detail.batch.scope.side] }}</text>
          <text class="small block">核对 {{ detail.batch.reviewed }} 笔，实际撤销 {{ detail.result.orders }} 笔普通委托和 {{ detail.result.conditions }} 组条件单</text>
          <text v-if="detail.result.count<detail.batch.reviewed" class="small muted block">{{ detail.batch.reviewed-detail.result.count }} 笔在确认前已结束或已改单</text>
          <text class="tiny muted block" selectable>{{ detail.batch.id }}</text></view>
        <view v-for="a in detail.result.assets" :key="a.asset" class="list-row">
          <text>{{ a.asset }}</text><view class="align-r"><text class="strong">解冻 {{ a.released }}</text><text class="small muted block">自动还款 {{ a.repaid }} · 返还可用 {{ a.available }}</text></view>
        </view>
        <view v-for="r in detail.items" :key="r.kind+r.id" class="bulk-item">
          <text class="strong">{{ r.symbol }} · {{ cancelKinds[r.kind] }} · {{ cancelSides[r.side] }}</text>
          <text v-if="r.quantity===null" class="small block">已撤销随仓位数量执行的平仓条件</text>
          <text v-else class="small block">已成交 {{ r.filled }} · 已撤 {{ r.quantity }} {{ r.symbol }} · 解冻 {{ r.released }} {{ r.asset }}</text>
          <text v-if="r.proceedsReturn" class="small block" selectable>成交所得退回 {{ r.proceedsReturn.amount }} {{ r.proceedsReturn.asset }} · 流水 #{{ r.proceedsReturn.movement }}</text>
          <text v-if="r.loanReceipt" selectable class="tiny muted block">还款 {{ r.repaid }} {{ r.asset }} · {{ r.loanReceipt }}</text>
          <button v-if="r.order" class="text-btn" @click="orderId=r.order">查看委托与成交</button>
        </view>
      </template>
      <view class="actions"><button v-if="detailTrail.length" class="chip" @click="detailBack">上一页</button><button class="chip" @click="readDetail">刷新回执</button><button v-if="detailNext" class="chip" @click="detailForward">下一页</button></view>
      <text v-if="detailError" class="small down">{{ detailError }}</text>
      <Sheet v-if="orderId" title="委托回报" @close="orderId=''"><OrderFills :order-id="orderId"/></Sheet>
    </template>
    <text v-if="actionError" class="small down" role="alert">{{ actionError }}</text>
  </view>
</template>
<script setup>
import {marginSymbol} from '../../utils/venueMarkets.js'
import {computed,ref,shallowRef,reactive,watch,onScopeDispose} from 'vue'
import SelectBox from './SelectBox.vue'
import Sheet from '../Sheet.vue'
import OrderFills from '../chart/OrderFills.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { request,token,platformApiOrigin,when,refresh,livePage } from '../../services/platform.js'
import { clock } from '../../utils/format.js'
import { cancelWallets,cancelSymbols,cancelSides,cancelCategories,cancelKinds,validScope,validCancelDetail,validCancelOrderQuote,useCancelOrders } from '../../services/cancelOrders.js'
import { useExitPages } from '../../services/exitPages.js'
const p=defineProps({owner:String,wallet:String,symbol:String,initial:String})
const owner=computed(()=>p.owner), visible=useChartVisibility()
const screen=ref(p.initial==='history'?'history':'quote'), selected=ref(''),orderId=ref('')
const scope=reactive({wallet:Object.prototype.hasOwnProperty.call(cancelWallets,p.wallet)?p.wallet:'spot',symbol:cancelSymbols.includes(p.symbol)?p.symbol:'all',side:'all',category:'all'})
const symbols=computed(()=>marginSymbol(scope.wallet)?[marginSymbol(scope.wallet)]:['all',...cancelSymbols])
const symbolNames={all:'全部交易对',...Object.fromEntries(cancelSymbols.map(s=>[s,s+'/USDT']))}
watch(()=>scope.wallet,w=>{if(marginSymbol(w))scope.symbol=marginSymbol(w)},{immediate:true,flush:'sync'})
const quote=shallowRef(null),secondsLeft=ref(0),reading=ref(false),quoteError=ref('')
let epoch=0,timer,deadline=0
const elapsedTime=()=>globalThis.performance?.now?.() ?? Date.now()
function updateClock(){
  secondsLeft.value=Math.max(0,Math.ceil((deadline-elapsedTime())/1000))
  if(!secondsLeft.value)clearInterval(timer)
}
function confirmQuote(){
  updateClock()
  if(secondsLeft.value && quote.value)submit(quote.value)
}
function openDetail(id){selected.value=id;screen.value='detail'}
const {pending,busy:sending,error:actionError,missing,lookup,submit}=useCancelOrders(owner,{
  token,origin:platformApiOrigin,request,
  store:{get:k=>uni.getStorageSync(k),set:(k,v)=>uni.setStorageSync(k,v),remove:k=>uni.removeStorageSync(k)},
  accepted:b=>{openDetail(b.id);refresh(false).catch(()=>{})}
})
async function readQuote(){
  const n=++epoch;clearInterval(timer);quote.value=null;secondsLeft.value=0;quoteError.value='';reading.value=false
  if(!visible.value||!token.value||!owner.value||screen.value!=='quote')return
  const reviewed={...scope},started=elapsedTime();reading.value=true
  try{
    const r=await request('/orders/cancel-all/quote','POST',reviewed)
    if(n!==epoch)return
    if(!validCancelOrderQuote(r,owner.value,reviewed))throw Error('返回的委托或资金范围与当前账户不符')
    quote.value=r
    if(r.count){
      // Deduct transit time so a slow response never extends the signed confirmation.
      deadline=started+(r.expiresMs-r.serverTime)
      timer=setInterval(updateClock,250)
      updateClock()
    }
  }catch(e){if(n===epoch)quoteError.value=e.message}finally{if(n===epoch)reading.value=false}
}
watch([visible,token,owner,screen,()=>scope.wallet,()=>scope.symbol,()=>scope.side,()=>scope.category],readQuote,{immediate:true,flush:'sync'})
watch([owner,token],()=>{selected.value='';orderId.value='';screen.value=p.initial==='history'?'history':'quote'},{flush:'sync'})
onScopeDispose(()=>{epoch++;clearInterval(timer)})
const historyPath=computed(()=>visible.value&&screen.value==='history'?'/orders/cancel-all':'')
const {items:batches,trail:historyTrail,next:historyNext,busy:historyBusy,error:historyError,read:readHistory,forward:historyForward,back:historyBack}=useExitPages(historyPath,{token,request,validate:r=>r.owner===owner.value&&r.scope==='mine'&&r.items.every(b=>b.owner===owner.value&&validScope(b.scope))})
const detailPath=computed(()=>visible.value&&screen.value==='detail'&&selected.value?'/orders/cancel-all/'+encodeURIComponent(selected.value):'')
const {page:detail,trail:detailTrail,next:detailNext,error:detailError,read:readDetail,forward:detailForward,back:detailBack}=useExitPages(detailPath,{token,request,validate:r=>validCancelDetail(r,owner.value,selected.value)})
</script>
<style scoped>
.bulk-cancel{display:grid;gap:14px}.bulk-fields{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:12px}.bulk-entry{width:100%;text-align:left;background:#fff}.bulk-item{padding:10px 0;border-bottom:1px solid var(--line)}.summary-box>.small,.summary-box>.tiny{margin-top:6px}
</style>
