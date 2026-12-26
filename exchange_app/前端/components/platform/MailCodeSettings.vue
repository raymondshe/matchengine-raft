<template>
  <view class="panel pad mail-code-panel">
    <view class="section-head"><text class="h2">邮件防钓鱼码</text><button class="text-btn" @click="$emit('close')">返回</button></view>
    <text class="small muted">启用后，请在平台邮件首行核对你设置的字符。提币和放币时仍须核对金额和收款信息。</text>
    <view class="list-row"><text>当前状态</text><text>{{ status.enabled ? '已启用' : '未设置' }}</text></view>
    <text class="label">{{ status.enabled ? '新的防钓鱼码' : '设置防钓鱼码' }}</text>
    <view class="field">
      <input v-model="candidate" class="mail-code-value" :disabled="busy || !!proof" type="text" maxlength="8"
        autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="输入自己能辨认的字符" />
      <button v-if="proof" class="text-btn" :disabled="busy" @click="edit">修改</button>
    </view>
    <text class="tiny muted">{{ mailCodeRules }}</text>
    <text class="label">绑定邮箱 · {{ email }}</text>
    <view class="field">
      <input v-model="emailCode" class="mail-code-otp" type="text" inputmode="numeric" maxlength="8" autocomplete="one-time-code" placeholder="8 位邮箱验证码" />
      <button class="text-btn mail-code-send" :disabled="busy || !validMailCode(candidate) || wait > 0" @click="send">
        {{ wait > 0 ? wait + ' 秒' : proof ? '重新发送' : '发送验证码' }}
      </button>
    </view>
    <template v-if="proof?.authenticatorRequired">
      <text class="label">验证器动态码</text>
      <view class="field"><input v-model="otp" class="mail-code-factor" type="text" inputmode="numeric" maxlength="6" placeholder="6 位动态码" /></view>
    </template>
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
    <button class="btn primary wide mail-code-confirm" :disabled="busy || !canSubmit" @click="confirm">
      {{ busy ? '正在处理…' : status.enabled ? '确认更换' : '确认启用' }}
    </button>
  </view>
</template>
<script setup>
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { beginMailCode, finishMailCode, mailCodeReceipt, mailCodeRules, validMailCode } from '../../../shared/security/mail-code.js'
import { request, token, pendingCommand, rememberCommand, forgetCommand } from '../../services/platform.js'

const props = defineProps({ owner: String, email: String, status: Object })
const emit = defineEmits(['close','changed'])
const candidate = ref(''), emailCode = ref(''), otp = ref(''), proof = ref(null)
const busy = ref(false), error = ref(''), clock = ref(0)
const record = { kind:'email_identity' }
let offset = 0, epoch = 0, operation, timer
const wait = computed(() => Math.max(0,(proof.value?.resendAt || 0) - clock.value))
const canSubmit = computed(() => proof.value && clock.value < proof.value.expires &&
  /^[0-9]{8}$/.test(emailCode.value) && (!proof.value.authenticatorRequired || /^[0-9]{6}$/.test(otp.value)))
function tick() { clock.value = Math.floor((Date.now() + offset) / 1000) }
function edit() { proof.value = null; emailCode.value = ''; otp.value = ''; error.value = '' }
function erase() { epoch++; edit(); candidate.value = ''; operation = null; busy.value = false }
function done(receipt) {
  if (operation) forgetCommand(operation.key,operation.nonce)
  erase()
  emit('changed',receipt.mailCode)
}
async function run(action) {
  if (busy.value) return
  const v = epoch
  busy.value = true
  error.value = ''
  try { await action(() => v === epoch) }
  catch (e) { if (v === epoch) error.value = e.message }
  finally { if (v === epoch) busy.value = false }
}
const terms = () => ({ revision: props.status.revision, newCode: candidate.value })
function send() {
  return run(async current => {
    operation = rememberCommand(record)
    const r = await beginMailCode(request, props.owner, terms(), operation.nonce)
    if (!current()) return
    if (r.item) { done(r.item); return }
    proof.value = r
    offset = r.serverNow * 1000 - Date.now()
    tick()
    emailCode.value = otp.value = ''
  })
}
function confirm() {
  return run(async current => {
    const receipt = await finishMailCode(request, props.owner, terms(), operation.nonce, proof.value, emailCode.value, otp.value)
    if (current()) done(receipt)
  })
}
watch([() => props.owner,token],erase,{flush:'sync'})
onMounted(() => {
  timer = setInterval(tick,1000)
  operation = pendingCommand(record)
  if (operation) void run(async current => {
    const r = await mailCodeReceipt(request,props.owner,operation.nonce)
    if (current() && r) done(r)
  })
})
onUnmounted(() => { clearInterval(timer); erase() })
</script>
<style scoped>
.mail-code-panel{display:grid;gap:9px}.mail-code-panel .label{margin:3px 0 0}
.mail-code-panel .field input{min-width:0;flex:1}.mail-code-panel .field .text-btn{white-space:nowrap}
</style>
