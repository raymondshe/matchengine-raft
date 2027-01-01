<template>
  <view class="stack">
    <view class="panel pad">
      <view class="section-head c2c-heading">
        <text class="h2">C2C 交易大厅</text>
        <view class="actions"><button v-if="owner" class="text-btn open-feedback" @click="feedback={mode:'received',target:owner}">收到的评价</button><button v-if="owner" class="text-btn open-block-list" @click="openBlocks()">屏蔽名单</button><button v-if="owner" class="text-btn open-order-inbox" @click="openInbox(false)">订单消息{{activity?.unreadChats ? '（'+activity.unreadChats+'）' : ''}}</button><button v-if="!data?.sandbox" class="text-btn payment-methods-entry" @click="tab='收款方式'">收款方式</button><TradeRules market="c2c" /></view>
      </view>
      <view v-if="readError" class="row-between small warning-text" role="status">
        <text>{{ readError }}</text>
        <button class="text-btn" @click="reloadAds">重试</button>
      </view>
      <FiatSandbox v-if="data?.sandbox" :data="data.sandbox" @updated="reloadAds" />
      <button v-if="data?.releaseAttention && (tab!=='我的订单' || orderState!=='release_inbox')" class="text-btn release-attention" @click="tab='我的订单';orderState='release_inbox'">有买方已付款，待我核收 ›</button>
      <button v-if="data?.appealAttention && (tab!=='我的订单' || orderState!=='attention')" class="text-btn appeal-attention" @click="tab='我的订单';orderState='attention'">有待我回应的申诉与退款 ›</button>
      <button v-if="data?.cancellation?.waitingForMe && (tab!=='我的订单' || orderState!=='cancel_inbox')" class="text-btn cancel-attention" @click="tab='我的订单';orderState='cancel_inbox'">有待我确认的取消申请 ›</button>
      <text v-if="data?.restorationHoldUntil" class="small warning-text block" role="status">账户安全保护至 {{ when(data.restorationHoldUntil) }}，期间暂停 C2C 交易。已有复核可在「我的订单」查看。</text>
      <text v-if="data?.cancellation?.restricted" class="small warning-text block">今日 C2C 主动下单已受限，将于 {{ when(data.cancellation.nextDayMs/1000) }} 恢复。可继续处理已有订单。</text>
      <view v-if="slots && ['买入','卖出','快捷','我的订单'].includes(tab)" class="row-between taker-slots">
        <view><text class="small strong">主动下单名额　{{ slots.used }} / {{ slots.limit }}</text>
          <text v-if="slots.used>slots.limit" class="tiny muted block">升级前的订单可继续履约，剩余一笔未结订单时可再次下单。</text>
          <text v-else-if="slots.remaining===0" class="tiny muted block">待付款、待放币和申诉中的主动订单占用名额，结单后释放。</text></view>
        <button v-if="slots.used && !(tab==='我的订单' && orderState==='taker_open')" class="text-btn" @click="viewSlots">查看占用订单</button>
      </view>
      <C2cPending v-if="data && !offer && !step" :items="pendingOps" :error="opError" :busy="opBusy" :retryable="canRetry" reopen
        @check="checkOp" @abandon="endPending" @retry="retryOp" @resume="resumeRelease" />
      <view v-if="lastResult && !step && !offer" class="row-between section-gap">
        <text class="small strong">已查到{{ c2cActions[lastResult.action] }}回执</text>
        <button class="text-btn" @click="receiptId=lastResult.id">查看本次订单</button>
      </view>
      <view class="tabs">
        <button
          v-for="g in ['买入', '卖出', '快捷', '我的订单', 'U 商中心']"
          :key="g"
          :class="['tab', { on: tab === g }]"
          @click="tab = g"
        >
          {{ g }}
        </button>
      </view>
      <OutboundHint v-if="owner&&['卖出','快捷','U 商中心'].includes(tab)" :owner="owner" asset="USDT" />
      <C2cMarket v-if="tab==='买入'||tab==='卖出'" ref="marketList" :side="tab==='买入'?'buy':'sell'"
        :uid="data?.user.id" :at-capacity="slots?.remaining===0" :frozen="!!data?.user.frozen || !!data?.restorationHoldUntil" @select="select" @feedback="feedback={mode:'public',target:$event}" @manage-block="openBlocks" />
      <C2cExpress v-else-if="tab==='快捷'" :at-capacity="slots?.remaining===0" @slots="viewSlots" :owner="owner" :frozen="!!data?.user.frozen || !!data?.restorationHoldUntil" :sandbox="!!data?.sandbox"
        :submit="submitOp" :working="opBusy" :pending="pendingOps" @clear-error="opError=''">
        <template #recovery="{ ad: quotedAd }">
          <C2cPending :items="pendingOps.filter(e=>e.action==='create' && e.target===quotedAd)" :error="opError"
            :busy="opBusy" :retryable="canRetry" @check="checkOp" @retry="retryOp" @abandon="endPending" />
        </template>
      </C2cExpress>
      <AuthBox v-else-if="!data" />
      <C2cActivityInbox v-else-if="tab==='订单消息'" :owner="owner" :revision="activity?.revision" :initial="inboxScope" @chat="chat=$event" @receipt="receiptId=$event" />
      <PayeeManager v-else-if="tab==='收款方式' && !data.sandbox" :owner="owner" :frozen="!!data.user.frozen" />
      <template v-else-if="tab === 'U 商中心'">
        <view class="list-row">
          <text>商家资格</text>
          <text class="strong">{{ data.user.merchant==='none' && data.bond?.exit ? '已退出' : merchantNames[data.user.merchant] }}</text>
        </view>
        <button
          v-if="['none', 'rejected'].includes(data.user.merchant) && (!data.bond?.exit || data.bond.exit.status==='done')"
          class="btn primary section-gap"
          :disabled="busy"
          @click="act({ kind: 'merchant_apply' }, '已提交审核')"
        >
          申请成为 U 商
        </button>
        <MerchantBond
          v-if="data.bond && ['pending', 'approved'].includes(data.user.merchant)"
          :bond="data.bond"
          :owner="owner" :frozen="!!data.user.frozen || !!data.restorationHoldUntil"
          @receipt="receiptId=$event"
          @updated="reloadAds"
        />
        <MerchantExit v-if="data.bond" :owner="owner" :merchant="data.user.merchant" :bond="data.bond"
          :frozen="!!data.user.frozen" @updated="reloadAds" />
        <MerchantBusiness v-if="data.user.merchant==='approved'" :owner="owner" :eligible="!!data.bond?.eligible" :frozen="!!data.user.frozen || !!data.restorationHoldUntil" @state="business=$event" @updated="reloadAds"/>
        <MerchantAds :business="business?.owner===owner?business:null" :owner="owner" :eligible="data.user.merchant==='approved' && !!data.bond?.eligible"
          :frozen="!!data.user.frozen" :sandbox="!!data.sandbox" :cleaning="!!data.bond?.adCleanupPending"
          :exit="data.user.merchant==='none' ? data.bond?.exit : null" @updated="reloadAds" />
      </template>
      <template v-else>
        <view class="pay-filter">
          <button v-for="(name,k) in orderStates" :key="k" :class="['chip',{on:orderState===k}]" @click="orderState=k">{{ name }}</button>
        </view>
        <C2cAppealInbox v-if="orderState==='attention'" :owner="owner" @open="reviewOrder=$event" />
        <template v-else><view class="field order-number-search">
          <input v-model="orderNumber" maxlength="36" placeholder="输入完整 C2C 订单号" @confirm="findOrder" />
          <button class="text-btn" :disabled="!orderNumber.trim()" @click="findOrder">查订单号</button>
        </view>
        <text v-if="historyError" class="down small">{{ historyError }}</text>
        <view v-for="o in orders" :key="o.id" class="p-order">
          <view class="row-between">
            <text class="h3">
              {{ o.buyer === data.user.id ? '买入' : '卖出' }} {{ o.quantity }} USDT
            </text>
            <text class="badge">{{ stateName(o.state) }}</text>
          </view>
          <text class="small muted block">
            对方 {{ o.buyer === data.user.id ? o.seller_name : o.buyer_name }} · {{ when(o.created) }}
          </text>
          <text v-if="orderState==='release_inbox'" class="tiny muted block release-order-id" selectable>订单号 {{ o.id }}</text>
          <text class="numeric strong block">{{ o.buyer === data.user.id ? '应付' : '应收' }} ¥{{ num(o.fiat) }}</text>
          <view v-if="['pending', 'paid', 'disputed'].includes(o.state)" class="summary-box">
            <text class="small">{{ o.method }}</text>
            <text v-if="showInstructions(o)" selectable class="block payinfo">{{ o.payinfo }}</text>
            <button v-if="o.has_payee_qr && showInstructions(o)" class="chip" @click="receiptId=o.id">查看本单收款码</button>
            <text v-if="o.release_period" class="tiny muted block">{{ o.release_started?'进入待核收 '+when(o.release_started/1000):'历史订单待核收' }}</text>
            <text v-if="o.state === 'pending'" class="tiny muted">{{ paymentLabel(o) }} · 截止 {{ when(o.deadline) }}</text>
          </view>
          <text v-if="o.claim_state" class="small muted block">
            {{ o.claim_amount==='0' ? '托管款结算' : '保证金赔付 '+o.claim_amount+' USDT' }} ·
            {{
              { pending: '待复核', approved: '已到账', rejected: '申请已退回', withdrawn: '已撤回' }[
                o.claim_state
              ]
            }}
          </text>
          <view v-if="o.payment_reference" class="receipt">
            <text class="small strong">
              {{ o.method }} · {{ o.refund_ref ? '已原路退回' : '测试付款已到账' }}
            </text>
            <text selectable class="tiny muted block">支付回执 {{ o.payment_reference }}</text>
            <text v-if="o.refund_ref" selectable class="tiny muted block">
              退款回执 {{ o.refund_ref }}
            </text>
          </view>
          <view v-if="o.cancel_id" class="summary-box cancel-wait">
            <text class="strong">等待卖方确认取消</text><text class="small block">{{ reasonLabel(o.cancel_reason) }} · 截止 {{ when(o.cancel_due/1000) }}</text>
            <text class="tiny muted">USDT 仍在托管。已转账或双方有异议时，可从本单发起申诉。</text>
            <button v-if="o.seller===owner && windowFor(o).cancelOpen" class="chip" @click="ask(o,'cancel_accept')">确认取消申请</button>
            <button v-if="o.buyer===owner && windowFor(o).payable && windowFor(o).cancelOpen" class="chip" @click="ask(o,'cancel_withdraw')">撤回取消申请</button>
          </view>
          <view class="actions section-gap">
            <button v-if="o.review_id || ['expired','cancelled','filled','refunded'].includes(o.state) || (o.state==='pending' && !o.cancel_id && windowFor(o).expired)" class="chip review-entry" @click="reviewOrder=o">{{ o.review_state==='open'?'查看复核进度':'售后与复核记录' }}</button>
            <button v-if="!data.sandbox && o.state==='paid' && o.seller===data.user.id && o.incomingChannel" class="chip incoming-entry" @click="receiptId=o.id">核对到账流水</button>
            <button v-if="o.buyer===owner && o.state==='paid'" class="chip release-progress-entry" @click="receiptId=o.id">核收与提醒</button>
            <button class="chip open-c2c-receipt" @click="receiptId=o.id">订单回执</button>
            <button v-if="['filled','disputed','refunded'].includes(o.state)" class="chip order-feedback" @click="feedback={mode:'order',target:o.id}">订单评价</button>
            <button class="chip" @click="chat=o">订单聊天</button>
            <button
              v-if="o.state === 'disputed'"
              class="btn outline"
              :disabled="busy"
              @click="appealChat(o)"
            >
              查看申诉会话
            </button>
            <template v-if="o.state === 'pending' && o.buyer === data.user.id && windowFor(o).payable && (!o.cancel_id || windowFor(o).cancelOpen)">
              <button class="btn primary" @click="ask(o, data.sandbox ? 'testpay' : 'paid')">
                {{ data.sandbox ? '测试付款' : '已实际付款' }}
              </button>
              <button v-if="!o.cancel_id" class="btn outline" @click="ask(o, 'cancel')">取消订单</button>
            </template>
            <button
              v-if="o.state === 'paid' && o.seller === data.user.id"
              class="btn primary"
              @click="ask(o, 'release')"
            >
              核实收款并放币
            </button>
            <button v-if="['pending', 'paid'].includes(o.state)" class="chip" @click="ask(o, 'dispute')">
              联系客服申诉
            </button>
          </view>
        </view>
        <Empty v-if="!orders.length && !historyBusy && !historyError" title="暂无 C2C 订单" />
        <view v-if="historyNext || historyTrail.length" class="row-between section-gap">
          <button class="chip" :disabled="historyBusy || !historyTrail.length" @click="historyBack">上一页</button>
          <text class="small muted">第 {{ historyTrail.length+1 }} 页</text>
          <button class="chip" :disabled="historyBusy || !historyNext" @click="historyForward">下一页</button>
        </view></template>
      </template>
    </view>
    <Sheet v-if="reviewOrder && data" title="订单复核" @close="reviewOrder=null">
      <C2cReview :key="reviewOrder.id" :order="orders.find(r=>r.id===reviewOrder.id)||reviewOrder" :initial-review="reviewOrder.selectedReview" :uid="data.user.id"
        :submit-appeal="submitOp" :appeal-busy="opBusy" @changed="appealChanged">
        <C2cPending :items="pendingOps.filter(e=>e.target===reviewOrder.id && (e.action.startsWith('appeal_') || e.action.startsWith('refund_')))" :error="opError"
          :busy="opBusy" :retryable="canRetry" @check="checkOp" @retry="retryOp" @abandon="endPending" />
      </C2cReview>
    </Sheet>
    <Sheet v-if="receiptId && data && !blockPanel && !feedback" title="C2C 订单回执" @close="receiptId=''"><C2cOrderReceipt :id="receiptId" :owner="data.user.id" review-link @review="openExcessReview" @feedback="feedback=$event" @manage-block="openBlocks" /></Sheet>
    <Sheet v-if="chat && data" title="订单聊天" @close="chat=null"><C2cOrderChat :key="chat.id" :order="chat" :uid="data.user.id" /></Sheet>
    <Sheet v-if="offer" :title="tab + ' USDT'" @close="offer = null">
      <AuthBox v-if="!data" />
      <C2cOfferTicket v-else :key="owner+'-'+offer.id" :offer="offer" :initial="offerInput" :at-capacity="slots?.remaining===0" @slots="viewSlots" :owner="owner" :sandbox="!!data.sandbox"
        :frozen="!!data.user.frozen || !!data.restorationHoldUntil" :working="opBusy" :uncertain="offerPending.length > 0" :submit="submitOp">
        <C2cPending :items="offerPending" :error="opError" :busy="opBusy" :retryable="canRetry" @check="checkOp" @retry="retryOp" @abandon="endPending" />
      </C2cOfferTicket>
    </Sheet>
    <Sheet v-if="step" :title="steps[step.action]" @close="step = null">
      <C2cPending :items="stepPending" :error="step.action==='release'?'':opError" :busy="opBusy" :retryable="canRetry" @check="checkOp" @retry="retryOp" @abandon="endPending" />
      <view v-if="!stepAllowed()" class="payment-window-ended">
        <text class="small block">付款或取消状态已变化，请核对本单最新回执。</text>
        <button class="chip" @click="receiptId=step.o.id;step=null">查看本单回执</button>
      </view>
      <C2cReleaseVerify v-else-if="step.action==='release'" :key="step.o.id" :order="step.o" :owner="data.user.id" :prepare="prepareOp" :reconcile="checkOp"
        :busy="busy || opBusy || stepPending.some(e=>e.phase==='sending')" :error="opError" @verify="advance" />
      <C2cCancelForm v-else-if="step.action==='cancel'" :key="step.o.id" :order="step.o" :owner="owner" :working="busy || opBusy || stepPending.some(e=>e.phase==='sending')" @confirm="advance($event)" />
      <template v-else>
      <text class="h3">{{ step.o.quantity }} USDT · ¥{{ num(step.o.fiat) }}</text>
      <text class="form-tip block section-gap">{{ explain[step.action] }}</text>
      <template v-if="step.action === 'dispute'">
        <text class="label block section-gap">订单问题（双方可见）</text>
        <view class="pay-filter"><button v-for="code in escrowIssues(step.o.state,step.o.buyer===owner)" :key="code" :class="['chip',{on:issue===code}]" @click="issue=code">{{ reviewIssues[code] }}</button></view>
        <view class="field"><input v-model="reason" placeholder="向客服说明情况" maxlength="500" /></view>
      </template>
      <view v-if="step.action==='paid'" class="form-row">
        <text class="label">付款流水号（选填）</text><view class="field"><input v-model="payerReference" maxlength="96" placeholder="本次转账回单的流水号" /></view>
      </view>
      <button class="btn primary wide section-gap" :disabled="busy || opBusy || stepPending.some(e=>e.phase==='sending')" @click="advance()">
        确认{{ steps[step.action] }}
      </button>
      </template>
    </Sheet>
    <Sheet v-if="feedback" :title="feedback.mode==='order'?'评价交易对方':feedback.mode==='received'?'我的交易评价':'交易对手评价'" @close="feedback=null">
      <C2cFeedback :key="feedback.mode+feedback.target+(owner||'')" :mode="feedback.mode" :target="feedback.target" :owner="owner" @contact="contact" @changed="marketList?.reload()"/>
    </Sheet>
    <Sheet v-if="blockPanel && owner" title="C2C 屏蔽名单" @close="blockPanel=null">
      <C2cBlocks :key="owner" :owner="owner" :peer="blockPanel.peer" @changed="marketList?.reload()" />
    </Sheet>
  </view>
</template>
<script setup>
import { provide, ref, computed, shallowRef, watch, onMounted, onBeforeUnmount } from 'vue'
import Empty from '../Empty.vue'
import Sheet from '../Sheet.vue'
import MerchantAds from './MerchantAds.vue'
import MerchantBusiness from './MerchantBusiness.vue'
const business=ref(null)
import MerchantBond from './MerchantBond.vue'
import MerchantExit from './MerchantExit.vue'
import {orderOperationsKey,usePlatformC2cOperations} from '../../services/platformC2cOperations.js'
import {useExitPages} from '../../services/exitPages.js'
import {useChartVisibility} from '../chart/navigation.js'
import TradeRules from './TradeRules.vue'
import C2cReview from './C2cReview.vue'
import C2cAppealInbox from './C2cAppealInbox.vue'
import { escrowIssues, reviewIssues } from '../../utils/c2cReview.js'
import C2cFeedback from './C2cFeedback.vue'
import C2cBlocks from './C2cBlocks.vue'
import C2cOrderReceipt from './C2cOrderReceipt.vue'
import C2cActivityInbox from './C2cActivityInbox.vue'
import {paymentWindow,countdown,orderActivity,currentTakerSlots} from '../../utils/c2cActivity.js'
import {elapsed,timedC2cRequest,useC2cTime} from '../../services/c2cClock.js'
import C2cCancelForm from './C2cCancelForm.vue'
import { reasonLabel } from '../../utils/c2cCancellation.js'
import C2cPending from './C2cPending.vue'
import C2cReleaseVerify from './C2cReleaseVerify.vue'
import { c2cActions } from '../../services/c2cOperations.js'
import C2cOrderChat from './C2cOrderChat.vue'
import C2cMarket from './C2cMarket.vue'
import C2cExpress from './C2cExpress.vue'
import AuthBox from './AuthBox.vue'
import PayeeManager from './PayeeManager.vue'
import C2cOfferTicket from './C2cOfferTicket.vue'
import FiatSandbox from './FiatSandbox.vue'
import { request, command, refresh, token, when, stateName, runBusy, contact } from '../../services/platform.js'
import { toast, num } from '../../utils/format.js'
import OutboundHint from './OutboundHint.vue'
const p = defineProps({ data: Object, initial: String, reference:String })
const personal = shallowRef(null), marketList=ref(null)
const activity=computed(()=>p.data?.accountStream?.c2cActivity)
const data = computed(() => {
  const latest=personal.value && p.data?.user.id===personal.value.user.id ? personal.value : p.data
  return latest && activity.value ? {...latest,appealAttention:p.data.appealAttention,releaseAttention:p.data.releaseAttention,cancellation:p.data.cancellation} : latest
})
const slots=computed(()=>currentTakerSlots(data.value,activity.value))
function viewSlots(){offer.value=null;tab.value='我的订单';orderState.value='taker_open'}
const inboxScope=ref(p.initial==='unreadChats'?'unread':'all')
function openInbox(unread){inboxScope.value=unread?'unread':'all';tab.value='订单消息'}
const tab = ref(({messages:'订单消息',unreadChats:'订单消息',express:'快捷',merchant:'U 商中心',orders:'我的订单',appeals:'我的订单',cancelInbox:'我的订单',releaseInbox:'我的订单',paymentMethods:'收款方式'})[p.initial] || '买入'),
  offer = ref(null),
  step = ref(null),
  offerInput = shallowRef(null),
  reason = ref(''), issue=ref('order_dispute'),
  busy = ref(false)
const receiptId = ref(''),
  payerReference = ref(''),
  orderNumber = ref('')
function findOrder() {
  const id = orderNumber.value.trim()
  if (!/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)) {
    toast('请输入完整的 C2C 订单号')
    return
  }
  receiptId.value = id.toLowerCase()
}
function openExcessReview(receipt) {
  receiptId.value=''
  reviewOrder.value={...receipt,selectedReview:receipt.incoming.active.overpayment.review}
}
const reviewOrder = ref(null),
  chat = ref(null),
  orderState = ref(({appeals:'attention',cancelInbox:'cancel_inbox',releaseInbox:'release_inbox'})[p.initial] || 'all'),
  orderStates = { all: '全部', open: '进行中', taker_open:'占用名额', closed: '已结束', release_inbox:'待我核收', attention:'待我回应', cancel_inbox:'待确认取消' }
const owner = computed(() => p.data?.user.id || '')
const feedback=ref(null),blockPanel=ref(null)
function openBlocks(peer=''){if(owner.value)blockPanel.value={peer}}
watch([owner,token],()=>{blockPanel.value=null;feedback.value=null},{flush:'sync'})
const orderOps=usePlatformC2cOperations(owner,(result,ack,notify)=>{
    const relevant =
      (!offer.value || offer.value.id === result.target) && (!step.value || step.value.o.id === result.id)
    const original=step.value?.o
    if (relevant && !(result.action==='release_remind' || result.action.startsWith('appeal_') || result.action.startsWith('refund_'))) {
      offer.value = null
      step.value = null
      tab.value = '我的订单'
      orderState.value = 'all'
    }
    appealChanged()
    if (notify && result.action === 'dispute' && ack?.review && original?.id===result.id) {
      reviewOrder.value={...original,state:'disputed',review_id:ack.review}
    } else if(notify && result.action==='dispute' && ack?.ticket) contact(ack.ticket)
})
provide(orderOperationsKey,orderOps)
const {
  entries: pendingOps,
  error: opError,
  result: lastResult,
  busy: opBusy,
  prepare: prepareOp,
  submit: submitOp,
  check: checkOp,
  retry: retryOp,
  canRetry
} = orderOps
const offerPending = computed(() =>
  pendingOps.value.filter((e) => e.action === 'create' && e.target === offer.value?.id)
)
const stepPending = computed(() =>
  pendingOps.value.filter(
    (e) => e.target === step.value?.o.id && e.action === step.value?.action && e.phase !== 'ready'
  )
)
async function endPending(entry) {
  await checkOp(entry, true)
}
async function resumeRelease(entry) {
  const uid = owner.value
  try {
    const r = await request('/c2c/orders/' + encodeURIComponent(entry.target))
    if (owner.value !== uid || r.owner !== uid || r.role !== 'seller' || r.state !== 'paid')
      throw Error('本单已变更，请核对订单回执')
    ask(r, 'release')
  } catch (e) {
    toast(e.message)
  }
}
const visible=useChartVisibility()
const listVisible=computed(()=>visible.value && tab.value==='我的订单')
const paymentTime=useC2cTime(listVisible)
const {page:orderPage,items:orders,next:historyNext,trail:historyTrail,busy:historyBusy,error:historyError,back:historyBack,forward:historyForward,read:readOrders}=useExitPages(
  computed(()=>visible.value && tab.value==='我的订单' && orderState.value!=='attention' && p.data?.user.id ? '/c2c/orders?state='+orderState.value : ''),
  {token,request:timedC2cRequest,revision:()=>activity.value?.revision,interval:4500,validate:r=>r.owner===owner.value && r.items.every(o=>o.buyer===p.data?.user.id || o.seller===p.data?.user.id)})
function windowFor(o,at=paymentTime.value){
  return paymentWindow(o,orderPage.value?.clockSample,at,orderActivity(activity.value,o.id))
}
function showInstructions(o){
  const w=windowFor(o)
  return w.verified && (o.state==='pending'?w.payable:['paid','disputed'].includes(o.state))
}
function paymentLabel(o){
  const w=windowFor(o)
  return w.expired?'付款时限已到':w.payable?'付款剩余 '+countdown(w.remaining):'正在核对付款状态'
}
function stepAllowed(at=paymentTime.value){
  const action=step.value?.action
  if(!['paid','testpay','cancel','cancel_accept','cancel_withdraw'].includes(action))return true
  const initial=step.value.o, current=orders.value.find(r=>r.id===initial.id)
  if(!current || current.state!=='pending' || current.cancel_id!==initial.cancel_id)return false
  const w=windowFor(current,at)
  return action==='cancel_accept'?w.cancelOpen:w.payable
}
let timer
const merchantNames = {
    none: '尚未申请',
    pending: '审核中',
    approved: '已审核',
    rejected: '申请已退回'
  },
  steps = {
    testpay: '测试付款',
    paid: '标记已付款',
    cancel: '取消订单',
    cancel_accept: '未收款并同意取消', cancel_withdraw: '撤回取消申请',
    release: '确认放币',
    dispute: '发起申诉'
  },
  explain = {
    testpay: '使用本单所选通道的测试人民币付款，扣款与收款回执同时入账。',
    paid: '请完成约定的线下转账后确认，标记后等待卖方核实。',
    release: '核对本人收款账户实际到账后确认。放币后 USDT 将划入买方资金账户。',
    cancel_accept: '请先核对本单确实没有收到人民币，同意后托管款退回。若已收款或双方有分歧，请发起托管申诉。',
    cancel_withdraw: '撤回后继续使用原付款期限，本单托管的 USDT 保持冻结。',
    cancel: '待付款订单将取消，冻结额度按广告状态返还。',
    dispute: '资产继续冻结。客服可在与本订单关联的会话中跟进。'
  }
const readError = ref('')
let generation = 0,
  reading = false
async function load() {
  const version = ++generation
  reading = true
  try {
    if(!p.data?.user.id){personal.value=null;readError.value='';return}
    const mine=await request('/p2p/me?c2c=paged')
    if (version === generation) {
      personal.value = mine
      readError.value = ''
    }
  } catch (e) {
    if (version === generation) readError.value = e.message || '订单与报价暂未更新'
  } finally {
    if (version === generation) reading = false
  }
}
watch(
  () => p.data?.user.id,
  (uid, old) => {
    generation++
    personal.value = null
    receiptId.value = ''
    orderNumber.value = ''
    step.value = null
    chat.value = null
    reviewOrder.value = null
    if (old && old !== uid) offer.value = null
    reading = false
    load()
  }
)
onMounted(() => {
  if (p.initial==='orders' && p.reference) {orderNumber.value=p.reference;findOrder()}
  reloadAds()
  timer = setInterval(() => {
    if (visible.value && !reading) load().catch(() => {})
  }, 4500)
})
onBeforeUnmount(() => {
  generation++
  clearInterval(timer)
})
function reloadAds() {
  marketList.value?.reload()
  load().catch((e) => toast(e.message))
}
async function appealChat(o) {
  return runBusy(busy, async () => {
    const r = await command({ kind: 'p2p_step', id: o.id, step: 'appeal_chat' })
    contact(r.ticket)
  })
}
async function act(v, msg) {
  return runBusy(busy, async () => {
    await command(v)
    await Promise.all([refresh(), load(), readOrders()])
    toast(msg)
  })
}
function select(a, search) {
  if(slots.value?.remaining===0){toast('请先处理占用名额的订单');return}
  opError.value = ''
  offer.value = a
  offerInput.value = search || null
}
function ask(o, action) {
  opError.value = ''
  payerReference.value = ''
  step.value = { o, action }
  reason.value = ''
  issue.value = escrowIssues(o.state,o.buyer===owner.value)[0] || 'order_dispute'
}
function appealChanged(){Promise.all([refresh(false),load(),readOrders()]).catch(e=>toast(e.message))}
async function advance(proof) {
  if (!step.value || !stepAllowed(elapsed())) return
  const { o, action } = step.value
  if (action === 'dispute' && !reason.value.trim()) {
    opError.value = '请填写申诉原因'
    return
  }
  const body =
    action === 'testpay'
      ? { kind: 'sandbox_pay', id: o.id }
      : {
          kind: 'p2p_step',
          id: o.id,
          step: action,
          ...(action==='cancel'?proof:{}),
          ...(['cancel_accept','cancel_withdraw'].includes(action)?{request:o.cancel_id}:{}),
          ...(action==='cancel_accept'?{unpaid:true}:{}),
          reason: action === 'dispute' ? reason.value : '',
          ...(action === 'dispute' ? {issue:issue.value} : {}),
          ...(action === 'paid' && payerReference.value.trim()
            ? { payerReference: payerReference.value.trim() }
            : {})
        }
  await submitOp(body, action === 'release' ? proof : undefined)
}
</script>
<style scoped>
.c2c-heading{flex-wrap:wrap;gap:6px 14px}.c2c-heading .h2{white-space:nowrap}.c2c-heading .actions{flex-wrap:wrap;gap:6px 12px}
.order-number-search{margin:8px 0}.order-number-search input{flex:1;min-width:0}
.pay-filter {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  margin: 10px 0;
}
.pay-filter .on {
  background: #fff1c0;
  color: #735508;
}
.receipt {
  padding: 10px 0;
  overflow-wrap: anywhere;
}
.p-order {
  border-bottom: 1px solid var(--line);
  padding: 16px 0;
}
.p-order > text {
  margin: 5px 0;
}
.p-order .summary-box {
  margin-top: 8px;
}
.payinfo {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
