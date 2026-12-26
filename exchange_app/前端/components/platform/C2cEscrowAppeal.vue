<template>
  <view class="appeal-progress">
    <view class="row-between"
      ><text class="strong">托管申诉 #{{ review.seq }}</text
      ><text class="badge">{{ reviewProgress(review) }}</text></view
    >
    <text
      >{{ reviewIssues[review.issue]
      }}<template v-if="review.openedBy && review.issue !== 'account_review'">
        · {{ applicant ? '我发起的申诉' : '对方发起的申诉' }}</template
      ></text
    >
    <text v-if="active" class="muted small">{{ review.quantity }} USDT 继续托管，等待订单结算。</text>
    <text v-if="appeal.replyDueMs" class="small">回复截止 {{ stamp(appeal.replyDueMs) }}</text>
    <text v-if="active && appeal.stage === 'reply'" class="reply-clock">
      {{
        clock < appeal.replyDueMs
          ? '剩余 ' + remainingReply(appeal.replyDueMs, clock)
          : '回复期已到，转客服核验'
      }}
    </text>
    <text v-if="appeal.response" class="small"
      >{{ appeal.response === 'agreed' ? '交易对方回复已达成一致' : '交易对方回复协商失败' }} ·
      {{ stamp(appeal.repliedMs) }}</text
    >
    <text v-if="appeal.handoff" class="small"
      >{{ handoffNames[appeal.handoff] }} · {{ stamp(appeal.handoffMs) }}</text
    >
    <text v-if="appeal.withdrawnMs && applicant" class="small"
      >可再次申诉时间 {{ stamp(appeal.reopenAtMs) }}</text
    >
    <text v-if="notice" class="small muted">最近的申诉邮件 · {{ noticeStatus(notice) }}</text>
    <template v-if="active && !review.restricted && ['buyer', 'seller'].includes(detail.party)">
      <view v-if="confirming" class="approval">
        <text class="strong">{{ labels[confirming] }}</text>
        <text class="small">{{ explanation }}</text>
        <view class="actions">
          <button class="chip" :disabled="busy" @click="confirming = ''">返回</button>
          <button class="btn primary confirm-appeal" :disabled="busy" @click="confirm">
            确认{{ labels[confirming] }}
          </button>
        </view>
      </view>
      <view v-else class="actions">
        <template v-if="!applicant && appeal.stage === 'reply' && clock < appeal.replyDueMs">
          <button class="btn outline" :disabled="busy" @click="confirming = 'agreed'">已达成一致</button>
          <button class="chip" :disabled="busy" @click="confirming = 'failed'">协商失败</button>
        </template>
        <button
          v-if="detail.canWithdraw"
          class="chip withdraw-appeal"
          :disabled="busy"
          @click="confirming = 'withdraw'"
        >
          撤回本次申诉
        </button>
        <button
          v-if="
            appeal.stage === 'agreement' ||
            (applicant && appeal.stage === 'reply' && clock < appeal.replyDueMs)
          "
          class="chip"
          :disabled="busy"
          @click="confirming = 'escalate'"
        >
          请求客服介入
        </button>
      </view>
      <text
        v-if="applicant && review.originState === 'pending' && clock >= review.orderDeadline * 1000"
        class="small muted"
        >原付款期限已过，托管款由客服继续核对。</text
      >
    </template>
    <slot />
    <text v-if="error" class="down small" role="alert">{{ error }}</text>
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import { chartDate } from '../../utils/chart.js'
import {
  reviewProgress,
  reviewIssues,
  handoffNames,
  remainingReply,
  appealBody,
  noticeStatus
} from '../../utils/c2cReview.js'
const p = defineProps({ detail: Object, uid: String, busy: Boolean, submit: Function })
const emit = defineEmits(['changed'])
const review = computed(() => p.detail.review),
  appeal = computed(() => review.value.appeal),
  active = computed(() => review.value.state === 'open'),
  applicant = computed(() => review.value.openedBy === p.uid)
const notice = computed(() => p.detail.notices?.[p.detail.notices.length - 1])
const local = ref(Date.now()),
  received = ref(local.value)
const clock = computed(() => p.detail.serverTime + Math.max(0, local.value - received.value))
const confirming = ref(''),
  error = ref('')
const labels = { agreed: '已达成一致', failed: '协商失败', withdraw: '撤回申诉', escalate: '请求客服介入' }
const explanation = computed(
  () =>
    ({
      agreed: '将通知发起人核对协商结果。订单 USDT 仍在托管。',
      failed: '双方回复会进入本案记录，并转客服继续核验付款与托管款。',
      withdraw:
        review.value.originState === 'paid'
          ? '订单将恢复待放币。卖方仍须核实到账并重新通过邮箱验证。本人 5 分钟后可再次申诉。'
          : '订单将恢复待付款，沿用原截止时间。本人 5 分钟后可再次申诉。',
      escalate: '客服可以接待双方并核对本案凭证。'
    })[confirming.value]
)
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss') + ' 北京时间'
let timer
watch(
  () => p.detail.serverTime,
  () => {
    received.value = local.value = Date.now()
  },
  { immediate: true }
)
watch(
  [
    () => p.uid,
    () => review.value.seq,
    () => review.value.state,
    () => appeal.value.stage,
    () => review.value.restricted,
    () => p.detail.shortfall?.check?.revision,
    () => p.detail.canWithdraw
  ],
  () => {
    confirming.value = ''
    error.value = ''
  }
)
watch(
  () => active.value && appeal.value.stage === 'reply',
  (running) => {
    clearInterval(timer)
    if (running)
      timer = setInterval(() => {
        local.value = Date.now()
      }, 500)
  },
  { immediate: true }
)
onScopeDispose(() => clearInterval(timer))
async function confirm() {
  if (p.busy || !confirming.value) return
  try {
    const body = appealBody(review.value, confirming.value, p.uid)
    if (confirming.value === 'withdraw' && p.detail.shortfall?.check) body.shortfallCheck = p.detail.shortfall.check
    const result = await p.submit(body)
    if (result) {
      confirming.value = ''
      emit('changed')
    }
  } catch (e) {
    error.value = e.message
  }
}
</script>
<style scoped>
.appeal-progress,
.approval {
  display: grid;
  gap: 8px;
}
.appeal-progress {
  padding: 12px 0;
  border-top: 1px solid #e7ebee;
  border-bottom: 1px solid #e7ebee;
}
.approval {
  padding: 10px;
  background: #f6f8f9;
  border-radius: 6px;
}
.reply-clock {
  color: #76571c;
  font-variant-numeric: tabular-nums;
  font-weight: 600;
}
</style>
