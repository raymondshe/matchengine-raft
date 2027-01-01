<template>
  <view class="release-verification">
    <text class="h3 block">放币 {{ order.quantity }} USDT</text>
    <view class="list-row"
      ><text class="muted">应核实到账</text><text class="strong">¥ {{ num(order.fiat) }}</text></view
    >
    <view class="list-row"
      ><text class="muted">收款通道</text><text>{{ order.method }}</text></view
    >
    <text class="tiny muted block" selectable>订单 {{ order.id }}</text>
    <text v-if="order.payinfo" class="small block" selectable>本单收款资料 · {{ order.payinfo }}</text>
    <button :class="['receipt-check', { checked }]" :aria-pressed="checked" @click="checked = !checked">
      <text class="checkmark">{{ checked ? '✓' : '○' }}</text
      >已在收款账户核实足额到账
    </button>
    <view class="form-row">
      <text class="label">放币邮箱验证码</text>
      <view class="field"
        ><input v-model="code" type="number" maxlength="8" placeholder="8 位验证码" />
        <button
          class="text-btn send-release-code"
          :disabled="blocked || !checked || waiting > 0"
          @click="send"
        >
          {{ waiting > 0 ? waiting + ' 秒后重发' : challenge ? '重新发送' : '发送验证码' }}
        </button></view
      >
      <view v-if="challenge?.authenticatorRequired" class="form-row"><text class="label">验证器动态码</text><view class="field"><input class="authenticator-code" v-model="otp" type="text" inputmode="numeric" maxlength="6" placeholder="6 位动态码" /></view></view>
      <text v-if="challenge" class="tiny muted block"
        >{{ challenge.email }} · 仅用于本单和当前登录设备</text
      >
      <text v-if="challenge?.shortfall" class="small block">本次放币绑定案件 #{{challenge.shortfall.review}} 第 {{challenge.shortfall.revision}} 版 · 首次实收 ¥{{challenge.shortfall.original}} + 补款到账 ¥{{challenge.shortfall.supplement}}</text>
      <text v-if="challenge?.incomingRevision" class="small block bound-incoming">本次放币绑定到账记录第 {{ challenge.incomingRevision }} 版 · 流水尾号 {{ challenge.incomingTail }}</text>
      <button v-if="challenge?.overpayment" class="receipt-check excess-release" :class="{checked:excessChecked}" :aria-pressed="excessChecked" @click="excessChecked=!excessChecked">
        <text class="checkmark">{{ excessChecked ? '✓' : '○' }}</text>实收 ¥{{ challenge.actual }}，多付 ¥{{ challenge.overpayment.excess }}。确认放行 {{ order.quantity }} USDT 并核对差额退款。
      </button>
      <text v-if="challenge && localMailbox" class="tiny muted block">请在后端电脑的开发信箱查看验证码。</text>
    </view>
    <text v-if="issue || error" class="small down block" role="alert">{{ issue || error }}</text>
    <button class="btn primary wide section-gap" :disabled="blocked || !checked || !valid" @click="confirm">
      验证并放币
    </button>
  </view>
</template>
<script setup>
import { validAuthenticatorCode } from '../../../shared/security/authenticator.js'

import { computed, ref, shallowRef, watch, onMounted, onScopeDispose } from 'vue'
import { token, request } from '../../services/platform.js'
import {validReleaseAmounts} from '../../utils/c2cShortfall.js'
import {excessTerms} from '../../utils/c2cIncoming.js'
import { num } from '../../utils/format.js'
const otp=ref('')
const p = defineProps({
  order: Object,
  owner: String,
  prepare: Function,
  reconcile: Function,
  busy: Boolean,
  error: String
})
const emit = defineEmits(['verify'])
const checked = ref(false),
  excessChecked = ref(false),
  code = ref(''),
  challenge = shallowRef(null),
  localMailbox = ref(false),
  issue = ref(''),
  sending = ref(false),
  at = ref(Date.now())
const blocked = computed(() => sending.value || p.busy)
const waiting = computed(() => Math.max(0, (challenge.value?.resendAt || 0) - Math.floor(at.value / 1000)))
const valid = computed(
  () => (!challenge.value?.authenticatorRequired || validAuthenticatorCode(otp.value)) && challenge.value && (!challenge.value.overpayment || excessChecked.value) && challenge.value.expires * 1000 > at.value && /^\d{8}$/.test(String(code.value))
)
let version = 0,
  timer
onMounted(async () => {
  const mail = await request('/auth/mail').catch(() => null)
  localMailbox.value = mail?.delivery === 'local-mailbox'
})
watch(
  [() => p.order.id, () => p.owner, token],
  () => {
    version++
    checked.value = false
    excessChecked.value = false
    code.value = '';otp.value=''
    challenge.value = null
    issue.value = ''
    sending.value = false
    clearInterval(timer)
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  version++
  clearInterval(timer)
})
async function send() {
  if (blocked.value || !checked.value || waiting.value) return
  const v = version
  try {
    sending.value = true
    issue.value = ''
    const op = p.prepare({ kind: 'p2p_step', id: p.order.id, step: 'release', reason: '' })
    if (op.legacyKey) {
      const state = await p.reconcile(op)
      if (v !== version || state !== 'missing') return
    }
    const r = await request('/c2c/releases/challenge', 'POST', { order: p.order.id }, op.nonce)
    if (v !== version) return
    if (
      r.order !== p.order.id ||
      r.quantity !== p.order.quantity ||
      r.fiat !== p.order.fiat ||
      r.method !== p.order.method ||
      !validReleaseAmounts(r.shortfall,p.order) ||
      !r.challenge
    )
      throw Error('放币验证与当前订单不一致')
    if (r.overpayment) {
      const receipt = await request('/c2c/orders/' + encodeURIComponent(p.order.id))
      if (v !== version) return
      const incoming = receipt.incoming?.active, terms = excessTerms(receipt.fiat,incoming?.amount)
      if (receipt.id !== r.order || incoming?.revision !== r.incomingRevision || !terms ||
        terms.orderFiat !== r.overpayment.orderFiat || terms.excess !== r.overpayment.excess)
        throw Error('多付款金额或到账版本已变更，请刷新本单回执')
      r.actual=incoming.amount
    }
    excessChecked.value=false
    const receivedAt = Date.now()
    const serverAt = Number.isSafeInteger(r.serverNow) ? r.serverNow * 1000 : receivedAt
    challenge.value = r
    at.value = serverAt
    code.value = '';otp.value=''
    clearInterval(timer)
    timer = setInterval(() => {
      at.value = serverAt + Math.max(0, Date.now() - receivedAt)
    }, 1000)
  } catch (e) {
    if (v === version) issue.value = e.message
  } finally {
    if (v === version) sending.value = false
  }
}
function confirm() {
  if (!checked.value || !valid.value || blocked.value) return
  emit('verify', { challenge: challenge.value.challenge, code: String(code.value), ...(challenge.value.authenticatorRequired ? {authenticatorCode:otp.value} : {}), ...(challenge.value.overpayment ? {overpayment:challenge.value.overpayment} : {}) })
  code.value = '';otp.value=''
}
</script>
<style scoped>
.release-verification .receipt-check {
  display: flex;
  align-items: center;
  gap: 8px;
  text-align: left;
  margin: 14px 0;
  font-size: 14px;
  line-height: 1.5;
}
.receipt-check .checkmark {
  color: #69717e;
  border: 1px solid #bdc3cc;
  border-radius: 5px;
  width: 20px;
  height: 20px;
  text-align: center;
}
.receipt-check.checked .checkmark {
  background: #15191e;
  color: white;
  border-color: #15191e;
}
.release-verification .field input {
  min-width: 0;
  flex: 1;
}
.send-release-code {
  flex: none;
}
.release-verification .down {
  margin-top: 8px;
}
</style>
