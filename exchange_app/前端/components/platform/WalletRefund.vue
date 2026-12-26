<template>
  <view v-if="op || row" class="panel pad refund-panel">
    <view class="section-head">
      <text class="h3">{{ op ? '待核对退款' : preview ? '确认原单退款' : '原单退款' }}</text>
      <text v-if="!op" class="small muted">资金账户 · 免手续费</text>
    </view>
    <template v-if="op">
      <view class="refund-sum numeric">{{ op.terms.amount }} {{ op.terms.asset }}</view>
      <view class="line"
        ><text>原单号</text><text class="mono" selectable>{{ op.terms.original }}</text></view
      >
      <text class="small muted block"
        >上次未收到退款结果。核对时，已到账的退款会显示回执，未扣款的申请会关闭。核对不会扣款。</text
      >
      <button class="btn wide primary section-gap resolve-refund" :disabled="busy" @click="resolve">
        核对原退款
      </button>
    </template>
    <template v-else>
      <view v-if="preview" class="refund-sum numeric">{{ preview.terms.amount }} {{ row.asset }}</view>
      <view class="line"
        ><text>原付款人 UID</text><text class="mono" selectable>{{ row.sender }}</text></view
      >
      <view class="line"
        ><text>原单号</text><text class="mono" selectable>{{ row.id }}</text></view
      >
      <view class="line"
        ><text>原收款数量</text><text class="numeric">{{ row.amount }} {{ row.asset }}</text></view
      >
      <view class="line"
        ><text>此前已退</text><text class="numeric">{{ row.returned || '0' }} {{ row.asset }}</text></view
      >
      <template v-if="!preview">
        <view class="line"
          ><text>可退数量</text
          ><text class="strong numeric">{{ unreturned(row) }} {{ row.asset }}</text></view
        >
        <view class="form-row">
          <text class="label">本次退款</text>
          <view class="field">
            <input
              class="refund-amount"
              :disabled="busy"
              v-model="amount"
              type="digit"
              inputmode="decimal"
              maxlength="19"
              placeholder="输入退款数量"
            />
            <text class="strong">{{ row.asset }}</text>
            <button class="text-btn all-refund" :disabled="busy" @click="amount = unreturned(row)">
              全部
            </button>
          </view>
          <text v-if="amount && !terms" class="small down block"
            >请在可退范围内输入正数，最多 8 位小数。</text
          >
        </view>
        <text class="small muted block">只会退回原付款人的资金账户。请核对原单号和对方 UID。</text>
        <view class="pair">
          <button class="btn outline" :disabled="busy" @click="close">取消</button>
          <button class="btn primary preview-refund" :disabled="!terms || busy || frozen" @click="review">
            核对退款
          </button>
        </view>
      </template>
      <template v-else>
        <view class="line"
          ><text>本次后可退</text><text class="numeric">{{ preview.remaining }} {{ row.asset }}</text></view
        >
        <view class="line"
          ><text>资金账户可用</text><text class="numeric">{{ preview.available }} {{ row.asset }}</text></view
        >
        <OutboundHint :owner="owner" :asset="row.asset" />
        <text class="small block warning-text">确认后立即扣款并退回原付款人，无法自行撤回。</text>
        <text v-if="reason" class="small block down section-gap">{{ reason }}</text>
        <button v-if="!preview.sufficient" class="text-btn section-gap" @click="fund">划入资金账户</button>
        <template v-if="!reason">
          <view class="field section-gap">
            <input
              class="refund-code"
              v-model="code"
              :disabled="busy || !challenge"
              type="number"
              maxlength="8"
              placeholder="8 位邮箱验证码"
              autocomplete="one-time-code"
            />
            <button class="text-btn send-refund" :disabled="busy || resend > 0" @click="send">
              {{ resend > 0 ? resend + ' 秒' : challenge ? '重新发送' : '发送验证码' }}
            </button>
          </view>
          <text v-if="challenge" class="small muted block refund-mail">{{ delivery }}</text>
          <view v-if="challenge?.authenticatorRequired" class="field section-gap">
            <input
              v-model="otp"
              :disabled="busy"
              type="number"
              maxlength="6"
              placeholder="6 位验证器动态码"
            />
          </view>
        </template>
        <view class="pair">
          <button class="btn outline" :disabled="busy" @click="edit">修改</button>
          <button class="btn primary submit-refund" :disabled="!ready" @click="submit">确认退款</button>
        </view>
      </template>
    </template>
    <text v-if="error" role="alert" class="down block small section-gap refund-error">{{ error }}</text>
  </view>
</template>
<script setup>
import { ref, computed, onBeforeUnmount, onMounted } from 'vue'
import {
  livePage,
  newKey,
  platformApiOrigin,
  profile,
  request,
  token,
  when
} from '../../services/platform.js'
import { unreturned, validPayment } from '../../utils/walletPay.js'
import {
  refundRecovery,
  refundTerms,
  sameRefund,
  matchesRefund,
  validRefundPreview,
  validRefundChallenge
} from '../../utils/payRefund.js'
import OutboundHint from './OutboundHint.vue'
const props = defineProps({ owner: String, now: Number, frozen: Boolean })
const emit = defineEmits(['active', 'sync', 'posted', 'closed'])
const owner = props.owner,
  session = token.value,
  base = '/wallets/pay/refund/',
  slot = 'exchange.wallet.refund.v1.' + platformApiOrigin + '.' + owner
const op = ref(null),
  row = ref(null),
  amount = ref(''),
  preview = ref(null),
  challenge = ref(null),
  busy = ref(false)
const code = ref(''),
  otp = ref(''),
  error = ref('')
let alive = true,
  nonce = ''
const current = () => alive && token.value === session && profile.value?.user?.id === owner
const terms = computed(() => refundTerms(row.value, owner, amount.value))
const resend = computed(() => Math.max(0, (challenge.value?.resendAt || 0) - props.now))
const reason = computed(() => {
  if (props.frozen) return '账户资金已冻结'
  if (preview.value?.whitelist) return '已启用提币白名单，站内退款受限'
  if (preview.value?.holdUntil > props.now) return '资金保护期至 ' + when(preview.value.holdUntil)
  if (!preview.value?.sufficient) return '资金账户可用余额不足'
  return ''
})
const delivery = computed(() => {
  const c = challenge.value
  if (!c) return ''
  if (c.expires <= props.now) return '验证码已过期，请重新发送'
  return c.delivery === 'local-mailbox'
    ? '开发信箱 · 文件名以 ' + c.challenge.slice(0, 8) + ' 开头'
    : '验证邮件已发送至 ' + c.email
})
const ready = computed(
  () =>
    !busy.value &&
    !op.value &&
    !reason.value &&
    challenge.value?.expires > props.now &&
    /^\d{8}$/.test(code.value) &&
    (!challenge.value.authenticatorRequired || /^\d{6}$/.test(otp.value))
)
async function run(action) {
  if (!current() || busy.value) return
  busy.value = true
  error.value = ''
  try {
    await action()
  } catch (e) {
    if (current()) error.value = e.message || '服务暂不可用，请稍后重试'
  } finally {
    busy.value = false
  }
}
function saved() {
  const v = uni.getStorageSync(slot)
  return v?.owner === owner ? refundRecovery(owner, v.terms, v.nonce) : null
}
function edit() {
  preview.value = null
  challenge.value = null
  nonce = ''
  code.value = ''
  otp.value = ''
  error.value = ''
}
function open(r) {
  if (
    !current() ||
    busy.value ||
    !validPayment(r, owner) ||
    r.state !== 'received' ||
    r.refund ||
    unreturned(r) === '0'
  )
    return
  edit()
  row.value = r
  amount.value = ''
  op.value = saved()
  emit('active', true)
}
defineExpose({ open })
function close() {
  edit()
  row.value = null
  amount.value = ''
  emit('active', false)
}
function fund() {
  const asset = row.value.asset
  close()
  livePage('funds', { mode: 'transfer', from: 'spot', to: 'funding', asset })
}
function review() {
  if (!terms.value || props.frozen) return
  run(async () => {
    const q = terms.value
    const data = await request(base + 'preview', 'POST', { original: q.original, amount: q.amount })
    if (!current()) return
    if (!validRefundPreview(data, q)) throw Error('原单或已退金额有变化，请取消并刷新收付记录')
    emit('sync', data.serverNow)
    nonce = newKey()
    preview.value = data
  })
}
function send() {
  if (reason.value || resend.value) return
  run(async () => {
    const q = preview.value.terms
    const data = await request(base + 'challenge', 'POST', q, nonce)
    if (!current()) return
    if (data.item) return finish(data.item, q)
    if (!validRefundChallenge(data, q)) throw Error('验证信息与本次退款不符')
    emit('sync', data.serverNow)
    challenge.value = data
    code.value = ''
    otp.value = ''
  })
}
function clear() {
  if (op.value && saved()?.nonce === op.value.nonce) uni.removeStorageSync(slot)
  op.value = null
}
function finish(item, q) {
  if (!current()) return
  if (!matchesRefund(item, q)) throw Error('回执与原单不符，请核对原退款')
  clear()
  close()
  emit('posted', item)
}
function submit() {
  if (!ready.value) return
  run(async () => {
    const q = preview.value.terms
    const next = refundRecovery(owner, q, nonce)
    if (!next || !sameRefund(terms.value, q) || !validRefundChallenge(challenge.value, q))
      throw Error('请重新核对退款')
    const prior = saved()
    if (prior) {
      op.value = prior
      edit()
      throw Error('请先核对上一笔退款')
    }
    uni.setStorageSync(slot, next)
    const stored = saved()
    if (!stored || stored.nonce !== nonce || !sameRefund(stored.terms, q))
      throw Error('未能保存核对信息，退款尚未提交')
    op.value = stored
    try {
      const item = await request(
        base + 'confirm',
        'POST',
        { terms: q, challenge: challenge.value.challenge, code: code.value, authenticatorCode: otp.value },
        nonce
      )
      finish(item, q)
    } catch (e) {
      if (current() && [400, 403, 409, 422, 428, 429].includes(e.status)) clear()
      throw e
    } finally {
      code.value = ''
      otp.value = ''
    }
  })
}
function resolve() {
  run(async () => {
    const v = op.value
    const data = await request(base + 'resolve', 'POST', v.terms, v.nonce)
    if (!current()) return
    if (data.owner !== owner) throw Error('退款账户已变化')
    if (data.closed === false && data.item) return finish(data.item, v.terms)
    if (data.closed !== true || data.item !== null) throw Error('暂未取得核对结果')
    clear()
    close()
    emit('closed', v.terms.original)
  })
}
onMounted(() => {
  op.value = saved()
  if (op.value) emit('active', true)
})
onBeforeUnmount(() => {
  alive = false
})
</script>
<style scoped>
.refund-panel {
  min-width: 0;
  overflow-wrap: anywhere;
}
.refund-sum {
  font-size: 23px;
  font-weight: 650;
  line-height: 1.35;
  margin: 5px 0 12px;
}
.line {
  display: flex;
  gap: 10px;
  justify-content: space-between;
  align-items: center;
  margin: 11px 0;
  font-size: 13px;
}
.line > :first-child {
  flex-shrink: 0;
  color: #707a8a;
}
.line > :last-child {
  text-align: right;
  min-width: 0;
  overflow-wrap: anywhere;
}
.mono {
  font:
    12px/1.45 ui-monospace,
    monospace;
  word-break: normal;
  text-wrap: balance;
}
.pair {
  display: grid;
  grid-template-columns: minmax(0, 2fr) minmax(0, 3fr);
  gap: 8px;
  margin-top: 16px;
}
.pair .btn {
  min-height: 42px;
  padding: 0 5px;
}
.refund-mail {
  margin-top: 7px;
}
.field input {
  min-width: 0;
  flex: 1;
}
@media (max-width: 360px) {
  .mono {
    font-size: 11px;
  }
  .refund-sum {
    font-size: 20px;
  }
  .line {
    font-size: 12px;
  }
}
</style>
