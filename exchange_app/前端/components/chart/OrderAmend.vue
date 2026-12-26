<template>
  <view class="order-amend">
    <template v-if="receipt">
      <text class="strong">改单已受理</text><AmendReceipt :item="receipt" :zone="zone" />
      <button
        class="chip amend-history-link"
        @click="livePage('orders', { section: 'amendments', order: receipt.id })"
      >
        改单记录
      </button>
    </template>
    <template v-else>
      <view class="row-between"
        ><text class="strong">{{ old.symbol }}/USDT · {{ walletName(old.wallet) }}</text
        ><text :class="old.side === 'buy' ? 'up' : 'down'">{{ direction }}</text></view
      >
      <text class="amend-info"
        >原限价 {{ fmt(old.price) }} USDT · 剩余 {{ fmt(old.remaining) }} {{ old.symbol }}</text
      >
      <text class="amend-info">原委托 {{ old.id }}</text>
      <text v-if="old.good_till_ms" class="amend-info">改单沿用原到期时间 {{ deadlineLabel(old.good_till_ms) }}</text>
      <template v-if="!review">
        <text class="label">新委托价格 · USDT</text>
        <PriceMatchPicker v-if="old.venue==='perp'" v-model="priceMatch"/>
        <SpotPegPicker v-if="old.venue==='spot'" v-model:mode="pegMode" v-model:rank="pegRank" :policy="old.time_in_force || 'GTC'"/>
        <view v-if="!priceMatch && !pegMode" class="field"
          ><input v-model="price" class="amend-price" type="digit" maxlength="32" placeholder="输入限价"
        /></view>
        <text class="label">修改后剩余数量 · {{ old.symbol }}</text>
        <view class="field"
          ><input
            v-model="left"
            class="amend-left"
            type="digit"
            maxlength="32"
            placeholder="输入仍需挂单的数量"
        /></view>
      </template>
      <view v-else class="amend-review">
        <text class="strong">{{ amendMethods[review.method] }}</text>
        <text v-if="review.fees" class="small">{{feeRatesText(review.fees)}} · {{review.method==='keep'?'沿用原委托费率':'按修改时的费率执行余量'}}</text>
        <text
          >{{ review.pricing ? '参考限价' : '新限价' }} {{ fmt(pricingPrice(review.pricing) || review.command.price) }} USDT · 新剩余 {{ fmt(review.command.remaining) }}
          {{ old.symbol }}</text
        >
        <text v-if="review.pricing">{{ review.pricing.pegPriceType ? spotPegLabel(review.pricing) : priceMatchLabel(review.pricing.priceMatch) }} · 确认时重新取价</text>
        <text
          >原单已成交 {{ fmt(review.filledBefore) }} ·
          {{ review.method === 'replace' ? '新单总量' : '修改后总量' }} {{ fmt(review.quantity) }}
          {{ old.symbol }}</text
        >
        <text>成交前本单预计冻结 {{ fmt(review.reserve) }} {{ review.asset }}（{{ reserveChange }}）</text>
        <text v-if="review.command.maxBorrow != null">本次换单最多借入 {{ review.command.maxBorrow }} {{ review.asset }}</text>
        <text v-if="old.wallet.startsWith('margin:') && old.margin_effect" class="muted">借还方式 · {{ marginEffects[old.margin_effect] }}</text>
        <text class="muted">{{ effectText }}</text>
        <text v-if="old.time_in_force==='POST_ONLY'" class="muted">只挂单继续生效。{{ old.venue==='perp' ? '新价会立即成交时，系统撤回该合约委托余量。' : '新价会立即成交时，原委托保留。' }}</text>
        <button class="chip" :disabled="busy || !!pending" @click="review = null">返回编辑</button>
      </view>
      <view v-if="pending" class="amend-uncertain">
        <text class="amend-error">{{ error || '正在核对提交结果…' }}</text>
        <button class="chip check-receipt" :disabled="busy" @click="lookup">核对提交回报</button>
        <button
          v-if="missing && !stale && !restricted"
          class="chip retry-amend"
          :disabled="busy"
          @click="submit"
        >
          按原操作编号重试
        </button>
        <button class="chip" @click="livePage('orders', { section: 'amendments', order: old.id })">
          查看改单记录
        </button>
      </view>
      <template v-else>
        <text v-if="stale || error" class="amend-error">{{
          stale ? '原委托已发生变化，请重新核对' : error
        }}</text>
        <button v-if="stale" class="chip amend-reload" :disabled="busy || !current" @click="reload">
          载入最新委托
        </button>
        <button
          class="btn primary wide amend-submit"
          :disabled="busy || stale || restricted"
          @click="submit"
        >
          {{ busy ? '提交中…' : review ? '确认修改' : '核对改单' }}
        </button>
      </template>
    </template>
  </view>
</template>
<script setup>
import {isolatedAccount} from '../../utils/venueMarkets.js'
import {feeEstimate,feeRatesText,validFeeRates} from '../../utils/tradeFees.js'
import { computed, ref, shallowRef, onBeforeUnmount } from 'vue'
import SpotPegPicker from './SpotPegPicker.vue'
import {spotPegTerms,spotPegLabel,previewSpotPeg,validSpotPeg,pricingPrice} from '../../utils/spotPeg.js'
import PriceMatchPicker from './PriceMatchPicker.vue'
import { priceMatchLabel, previewPricing } from '../../utils/priceMatch.js'
import Decimal from 'decimal.js'
import { deadlineLabel } from '../../utils/orderTicket.js'
import {
  command,
  request,
  amendmentReceipt,
  refresh,
  walletName,
  livePage,
  token,
  profile
} from '../../services/platform.js'
import { sameOrder, reviewAmendment, validAmendment, amendMethods } from '../../utils/orderAmendments.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
import { accountSide } from '../../utils/accountChart.js'
import { replacementBorrowCap, marginEffects } from '../../utils/marginCredit.js'
import AmendReceipt from './AmendReceipt.vue'
const props = defineProps({
  original: Object,
  current: Object,
  picked: String,
  zone: { type: String, default: 'Asia/Shanghai' }
})
const emit = defineEmits(['changed'])
const old = shallowRef({ ...props.original }),
  price = ref(props.picked || old.value.price),
  priceMatch = ref(props.picked ? '' : old.value.price_match || ''),
  pegMode=ref(''), pegRank=ref('1'),
  left = ref(old.value.remaining)
const receipt = shallowRef(null),
  review = shallowRef(null),
  busy = ref(false),
  error = ref('')
const pending = shallowRef(null),
  missing = ref(false)
const session = token.value
let mounted = true
onBeforeUnmount(() => {
  mounted = false
})
const alive = () => mounted && session === token.value && profile.value?.user?.id === old.value.uid
const restricted = computed(
  () =>
    !token.value ||
    token.value !== session ||
    profile.value?.user?.id !== old.value.uid ||
    !!profile.value?.user?.frozen
)
const stale = computed(() => !sameOrder(old.value, props.current))
const direction = computed(() =>
  accountSide(old.value.side, old.value.intent, old.value.venue === 'perp' ? 'futures' : 'spot')
)
const reserveChange = computed(() => {
  const d = new Decimal(review.value?.change || 0)
  return d.isZero()
    ? '持平'
    : (d.gt(0) ? '增加 ' : '释放 ') + fmt(d.abs().toFixed()) + ' ' + review.value.asset
})
const effectText = computed(
  () =>
    ({
      keep: '保留原委托编号和同价排队位置。',
      replace: '原单余量撤回，新单按新限价参与撮合。未成交部分重新排队。',
      requeue: '原委托编号及既有成交保留，未成交部分按新限价重新撮合和排队。'
    })[review.value?.method]
)
function reload() {
  if (!props.current || restricted.value) return
  old.value = { ...props.current }
  price.value = old.value.price
  priceMatch.value = old.value.price_match || ''
  pegMode.value='';pegRank.value='1'
  left.value = old.value.remaining
  error.value = ''
  review.value = null
}
function accepted(result) {
  if (
    !validAmendment(result) ||
    result.originalId !== old.value.id ||
    (review.value.command.pegPriceType ? !validSpotPeg(result.spotPeg,old.value.symbol,old.value.side,review.value.command) : review.value.command.priceMatch ? result.pricing?.priceMatch !== review.value.command.priceMatch : result.price !== review.value.command.price) ||
    result.requestedRemaining !== review.value.command.remaining ||
    (old.value.good_till_ms && result.goodTillDate !== old.value.good_till_ms)
  )
    throw Error('回报与核对的委托不一致，请查看改单记录')
  receipt.value = result
  pending.value = null
  error.value = ''
  emit('changed', result)
}
async function lookup() {
  const attempt = pending.value
  if (!attempt || busy.value || !alive()) return
  busy.value = true
  missing.value = false
  try {
    const r = await amendmentReceipt(attempt.body, attempt.nonce)
    if (!alive()) return
    if (r) accepted(r)
    else {
      missing.value = true
      error.value = '尚无已提交回报，可再次查询'
    }
  } catch (e) {
    if (alive()) error.value = '提交回报待核对 · ' + e.message
  } finally {
    busy.value = false
  }
}
async function submit() {
  if (busy.value || restricted.value || (pending.value && !missing.value)) return
  error.value = ''
  let sent = false,
    recover = false
  try {
    if (stale.value) throw Error('原委托已发生变化，请重新核对')
    if (!review.value) {
      const mode=priceMatch.value,peg=pegMode.value?spotPegTerms(pegMode.value,pegRank.value):null
      const stamp=JSON.stringify([pegMode.value,pegRank.value,mode,left.value,price.value])
      const currentForm=()=>stamp===JSON.stringify([pegMode.value,pegRank.value,priceMatch.value,left.value,price.value])
      busy.value=true
      const pricing=peg ? await previewSpotPeg(request,old.value.symbol,old.value.side,peg,old.value.id) : mode ? await previewPricing(request,old.value.symbol,old.value.side,mode) : null
      if (!alive() || !currentForm() || restricted.value) return
      const next=reviewAmendment(old.value,props.current,pricingPrice(pricing) || price.value,left.value,mode,peg)
      const o=old.value
      const feeData=next.method==='keep'
        ? await request('/orders/receipt?limit=1&order='+encodeURIComponent(o.id))
        : await request('/market?venue='+encodeURIComponent(o.venue)+'&symbol='+encodeURIComponent(o.symbol))
      if(!alive() || !currentForm() || restricted.value || stale.value)return
      next.fees=next.method==='keep'?feeData.detail?.commission:feeData.rules?.feeSchedule
      if(!validFeeRates(next.fees))throw Error('交易费率暂不可用，请刷新')
      if(next.method!=='keep')next.command.feeRevision=next.fees.revision
      if(o.venue==='perp' && o.intent!=='close'){
        const estimate=feeEstimate(next.fees,{venue:o.venue,symbol:o.symbol,side:o.side,quantity:next.command.remaining},pricingPrice(pricing) || next.command.price)
        next.reserve=new Decimal(next.reserve).plus(estimate.reserve).toFixed()
        next.change=new Decimal(next.reserve).minus(o.reserve).toFixed()
      }
      if (pricing) next.pricing=pricing
      const free=isolatedAccount(profile.value,old.value.symbol)?.assets[next.asset]?.free
      if (free != null) {
        const cap=replacementBorrowCap(old.value,next,free)
        if(cap!=null)next.command.maxBorrow=cap
      }
      review.value = next
      return
    }
    sent = true
    busy.value = true
    const result = await command(review.value.command, pending.value?.nonce)
    if (alive()) accepted(result)
  } catch (e) {
    if (alive()) {
      if (e.commandNonce && review.value) {
        pending.value = { body: review.value.command, nonce: e.commandNonce }
        missing.value = false
        recover = true
      } else if (!e.tradeBusy && e.status >= 400 && e.status < 500) pending.value = null
      error.value = e.message
    }
  } finally {
    busy.value = false
    if (recover && alive()) await lookup()
    if (sent && alive()) await refresh(false)
  }
}
</script>
<style scoped>
.order-amend {
  font-size: 14px;
  color: #24313b;
}
.amend-info,
.order-amend .label,
.amend-error {
  display: block;
  margin-top: 7px;
  overflow-wrap: anywhere;
}
.amend-info {
  font-size: 11px;
  color: #647581;
}
.order-amend .label {
  margin-top: 15px;
}
.order-amend .field {
  margin-top: 4px;
}
.amend-review {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 8px;
  padding: 12px;
  margin-top: 10px;
  background: #f6f8f9;
  border-radius: 8px;
  font-size: 13px;
}
.amend-error {
  color: #a64442;
  font-size: 12px;
}
.amend-submit,
.amend-history-link,
.amend-reload {
  margin-top: 13px;
}
.amend-uncertain button {
  margin: 8px 5px 0 0;
}
</style>
