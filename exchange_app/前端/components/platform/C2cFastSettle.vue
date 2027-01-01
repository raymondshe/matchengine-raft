<template>
  <view class="fast-form">
    <view class="row-between"
      ><text class="h3">{{ label }}</text
      ><text class="small muted">广告方保障</text></view
    >
    <text class="small">{{
      action === 'fast_release'
        ? '已付款且卖方未回应，可申请将本单托管币划入你的资金账户。'
        : '买方标记付款后未回应，请先核对收款账户。快速取消后，本单托管币将退回你的资金账户。'
    }}</text>
    <view class="row-between"
      ><text>本单占用保证金</text><text class="strong numeric">{{ offer.terms.quantity }} USDT</text></view
    >
    <view class="row-between small muted"
      ><text>当前已占用 ／ 保障上限</text><text>{{ offer.held }} ／ {{ offer.cap }} USDT</text></view
    >
    <text class="tiny muted"
      >最多使用实缴保证金的 80%。每单保障 72 小时。期间受理的售后争议将继续占用保证金，直至复核结束。</text
    >
    <template v-if="!offer.available">
      <text class="small muted">{{ offer.reason }}</text>
      <template v-if="funding">
        <text class="small">本单还需补足 {{ funding.quantity }} USDT 的履约保证金。</text>
        <BondFundingOptions :owner="owner" :quantity="funding.quantity" />
        <text v-if="fundingApproval" class="small"
          >将从资金账户转入 {{ funding.quantity }} USDT，追加后实缴
          {{ fundedTotal }} USDT。剩余保证金须在退出 U 商后退回。</text
        >
        <button class="btn outline" :disabled="busy" @click="fundOrder">
          {{ fundingApproval ? '确认从资金账户补足' : '核对本单补款' }}
        </button>
      </template>
    </template>
    <template v-else>
      <template v-if="action === 'fast_release'">
        <text class="small strong">选择本单付款凭证</text>
        <view class="choices">
          <button
            v-for="(e, i) in evidence"
            :key="e.id"
            :class="['chip', { on: photo === e.id }]"
            :aria-pressed="photo === e.id"
            @click="photo = e.id"
          >
            凭证 {{ i + 1 }}
          </button>
          <button v-if="evidence.length < 6" class="chip" :disabled="busy" @click="$emit('upload')">
            上传付款凭证
          </button>
        </view>
      </template>
      <button class="consent" :aria-pressed="checked" :disabled="busy" @click="checked = !checked">
        {{ checked ? '☑' : '☐' }}
        {{
          action === 'fast_release'
            ? '确认已付款，同意向本单卖方出示所选凭证并占用等额保证金'
            : '确认收款账户未收到本单款项，同意占用等额保证金'
        }}
      </button>
      <view v-if="challenge?.authenticatorRequired" class="form-row"><text class="label">验证器动态码</text><view class="field"><input class="authenticator-code" v-model="otp" type="text" inputmode="numeric" maxlength="6" placeholder="6 位动态码" /></view></view>
      <view class="field"
        ><input v-model="code" type="number" maxlength="8" placeholder="8 位邮箱验证码" />
        <button class="text-btn" :disabled="busy || !body || wait > 0" @click="send">
          {{ wait > 0 ? wait + ' 秒后重发' : '发送保障验证码' }}
        </button>
      </view>
      <text v-if="challenge" class="tiny muted">{{ challenge.email }} · 仅用于本单和当前设备</text>
      <button class="btn primary" :disabled="busy || !body || !canConfirm" @click="confirm">
        验证并{{ label }}
      </button>
    </template>
    <view v-if="pending" class="choices">
      <button class="text-btn" :disabled="busy" @click="check(false)">查询这次提交</button>
      <button v-if="pending.phase !== 'sending'" class="text-btn" :disabled="busy" @click="check(true)">
        结束未提交操作
      </button>
    </view>
    <text v-if="error || ops.error.value" role="alert" class="down small">{{
      error || ops.error.value
    }}</text>
  </view>
</template>
<script setup>
import { validAuthenticatorCode } from '../../../shared/security/authenticator.js'

import { computed, ref, shallowRef, inject, watch, onScopeDispose } from 'vue'
import Decimal from 'decimal.js'
import BondFundingOptions from './BondFundingOptions.vue'
import { request, token, command, refresh } from '../../services/platform.js'
import { orderOperationsKey } from '../../services/platformC2cOperations.js'
import { fastActions, fastApproval, orderTopup } from '../../utils/c2cFast.js'
const otp=ref('')
const p = defineProps({ offer: Object, evidence: Array, owner: String })
const emit = defineEmits(['changed', 'upload'])
const ops = inject(orderOperationsKey),
  action = computed(() => p.offer.terms.action),
  label = computed(() => fastActions[action.value])
const code = ref(''),
  checked = ref(false),
  photo = ref(''),
  challenge = shallowRef(null),
  error = ref(''),
  sending = ref(false),
  now = ref(0)
const funding = computed(() => orderTopup(p.offer, p.owner)),
  fundingApproval = ref(''),
  fundingBusy = ref(false)
const fundedTotal = computed(() =>
  funding.value ? new Decimal(funding.value.expectedPosted).plus(funding.value.quantity).toFixed() : ''
)
const busy = computed(() => sending.value || fundingBusy.value || ops.busy.value)
const pending = computed(() =>
  ops.entries.value.find((e) => e.action === action.value && e.target === p.offer.terms.order)
)
const body = computed(() => {
  const t = p.offer.terms
  if (
    !checked.value ||
    !p.offer.available ||
    t.merchant !== p.owner ||
    (action.value === 'fast_release' && !p.evidence.some((e) => e.id === photo.value))
  )
    return null
  const b = {
    kind: 'c2c_fast_settle',
    id: t.order,
    terms: t,
    confirmed: true,
    ...(action.value === 'fast_release' ? { evidence: photo.value, shareProof: true } : {})
  }
  try {
    fastApproval(b)
    return b
  } catch {
    return null
  }
})
const wait = computed(() => Math.max(0, (challenge.value?.resendAt || 0) - now.value))
const canConfirm = computed(
  () => (!challenge.value?.authenticatorRequired || validAuthenticatorCode(otp.value)) && !!challenge.value && challenge.value.expires > now.value && /^\d{8}$/.test(String(code.value))
)
let version = 0,
  timer
watch(
  () => JSON.stringify(funding.value),
  () => {
    fundingApproval.value = ''
  },
  { flush: 'sync' }
)
async function fundOrder() {
  const intent = funding.value
  if (!intent || busy.value) return
  const snapshot = JSON.stringify(intent)
  if (fundingApproval.value !== snapshot) {
    fundingApproval.value = snapshot
    return
  }
  const v = version,
    after = fundedTotal.value
  fundingBusy.value = true
  error.value = ''
  try {
    const r = await command(intent)
    if (v !== version) return
    if (
      r.order !== intent.forOrder.order ||
      r.quantity !== intent.quantity ||
      r.posted !== after ||
      !r.reference
    )
      throw Error('补款回执与本单不符，请核对资金流水')
    fundingApproval.value = ''
    emit('changed')
    await refresh()
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    fundingBusy.value = false
  }
}
function clear() {
  version++
  clearInterval(timer)
  challenge.value = null
  code.value = '';otp.value=''
  error.value = ''
  sending.value = false
}
watch(
  [() => p.owner, token, () => JSON.stringify(p.offer.terms), () => p.offer.available],
  () => {
    clear()
    photo.value = ''
    checked.value = false
  },
  { flush: 'sync' }
)
watch([photo, checked], clear, { flush: 'sync' })
onScopeDispose(clear)
async function send() {
  const b = body.value,
    v = version
  if (!b || busy.value || wait.value) return
  sending.value = true
  error.value = ''
  try {
    const op = ops.prepare(b)
    if (op.phase === 'sending') throw Error('请先查询这次提交的回执')
    const r = await request('/c2c/fast/challenge', 'POST', b, op.nonce)
    if (v !== version) return
    if (
      !r.challenge ||
      !Number.isSafeInteger(r.serverNow) ||
      JSON.stringify(r.terms) !== JSON.stringify(b.terms) ||
      r.evidence !== (b.evidence || null)
    )
      throw Error('验证码与所选订单或凭证不一致')
    const at = Date.now()
    challenge.value = r
    now.value = r.serverNow
    code.value = '';otp.value=''
    clearInterval(timer)
    timer = setInterval(() => {
      now.value = r.serverNow + Math.floor(Math.max(0, Date.now() - at) / 1000)
    }, 1000)
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    if (v === version) sending.value = false
  }
}
async function confirm() {
  if (!body.value || busy.value || !canConfirm.value) return
  const proof = { challenge: challenge.value.challenge, code: String(code.value), ...(challenge.value.authenticatorRequired ? {authenticatorCode:otp.value} : {}) }
  code.value = '';otp.value=''
  if (await ops.submit(body.value, proof)) {
    clear()
    emit('changed')
  }
}
async function check(end) {
  const row = pending.value
  if (!row || busy.value) return
  const state = await ops.check(row, end)
  if (state === 'abandoned' || state === 'posted') {
    clear()
    emit('changed')
  }
}
</script>
<style scoped>
.fast-form {
  display: grid;
  gap: 9px;
  border: 1px solid var(--line);
  border-radius: 10px;
  padding: 12px;
  background: #fff;
}
.fast-form .field input {
  min-width: 0;
  flex: 1;
}
.choices {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
.choices .on {
  background: #fff0ad;
}
.consent {
  font-size: 13px;
  line-height: 1.5;
  text-align: left;
  padding: 8px 0;
}
.text-btn {
  flex: none;
}
</style>
