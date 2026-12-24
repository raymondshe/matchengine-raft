<template>
  <view class="stack pay">
    <WalletRefund ref="refund" :owner="owner" :frozen="frozen" :now="now" @sync="sync"
      @active="setRefund" @posted="postedRefund" @closed="closedRefund" />
    <template v-if="!refunding">
    <view v-if="pending" class="panel pad resume">
      <text class="strong block">待核对付款 · {{pending.terms.amount}} {{pending.terms.asset}}</text>
      <text class="small muted block">上次没有收到付款回执，请先核对结果。查询不会再次扣款。</text>
      <button class="btn wide outline check-receipt" :disabled="busy" @click="recover">核对原回执</button>
    </view>
    <view v-else-if="!filter && !original" class="panel pad">
      <view class="tabs">
        <button v-for="(label,key) in {receive:'收款',send:'付款'}" :key="key"
          :class="['tab','pay-'+key,{on:mode===key}]" :disabled="busy" @click="switchTo(key)">{{label}}</button>
        <text class="small muted account">资金账户 · 免手续费</text>
      </view>
      <OutboundHint v-if="mode==='send'" :owner="owner" :asset="terms?.asset" />
      <template v-if="mode==='receive'">
        <template v-if="picture">
          <view class="qr-block">
            <view class="row gap8"><Coin :code="picture.terms.asset" :size="24" />
              <text class="numeric pay-value">{{picture.terms.amount}} {{picture.terms.asset}}</text></view>
            <image v-if="now<picture.terms.expires" :src="picture.src" class="pay-qr" mode="aspectFit" aria-label="一次性站内收款二维码"/>
            <text v-if="now<picture.terms.expires" class="small muted">等待付款 · {{durationLeft(picture.terms.expires,now)}} 后失效</text>
            <text v-else class="warning-text small">收款码已过期</text>
          </view>
          <view class="line small"><text class="muted">收款 UID</text><text class="mono" selectable>{{owner}}</text></view>
          <text class="tiny muted block safe-pay">此码只能在本站收款一次。请以到账记录为准，切勿凭截图放币。</text>
          <view class="pair">
            <button class="btn outline" :disabled="busy" @click="picture=null">返回</button>
            <button class="btn primary copy-code" :disabled="busy || now>=picture.terms.expires" @click="copy(picture.code)">复制收款码</button>
          </view>
          <text class="tiny mono block code-text" selectable>{{picture.code}}</text>
          <button v-if="now<picture.terms.expires" class="text-btn small cancel-code" :disabled="busy" @click="cancel(picture.terms)">取消收款</button>
        </template>
        <template v-else>
          <text class="label block">收款币种</text>
          <view class="coins">
            <button v-for="s in paymentAssets" :key="s" :class="['chip',{on:asset===s}]" :aria-pressed="asset===s" :disabled="busy" @click="asset=s">{{s}}</button>
          </view>
          <view class="form-row">
            <text class="label">收款数量</text>
            <view class="field"><input class="receive-amount" :disabled="busy" v-model="amount" type="digit" inputmode="decimal" maxlength="19" placeholder="输入数量，最多 8 位小数"/><text class="strong">{{asset}}</text></view>
          </view>
          <text class="muted small block">收款码 30 分钟内有效，仅可收款一次。对方可核对你的昵称和 UID。</text>
          <button class="btn primary wide section-gap create-code" :disabled="busy || frozen || !payAmount(amount)" @click="create">生成收款码</button>
        </template>
      </template>
      <template v-else-if="!review">
        <text class="label block">对方的站内收款码</text>
        <view class="field"><input class="code-input" v-model="input" :disabled="busy" :maxlength="90" placeholder="粘贴 XLP1- 开头的收款码" @confirm="lookup()"/></view>
        <text class="small muted block section-gap">请使用对方分享的站内收款码。链上地址、银行卡和 C2C 付款码不能在这里使用。</text>
        <view class="pair">
          <button class="btn outline scan-code" :disabled="busy || frozen" @click="scan">相册识别</button>
          <button class="btn primary preview-code" :disabled="busy || frozen || !input.trim()" @click="lookup()">核对收款人</button>
        </view>
      </template>
      <template v-else>
        <view class="pay-preview">
          <view class="line"><text class="muted">付款数量</text><text class="pay-value numeric">{{terms.amount}} {{terms.asset}}</text></view>
          <view class="line"><text class="muted">收款昵称</text><text class="peer">{{review.recipientName}}</text></view>
          <view class="line small"><text class="muted">收款 UID</text><text class="mono" selectable>{{terms.recipient}}</text></view>
          <view class="line small"><text class="muted">可用余额</text><text class="numeric">{{review.available}} {{terms.asset}}</text></view>
          <view class="line small"><text class="muted">收款码有效期</text><text class="numeric">{{durationLeft(terms.expires,now)}}</text></view>
        </view>
        <text class="small block warning-text">付款后立即到账，无法自行撤回。请通过可信渠道核对完整 UID 和金额。</text>
        <text v-if="reason" class="small block down section-gap">{{reason}}</text>
        <button v-if="!review.sufficient" class="text-btn small" @click="fund">划入资金账户</button>
        <template v-if="!reason">
          <view class="field section-gap">
            <input class="pay-email" v-model="emailCode" :disabled="busy || !challenge" type="number" maxlength="8" placeholder="8 位邮箱验证码" autocomplete="one-time-code"/>
            <button class="text-btn request-proof" :disabled="busy || resend>0" @click="send">{{resend>0?resend+' 秒':challenge?'重新发送':'发送验证码'}}</button>
          </view>
          <text v-if="challenge" class="small muted block delivery">{{delivery}}</text>
          <view v-if="challenge?.authenticatorRequired" class="field section-gap">
            <input class="pay-otp" v-model="otp" :disabled="busy" type="number" maxlength="6" placeholder="6 位验证器动态码"/>
          </view>
        </template>
        <view class="pair">
          <button class="btn outline" :disabled="busy" @click="reset">返回</button>
          <button class="btn primary execute-pay" :disabled="!canPay" @click="submit">确认付款</button>
        </view>
      </template>
    </view>
    <text v-if="error" class="small block down pay-error" role="alert">{{error}}</text>
    <view v-if="!filter && !original && mode==='receive' && !picture && codes.length" class="panel pad">
      <view class="section-head"><text class="h3">待收款</text><text class="small muted">{{codes.length}} / 10</text></view>
      <view v-for="q in codes" :key="q.id" class="line payment-row">
        <view><text class="strong numeric">{{q.amount}} {{q.asset}}</text><text class="tiny muted block">{{durationLeft(q.expires,now)}} · 尾号 {{q.id.slice(-6)}}</text></view>
        <view class="row gap12">
          <button class="text-btn small" :disabled="busy" @click="cancel(q)">取消</button>
          <button class="chip show-code" :disabled="busy" @click="show(q)">查看码</button>
        </view>
      </view>
    </view>
    <view class="panel pad payments">
      <view class="section-head"><text class="h3">{{original?'原单退款记录':filter?'收付回执':'收付记录'}}</text>
        <button v-if="filter || original" class="text-btn" @click="clearFilter">所有记录</button>
        <button v-else class="text-btn refresh-pay" :disabled="loading || busy" @click="load()">刷新</button>
      </view>
      <view v-if="original" class="line small origin-bar">
        <text class="muted">原单尾号 {{original.slice(-8)}}</text>
        <button class="text-btn back-original" @click="select(original)">查看原单</button>
      </view>
      <text v-if="!rows.length" class="small muted block">{{loading?'正在加载记录…':filter?'没有找到对应回执':'暂无已完成的收付款'}}</text>
      <view v-for="r in rows" :key="r.id" class="payment-row">
        <button class="line pay-detail" :aria-expanded="expanded===r.id" @click="expanded=expanded===r.id?'':r.id">
          <view class="row gap8">
            <Coin :code="r.asset" :size="24"/>
            <view><text class="strong">{{r.refund?(r.state==='sent'?'已退款':'退款到账'):(r.state==='sent'?'已付款':'已收款')}}</text><text class="tiny block muted">{{when(r.created)}}</text></view>
          </view>
          <text class="numeric strong" :class="{up:r.state==='received'}">{{r.state==='sent'?'−':'+'}}{{r.amount}} {{r.asset}}</text>
        </button>
        <view v-if="expanded===r.id" class="proof small">
          <view class="line"><text class="muted">{{r.state==='sent'?'收款':'付款'}} UID</text><text selectable class="mono">{{r.state==='sent'?r.recipient:r.sender}}</text></view>
          <view class="line"><text class="muted">收付单号</text><text selectable class="mono">{{r.id}}</text></view>
          <view class="line"><text class="muted">我的流水</text><text>#{{r.movement}} · 手续费 0</text></view>
          <template v-if="r.refund">
            <view class="line"><text class="muted">原单号</text><text selectable class="mono">{{r.refund.original}}</text></view>
            <view class="line"><text class="muted">本笔后累计</text><text class="numeric">{{r.refund.cumulative}} / {{r.refund.total}} {{r.asset}}</text></view>
            <button class="text-btn back-original" @click="select(r.refund.original)">查看原单 ›</button>
          </template>
          <template v-else-if="r.returned">
            <view class="line"><text class="muted">{{unreturned(r)==='0'?'已全额退回':'累计已退'}}</text><text class="numeric">{{r.returned}} {{r.asset}}</text></view>
            <view class="line"><text class="muted">剩余可退</text><text class="numeric">{{unreturned(r)}} {{r.asset}}</text></view>
            <button class="text-btn view-refunds" @click="select('',r.id)">查看退款记录 ›</button>
          </template>
          <view class="line"><button class="text-btn" @click="copy(r.id)">复制单号</button><button class="text-btn pay-help" @click="contactReceipt({type:'wallet_pay',id:r.id})">咨询客服</button></view>
          <view v-if="r.state==='received' && (r.refund || unreturned(r)!=='0')" class="pay-actions">
            <button v-if="refundsEnabled && !r.refund && unreturned(r)!=='0'" class="btn outline start-refund"
              :disabled="frozen || busy || loading || !!pending || !!review || !!picture" @click="refund.open(r)">原单退款</button>
            <button class="btn outline pay-transfer" :disabled="frozen || busy"
              @click="livePage('funds',{mode:'transfer',asset:r.asset,to:'spot',order:r.id})">划入交易账户</button>
          </view>
        </view>
      </view>
      <button v-if="next" class="text-btn" :disabled="loading" @click="load(next)">更早记录</button>
    </view>
    </template>
  </view>
</template>
<script setup>
import { computed, onMounted, onBeforeUnmount, ref } from 'vue'
import { onHide, onShow } from '@dcloudio/uni-app'
import WalletRefund from './WalletRefund.vue'
import OutboundHint from './OutboundHint.vue'
import Coin from '../Coin.vue'
import { command, contactReceipt, livePage, newKey, platformApiOrigin, profile, refresh, request, scanWalletCode, token, when } from '../../services/platform.js'
import { chooseEvidence } from '../../services/c2cEvidence.js'
import { qrImage } from '../../utils/payees.js'
import { unreturned, durationLeft, parsePayCode, payAmount, paymentAssets, recoveryItem, sameTerms, validChallenge,
  validPayment, validPayments, validPreview, validTerms } from '../../utils/walletPay.js'

const props=defineProps({owner:String,initial:String,reference:String})
const owner=props.owner, session=token.value, base='/wallets/pay'
const slot='exchange.wallet.pay.v1.'+platformApiOrigin+'.'+owner
const mode=ref(props.initial==='send'?'send':'receive'), asset=ref('USDT'),amount=ref(''),input=ref('')
const busy=ref(false),loading=ref(false),error=ref(''),filter=ref(props.reference || ''),expanded=ref(filter.value)
const refund=ref(null),refunding=ref(false),original=ref(''),refundsEnabled=ref(false)
const pending=ref(null),rows=ref([]),next=ref(''),requests=ref([]),picture=ref(null),review=ref(null)
const challenge=ref(null),emailCode=ref(''),otp=ref(''),now=ref(Math.floor(Date.now()/1000))
const terms=computed(()=>review.value?.terms)
const codes=computed(()=>requests.value.filter(q=>q.expires>now.value))
const frozen=computed(()=>!!profile.value?.user?.frozen)
const reason=computed(()=>{
  if(!review.value)return ''
  if(frozen.value)return '账户资金已冻结'
  if(terms.value.expires<=now.value)return '收款码已过期，请联系收款人重新生成'
  if(review.value.whitelist)return '已启用提币白名单，站内付款受限'
  if(review.value.holdUntil>now.value)return '资金保护期至 '+when(review.value.holdUntil)
  if(!review.value.sufficient)return '资金账户可用余额不足'
  return ''
})
const delivery=computed(()=>{
  const c=challenge.value
  if(!c)return ''
  if(c.expires<=now.value)return '验证码已过期，请重新发送'
  return c.delivery==='local-mailbox'?'本机调试邮件 · 请在开发信箱查找以 '+c.challenge.slice(0,8)+' 开头的文件':'验证邮件已发送至 '+c.email
})
const resend=computed(()=>Math.max(0,(challenge.value?.resendAt || 0)-now.value))
const canPay=computed(()=>!busy.value && !reason.value && challenge.value?.expires>now.value &&
  /^\d{8}$/.test(emailCode.value) && (!challenge.value.authenticatorRequired || /^\d{6}$/.test(otp.value)))
let alive=true,visible=true,nonce='',offset=0,timer,generation=0,tick=0
const current=()=>alive && profile.value?.user?.id===owner && session===token.value
const copy=data=>uni.setClipboardData({data})
const sync=t=>{offset=t*1000-Date.now();now.value=t}
const toast=title=>uni.showToast({title,icon:'none'})
async function run(action){
  if(!current() || busy.value)return
  busy.value=true
  error.value=''
  try{await action()}catch(e){if(current())error.value=e.message || '操作失败，请稍后重试'}
  finally{busy.value=false}
}
function reset(){
  review.value=null;challenge.value=null;emailCode.value='';otp.value='';nonce='';error.value=''
}
function switchTo(key){
  if(mode.value===key)return
  reset();picture.value=null;mode.value=key
}
function fund(){
  const asset=terms.value.asset
  reset()
  livePage('funds',{mode:'transfer',from:'spot',to:'funding',asset})
}
async function load(cursor='',poll=false){
  const rev=++generation
  loading.value=true
  try{
    const page=await request(base+'?limit=20'+(filter.value?'&id='+encodeURIComponent(filter.value):'')+(original.value?'&original='+encodeURIComponent(original.value):'')+(cursor?'&before='+cursor:''))
    if(!current() || generation!==rev)return
    if(!validPayments(page,owner,filter.value,original.value))throw Error('收付记录与当前账户不符')
    sync(page.serverNow)
    refundsEnabled.value=page.refundsEnabled===true
    requests.value=page.pending
    rows.value=cursor?rows.value.concat(page.items):page.items
    next.value=page.next
    if(!poll || picture.value)error.value=''
    if(picture.value && !page.pending.some(q=>sameTerms(q,picture.value.terms))){
      const key=picture.value.terms.id
      picture.value=null
      const paid=page.items.find(r=>r.id===key)
      if(paid){
        expanded.value=key
        toast('已收款 '+paid.amount+' '+paid.asset)
        refresh()
      }else if(!busy.value)toast('收款码已结束，请核对记录')
    }
  }catch(e){if(current() && generation===rev)error.value=e.message}
  finally{if(generation===rev)loading.value=false}
}
function select(id,origin=''){
  filter.value=id;original.value=origin;expanded.value=id;rows.value=[];next.value=null;load()
  uni.pageScrollTo({scrollTop:0,duration:0})
}
function clearFilter(){select('')}
function setRefund(active){
  refunding.value=active
  uni.pageScrollTo({scrollTop:0,duration:0})
}
function postedRefund(item){
  if(!current())return
  select(item.id);rows.value=[item];refresh();toast('退款已到账')
}
function closedRefund(id){
  if(!current())return
  select(id);toast('未扣款，原申请已关闭')
}
async function openPicture(terms){
  const data=await request(base+'/qr?id='+terms.id)
  if(!current())return
  if(data.owner!==owner || !sameTerms(data.terms,terms) || terms.recipient!==owner ||
    parsePayCode(data.code)!==terms.id || !Number.isSafeInteger(data.serverNow))throw Error('收款二维码与原收款单不符')
  sync(data.serverNow)
  picture.value={terms,code:data.code,src:qrImage(data)}
}
function show(q){run(()=>openPicture(q))}
function create(){
  const value=payAmount(amount.value)
  if(!value)return
  run(async()=>{
    const q=await command({kind:'pay_request',asset:asset.value,amount:value})
    if(!current())return
    if(!validTerms(q) || q.recipient!==owner || q.amount!==value || q.asset!==asset.value)throw Error('请刷新核对收款单')
    amount.value=''
    await load()
    await openPicture(q)
  })
}
function cancel(q){
  uni.showModal({title:'取消收款',content:'确认取消 '+q.amount+' '+q.asset+' 的收款码？已分享的码也会失效。',
    confirmText:'确认取消',cancelText:'保留',success:r=>{
      if(r.confirm)run(async()=>{
        try{await command({kind:'pay_cancel',id:q.id});picture.value=null}
        finally{await load()}
      })
    }})
}
async function check(value){
  const id=parsePayCode(value)
  if(!id)throw Error('请使用 XLP1- 开头的完整站内收款码')
  const p=await request(base+'/preview','POST',{code:value.trim()})
  if(!current())return
  if(!validPreview(p,owner,id))throw Error('收款资料与原收款码不符，请重新核对')
  sync(p.serverNow)
  reset();review.value=p;nonce=newKey()
}
function lookup(){run(()=>check(input.value))}
function scan(){
  run(async()=>{
    const path=await chooseEvidence()
    if(!path || !current())return
    const q=await scanWalletCode(path)
    if(!current())return
    if(q.owner!==owner || q.channel!=='wallet' || !parsePayCode(q.qr))throw Error('无法识别本站收款码')
    input.value=q.qr
    await check(q.qr)
  })
}
function send(){
  if(reason.value || resend.value)return
  run(async()=>{
    const q=terms.value
    const data=await request(base+'/challenge','POST',q,nonce)
    if(!current())return
    if(data.item)return finish(data.item,q)
    if(!validChallenge(data,owner,q))throw Error('验证码与原付款不符，请重新核对')
    sync(data.serverNow);challenge.value=data;emailCode.value='';otp.value=''
  })
}
function clearRecovery(){
  const last=uni.getStorageSync(slot)
  if(last?.nonce===pending.value?.nonce)uni.removeStorageSync(slot)
  pending.value=null
}
async function finish(item,q){
  if(!current())return
  if(!validPayment(item,owner,q))throw Error('回执与原付款不符，请核对收付记录')
  clearRecovery()
  reset();input.value='';original.value='';filter.value=item.id;expanded.value=item.id;rows.value=[item];next.value=null
  toast('付款已到账')
  refresh()
}
function submit(){
  if(!canPay.value)return
  run(async()=>{
    const q=terms.value
    const op=recoveryItem(owner,q,nonce)
    if(!op)throw Error('付款内容已更改，请重新核对')
    const saved=uni.getStorageSync(slot)
    const other=saved?.owner===owner && recoveryItem(owner,saved.terms,saved.nonce)
    if(other && other.nonce!==nonce){
      pending.value=other
      throw Error('请先核对上一笔付款')
    }
    uni.setStorageSync(slot,op)
    pending.value=op
    try{
      const item=await request(base+'/confirm','POST',{terms:q,challenge:challenge.value.challenge,
        code:emailCode.value,authenticatorCode:otp.value},nonce)
      await finish(item,q)
    }catch(e){
      if([400,403,409,422,428,429].includes(e.status) && current())clearRecovery()
      throw e
    }finally{emailCode.value='';otp.value=''}
  })
}
function recover(){
  run(async()=>{
    const saved=pending.value
    const op=recoveryItem(owner,saved?.terms,saved?.nonce)
    if(!op || saved.owner!==owner)throw Error('请在收付记录中核对原付款')
    const data=await request(base+'/receipt','POST',op.terms,op.nonce)
    if(!current())return
    if(data.owner!==owner)throw Error('账户发生变化')
    if(data.item)return finish(data.item,op.terms)
    if(data.item!==null)throw Error('暂未取得核对结果')
    clearRecovery();reset();await load()
    error.value='暂未找到已完成的付款。请核对收付记录后，再决定是否重新付款。'
  })
}
onMounted(()=>{
  const saved=uni.getStorageSync(slot)
  if(saved?.owner===owner)pending.value=recoveryItem(owner,saved.terms,saved.nonce)
  if(saved && !pending.value)uni.removeStorageSync(slot)
  load()
  timer=setInterval(()=>{
    now.value=Math.floor((Date.now()+offset)/1000)
    if(++tick%4===0 && picture.value && visible && current() && !busy.value && !loading.value)load('',true)
  },1000)
})
onHide(()=>{visible=false})
onShow(()=>{if(!visible && current() && !busy.value)load();visible=true})
onBeforeUnmount(()=>{alive=false;clearInterval(timer)})
</script>
<style scoped>
.pay {overflow-wrap:anywhere}
.account {margin-left:auto;align-self:center;white-space:nowrap}
.coins {display:grid;grid-template-columns:repeat(5,minmax(0,1fr));gap:5px;margin-top:6px}
.coins .chip {min-width:0;padding:7px 1px;justify-content:center}
.pair {display:grid;grid-template-columns:minmax(0,2fr) minmax(0,3fr);gap:8px;margin-top:16px}
.pair .btn {padding:0 6px;min-height:42px}
.qr-block {display:flex;flex-direction:column;align-items:center;gap:6px;margin-bottom:12px}
.pay-qr {width:min(58vw,222px);height:min(58vw,222px);image-rendering:pixelated}
.pay-value {font-size:23px;font-weight:650;letter-spacing:-.45px;line-height:1.25;min-width:0}
.line {display:flex;align-items:center;justify-content:space-between;gap:10px;min-width:0}
.line>.muted {flex-shrink:0}
.line>:last-child {text-align:right;min-width:0;overflow-wrap:anywhere}
.mono {font-size:12px;line-height:1.5;font-family:ui-monospace,monospace;word-break:normal;text-wrap:balance;user-select:all}
.code-text {text-align:center;margin-top:10px}
.cancel-code {margin:12px auto 0;display:block;width:100%;text-align:center}
.safe-pay {margin-top:8px}
.pay-actions{display:flex;gap:8px}
.pay-actions .btn{flex:1 1 auto;font-size:13px;padding:0 6px;min-width:0}
.origin-bar{padding-bottom:9px}
.pay-detail>.numeric{overflow-wrap:normal;word-break:normal}
.pay .tabs{margin-bottom:12px}
.payment-row {padding:11px 0;border-top:1px solid #edf0f2}
.payment-row:last-child {padding-bottom:2px}
.pay-detail {width:100%;padding:0;line-height:1.6;text-align:left;font-size:14px}
.pay-detail>.row {flex-shrink:0}
.proof,.pay-preview {display:grid;gap:10px;margin:12px 0}
.proof {background:#f7f8fa;border-radius:6px;padding:10px;margin-bottom:0}
.resume .btn,.delivery {margin-top:9px}
.pay-error {padding:0 6px}
.peer {unicode-bidi:isolate;white-space:normal;font-weight:600}
@media(max-width:360px){
  .pay-value{font-size:20px}
  .tabs .account{font-size:10px}
  .pay-detail{font-size:13px}
  .mono{font-size:11px}
}
</style>
