<template>
  <view class="trade-history">
    <view class="history-tools">
      <button class="chip filter-button" @click="editFilters">筛选{{ count ? ' · ' + count : '' }} <Icon name="down" :size="12"/></button>
      <text v-if="summary" class="tiny muted scope-summary">{{ summary }}</text>
      <text v-else class="tiny muted">全部交易账户</text>
      <button v-if="!fills" class="text-btn bulk-history" @click="livePage('cancelOrders',{section:'history'})">批量撤单记录</button>
    </view>
    <view v-for="r in items" :key="r.seq + '/' + r.side" class="trade-record">
      <view class="record-head">
        <text class="strong">{{ r.symbol }}/USDT</text>
        <text class="small" :class="r.side === 'buy' ? 'up' : 'down'">{{ accountSide(r.side, r.intent, r.wallet) }}</text>
        <text class="record-status small">{{ fills ? (roleLabels[r.role] || '历史成交') : orderStatusText(r) }}</text>
      </view>
      <view class="tiny muted record-time">{{ chartDate(fills ? r.atMs : r.created * 1000, historyZone, fills ? executionTimePattern(r) : 'YYYY-MM-DD HH:mm:ss') }} 北京时间 · {{ walletName(r.wallet) }}</view>
      <view class="record-numbers">
        <view><text class="tiny muted">{{ fills ? '成交价' : r.type === 'market' ? '保护价' : '委托价' }} (USDT)</text><text>{{ r.price }}</text></view>
        <view><text class="tiny muted">成交量 ({{ r.symbol }})</text><text>{{ fills ? r.quantity : r.filled }}</text></view>
        <view><text class="tiny muted">{{ fills ? '成交额 (USDT)' : r.quoteOrder ? '委托额 (USDT)' : '委托量 (' + r.symbol + ')' }}</text><text>{{ fills ? r.amount : r.quoteOrder ? r.quoteOrder.requested : r.quantity }}</text></view>
      </view>
      <view v-if="fills && (r.commission || r.realizedPnl !== null)" class="small record-extra">
        <text v-if="r.commission">手续费 {{ r.commission.paid }} {{ r.commission.asset }}</text>
        <button v-if="r.commission?.invite" class="text-btn small invite-link" @click="livePage('invite',{order:r.commission.invite.id})">{{ inviteLabel(r.commission.invite) }} ›</button>
      <button v-if="r.commission?.vip" class="text-btn small vip-link" @click="livePage('vip',{order:r.commission.vip.id})">{{ vipLabel(r.commission.vip) }} ›</button>
      <button v-if="r.commission?.xlan" class="text-btn small xlan-link" @click="livePage('xlan',{order:r.commission.xlan.id})">{{xlanLabel(r.commission)}} ›</button>
        <text v-if="r.commission?.bnbDiscount" class="tiny muted">{{bnbFeeNote(r.commission.bnbDiscount)}}</text>
        <text v-if="r.realizedPnl !== null">平仓盈亏 {{ signedFunding(r.realizedPnl) }} USDT</text>
      </view>
      <text v-if="r.goodTillDate" class="tiny muted block">GTD 至 {{ deadlineLabel(r.goodTillDate) }}</text>
      <text v-if="r.spotPeg" class="tiny muted block">{{ spotPegLabel(r.spotPeg) }}</text>
      <text v-if="r.iceberg" class="tiny block">冰山 {{r.iceberg.part}}/{{r.iceberg.parts}} 段 · 每段 {{r.iceberg.icebergQty}} {{r.symbol}}<template v-if="r.state==='open'"> · 当前展示 {{r.iceberg.visibleQty}}</template></text>
      <text v-if="r.priceMatch" class="tiny muted block">{{ priceMatchLabel(r.priceMatch) }}</text>
      <text v-if="r.quoteOrder" class="tiny muted block">按金额市价 · 已成交 {{ r.quoteOrder.gross }} USDT</text>
      <view class="record-links">
        <button v-if="!fills && r.revision !== '0'" class="text-btn small" @click="$emit('amendments',r.id)">改单记录</button>
        <button class="text-btn small open-order-receipt" @click="receipt = fills ? r.order : r.id">{{ fills ? '原委托' : '委托回报' }}</button>
        <button v-if="fills" class="text-btn small trade-fill-detail" @click="livePage('fillChart',{order:r.order,fill:r.seq,zone:'Beijing'})">成交明细与 K 线</button>
      </view>
    </view>
    <text v-if="error" class="small down block" role="alert">{{ error }}</text>
    <Empty v-else-if="!items.length && !busy" :title="fills?'暂无符合条件的成交':'暂无符合条件的委托'"/>
    <view class="history-pages">
      <button v-if="trail.length" class="chip" :disabled="busy" @click="back">上一页</button>
      <button class="chip" :disabled="busy" @click="read">{{ busy ? '读取中…' : fills ? '刷新成交记录' : '刷新委托记录' }}</button>
      <button v-if="next" class="chip" :disabled="busy" @click="forward">下一页</button>
    </view>
    <Sheet v-if="draft" :title="fills?'筛选成交记录':'筛选委托记录'" @close="draft=null">
      <view class="filter-fields">
        <view v-for="group in choices" :key="group.key">
          <text class="small muted block">{{ group.label }}</text>
          <view class="choices"><button v-for="(name, key) in group.labels" :key="key" class="filter-choice"
            :class="{ chosen:draft[group.key]===key }" @click="draft[group.key]=key">{{ name }}</button></view>
        </view>
        <view><text class="small muted block">{{ fills ? '成交日期' : '下单日期' }} · 北京时间</text>
          <view class="choices"><button v-for="option in dates" :key="option.days" class="filter-choice" :class="{chosen:activeDates(option.days)}" @click="setDates(option.days)">{{option.label}}</button></view>
          <view class="dates">
            <picker mode="date" :value="draft.startDay || today()" :end="draft.endDay || today()" @change="draft.startDay=$event.detail.value"><view>{{draft.startDay || '开始日期'}}</view></picker>
            <text class="tiny muted">至</text>
            <picker mode="date" :value="draft.endDay || today()" :start="draft.startDay || '2009-01-01'" :end="today()" @change="draft.endDay=$event.detail.value"><view>{{draft.endDay || '结束日期'}}</view></picker>
          </view>
        </view>
        <view><text class="small muted block">委托编号</text><input v-model="draft.order" class="ref-input" aria-label="委托编号" placeholder="输入完整委托编号" maxlength="64"/></view>
        <text v-if="filterError" class="small down" role="alert">{{ filterError }}</text>
        <view class="apply-actions"><button class="btn" @click="draft=historyDefaults(); filterError=''">重置</button><button class="btn primary" @click="apply">查看记录</button></view>
      </view>
    </Sheet>
    <Sheet v-if="receipt" title="委托回报" @close="receipt=''">
      <OrderFills :order-id="receipt"/>
      <button v-if="!fills" class="chip" @click="forOrder">查看本单成交记录</button>
    </Sheet>
  </view>
</template>
<script setup>
import {inviteLabel} from '../../utils/invite.js'
import {vipLabel} from '../../utils/vip.js'
import {xlanLabel} from '../../utils/xlan.js'
import {bnbFeeNote} from '../../utils/tradeFees.js'
import { computed, ref, watch } from 'vue'
import Empty from '../Empty.vue'
import Icon from '../Icon.vue'
import Sheet from '../Sheet.vue'
import OrderFills from '../chart/OrderFills.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { livePage, request, token, walletName } from '../../services/platform.js'
import { accountSide } from '../../utils/accountChart.js'
import { chartDate } from '../../utils/chartTime.js'
import { deadlineLabel } from '../../utils/orderTicket.js'
import { signedFunding } from '../../utils/perpFunding.js'
import { priceMatchLabel } from '../../utils/priceMatch.js'
import { spotPegLabel } from '../../utils/spotPeg.js'
import { executionTimePattern } from '../../utils/tradeActivity.js'
import { accountLabels, datePreset, historyDefaults, historyPath, historySymbols, historyTerms, historyZone,
  orderStatusText, roleLabels, sideLabels, statusLabels, validHistoryPage } from '../../utils/tradeHistory.js'

const p = defineProps({owner:String, fills:Boolean, revision:String, filters:{type:Object,required:true}})
const emit = defineEmits(['amendments','executions','update:filters'])
const draft = ref(null), receipt = ref(''), filterError = ref('')
const visible = useChartVisibility()
const terms = computed(() => historyTerms(p.filters, p.fills))
const path = computed(() => visible.value && p.owner ? historyPath(p.fills, terms.value) : '')
const { items, error, busy, next, trail, read, forward, back } = useExitPages(path, {
  token, request, revision:()=>p.revision, interval:6000,
  validate:page=>validHistoryPage(page,p.owner,terms.value,p.fills)
})
watch([()=>p.owner,token],()=>{
  draft.value=null
  receipt.value=''
}, {flush:'sync'})
watch(()=>p.fills,()=>{ draft.value=null; receipt.value='' })
const pairs = Object.fromEntries(historySymbols.map(s=>[s,s+'/USDT']))
const choices = computed(()=>[
  {key:'account',label:'交易账户',labels:{'':'全部',...accountLabels}},
  {key:'symbol',label:'交易对',labels:{'':'全部',...pairs}},
  {key:'side',label:'方向',labels:{'':'全部',...sideLabels}},
  p.fills ? {key:'role',label:'成交角色',labels:{'':'全部',...roleLabels}} :
    {key:'status',label:'委托状态',labels:{'':'全部',...statusLabels}}
])
const count = computed(()=>Object.keys(terms.value).length - (terms.value.startSec !== undefined && terms.value.endSec !== undefined ? 1 : 0))
const summary = computed(()=> {
  const f=p.filters
  const dates=f.startDay && f.startDay===f.endDay ? f.startDay :
    f.startDay || f.endDay ? (f.startDay || '起始') + ' 至 ' + (f.endDay || '今天') : ''
  return [accountLabels[f.account],pairs[f.symbol],sideLabels[f.side],p.fills?roleLabels[f.role]:statusLabels[f.status],dates,f.order?'指定委托':''].filter(Boolean).join(' · ')
})
const dates = [{days:0,label:'全部'},{days:1,label:'今天'},{days:7,label:'近 7 天'},{days:30,label:'近 30 天'}]
const today = () => chartDate(Date.now(), historyZone, 'YYYY-MM-DD')
function editFilters(){ draft.value={...p.filters}; filterError.value='' }
function setDates(days){ Object.assign(draft.value,datePreset(days)) }
function activeDates(days){ const d=datePreset(days); return draft.value.startDay===d.startDay && draft.value.endDay===d.endDay }
function forOrder(){
  emit('update:filters',{...historyDefaults(),order:receipt.value})
  receipt.value=''
  emit('executions')
}
function apply(){
  try {
    historyTerms(draft.value,p.fills)
    emit('update:filters',{...draft.value,order:draft.value.order.trim()})
    draft.value=null
  } catch(err){ filterError.value=err.message }
}
</script>
<style scoped>
.history-tools,.record-head,.record-extra,.record-links,.history-pages,.choices,.apply-actions,.dates {display:flex;align-items:center;gap:8px;flex-wrap:wrap}
.history-tools {margin:10px 0}
.scope-summary {min-width:0;flex:1;overflow-wrap:anywhere}
.bulk-history,.record-status {margin-left:auto}
.trade-record {border-top:1px solid #eaeced;padding:11px 0 7px}
.record-time {margin:3px 0 8px}
.record-numbers {display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:6px}
.record-numbers > view {min-width:0;display:flex;flex-direction:column;gap:2px;font-size:13px;font-variant-numeric:tabular-nums;overflow-wrap:anywhere}
.record-numbers > view:last-child {text-align:right}
.record-extra {margin-top:5px;font-variant-numeric:tabular-nums}
.record-links {justify-content:flex-end;gap:12px;margin-top:3px}
.history-pages {justify-content:center;border-top:1px solid #eaeced;padding-top:10px}
.filter-fields {display:flex;flex-direction:column;gap:13px}
.choices {gap:5px;margin-top:5px}
.filter-choice,.dates picker {margin:0;padding:5px 9px;line-height:1.45;font-size:13px;background:#f4f5f6;border:1px solid transparent;border-radius:5px}
.filter-choice.chosen {background:#fff8dd;border-color:#e7ba43;color:#42350b;font-weight:600}
.dates {margin-top:6px}.dates picker {flex:1;text-align:center}
.ref-input {box-sizing:border-box;width:100%;height:35px;border:1px solid #dce0e2;border-radius:5px;padding:0 8px;margin-top:4px;font-size:13px}
.apply-actions .btn {flex:1}
</style>
