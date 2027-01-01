<template>
  <view class="spot-ticket">
    <view class="row-between small"
      ><text class="muted">本站现货最新成交</text
      ><text class="numeric">{{ last?.price || '—' }} USDT</text></view
    >
    <text v-if="last" class="tiny muted block">{{ when(last.created) }} · 逐笔 #{{ last.seq }}</text>
    <text v-else class="small muted block condition-empty" role="status">{{
      marketError ||
      (marketLoaded ? '等待本站 ' + symbol + '/USDT 首笔成交后即可设置条件。' : '正在读取本站现货成交价…')
    }}</text>
    <view v-if="!pending && !review">
      <view v-if="original" class="row-between section-gap"
        ><text class="small">修改已有条件</text
        ><button class="text-btn" @click="$emit('new')">返回新建</button></view
      >
      <SpotConditionLegs :draft="draft" :peg-enabled="pegEnabled" :trailing-filter="trailingFilter" :side="side" :can-pick="!!last" reference-label="现价" @pick="$emit('pick',$event)" />
      <view class="form-row"
        ><text class="label">委托数量</text
        ><view class="field"
          ><input v-model="draft.quantity" class="plan-quantity" type="digit" :placeholder="quantityStep('spot',symbol)" /><text
            class="field-unit"
            >{{ symbol }}</text
          ></view
        ></view
      >
      <text class="small muted block">账户可用 {{ available }} {{ side === 'buy' ? 'USDT' : symbol }}</text>
      <MarginConditionOptions v-if="wallet==='margin'" :draft="credit" :asset="side==='buy'?'USDT':symbol" />
      <PreventionChoice v-model="draft.selfTradePreventionMode" venue="spot"/>
      <button class="btn primary wide section-gap" :disabled="frozen || !last || pricingBusy" @click="preview">
        核对{{ original ? '修改' : '条件委托' }}
      </button>
    </view>
    <view v-if="review && !pending" class="condition-review">
      <text class="small block">{{ feeRatesText(review.fees) }}</text>
        <text class="strong"
        >{{ original ? '替换条件委托' : conditionModes[draft.mode] }} · {{ side === 'buy' ? '买入' : '卖出' }}
        {{ review.body.quantity }} {{ symbol }}</text
      >
      <text v-for="key in keys" :key="key" class="small block">{{ describe(key, review.body[key]) }}</text>
      <text v-if="review.body.selfTradePreventionMode" class="small block">自成交保护 · {{ preventionNames[review.body.selfTradePreventionMode] }}</text>
      <text v-if="(review.body.stopLoss?.pegPriceType || review.body.takeProfit?.pegPriceType) && side==='buy'" class="small muted block">按参考价预留 USDT。触发时价格升高，差额使用本账户可用余额，逐仓沿用设单时授权的借款。</text>
      <text v-if="review.makerQuote" class="small muted block">只挂单参考 {{review.makerQuote.peggedPrice}} USDT · 盘口 #{{review.makerQuote.bookRevision}}</text>
      <text class="small block">合计冻结 {{ review.reserved }} {{ review.asset }}</text>
      <view v-if="review.credit" class="small condition-credit-review">
        <text class="block">{{ marginEffects[review.body.sideEffectType] }} · 预计借入 {{ review.credit.needed }} {{ review.asset }}</text>
        <text v-if="review.body.maxBorrow!=null && marginAccount?.leverageLimit" class="block">逐仓杠杆上限 {{marginAccount.leverageLimit.factor}}× · 借款时复核</text>
        <text v-if="review.body.maxBorrow!=null" class="block">授权上限 {{ review.body.maxBorrow }} {{ review.asset }} · {{ review.body.autoRepayAtCancel?'撤回时归还未用借款':'撤回后保留借款' }}</text>
        <text v-if="original?.marginCredit" class="block">原组预计还款 {{ review.credit.repaid }} {{ review.asset }}</text>
      </view>
      <text v-if="original" class="tiny muted block">新条件生效时同时撤回原单。</text>
      <view class="choices"
        ><button class="chip" @click="review = null">返回编辑</button
        ><button class="btn primary" :disabled="busy || frozen" @click="submit(review.body)">
          确认{{ original ? '替换' : '提交条件单' }}
        </button></view
      >
    </view>
    <view v-if="pending" class="condition-recovery">
      <text class="strong block">条件委托回执</text>
      <button class="chip" :disabled="busy" @click="lookup">查询原回执</button>
      <button v-if="unseen" class="chip" :disabled="busy" @click="retry">原编号重试</button>
    </view>
    <text v-if="issue || error" class="small down block" role="alert">{{ issue || error }}</text>
    <text v-if="message" class="small block condition-ack" role="status">{{ message }}</text>
  </view>
</template>
<script setup>
import {spotPegTerms,previewSpotPeg} from '../../utils/spotPeg.js'
import {creditDraft,conditionCredit,matchesMarginCondition} from '../../utils/marginConditions.js'
import {marginEffects} from '../../utils/marginCredit.js'
import MarginConditionOptions from './MarginConditionOptions.vue'
import SpotConditionLegs from './SpotConditionLegs.vue'
import PreventionChoice from './PreventionChoice.vue'
import {preventionNames} from '../../utils/selfTrade.js'
import {validFeeRates,feeRatesText} from '../../utils/tradeFees.js'
import { quantityStep } from '../../utils/venueMarkets.js'
import { computed, nextTick, ref, shallowRef, watch, toRef } from 'vue'
import Decimal from 'decimal.js'
import { request, token, when } from '../../services/platform.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
import {
  conditionTicket,
  conditionModes,
  conditionKeys,
  conditionFields,
  newCondition,
  describe
} from '../../utils/spotConditions.js'
const p = defineProps({
  owner: String,
  symbol: String,
  wallet: String,
  side: String,
  last: Object,
  pegEnabled:Boolean,
  trailingFilter:Object, marketLoaded: Boolean, fees:Object,
  marketError: String,
  available: String, marginAccount:Object,
  original: Object,
  frozen: Boolean
})
const emit = defineEmits(['changed', 'pick', 'new'])

const credit=ref(creditDraft(p.original?.marginCredit))
const draft = ref(newCondition(p.original)),
  review = shallowRef(null),
  issue = ref(''),
  message = ref('')
const scope = computed(() => ['place', p.wallet, p.symbol, p.side].join('/'))
const { pending, busy, error, unseen, submit, lookup, retry } = useConditionCommand(
  toRef(p, 'owner'),
  scope,
  (r) => {
    review.value = null
    draft.value = newCondition()
    credit.value=creditDraft()
    const session = token.value, originalScope = scope.value
    emit('changed', r)
    nextTick(() => {
      if (session === token.value && scope.value === originalScope && !p.original)
        message.value = '已受理 · 冻结 ' + r.reserved + ' ' + r.asset
    })
  },undefined,matchesMarginCondition
)
const keys = computed(() => conditionKeys(draft.value.mode))
function applyPrice(key, field, price) {
  if (!pending.value && !review.value && keys.value.includes(key) && conditionFields(draft.value[key]).includes(field))
    draft.value[key][field] = price
}
defineExpose({ applyPrice })
watch([scope, token, () => p.owner, () => p.original?.id], () => {
  credit.value=creditDraft(p.original?.marginCredit)
  draft.value = newCondition(p.original)
  review.value = null
  issue.value = ''
  message.value = ''
})
watch(
  draft,
  () => {
    issue.value = ''
    message.value = ''
  },
  { deep: true, flush: 'sync' }
)
const pricingBusy=ref(false)
function formStamp(){return JSON.stringify([p.owner,scope.value,token.value,p.frozen,p.original?.id,p.original?.sizeRevision,draft.value,credit.value,p.fees?.revision])}
async function preview() {
  if(pricingBusy.value || p.frozen)return
  const stamp=formStamp()
  issue.value = ''
  error.value = ''
  message.value = ''
  try {
    let makerQuote=null
    const take=draft.value.takeProfit
    if(keys.value.includes('takeProfit') && take.execution==='maker' && take.pegMode){
      pricingBusy.value=true
      makerQuote=await previewSpotPeg(request,p.symbol,p.side,spotPegTerms(take.pegMode,take.pegRank),p.original?.makerId)
      if(stamp!==formStamp())return
    }
    const ticket = conditionTicket({
      makerQuote,trailingFilter:p.trailingFilter,
      draft: draft.value,
      side: p.side,
      symbol: p.symbol,
      wallet: p.wallet,
      last: p.last?.price,
      replace: p.original?.id
    })
    if (p.original?.reductionTerms) ticket.body.expectedSize = {...p.original.reductionTerms}
    if(p.wallet==='margin'){
      ticket.credit=conditionCredit(ticket,credit.value,{available:p.available,account:p.marginAccount,original:p.original})
      Object.assign(ticket.body,ticket.credit.body)
    }else if (new Decimal(p.available || 0).plus(p.original?.reserved || 0).lt(ticket.reserved))
      throw Error('账户可用余额不足')
    if(!validFeeRates(p.fees))throw Error('交易费率尚未同步，请刷新行情')
    ticket.body.feeRevision=p.fees.revision
    ticket.fees={...p.fees};ticket.makerQuote=makerQuote
    review.value = ticket
  } catch (e) {
    if(stamp===formStamp())issue.value = e.message
  }finally{pricingBusy.value=false}
}
</script>
<style scoped>
.spot-ticket {
  padding-top: 12px;
  min-width: 0;
}
.choices {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  align-items: center;
}
.condition-leg {
  padding: 14px 0;
  border-bottom: 1px solid #e7eaf0;
}
.condition-leg .section-head {
  margin-bottom: 8px;
}
.condition-leg .form-row {
  margin: 8px 0;
}
.condition-review,
.condition-recovery {
  margin: 14px 0;
  padding: 12px;
  background: #f6f7f9;
  border-radius: 10px;
}
.condition-review .block,
.condition-review .choices,
.condition-ack {
  margin-top: 8px;
}
.spot-ticket .down {
  margin-top: 6px;
}
</style>
