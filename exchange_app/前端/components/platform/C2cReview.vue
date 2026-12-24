<template>
  <view class="case-panel">
    <text class="strong">{{ order.quantity }} USDT · ¥{{ num(order.fiat) }}</text>
    <text class="tiny muted" selectable>原订单 {{ order.id }} · {{ stateName(orderState) }}</text>
    <view v-if="cases.length > 1" class="case-options"
      ><button
        v-for="c in cases"
        :key="c.seq"
        :class="['chip', { on: selected === c.seq }]"
        @click="select(c.seq)"
      >
        {{ c.phase === 'escrow' ? '托管' : '售后' }} #{{ c.seq }}
      </button></view
    >
    <view v-if="older || pages.length" class="case-options">
      <button v-if="pages.length" class="chip" @click="turnPage(false)">较新案件</button>
      <button v-if="older" class="chip" @click="turnPage(true)">更早案件</button>
    </view>
    <view v-if="review && !filing" class="case-details">
      <C2cEscrowAppeal
        v-if="review.appeal"
        :key="review.seq"
        :detail="detail"
        :uid="uid"
        :busy="appealBusy"
        :submit="submitAppeal"
        @changed="read"
      />
      <view v-else class="row-between"
        ><text class="h3">{{ reviewIssues[review.issue] }}</text
        ><text class="badge">{{ reviewProgress(review) }}</text></view
      >
      <text class="small muted">建立于 {{ when(review.created) }} · {{ review.method }}</text>
      <text v-if="review.restricted && review.state === 'open'" class="small"
        >双方可提交材料。托管款将保留至接待人员提出方案、另一位管理员完成复核。</text
      >
      <text v-if="review.phase === 'after_sale' && review.state === 'open' && !detail.fiatRefund?.excessDue" class="small"
        >原订单{{ stateName(review.orderState) }}。可核对线下收付款、与对方和解，或请客服审查 U
        商保证金赔付。</text
      >
      <text v-if="review.conclusion" class="small" selectable>{{ review.conclusion }}</text>
      <text v-if="review.claim?.state === 'pending'" class="small"
        >待复核方案 · {{ disposition[review.claim.disposition] }} · 保证金
        {{ review.claim.amount }} USDT</text
      >
      <C2cShortfall v-if="detail.shortfall" :key="'short-'+review.seq" :info="detail.shortfall" :order-id="order.id" :review-id="review.seq" :party="detail.party" :owner="uid" :evidence="detail.evidence" :busy="busy || appealBusy" :submit="submitAppeal" @changed="read" @upload="upload"/>
      <C2cFiatRefund :shortfall="detail.shortfall" v-if="detail.fiatRefund" :key="review.seq" :info="detail.fiatRefund" :party="detail.party" :owner="uid" :evidence="detail.evidence" :busy="busy || appealBusy" :submit="submitAppeal" @changed="read" @upload="upload"/>
      <view v-if="detail.fiatRefund?.excessBond?.claim" class="case-options excess-bond">
        <text class="strong">差额保证金赔付 · {{ detail.fiatRefund.excessBond.quantity }} USDT</text>
        <text class="small">多付 ¥{{ detail.fiatRefund.excessDue }}，按成交单价 ¥{{ detail.fiatRefund.excessBond.price }} 折算。</text>
        <text v-if="detail.fiatRefund.excessBond.paid" class="small">赔付已从 U 商保证金划入买方资金账户，本笔差额已结清。</text>
        <text v-else-if="detail.fiatRefund.excessBond.accepted" class="small">买方已同意收取此数量，等待独立管理员复核。</text>
        <template v-else-if="detail.party==='buyer' && !detail.fiatRefund.active">
          <text class="small">可继续核对人民币退款。同意方案并经管理员通过后，以此笔 USDT 结清差额。</text>
          <button class="chip" :disabled="busy" @click="acceptExcessBond">{{ bondConfirmation===detail.fiatRefund.excessBond.claim ? '确认同意收取 '+detail.fiatRefund.excessBond.quantity+' USDT' : '核对 USDT 赔付方案' }}</button>
        </template>
        <text v-else class="small">等待核对买方选择和原路退款进度。</text>
      </view>
      <slot/>
      <C2cFastSettle v-if="detail.fastOffer" :key="'fast-'+review.seq" :offer="detail.fastOffer" :owner="uid" :evidence="detail.evidence" @changed="read" @upload="upload"/>
      <C2cFastRecord v-if="detail.fastGuarantee" :item="detail.fastGuarantee"/>
      <text class="strong">我提交的凭证</text>
      <text class="tiny muted">本人及获授权的工作人员可核验凭证。快速收币时，你选定并授权共享的一张付款凭证也会提供给本单卖方。请遮盖无关资料。</text>
      <button v-for="(im, i) in detail.evidence" :key="im.id" class="chip proof-item" @click="preview(im)">
        凭证 {{ i + 1 }} · {{ im.width }} × {{ im.height }}
      </button>
      <image v-if="picture" class="case-img" :src="picture" mode="widthFix" @click="picture = ''" />
      <view class="case-options">
        <button
          v-if="review.state === 'open' && detail.evidence.length < 6"
          class="chip"
          :disabled="busy"
          @click="upload"
        >
          上传凭证图片
        </button>
        <button
          v-if="detail.ticket || review.state === 'open'"
          class="chip"
          :disabled="busy"
          @click="openRoom"
        >
          我的客服会话
        </button>
      </view>
      <template
        v-if="review.phase === 'after_sale' && review.state === 'open' && review.claim?.state !== 'pending' && (!detail.fiatRefund?.excessDue || detail.fiatRefund.expected.state==='confirmed')"
      >
        <text class="strong">双方和解</text>
        <template v-if="review.agreement">
          <text selectable class="small">{{ review.agreement.terms }}</text>
          <button
            v-if="review.agreement.by === uid"
            class="chip"
            :disabled="busy"
            @click="act('c2c_withdraw_agreement', { agreement: review.agreement.id })"
          >
            撤回和解内容
          </button>
          <button v-else class="btn outline" :disabled="busy" @click="confirmAgreement">
            {{ confirming === agreementSnapshot ? '确认已履行并结案' : '核对和解内容' }}
          </button>
        </template>
        <template v-else>
          <view class="field">
            <textarea
              v-model="terms"
              auto-height
              maxlength="500"
              placeholder="填写双方可见的实际退款或其他处理结果"
            />
          </view>
          <button
            class="chip"
            :disabled="busy || !terms.trim()"
            @click="act('c2c_agreement', { terms: terms.trim() })"
          >
            请对方确认和解
          </button>
        </template>
        <text class="tiny muted">双方确认后售后结案，和解操作仅记录已履行的结果。</text>
      </template>
    </view>
    <template v-if="filing || (!review && canFile && ready)">
      <text class="strong">申请订单售后</text>
      <view class="case-options"
        ><button
          v-for="key in issues"
          :key="key"
          :class="['chip', { on: key === issue }]"
          @click="issue = key"
        >
          {{ reviewIssues[key] }}
        </button></view
      >
      <view class="field">
        <textarea
          v-model="reason"
          maxlength="500"
          auto-height
          placeholder="向客服说明实际支付时间、金额或订单问题"
        />
      </view>
      <text class="tiny muted">提交后可补充付款截图。原托管款与售后赔付分别记账。</text>
      <button class="btn primary" :disabled="busy || !issue || !reason.trim()" @click="fileCase">
        提交售后申请
      </button>
      <button v-if="review" class="chip" @click="filing = false">返回复核记录</button>
    </template>
    <button
      v-else-if="canFile && issues.length && cases.length && !cases.some((c) => c.state === 'open')"
      class="chip"
      @click="filing = true"
    >
      报告其他问题
    </button>
    <text v-if="error || readError" class="small down" role="alert">{{ error || readError }}</text>
    <button class="text-btn" @click="read">刷新进度</button>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onBeforeUnmount } from 'vue'
import { token, request, command, contact, when, stateName, uploadReceipt } from '../../services/platform.js'
import { chooseEvidence } from '../../services/c2cEvidence.js'
import { num } from '../../utils/format.js'
import { reviewIssues, afterSaleIssues, reviewProgress, endedOrder } from '../../utils/c2cReview.js'
import C2cShortfall from './C2cShortfall.vue'
import C2cFiatRefund from './C2cFiatRefund.vue'
import C2cFastSettle from './C2cFastSettle.vue'
import C2cFastRecord from './C2cFastRecord.vue'
import C2cEscrowAppeal from './C2cEscrowAppeal.vue'
const p = defineProps({
    order: { type: Object, required: true },
    uid: String,
    initialReview: String,
    submitAppeal: Function,
    appealBusy: Boolean
  }),
  emit = defineEmits(['changed'])
const cases = shallowRef([]),
  pages = ref([]),
  older = ref(''),
  selected = ref(''),
  detail = shallowRef(null),
  review = computed(() => detail.value?.review),
  orderState = computed(() => review.value?.orderState || p.order.state)
const busy = ref(false),
  ready = ref(false),
  filing = ref(false),
  error = ref(''),
  readError = ref(''),
  picture = ref(''),
  reason = ref(''),
  terms = ref(''),
  confirming = ref('')
const issues = computed(() =>
    afterSaleIssues(orderState.value, p.order.buyer === p.uid).filter(
      (key) => !cases.value.some((c) => c.phase === 'after_sale' && c.openedBy === p.uid && c.issue === key)
    )
  ),
  issue = ref('')
watch(
  issues,
  (choices) => {
    if (!choices.includes(issue.value)) issue.value = choices[0] || ''
  },
  { immediate: true }
)
const canFile = computed(
  () =>
    !pages.value.length &&
    (endedOrder(orderState.value) ||
      (orderState.value === 'pending' && p.order.deadline * 1000 <= Date.now()))
)
const disposition = { resolve_release: '放给买方', resolve_refund: '退回卖方', bond_only: '仅赔付保证金' }
let epoch = 0,
  requestId = 0,
  timer
async function read() {
  const v = ++requestId
  clearTimeout(timer)
  try {
    const before = pages.value[pages.value.length - 1]
    const list = await request(
      '/c2c/reviews?limit=20&order=' +
        encodeURIComponent(p.order.id) +
        (before ? '&before=' + encodeURIComponent(before) : '')
    )
    if (v !== requestId) return
    cases.value = list.items
    older.value = list.next || ''
    if (!cases.value.some((c) => c.seq === selected.value)) selected.value = list.items[0]?.seq || ''
    const seq = selected.value
    const next = seq ? await request('/c2c/reviews/' + seq) : null
    if (v !== requestId) return
    if (next && (next.review.order !== p.order.id || next.review.seq !== seq))
      throw Error('复核案件与订单不一致')
    detail.value = next
    readError.value = ''
    ready.value = true
  } catch (e) {
    if (v === requestId) readError.value = e.message
  } finally {
    if (v === requestId) timer = setTimeout(read, 4500)
  }
}
function turnPage(earlier) {
  if ((earlier && !older.value) || (!earlier && !pages.value.length)) return
  pages.value = earlier ? [...pages.value, older.value] : pages.value.slice(0, -1)
  older.value = ''
  cases.value = []
  if (selected.value) select('')
  else read()
}
function select(seq) {
  if (selected.value !== seq) {
    epoch++
    busy.value = false
    selected.value = seq
    detail.value = null
    picture.value = ''
    terms.value = ''
    confirming.value = ''
    filing.value = false
    error.value = ''
    readError.value = ''
    read()
  }
}
async function perform(fn) {
  if (busy.value) return
  const version = epoch
  busy.value = true
  error.value = ''
  try {
    await fn(() => version === epoch)
  } catch (e) {
    if (version === epoch) error.value = e.message
  } finally {
    if (version === epoch) busy.value = false
  }
}
function fileCase() {
  return perform(async (valid) => {
    const r = await command({
      kind: 'c2c_after_sale',
      id: p.order.id,
      issue: issue.value,
      reason: reason.value.trim()
    })
    if (!valid()) return
    selected.value = r.review
    filing.value = false
    reason.value = ''
    picture.value = ''
    await read()
    emit('changed')
  })
}
function act(kind, fields) {
  return perform(async (valid) => {
    await command({ kind, review: selected.value, ...fields })
    if (valid()) {
      terms.value = ''
      confirming.value = ''
      await read()
      emit('changed')
    }
  })
}
const bondConfirmation=ref('')
function acceptExcessBond() {
  const info=detail.value?.fiatRefund, b=info?.excessBond
  if (!b?.claim || b.accepted || info.active || detail.value.party!=='buyer') return
  if (bondConfirmation.value!==b.claim) { bondConfirmation.value=b.claim;return }
  bondConfirmation.value=''
  act('c2c_excess_bond_accept',{id:p.order.id,claim:b.claim,quantity:b.quantity,price:b.price,excess:info.excessDue,acceptUsdt:true})
}
const agreementSnapshot = computed(()=>JSON.stringify([review.value?.agreement?.id, detail.value?.fiatRefund?.check || null,detail.value?.shortfall?.check || null]))
function confirmAgreement() {
  const id = review.value.agreement.id
  const snapshot = agreementSnapshot.value
  if (confirming.value !== snapshot) {
    confirming.value = snapshot
    return
  }
  act('c2c_accept_agreement', { agreement: id, refundCheck:detail.value?.fiatRefund?.check || null, shortfallCheck:detail.value?.shortfall?.check || null })
}
function openRoom() {
  return perform(async (valid) => {
    const id =
      detail.value.ticket || (await command({ kind: 'c2c_review_room', review: selected.value })).ticket
    if (valid()) contact(id)
  })
}
function upload() {
  return perform(async (valid) => {
    const seq = selected.value,
      path = await chooseEvidence()
    if (!valid() || !path) return
    await uploadReceipt(seq, path)
    if (valid()) await read()
  })
}
function preview(im) {
  return perform(async (valid) => {
    const r = await request('/c2c/reviews/' + selected.value + '/evidence/' + im.id)
    if (valid() && r.id === im.id && r.mime === 'image/jpeg')
      picture.value = 'data:image/jpeg;base64,' + r.base64
  })
}
watch(
  [() => p.order.id, token],
  () => {
    epoch++
    requestId++
    clearTimeout(timer)
    cases.value = []
    detail.value = null
    picture.value = ''
    reason.value = ''
    terms.value = ''
    ready.value = false
    filing.value = false
    busy.value = false
    error.value = ''
    selected.value = p.initialReview || ''
    bondConfirmation.value=''
    readError.value = ''
    pages.value = []
    older.value = ''
    if (token.value) read()
  },
  { immediate: true }
)
onBeforeUnmount(() => {
  epoch++
  requestId++
  clearTimeout(timer)
})
</script>
<style scoped>
.case-panel,
.case-details {
  display: grid;
  gap: 10px;
}
.case-options {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
.case-options .on {
  background: #fff2be;
}
.case-panel textarea {
  width: 100%;
  font-size: 14px;
  max-height: 120px;
}
.case-img {
  width: 100%;
  max-width: 500px;
}
.proof-item {
  justify-self: start;
}
</style>
