<template>
  <view class="bond-card">
    <view class="section-head">
      <text class="h3">履约保证金</text>
      <text class="small muted">{{ bond.reserved!=='0' ? '赔付复核中' : bond.required==='0' ? '待核定额度' : bond.shortfall==='0' ? '已足额缴纳' : '待缴纳' }}</text>
    </view>
    <view class="row-between"><text>已锁定</text><text class="strong numeric">{{ bond.posted }} USDT</text></view>
    <view class="row-between small muted"><text>审核额度</text><text>{{ bond.required }} USDT</text></view>
    <view v-if="bond.reserved!=='0'" class="row-between small muted"><text>其中待复核赔付</text><text>{{ bond.reserved }} USDT</text></view>
    <view class="row-between small muted"><text>快速交易保障占用</text><text>{{ bond.fastHeld || '0' }} USDT</text></view>
    <button v-if="bond.shortfall!=='0'" class="btn primary section-gap" :disabled="busy || frozen" @click="open=true">缴纳 {{ bond.shortfall }} USDT</button>
    <view class="actions">
      <button v-if="canAdd" class="chip" :disabled="busy || frozen" @click="startTopup">追加保证金</button>
      <button class="chip" @click="history=!history">{{ history?'收起记录':'三天保障记录' }}</button>
    </view>
    <view v-if="history" class="bond-history">
      <view class="actions">
        <button v-for="(name,key) in filters" :key="key" :class="['chip',{on:state===key}]" @click="state=key">{{ name }}</button>
      </view>
      <button v-for="r in items" :key="r.order" class="history-row" @click="$emit('receipt',r.order)">
        <text class="strong">{{ fastActions[r.action] }} · {{ r.quantity }} USDT</text>
        <text>{{ fastStates[r.state] }} · 截止 {{ when(r.dueMs/1000) }}</text>
        <text class="tiny muted">{{ r.order }}</text>
      </button>
      <text v-if="!items.length && !reading && !error" class="small muted">此状态下暂无保障记录</text>
      <text v-if="error" class="small down">{{ error }}</text>
      <view class="actions"><button class="text-btn" @click="read">刷新记录</button><button v-if="trail.length" class="chip" @click="back">上一页</button><button v-if="next" class="chip" @click="forward">下一页</button></view>
    </view>
    <Sheet v-if="open" title="确认缴纳保证金" @close="open=false">
      <text class="h2">{{ bond.shortfall }} USDT</text>
      <text class="screen-note block section-gap">从你的资金账户转入专用保证金账户。广告库存和订单托管额单独记账。</text>
      <text class="screen-note block section-gap">发生订单争议时，客服可提出赔付，由另一位管理员复核。每笔赔付以该订单数量和可用保证金为限。退出时，剩余保证金退回资金账户。</text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="submit">确认缴纳</button>
    </Sheet>
    <Sheet v-if="adding" title="追加 USDT 保证金" @close="adding=false">
      <text class="small block">已缴 {{ bond.posted }} USDT。追加资金将从资金账户转入履约保证金账户。</text>
      <view class="field section-gap"><input v-model="amount" type="digit" placeholder="追加 USDT 数量，最多六位小数" @input="approval=null"/></view>
      <BondFundingOptions v-if="validAmount" :quantity="amount" :owner="owner"/>
      <text v-if="approval" class="strong block section-gap">追加 {{ approval.quantity }} USDT 后，实缴总额为 {{ total }} USDT。</text>
      <button class="btn primary wide section-gap" :disabled="busy || frozen || !validAmount" @click="topup">{{ approval?'确认追加 '+approval.quantity+' USDT':'核对追加金额' }}</button>
    </Sheet>
  </view>
</template>
<script setup>
import {computed,ref,shallowRef,watch} from 'vue'
import Decimal from 'decimal.js'
import Sheet from '../Sheet.vue'
import BondFundingOptions from './BondFundingOptions.vue'
import {command,refresh,runBusy,request,token,when} from '../../services/platform.js'
import {useExitPages} from '../../services/exitPages.js'
import {fastActions,fastStates} from '../../utils/c2cFast.js'
import {toast} from '../../utils/format.js'
const p=defineProps({bond:Object,frozen:Boolean,owner:String})
const emit=defineEmits(['updated','receipt'])
const open=ref(false),busy=ref(false)
const history=ref(false),state=ref('open'),filters={open:'保障中',done:'已解除'}
const adding=ref(false),amount=ref(''),approval=shallowRef(null)
const canAdd=computed(()=>p.bond.required!=='0' && !p.bond.adCleanupPending && (!p.bond.exit || p.bond.exit.status==='done'))
const validAmount=computed(()=>/^\d{1,10}(?:\.\d{1,6})?$/.test(amount.value) && new Decimal(amount.value).gt(0))
const total=computed(()=>approval.value ? new Decimal(approval.value.expectedPosted).plus(approval.value.quantity).toFixed() : '')
const {items,error,busy:reading,back,forward,trail,next,read}=useExitPages(
  computed(()=>history.value && p.owner ? '/c2c/fast?scope=mine&state='+state.value : ''),
  {token,request,validate:r=>r.owner===p.owner && r.items.every(h=>[h.merchant,h.party].includes(p.owner))})
watch([token,()=>p.owner],()=>{adding.value=false;history.value=false;approval.value=null;open.value=false})
watch([()=>p.bond.posted,()=>p.bond.required],()=>{approval.value=null})
function startTopup(){approval.value=null;amount.value='';adding.value=true}
function topup(){
  if(!validAmount.value || !canAdd.value || p.frozen)return
  const terms={kind:'merchant_bond_topup',quantity:new Decimal(amount.value).toFixed(),expectedPosted:p.bond.posted,expectedRequired:p.bond.required}
  if(!approval.value || JSON.stringify(terms)!==JSON.stringify(approval.value)){approval.value=terms;return}
  return runBusy(busy,async()=>{
    const r=await command(terms)
    if(r.posted!==new Decimal(terms.expectedPosted).plus(terms.quantity).toFixed() || !r.reference)throw Error('请刷新保证金流水，核对原回执')
    adding.value=false;await refresh();emit('updated');toast('保证金已追加')
  })
}
const submit=()=>runBusy(busy,async()=>{
  await command({kind:'merchant_pledge',quantity:p.bond.shortfall})
  open.value=false
  await refresh()
  emit('updated')
  toast('保证金已锁定')
})
</script>
<style scoped>
.bond-card { margin:12px 0; padding:14px; border:1px solid var(--line); border-radius:10px; }
.bond-card .row-between { padding:4px 0; }
.actions{display:flex;gap:8px;flex-wrap:wrap;margin-top:8px}.actions .on{background:#fff0ad}
.bond-history{display:grid;gap:8px}.history-row{display:grid;gap:4px;padding:9px 0;text-align:left;border-bottom:1px solid var(--line);font-size:13px}
</style>
