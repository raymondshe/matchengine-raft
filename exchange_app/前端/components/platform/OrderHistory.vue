<template>
  <view class="panel pad">
    <view class="tabs history-tabs">
      <button v-for="g in primary" :key="g.id" :class="['tab',{on:tab===g.id}]" @click="choose(g.id)">{{ g.label }}</button>
      <button :class="['tab',{on:secondary.some(g=>g.id===tab)}]" @click="more=true">{{ secondary.find(g=>g.id===tab)?.label || '更多' }} ▾</button>
      <button v-if="['orders','executions','flows'].includes(tab)" class="text-btn statement-open" @click="exporting=true">导出账单</button>
    </view>
    <AccountStatements v-if="exporting" :key="data.user.id" :owner="data.user.id" :initial-kind="tab==='flows'?'ledger':'trades'"
      :initial-account="tab==='flows'?pocket.wallet:tradeFilters.account" :initial-asset="tab==='flows'?pocket.asset:tradeFilters.symbol" @close="exporting=false"/>
    <Sheet v-if="more" title="更多记录" @close="more=false">
      <view class="history-menu"><button v-for="g in secondary" :key="g.id" :class="['chip',{selected:tab===g.id}]" @click="choose(g.id)">{{g.label}}</button></view>
    </Sheet>
    <TradeHistory v-if="tab==='orders' || tab==='executions'" :key="data.user.id" :owner="data.user.id" :fills="tab==='executions'"
      v-model:filters="tradeFilters" :revision="tab==='orders'?data.accountStream?.cursor.orders:data.accountStream?.cursor.fills"
      @amendments="id=>choose('amendments',id)" @executions="choose('executions')"/>
    <template v-if="tab === 'amendments'">
      <button v-if="filter" class="chip" @click="filter = ''">查看全部改单</button>
      <AmendHistory :order="filter" />
    </template>
    <template v-if="tab==='orderLists'">
      <button v-if="filter" class="chip" @click="filter=''">查看全部组合委托</button>
      <SpotOrderLists :owner="data.user.id" :order-id="filter" />
    </template>
    <template v-if="tab==='conditions'">
      <button v-if="filter" class="chip" @click="filter=''">查看全部条件单</button>
      <SpotConditionHistory :key="filter" :condition-id="filter" :owner="data.user.id" />
    </template>
    <PreventedMatches v-if="tab==='selfTrades'"/>
    <TradeRequestRecovery v-if="tab==='perpConditions'" :owner="data.user.id" :frozen="!!data.user.frozen" @resolved="conditionRevision++"/>
    <PerpConditionHistory :revision="conditionRevision" v-if="tab==='perpConditions'" :owner="data.user.id" :id="filter"/>
    <button v-if="tab==='perpConditions' && filter" class="chip" @click="filter=''">查看全部条件开仓</button>
    <EntryExitHistory v-if="tab==='entryExits'" :owner="data.user.id" :id="filter" />
    <button v-if="tab==='entryExits' && filter" class="chip" @click="filter=''">查看全部开仓保护</button>
    <ExitHistory v-if="tab === 'exits'" />
    <PerpCloseHistory v-if="tab==='settlements'" :owner="data.user.id" />
    <Sheet v-if="tab==='contracts' && settlementLot" title="仓位结算" @close="settlementLot=''">
      <PerpCloseHistory :owner="data.user.id" :contract="settlementLot" />
    </Sheet>
    <PositionMarginHistory v-if="tab === 'marginAdjustments'" :owner="data.user.id" />
    <LeverageHistory v-if="tab === 'leverageChanges'" :owner="data.user.id" />
    <LiquidationHistory v-if="tab==='liquidations'" :owner="data.user.id" />
    <FundingPayments v-if="tab === 'fundingFees'" :owner="data.user.id" />
    <view v-if="tab === 'contracts' && data.positionSummary" class="tabs">
      <button class="tab" :class="{ on: lotState==='open' }" @click="lotState='open'">持仓中</button>
      <button class="tab" :class="{ on: lotState==='closed' }" @click="lotState='closed'">已结算</button>
    </view>
    <view v-if="tab==='flows'" class="journal-filter">
      <button class="chip" @click="pocketMenu=true">{{ pocket.label }} ▾</button>
      <button class="text-btn journal-days" @click="livePage('balanceDays',{asset:pocket.asset||'USDT',mode:pocket.wallet||''})">余额走势 ›</button>
      <text v-if="currentPocket" class="small muted">可用 {{ currentPocket.free }} · 冻结 {{ currentPocket.held }} {{ currentPocket.asset }}</text>
    </view>
    <Sheet v-if="tab==='flows' && pocketMenu" title="筛选资金流水" @close="pocketMenu=false">
      <button v-for="w in pockets" :key="w.key" :class="['journal-choice',{on:w.key===pocket.key}]" @click="selectPocket(w)">{{ w.label }}</button>
    </Sheet>
    <view v-if="tab==='flows' && anchor" class="row-between journal-filter">
      <text class="small strong">{{anchor.basis?'成本关联':anchor.notice?'通知关联':anchor.reason.startsWith('活期')?'活期':anchor.reason.startsWith('账户划')?'划转':anchor.reason.startsWith('资金费补足')?'补足':anchor.reason==='逐仓借款'?'借款':'还款'}}流水 #{{ anchor.seq }}</text>
      <button class="text-btn small journal-all" @click="anchor=null">查看该账户全部流水 ›</button>
    </view>
    <view v-for="r in rows" :key="r.id || r.seq" class="list-row">
      <view>
        <text class="strong">{{ tab === 'flows' ? cashTitle(r) : r.symbol + ' / USDT' }}</text>
        <text class="tiny muted block">
          {{ when(r.created) }} ·
          {{ r.wallet ? walletName(r.wallet) : r.state === 'liquidated' ? '强平' : '合约' }}
        </text>
        <view v-if="tab==='flows'" class="journal-actions">
          <button class="text-btn small journal-entry" @click="flowDetail=r">流水 #{{ r.seq }} · 查看明细</button>
          <button v-if="['账户划出','账户划入'].includes(r.reason)" class="text-btn small fund-support" @click="contactReceipt({type:'transfer',id:r.ref})">咨询这笔划转</button>
        </view>
        <button v-if="tab==='contracts'" class="text-btn small" @click="settlementLot=r.id">平仓明细</button>
        <button v-if="tab==='contracts' && r.state==='liquidated'" class="text-btn small" @click="livePage('liquidation',{order:r.id})">强平凭证</button>

      </view>
      <view class="align-r">
        <text class="numeric">
          {{
            tab === 'flows'
              ? (r.held_delta !== '0' ? '可用 ' + signedFunding(r.free_delta) + ' · 冻结 ' + signedFunding(r.held_delta) : signedFunding(r.free_delta)) + ' ' + r.asset
              : r.quantity + ' ' + r.symbol
          }}
        </text>
        <text class="tiny muted block">
          {{
            tab === 'flows'
              ? '可用余额 ' + r.free_after + ' · 冻结 ' + r.held_after
              : stateName(r.state) + ' · ' + (r.price || r.entry)
          }}
        </text>
      </view>
    </view>
    <view v-if="tab==='flows'" class="section-gap">
      <text v-if="flowError" class="small down block" role="alert">{{ flowError }}</text>
      <view class="row-between">
        <button v-if="flowTrail.length" class="chip" :disabled="flowBusy" @click="previousFlow">上一页</button>
        <button class="chip" :disabled="flowBusy" @click="readFlows">{{ flowBusy?'读取中…':'刷新流水' }}</button>
        <button v-if="flowNext && !anchor" class="chip" :disabled="flowBusy" @click="nextFlow">下一页</button>
      </view>
    </view>
    <Sheet v-if="tab==='flows' && flowDetail" title="资金流水明细" @close="flowDetail=null">
      <view class="journal-detail">
        <text class="h3">{{ cashTitle(flowDetail) }}</text>
        <text v-if="flowDetail.refund_original" class="small block journal-reference" selectable>原单号 {{flowDetail.refund_original}} · {{flowDetail.reason}}</text>
        <text class="small muted block">{{ walletName(flowDetail.wallet) }} · {{ flowDetail.asset }} · {{ when(flowDetail.created) }}</text>
        <view class="journal-grid">
          <text></text><text class="muted">可用</text><text class="muted">冻结</text>
          <text>变动前</text><text>{{ beforeMovement(flowDetail.free_after,flowDetail.free_delta) }}</text><text>{{ beforeMovement(flowDetail.held_after,flowDetail.held_delta) }}</text>
          <text>本次变动</text><text>{{ signedFunding(flowDetail.free_delta) }}</text><text>{{ signedFunding(flowDetail.held_delta) }}</text>
          <text>变动后</text><text>{{ flowDetail.free_after }}</text><text>{{ flowDetail.held_after }}</text>
        </view>
        <text class="small muted block">流水 #{{ flowDetail.seq }} · 业务编号</text>
        <text class="small block journal-reference" selectable>{{ flowDetail.ref }}</text>
        <button v-if="flowDetail.reason==='合约自动追加保证金'" class="text-btn guard-journal" @click="livePage('alerts',{section:'guard',order:flowDetail.ref})">查看自动追加回执</button>
        <button v-if="['逐仓借款','逐仓还款'].includes(flowDetail.reason) && flowDetail.wallet.startsWith('margin:')" class="text-btn loan-journal" @click="livePage('marginInterest',{symbol:flowDetail.wallet.slice(7),asset:flowDetail.asset,order:flowDetail.ref})">核对本笔利息 ›</button>
        <button v-if="['资金费补足划出','资金费补足划入'].includes(flowDetail.reason)" class="text-btn cover-journal" @click="livePage('fundingCover',{order:flowDetail.ref})">查看资金费补足凭证 ›</button>
        <button v-if="flowDetail.transfer_batch" class="text-btn batch-journal" @click="livePage('transferBatch',{order:flowDetail.transfer_batch})">查看整批划转回执 ›</button>
        <button v-if="flowDetail.repayment_batch" class="text-btn repay-journal" @click="livePage('walletRepay',{order:flowDetail.repayment_batch})">查看多账户还款回执 ›</button>
        <button v-if="['逐仓结算转入','逐仓结算转出'].includes(flowDetail.reason)" class="text-btn margin-journal" @click="livePage('marginExit',{order:flowDetail.ref})">查看逐仓结算回执</button>
        <button v-if="['奖励池投入','奖励池赎回','奖励池到期解锁','奖励池发奖'].includes(flowDetail.reason)" class="text-btn launch-journal" @click="livePage('launch',{order:flowDetail.ref})">查看奖励池回执 ›</button>
        <button v-if="flowDetail.reason==='持币空投奖励'" class="text-btn drop-journal" @click="livePage('drops',{order:flowDetail.ref})">查看持币空投回执</button>
        <button v-if="flowDetail.reason?.startsWith('活期')" class="text-btn earn-journal" @click="livePage('earn',{order:flowDetail.ref})">查看活期赚币凭证</button>
        <button v-if="['站内收款','站内付款'].includes(flowDetail.reason)" class="text-btn pay-journal" @click="livePage('pay',{order:flowDetail.ref})">查看收付回执</button>
        <button v-if="['邀请成交返佣','好友交易返费'].includes(flowDetail.reason)" class="text-btn invite-journal" @click="livePage('invite',{order:flowDetail.ref})">查看邀请凭证 ›</button>
        <button v-if="flowDetail.reason==='VIP成交返费'" class="text-btn vip-journal" @click="livePage('vip',{order:flowDetail.ref})">查看 VIP 返费凭证 ›</button>
        <button v-if="flowDetail.asset==='XLAN' || flowDetail.reason==='星澜币抵扣返还'" class="text-btn xlan-journal" @click="livePage('xlan',{order:flowDetail.ref})">查看星澜币凭证</button>
        <SpotListMovement v-if="flowDetail.listReduction" :key="flowDetail.seq" :flow="flowDetail" :owner="data.user.id" />
        <SpotDelivery v-if="flowDetail.spotDelivery" :key="flowDetail.seq" :movement="flowDetail.seq" />
        <button v-if="flowDetail.proceedsOrder" class="text-btn" @click="livePage('orders',{section:'orderLists',order:flowDetail.proceedsOrder})">查看成交所得与后续委托</button>
      </view>
    </Sheet>
    <template v-if="tab === 'contracts' && data.positionSummary">
      <text v-if="lotError" class="small down block" role="alert">{{ lotError }}</text>
      <button v-if="lotError" class="chip" :disabled="lotBusy" @click="readLots">刷新仓位记录</button>
      <view v-if="lotTrail.length || lotNext" class="row-between">
        <button class="chip" :disabled="lotBusy || !lotTrail.length" @click="previousLots">上一页</button>
        <text class="tiny muted">第 {{ lotTrail.length+1 }} 页</text>
        <button class="chip" :disabled="lotBusy || !lotNext" @click="nextLots">下一页</button>
      </view>
    </template>
    <Empty
      v-if="usesRows && !rows.length && !(tab==='contracts' && (lotBusy || lotError)) && !(tab==='flows' && (flowBusy || flowError))"
      title="暂无记录"
    />
  </view>
</template>
<script setup>
import { contactReceipt } from '../../services/platform.js'
import PreventedMatches from './PreventedMatches.vue'
import { ref, computed, watch } from 'vue'
import Empty from '../Empty.vue'
import SpotDelivery from './SpotDelivery.vue'
import SpotListMovement from './SpotListMovement.vue'
import Sheet from '../Sheet.vue'
import AccountStatements from './AccountStatements.vue'
import TradeHistory from './TradeHistory.vue'
import { historyDefaults, restoreTradeView } from '../../utils/tradeHistory.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import AmendHistory from './AmendHistory.vue'
import SpotOrderLists from './SpotOrderLists.vue'
import SpotConditionHistory from './SpotConditionHistory.vue'
import TradeRequestRecovery from './TradeRequestRecovery.vue'
import PerpConditionHistory from './PerpConditionHistory.vue'
import EntryExitHistory from './EntryExitHistory.vue'
import ExitHistory from './ExitHistory.vue'
import PerpCloseHistory from './PerpCloseHistory.vue'
import PositionMarginHistory from './PositionMarginHistory.vue'
import LeverageHistory from './LeverageHistory.vue'
import LiquidationHistory from './LiquidationHistory.vue'
import FundingPayments from './FundingPayments.vue'
import { validJournalPage,beforeMovement,repaymentAnchor,matchesRepayment } from '../../utils/walletJournal.js'
import {cashTitle} from '../../utils/accountNotices.js'
import { signedFunding } from '../../utils/perpFunding.js'
import { stateName, walletName, when, request, token, livePage } from '../../services/platform.js'
const p = defineProps({ data: Object, initial: String, order: String, initialAccount:String, initialSymbol:String, movement:String })
const anchor = ref(p.initial==='flows' ? repaymentAnchor(p.movement,p.order,p.initialAccount,p.initialSymbol) : null)
const filter = ref(p.order || '')
const more = ref(false), settlementLot = ref(''), exporting = ref(false)
watch([token,()=>p.data.user.id],()=>{settlementLot.value=''})
function choose(id, order = '') {
  settlementLot.value = ''
  anchor.value = null
  filter.value = order
  more.value = false
  flowDetail.value = null
  pocketMenu.value = false
  tab.value = id
}
const groups = [
    { id: 'orders', label: '委托记录' },
    { id: 'executions', label: '成交记录' },
    { id: 'contracts', label: '合约仓位' },
    { id: 'settlements', label: '平仓明细' },
    { id: 'marginAdjustments', label: '保证金调整' },
    { id: 'leverageChanges', label: '持仓杠杆' },
    { id:'liquidations',label:'强平记录' },
    { id: 'fundingFees', label: '永续资金费' },
    { id: 'conditions', label: '现货条件单' },
    { id:'orderLists',label:'成交后止盈止损' },
    { id:'perpConditions',label:'条件开仓' },
    { id:'entryExits',label:'开仓止盈止损' },
    { id: 'exits', label: '合约止盈止损' },
    { id: 'selfTrades', label: '自成交保护' },
    { id: 'amendments', label: '改单记录' },
    { id: 'flows', label: '资金流水' }
  ]
const primary = groups.filter(g=>['orders','executions','flows'].includes(g.id))
const secondary = groups.filter(g=>!primary.includes(g))
const conditionRevision=ref(0)
let restored = null
// #ifdef H5
const entryHash = location.hash
restored = restoreTradeView(history.state?.exchangeTradeHistory, p.data.user.id, entryHash)
// #endif
const tradeFilters = ref(restored?.filters || historyDefaults(p.initialAccount, p.initialSymbol))
if (!restored && ['executions','orders'].includes(p.initial) && p.order && p.order.length<=64) tradeFilters.value.order=p.order
const tab = ref(restored?.tab || (groups.some(group => group.id === p.initial) ? p.initial : 'orders'))
// #ifdef H5
watch([tab,tradeFilters],()=>{
  if (location.hash !== entryHash) return
  const state = {...history.state}
  if (['orders','executions'].includes(tab.value))
    state.exchangeTradeHistory = {owner:p.data.user.id,path:entryHash,tab:tab.value,filters:{...tradeFilters.value}}
  else delete state.exchangeTradeHistory
  try { history.replaceState(state,'') } catch { /* Browsers may restrict session history writes. */ }
}, {flush:'sync'})
// #endif
const visible = useChartVisibility()
const selectedPocket = ref(p.initial==='flows' && p.initialAccount && p.initialSymbol ? p.initialAccount+'|'+p.initialSymbol : ''), pocketMenu = ref(false), flowDetail = ref(null)
const pockets = computed(() => [{key:'',label:'全部钱包与资产',wallet:null,asset:null},
  ...(p.data.wallets || []).map(w=>({...w,key:w.wallet+'|'+w.asset,label:walletName(w.wallet)+' · '+w.asset}))])
const pocketIndex = computed(()=>Math.max(0,pockets.value.findIndex(w=>w.key===selectedPocket.value)))
const pocket = computed(()=>pockets.value[pocketIndex.value])
function selectPocket(w) { anchor.value=null; selectedPocket.value=w.key; pocketMenu.value=false }
const flowPath = computed(() => {
  if (!visible.value || tab.value!=='flows' || !p.data.user.id) return ''
  const {wallet,asset,before} = anchor.value || pocket.value
  const path = '/wallets/history'
  if (!wallet) return path
  return path+'?wallet='+encodeURIComponent(wallet)+'&asset='+encodeURIComponent(asset)+(before?'&before='+before:'')
})
const {page:flowPage,items:flowRows,trail:flowTrail,next:flowNext,busy:flowBusy,error:flowError,read:readFlows,forward:nextFlow,back:previousFlow} =
  useExitPages(flowPath,{
    token,request,revision:()=>p.data.accountStream?.cursor.movements,
    pageSize:()=>anchor.value ? 1 : 20, interval:()=>anchor.value ? 0 : 6000,
    validate:r=>{
      const scope = anchor.value || pocket.value
      if (!validJournalPage(r,p.data.user.id,scope.wallet,scope.asset)) return false
      if (anchor.value && !matchesRepayment(r,anchor.value)) throw Error('未找到与该凭证相符的资金流水')
      return true
    }
  })
const currentPocket = computed(()=>flowPage.value?.pockets.find(w=>w.wallet===pocket.value.wallet&&w.asset===pocket.value.asset))
const lotState = ref('open')
const lotPath = computed(() => visible.value && tab.value === 'contracts' && p.data.positionSummary
  ? '/positions/history?state=' + lotState.value : '')
const {
  items: lotRows, trail: lotTrail, next: lotNext, busy: lotBusy, error: lotError,
  read: readLots, forward: nextLots, back: previousLots
} = useExitPages(lotPath, {
  token, request, interval: 6000, revision:()=>p.data.accountStream?.cursor.fills,
  validate: page => page.owner === p.data.user.id && page.state === lotState.value &&
    page.items.every(lot => (lot.buyer === page.owner || lot.seller === page.owner) &&
      ((lot.state === 'open') === (lotState.value === 'open')))
})
watch([token, () => p.data.user.id], () => {
  exporting.value = false
  more.value = false
  anchor.value = null
  selectedPocket.value = ''
  pocketMenu.value = false
  flowDetail.value = null
})
const usesRows = computed(() => ['contracts', 'flows'].includes(tab.value))
const rows = computed(() => {
  if (tab.value === 'contracts') return p.data.positionSummary ? lotRows.value : p.data.contracts
  if (tab.value === 'flows') return flowRows.value
  return []
})
</script>

<style scoped>
.journal-filter {display:flex;flex-wrap:wrap;align-items:center;gap:8px;margin:12px 0;}
.journal-actions {display:flex;flex-wrap:wrap;align-items:center;gap:4px 12px;}
.journal-choice {margin:0;padding:12px;text-align:left;background:white;color:#1e2329;border-bottom:1px solid #eceef1;}
.journal-choice.on {font-weight:600;background:#f7f8fa;}
.journal-grid {display:grid;grid-template-columns:auto minmax(0,1fr) minmax(0,1fr);gap:10px 6px;margin:16px 0;font-variant-numeric:tabular-nums;}
.journal-grid > * {min-width:0;overflow-wrap:anywhere;text-align:right;}
.journal-grid > :nth-child(3n+1) {text-align:left;}
.journal-reference {overflow-wrap:anywhere;margin-top:4px;}
.history-tabs {flex-wrap:wrap;gap:4px}
.statement-open{margin-left:auto;padding:5px 2px;font-size:12px}
.history-tabs .tab {padding-left:8px;padding-right:8px}
.history-menu {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px}
.history-menu .chip {margin:0;text-align:left}
.history-menu .selected {background:#fff6cf}
</style>
