<template>
  <view class="c2c-market">
    <view v-if="shopId" class="merchant-profile">
      <view class="row-between"><text class="h3">商家主页</text><button class="text-btn" @click="leaveShop">返回大厅报价</button></view>
      <template v-if="shop">
        <text class="h2 block">{{ shop.nick }}</text>
        <text v-if="shop.business" class="small block shop-hours-status">{{businessStates[shop.business.mode]}}<template v-if="shop.business.dueMs && shop.business.mode!=='closed'"> · 截止 {{ businessTime(shop.business.dueMs,shop.business.schedule?.zone,shop.business.dueOffsetMinutes) }}</template></text>
        <template v-if="shop.business?.schedule">
          <button class="text-btn" @click="showHours=!showHours">{{showHours?'收起营业时间':'查看每周营业时间'}}</button>
          <view v-if="showHours" class="small muted block"><text class="block">{{shop.business.schedule.zone}}</text><text v-for="(span,i) in shop.business.schedule.days" :key="i" class="block">{{weekdays[i]}}　{{businessSpan(span)}}</text></view>
        </template>
        <button v-if="uid && shop.id!==uid" class="text-btn shop-block" @click="$emit('manage-block',shop.id)">{{ shop.tradeRestriction==='mine'?'管理我的屏蔽':'屏蔽该商家' }}</button>
        <text selectable class="tiny muted block shop-id">商家编号 {{ shop.id }}</text>
        <view class="shop-metrics">
          <view><text class="tiny muted block">已缴担保</text><text class="strong">{{ shop.bondPosted }} USDT</text></view>
          <view><text class="tiny muted block">近 30 天完成率</text><text class="strong">{{ completion(shop) }}</text></view>
        </view>
        <button class="text-btn shop-feedback" @click="$emit('feedback',shop.id)">交易评价 · {{scoreLabel(shop.feedbackScore) || '查看评价'}} ›</button>
        <text class="small muted block">近 30 天结单 {{ shop.closed30d }} 笔，成交 {{ shop.completed30d }} 笔</text>
        <view class="merchant-timings">
          <text class="small block">近 30 天平均放币 · {{ shop.timings30d?.release ? releaseDuration(shop.timings30d.release.averageMs)+'（'+shop.timings30d.release.samples+' 笔）' : '暂无已核验样本' }}</text>
          <text class="small block">近 30 天平均付款 · {{ shop.timings30d?.pay ? releaseDuration(shop.timings30d.pay.averageMs)+'（'+shop.timings30d.pay.samples+' 笔）' : '暂无已核验样本' }}</text>
        </view>
        <text v-if="shop.assessed30d!=null && shop.assessed30d<shop.closed30d" class="tiny muted block">完成率按 {{ shop.assessed30d }} 笔计算，对方责任取消 {{ shop.closed30d-shop.assessed30d }} 笔。</text>
        <text class="small block">出售广告 {{ shop.sellAds }} 条 · 收购广告 {{ shop.buyAds }} 条</text>
      </template>
    </view>
    <view v-if="!shopId" class="pay-filter" aria-label="支付方式筛选">
      <button :class="['chip', { on: !channel }]" @click="channel = ''">全部方式</button>
      <button
        v-for="(n, k) in channelNames"
        :key="k"
        :class="['chip', { on: channel === k }]"
        @click="channel = k"
      >
        {{ n }}
      </button>
    </view>
    <view v-if="!shopId" class="market-search">
      <view class="field"
        ><input v-model="amount" type="digit" placeholder="交易金额" @confirm="apply" /><button
          class="text-btn"
          @click="unit = unit === 'CNY' ? 'USDT' : 'CNY'"
        >
          {{ unit }} ⇄
        </button></view
      >
      <view class="field"
        ><input v-model="keyword" maxlength="40" placeholder="商家昵称" @confirm="apply"
      /></view>
      <view class="field market-bond">
        <text class="tiny muted">担保 ≥</text>
        <input v-model="minimumBond" type="digit" maxlength="17" aria-label="最低 USDT 担保" placeholder="不限" @confirm="apply" />
        <text class="tiny muted">USDT</text>
      </view>
      <view class="field"><text class="tiny muted">好评率 ≥</text><input v-model="minimumRating" type="number" maxlength="3" aria-label="最低好评率" placeholder="不限" @confirm="apply"/><text class="tiny muted">%</text></view>
      <button class="chip market-apply" @click="apply">筛选</button>
    </view>
    <view v-if="uid" class="personal-market">
      <view class="pay-filter">
        <button class="chip" :class="{on:tradable}" :aria-pressed="tradable" @click="tradable=!tradable">只看可下单</button>
        <button class="chip" :class="{on:beginner}" :aria-pressed="beginner" @click="beginner=!beginner">仅新手广告</button>
      </view>
      <text v-if="completed!==undefined" class="tiny muted">我的累计成交 {{ completed }} 单</text>
    </view>
    <view class="row-between"
      ><text class="tiny muted">{{ side === 'buy' ? '卖方报价从低到高' : '买方报价从高到低' }}</text
      ><button class="text-btn" @click="refreshList">刷新报价</button></view
    >
    <view v-if="error" class="warning-text small">{{ error }}</view>
    <view v-for="a in items" :key="a.id" class="list-row c2c-offer">
      <view v-if="!shopId" class="offer-merchant">
        <button class="merchant-name" :aria-label="'查看 '+a.nick+' 的商家主页'" @click="visitShop(a)">
          <text class="merchant-nick">{{ a.nick }}</text><text class="merchant-arrow" aria-hidden="true">›</text>
        </button>
        <text class="tiny muted block"
          >近 30 天结单 {{ a.closed30d }} 笔 · 成交 {{ a.completed30d }} 笔 · 完成率
          {{ completion(a) }}<template v-if="a.feedbackScore"> · {{scoreLabel(a.feedbackScore)}}</template></text
        >
      </view>
      <view class="offer-quote">
        <view class="offer-price">
          <text class="h3 numeric">¥ {{ num(a.price) }}</text>
          <text v-if="a.floatingPrice" class="tiny muted block">{{ floatLabel(a.floatingPrice) }}</text>
        </view>
        <button :class="['btn', a.tradeRestriction==='mine' ? 'outline' : side==='buy' ? 'buy' : 'sell']"
          :disabled="a.tradeRestriction!=='mine' && (frozen || atCapacity || a.owner === uid || !!a.tradeRestriction || a.experienceEligible===false)"
          @click="a.tradeRestriction==='mine' ? $emit('manage-block',a.owner) : $emit('select', a, shopId ? { channel } : { channel, amount: terms.amount, unit: terms.unit })"
        >
          {{ a.tradeRestriction==='mine' ? '已屏蔽 · 管理' : a.tradeRestriction ? '暂不可交易' : a.owner === uid ? '我的广告' : a.experienceEligible===false ? '未满足成交条件' : atCapacity ? '名额已满' : side === 'buy' ? '买入 USDT' : '卖出 USDT' }}
        </button>
      </view>
      <view class="offer-details">
        <text class="small">限额 <text class="numeric">{{ a.minimum }}–{{ cap(a) }} USDT</text></text>
        <text class="small">{{ a.method }} · {{ a.paymentMinutes || 15 }} 分钟</text>
        <text class="tiny muted">剩余 {{ a.remaining }} USDT<template v-if="!shopId"> · 已缴担保 {{ a.bond_posted }} USDT</template></text>
        <MerchantRemarks :remarks="a.remarks" compact />
        <text v-if="a.orderLimits" class="small ad-terms">{{ limitsLabel(a.orderLimits) }}</text>
      </view>
    </view>
    <Empty
      v-if="!busy && !error && !items.length"
      :title="shopId ? '商家当前没有此方向的报价' : '暂无符合条件的 U 商报价'"
      :note="beginner && completed && completed!=='0' ? '新手专享广告仅对累计成交为 0 单的用户开放' : tradable ? '可调整金额、支付方式或成交条件筛选' : shopId ? '可切换买入、卖出或返回大厅' : '可更换支付方式或调整筛选条件'"
      icon="people"
    />
    <text v-if="busy" class="small muted">读取报价中…</text>
    <view v-if="trail.length || next" class="row-between">
      <button class="chip" :disabled="busy || !trail.length" @click="previous">上一页</button
      ><text class="tiny muted">第 {{ trail.length + 1 }} 页</text>
      <button class="chip" :disabled="busy || !next" @click="forward">下一页</button>
    </view>
  </view>
</template>
<script setup>
import { validMerchantNote } from '../../utils/merchantAdNotes.js'
import MerchantRemarks from './MerchantRemarks.vue'
import {businessStates,businessTime,businessSpan,weekdays} from '../../utils/merchantBusiness.js'
import {floatLabel,publicFloat} from '../../utils/floatingPrice.js'
import {scoreLabel} from '../../utils/c2cFeedback.js'
import {releaseDuration} from '../../utils/c2cReleaseWait.js'
import { ref, shallowRef, watch, onBeforeUnmount } from 'vue'
import Decimal from 'decimal.js'
import {validMarketRestriction} from '../../utils/c2cBlocks.js'
import {limitsLabel,validMarketExperience} from '../../utils/c2cExperience.js'
import Empty from '../Empty.vue'
import { request,token } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
import { channelNames } from '../../utils/p2pQuote.js'
import { num } from '../../utils/format.js'
const p = defineProps({ side: String, uid: String, frozen: Boolean, atCapacity:Boolean })
defineEmits(['select','manage-block','feedback'])
const visible = useChartVisibility(),
  channel = ref(''),
  amount = ref(''),
  unit = ref('CNY'),
  keyword = ref(''),
  minimumBond = ref(''), minimumRating = ref('')
const shopId = ref(''), shop = shallowRef(null),showHours=ref(false)
watch(shopId,()=>{showHours.value=false})
const tradable=ref(false), beginner=ref(false), completed=ref()
let previousPage = null
const terms = ref({ amount: '', unit: 'CNY', merchant: '', minBond: '' }),
  items = shallowRef([]),
  next = ref(''),
  trail = ref([]),
  error = ref(''),
  busy = ref(false)
let version = 0,
  timer
const cap = (a) => a.tradableQuantity ?? Decimal.min(a.remaining, a.maximum).toFixed()
const completion = (a) => {
  const assessed = a.assessed30d ?? a.closed30d
  return assessed ? ((a.completed30d / assessed) * 100).toFixed(1) + '%' : '—'
}
function visitShop(ad) {
  previousPage = { side: p.side, completed:completed.value, trail: [...trail.value] }
  shopId.value = ad.owner
  shop.value = null
  refreshList()
}
function leaveShop() {
  shopId.value = ''
  shop.value = null
  items.value = []
  next.value = ''
  trail.value = previousPage?.side === p.side && previousPage.completed===completed.value ? previousPage.trail : []
  previousPage = null
  load()
}
async function load() {
  const v = ++version
  clearTimeout(timer)
  if (!visible.value) return
  busy.value = true
  error.value = ''
  try {
    const q = {
      side: p.side,
      ...(p.uid?{personal:1}:{}),
      ...(p.uid && tradable.value?{tradable:1}:{}),
      ...(p.uid && beginner.value?{beginner:1}:{}),
      ...(shopId.value ? { owner: shopId.value } : { channel: channel.value, ...terms.value }),
      limit: 15,
      cursor: trail.value[trail.value.length - 1] || ''
    }
    const query = Object.entries(q)
      .filter(([, v]) => v !== '')
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
    const r = await request('/c2c/market?' + query)
    if (v !== version) return
    if (
      (p.uid ? r.viewer!==p.uid : r.viewer!=null) ||
      r.side !== p.side ||
      (Number(q.minPositive||0)!==Number(r.minPositive||0)) ||
      r.asset !== 'USDT' ||
      r.fiat !== 'CNY' ||
      !validMarketExperience(r,p.uid,tradable.value,beginner.value) ||
      r.items.some((a) => !validMerchantNote(a.remarks) || a.autoReply !== undefined || !validMarketRestriction(a,p.uid) || a.bondAsset !== 'USDT' || !Array.isArray(a.methods) || (shopId.value && a.owner !== shopId.value)) ||
      (shopId.value && r.shop && (!validMarketRestriction(r.shop,p.uid) || r.shop.id !== shopId.value || r.shop.bondAsset !== 'USDT'))
    )
      throw Error('报价市场不一致')
    for (const item of r.items) if(item.floatingPrice) publicFloat(item.floatingPrice,item.price)
    if(trail.value.length && completed.value!==undefined && completed.value!==r.completedOrders) {
      completed.value=r.completedOrders
      refreshList()
      return
    }
    items.value = r.items
    completed.value = r.completedOrders
    shop.value = r.shop || null
    next.value = r.next || ''
  } catch (e) {
    if (v!==version) return
    if(trail.value.length && e.status===422 && e.message.includes('大厅翻页已失效')) {
      refreshList()
      return
    }
    error.value = e.message
  } finally {
    if (v === version) {
      busy.value = false
      timer = setTimeout(load, 6000)
    }
  }
}
function apply() {
  const s = amount.value.trim()
  if (s && !(unit.value === 'CNY' ? /^\d{1,10}(\.\d{1,2})?$/ : /^\d{1,10}(\.\d{1,6})?$/).test(s)) {
    error.value = '请输入有效交易金额'
    return
  }
  const bond = minimumBond.value.trim()
  if (bond && !/^\d{1,10}(\.\d{1,6})?$/.test(bond)) {
    error.value = '请输入有效的 USDT 担保金额，最多六位小数'
    return
  }
  const rating=String(minimumRating.value ?? '').trim()
  if(rating && (!/^\d{1,3}$/.test(rating)||Number(rating)>100)){error.value='最低好评率须为 0 至 100 的整数';return}
  terms.value = { minPositive:Number(rating)||'', amount: s, unit: unit.value, merchant: keyword.value.trim(), minBond: bond && new Decimal(bond).toFixed() }
  refreshList()
}
function refreshList() {
  trail.value = []
  next.value = ''
  items.value = []
  load()
}
function forward() {
  if (next.value && !busy.value) {
    trail.value = [...trail.value, next.value]
    items.value = []
    load()
  }
}
function previous() {
  trail.value = trail.value.slice(0, -1)
  items.value = []
  load()
}
watch([() => p.uid,token],()=>{shop.value=null;previousPage=null;shopId.value='';completed.value=undefined;tradable.value=false;beginner.value=false;refreshList()},{flush:'sync'})
watch([tradable,beginner],()=>{previousPage=null;refreshList()},{flush:'sync'})
watch([() => p.side, channel], refreshList, { immediate: true })
watch(visible, (v) => {
  if (v) load()
  else {
    version++
    clearTimeout(timer)
    busy.value = false
  }
})
onBeforeUnmount(() => {
  version++
  clearTimeout(timer)
})
defineExpose({ reload: refreshList })
</script>
<style scoped>
.c2c-market {
  display: grid;
  gap: 8px;
}
.personal-market { display:flex; align-items:center; justify-content:space-between; flex-wrap:wrap; gap:6px; }
.ad-terms { font-weight:550; }
.merchant-profile {
  padding-bottom: 10px;
  border-bottom: 1px solid var(--line);
}
.shop-metrics {
  display: flex;
  gap: 30px;
  margin: 10px 0;
}
.shop-id {
  overflow-wrap: anywhere;
}
.merchant-profile .h2 { overflow-wrap: anywhere; }
.merchant-name {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: inherit;
  font-weight: 650;
  background: transparent;
  padding: 0;
  margin: 0;
  text-align: left;
  max-width: 100%;
}
.merchant-nick { min-width: 0; overflow-wrap: anywhere; }
.merchant-arrow { flex: none; color: var(--muted); }
.pay-filter {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
.market-search {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px;
  align-items: stretch;
}
.market-search .field {
  min-width: 0;
}
.market-bond {
  gap: 4px;
}
.market-bond text, .market-bond .tiny {
  flex: none;
  white-space: nowrap;
}
.market-apply {
  width: 100%;
  grid-column: 1 / -1;
}
@media (min-width: 720px) {
  .market-apply {grid-column:auto}
  .market-search {
    grid-template-columns: repeat(4, minmax(0, 1fr)) auto;
  }
}
.market-search input {
  min-width: 0;
  font-size: 12px;
}
.market-search .text-btn {
  flex: none;
}
.c2c-offer {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 5px;
  padding: 12px 0;
}
.offer-merchant, .offer-details, .offer-price { min-width: 0; }
.offer-quote {
  display: grid;
  grid-template-columns: minmax(0,1fr) auto;
  align-items: center;
  gap: 12px;
}
.offer-price .h3 { font-size: 20px; font-variant-numeric: tabular-nums; }
.offer-quote .btn { min-height: 36px; }
.offer-quote .btn[disabled] { color: var(--muted); background: var(--soft); opacity: 1; }
.offer-details {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 2px 14px;
  overflow-wrap: anywhere;
}
.offer-details .tiny, .offer-details .ad-terms { flex-basis: 100%; }
.c2c-offer .small, .c2c-offer .tiny { margin-top: 0; }
@media (min-width: 850px) {
  .c2c-offer { grid-template-columns: minmax(0, 1.1fr) minmax(0, 1fr); column-gap: 24px; }
  .offer-quote { grid-column: 2; grid-row: 1 / span 2; }
  .offer-details { grid-column: 1; }
}
</style>
