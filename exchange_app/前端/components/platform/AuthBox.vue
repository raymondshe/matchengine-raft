<template>
  <view v-if="sessionRestoring" class="panel pad muted">正在恢复本机登录状态…</view>
  <view v-else-if="installationAccess !== 'ready'" class="panel pad" role="status">
    <text v-if="installationAccess === 'checking'" class="small muted">正在核对登录连接…</text>
    <template v-else-if="installationAccess === 'upgrade'">
      <text class="h3 block">此服务要求设备签名</text>
      <text class="small block">请通过 HTTPS 打开平台或使用新版 App。使用原密码和绑定邮箱即可验证当前设备。</text>
    </template>
    <template v-else>
      <text class="small block">无法连接平台以核对登录方式。</text>
      <button class="text-btn" @click="identifyServer">重新连接</button>
    </template>
  </view>
  <view v-else class="panel pad auth-panel">
    <view v-if="androidHardwareProblem" class="section-gap">
      <text class="small warning-text block">此设备已启用硬件签名。请解锁手机后重试。若本机密钥已丢失，可使用密码和邮箱重新绑定。</text>
      <button class="text-btn" @click="recoverAndroid">重新绑定本机设备</button>
    </view>
    <ProtectionChat v-if="helpGrant" :grant="helpGrant" @leave="helpGrant=null;switchMode('login')" />
    <template v-else-if="completed || protectionNotice">
      <AccountProtectionReceipt :receipt="completed || protectionNotice" />
      <button v-if="(completed || protectionNotice).action==='disable'" class="text-btn section-gap" @click="enterHelp">联系停用专属客服</button>
      <button class="btn primary wide section-gap" @click="dismissReceipt">返回登录</button>
    </template>
    <template v-else>
    <view class="section-head"
      ><view
        ><text class="h2">{{ titles[mode] }}</text
        ><text class="screen-note">{{ hints[mode] }}</text></view
      ><Icon name="shield" :size="23"
    /></view>
    <view v-if="mode === 'migrate'" class="form-row"
      ><text class="label">原账号</text
      ><view class="field"
        ><input v-model="legacy" maxlength="48" placeholder="原登录账号或初始工作台账号" /></view
    ></view>
    <view class="form-row">
      <view class="email-label">
        <text class="label">邮箱</text>
        <button v-if="mode === 'login' && testCustomer" class="fill-test-login"
          :disabled="busy || sending || submitSeconds > 0" @click="fillTestLogin">填入测试账号</button>
      </view>
      <view class="field"
        ><input
          v-model="email"
          type="text"
          inputmode="email"
          autocomplete="username"
          maxlength="254"
          placeholder="输入邮箱地址"
          :disabled="mode === 'device' || mode === 'password' || (mode === 'disable' && !!initialEmail)" /></view
    ></view>
    <view v-if="mode === 'register'" class="form-row"
      ><text class="label">公开昵称（选填）</text
      ><view class="field"><input v-model="nick" maxlength="40" placeholder="在 C2C 大厅和聊天中显示" /></view
    ></view>
    <view v-if="mode==='register'" class="form-row invite-register">
      <text class="label">邀请码（选填）</text>
      <view class="field">
        <input v-model="invite" :disabled="busy || sending" autocomplete="off" maxlength="24" placeholder="好友分享的 XL 邀请码" />
        <button v-if="invite" class="text-btn" :disabled="busy || sending" @click="invite=''">清空</button>
      </view>
      <text v-if="invitation" class="small block invite-rates">可返净手续费的 {{invitation.spot}}%（现货与逐仓）、{{invitation.perp}}%（永续）。仅活动期间符合条件的成交可返费。</text>
      <text v-if="invite.trim()" class="small muted block">创建账户后无法更换邀请人。对方可查看返佣时间、市场、币种和金额，无法查看你的邮箱或订单号。修改邀请码后需重新获取验证码。</text>
    </view>
    <view v-if="!['protection_help','authenticator_reset'].includes(mode)" class="form-row"
      ><text class="label">{{
        ['recover','restore'].includes(mode)
          ? '设置新密码'
          : mode === 'password' || mode === 'migrate'
            ? '当前密码'
            : mode === 'register'
              ? '设置密码'
              : '密码'
      }}</text
      ><view class="field">
        <input
          v-model="password"
          password
          maxlength="128"
          :autocomplete="mode === 'register' || ['recover','restore'].includes(mode) ? 'new-password' : 'current-password'"
          :placeholder="mode === 'register' || ['recover','restore'].includes(mode) ? '15 至 128 个字符' : '输入账户密码'"
          @confirm="submit"
        /> </view
    ></view>
    <view v-if="mode === 'migrate' || mode === 'password'" class="form-row"
      ><text class="label">{{ mode === 'password' ? '新密码' : '设置登录密码' }}</text
      ><view class="field"
        ><input
          v-model="newPassword"
          password
          maxlength="128"
          autocomplete="new-password"
          placeholder="15 至 128 个字符" /></view
    ></view>
    <view v-if="mode==='protection_help'" class="form-row"><text class="label">咨询内容</text>
      <textarea v-model="helpBody" class="help-note" maxlength="3000" placeholder="描述需要客服核对的问题" /></view>
    <template v-if="mode !== 'login'">
      <view class="form-row"
        ><text class="label">邮箱验证码</text
        ><view class="field code-field">
          <input
            v-if="!confirming"
            v-model="code"
            type="number"
            maxlength="8"
            autocomplete="one-time-code"
            placeholder="8 位验证码"
            @confirm="submit"
          />
          <text v-else class="muted" aria-label="已输入验证码">••••••••</text>
          <button class="text-btn email-code" :class="{ 'auth-waiting': seconds > 0 }" :disabled="sending || busy || seconds > 0" @click="sendCode">
            {{ seconds > 0 ? seconds + ' 秒' : sending ? '发送中…' : '发送验证码' }}
          </button>
        </view></view
      >
      <text v-if="delivered" class="small muted block">{{ delivered }}</text>
    </template>
    <view v-if="showAuthenticator" class="form-row"><text class="label">验证器动态码</text>
      <view class="field"><input v-model="otp" class="authenticator-code" type="text" inputmode="numeric" maxlength="6" autocomplete="one-time-code" placeholder="输入验证器中的 6 位动态码" /></view></view>
    <view v-if="mode==='authenticator_reset'" class="form-row"><text class="label">离线恢复凭据</text>
      <view class="field"><input v-model="backup" password maxlength="64" placeholder="绑定验证器时保存的恢复凭据" /></view></view>
    <text v-if="error" class="down small block" role="alert">{{ error }}</text>
    <button class="btn primary wide section-gap" :class="{ 'auth-waiting': submitSeconds > 0 }" :disabled="busy || sending || submitSeconds > 0" @click="submit">
      {{ submitSeconds > 0 ? submitSeconds + ' 秒后可重试' : busy ? '正在验证…' : invitation ? '创建账户并绑定邀请' : submitLabels[mode] }}
    </button>
    <view class="auth-links">
      <button v-if="mode==='restore' || (mode==='disable' && initial!=='disable')" class="text-btn" @click="enterHelp">联系停用专属客服</button>
      <button v-if="mode === 'login'" class="text-btn" @click="switchMode('register')">注册新账户</button>
      <button v-if="mode === 'login'" class="text-btn" @click="switchMode('recover')">忘记密码</button>
      <button v-if="factorNeeded || mode==='login'" class="text-btn" @click="switchMode('authenticator_reset')">验证器遗失</button>
      <button v-if="mode === 'login'" class="text-btn" @click="switchMode('disable')">紧急停用账户</button>
      <button v-if="mode === 'login'" class="text-btn" @click="switchMode('restore')">恢复已停用账户</button>
      <button v-if="mode === 'login'" class="text-btn" @click="switchMode('migrate')">旧账号绑定邮箱</button>
      <button v-if="mode === 'password' || (initial === 'disable' && mode === 'disable')" class="text-btn" :disabled="busy" @click="emit('cancel')">返回设备安全</button>
      <button v-else-if="mode !== 'login'" class="text-btn" @click="switchMode('login')">返回邮箱登录</button>
    </view>
    <Sheet v-if="confirming" title="确认紧急停用" @close="confirming=false">
      <text class="small block">将退出所有设备，撤回挂单和止盈止损，停止广告接单。待审提币退回资金账户，已有 C2C 托管订单交给平台复核。</text>
      <text class="small block section-gap">已有合约仓位继续承担盈亏和强平风险。已出具签名指令的提币继续链上核验。</text>
      <button class="btn wide section-gap" :disabled="busy" @click="submit(true)">停用并撤回挂单</button>
    </Sheet>
    </template>
  </view>
</template>
<script setup>
import { computed, ref, watch, onBeforeUnmount } from 'vue'
import {validCode,validShares} from '../../utils/invite.js'
import Icon from '../Icon.vue'
import Sheet from '../Sheet.vue'
import ProtectionChat from './ProtectionChat.vue'
import AccountProtectionReceipt from './AccountProtectionReceipt.vue'
import { finishAuthenticatorRemoval, changePassword, identifyServer, installationAccess, protectionNotice, protectAccount, request, sessionRestoring, signIn, testLoginScope } from '../../services/platform.js'
import { secondsRemaining } from '../../utils/authRetry.js'
import { chartDate } from '../../utils/chart.js'
import {deviceLabel} from '../../services/deviceIdentity.js'
import {androidHardwareProblem,resetLocalAndroidDevice} from '../../services/platform.js'
function recoverAndroid() {
  uni.showModal({title:'重新绑定本机设备',content:'将清除本机对此后端的登录密钥。下次登录需要密码和邮箱验证码，账户资产仍保存在平台账本中。',confirmText:'重新绑定',
    success:({confirm})=>{if(confirm){try{resetLocalAndroidDevice();switchMode('login')}catch(e){error.value=e.message || '无法重置登录密钥'}}}})
}
const props = defineProps({
  authenticatorEnabled: Boolean,
  initial: { type: String, default: 'login' },
  initialInvite: { type: String, default: '' },
  initialEmail: { type: String, default: '' }
})
const emit = defineEmits(['authenticated', 'cancel'])
const titles = {
  authenticator_reset:'恢复验证器访问',
  protection_help:'停用账户专属客服',disable:'紧急停用账户',restore:'恢复已停用账户',
  login: '邮箱登录',
  register: '注册交易账户',
  device: '验证新设备',
  recover: '重置密码',
  password: '更换登录密码',
  migrate: '绑定登录邮箱'
}
const hints = {
  authenticator_reset:'使用绑定邮箱和保存的恢复凭据解除验证器。所有设备会退出，提币和 C2C 交易暂停 48 小时。',
  protection_help:'验证绑定邮箱后，可在本设备与客服核对本次停用。交易和资金操作继续锁定。',
  disable:'可在另一台设备上用当前密码和绑定邮箱验证。停用后最早 2 小时可恢复。',
  restore:'停用满 2 小时后，验证绑定邮箱，设置新密码并信任本设备。恢复后 48 小时内暂停提币和 C2C 交易。',
  login: '使用邮箱和密码登录平台账户。',
  register: '验证邮箱后启用单设备保护。',
  device: '验证并登录后，原设备的会话会立即退出。',
  recover: '验证邮箱并更换密码后，原登录会话会退出。',
  password: '请核验当前密码和绑定邮箱。更换后需重新登录，提币保护持续 24 小时。',
  migrate: '使用原账号密码和邮箱验证码接续已有账户。'
}
const submitLabels = {
  authenticator_reset:'解除绑定并退出所有设备',
  protection_help:'验证并进入专属客服',disable:'核对停用范围',restore:'恢复账户并设置新密码',
  login: '登录',
  register: '创建账户',
  device: '验证并在此设备登录',
  recover: '重置密码并登录',
  password: '确认更换密码并退出',
  migrate: '绑定邮箱并登录'
}
const factorNeeded=ref(props.authenticatorEnabled), otp=ref(''), backup=ref('')
const invite=ref(props.initialInvite), invitation=ref(null)
const mode = ref(props.initial),
  email = ref(props.initialEmail),
  password = ref(''),
  newPassword = ref(''),
  legacy = ref(''),
  nick = ref(''),
  code = ref('')
const showAuthenticator = computed(() => factorNeeded.value && ['login', 'device', 'recover', 'password', 'restore'].includes(mode.value))
const challenge = ref(''),
  delivered = ref(''),
  seconds = ref(0),
  submitSeconds = ref(0),
  busy = ref(false),
  sending = ref(false),
  error = ref('')
const localAccounts = __EXCHANGE_LOCAL_TEST_ACCOUNTS__
const testCustomer = computed(() => localAccounts?.[testLoginScope.value])
function fillTestLogin() {
  const customer = testCustomer.value
  if (!customer || mode.value !== 'login' || busy.value || sending.value || submitSeconds.value) return
  email.value = customer.email
  password.value = customer.password
  error.value = ''
}
let clock,
  sendDeadline = 0,
  submitDeadline = 0,
  version = 0
function updateCountdowns() {
  const now = Date.now()
  seconds.value = secondsRemaining(sendDeadline, now)
  submitSeconds.value = secondsRemaining(submitDeadline, now)
  if (!seconds.value && !submitSeconds.value) clearInterval(clock)
}
function waitForRetry(kind, milliseconds) {
  const until = Date.now() + milliseconds
  if (kind === 'send') sendDeadline = until
  else submitDeadline = until
  clearInterval(clock)
  updateCountdowns()
  clock = setInterval(updateCountdowns, 500)
}
function showFailure(e, kind) {
  error.value = e.message
  if (e.authRetry) {
    waitForRetry(kind, e.authRetry.wait)
    error.value += '。可重试时间 ' + chartDate(e.authRetry.at, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss') + ' 北京时间'
  }
}
function reset() {
  invitation.value=null
  factorNeeded.value=props.authenticatorEnabled;otp.value='';backup.value=''
  version++
  challenge.value = ''
  code.value = ''
  error.value = ''
  delivered.value = ''
  seconds.value = 0
  submitSeconds.value = 0
  sendDeadline = 0
  submitDeadline = 0
  sending.value = false
  busy.value = false
  clearInterval(clock)
}
watch([email, legacy, invite], reset, { flush: 'sync' })
onBeforeUnmount(() => {
  version++
  clearInterval(clock)
})
const completed=ref(null), confirming=ref(false), helpGrant=ref(null), helpBody=ref('')
function enterHelp(){completed.value=null;protectionNotice.value=null;switchMode('protection_help')}
function dismissReceipt(){ protectionNotice.value=null;completed.value=null;switchMode('login') }
function switchMode(v) {
  confirming.value=false
  reset()
  password.value = ''
  newPassword.value = ''
  mode.value = v
}
function identity() {
  return {
    email: email.value.trim().toLowerCase(),
    ...(mode.value==='register' && invite.value.trim() ? { inviteCode:invite.value.trim().toUpperCase() } : {}),
    ...(mode.value === 'migrate' ? { login: legacy.value.trim() } : {})
  }
}
function emailOk() {
  if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email.value.trim())) throw Error('请输入有效邮箱地址')
}
async function sendCode() {
  if (sending.value || busy.value || seconds.value) return
  error.value = ''
  const id = version
  sending.value = true
  try {
    emailOk()
    const requested=identity().inviteCode
    if(requested && !validCode(requested))throw Error('请核对 14 位邀请码，或清空后再注册')
    const needsPassword = ['migrate', 'device', 'password','disable'].includes(mode.value)
    if (needsPassword && !password.value) throw Error('请先输入当前密码')
    const q = await request('/auth/challenge', 'POST', {
      ...identity(),
      purpose: mode.value,
      ...(mode.value==='device'?{deviceLabel:deviceLabel()}:{}),
      ...(needsPassword ? { password: password.value } : {})
    })
    if (id !== version) return
    if(requested && (!validShares(q.invitation) || q.invitation.code!==requested)) throw Error('邀请信息有变化，请重新获取验证码')
    invitation.value=requested ? q.invitation : null
    challenge.value = q.challenge
    code.value = ''
    waitForRetry('send', q.resendAfter * 1000)
    delivered.value =
      q.delivery === 'local-mailbox' ? '调试验证码仅投递到开发机。打开项目中的「打开开发信箱.command」，查找文件名以 '+q.challenge.slice(0,8)+' 开头的邮件。' : '验证码已发送，请查看邮箱。'
  } catch (e) {
    if (id === version) showFailure(e, 'send')
  } finally {
    if (id === version) sending.value = false
  }
}
async function submit(confirmed=false) {
  if (busy.value || sending.value || submitSeconds.value) return
  error.value = ''
  const id = version
  busy.value = true
  try {
    emailOk()
    if(mode.value==='protection_help'){
      if(!helpBody.value.trim() || !challenge.value || !/^\d{8}$/.test(code.value))throw Error('请输入咨询内容和本设备收到的 8 位验证码')
      const input={...identity(),body:helpBody.value.trim(),challenge:challenge.value,code:code.value}
      const result=await request('/auth/protection/help','POST',input)
      if(id!==version)return
      if(!/^[a-f0-9]{64}$/.test(result.access) || !result.ticket || !result.case || !Number.isSafeInteger(result.expiresMs))throw Error('咨询授权响应无效')
      helpGrant.value=result;reset();helpBody.value=''
      return
    }
    if(mode.value==='authenticator_reset'){
      if(!challenge.value || !/^\d{8}$/.test(code.value) || !backup.value.trim())throw Error('请输入本次邮箱验证码和离线恢复凭据')
      await finishAuthenticatorRemoval('reset',{...identity(),challenge:challenge.value,code:code.value,recoveryKey:backup.value})
      if(id===version){switchMode('login');delivered.value='验证器已解除，请重新验证设备登录。';uni.showToast({title:'验证器已解除',icon:'none'})}
      return
    }
    if (!password.value) throw Error('请输入密码')
    if (showAuthenticator.value && !/^\d{6}$/.test(otp.value)) throw Error('请输入六位验证器动态码')
    if (['register', 'recover','restore'].includes(mode.value) && [...password.value].length < 15)
      throw Error('密码至少需要 15 个字符')
    if (mode.value !== 'login' && (!challenge.value || !/^\d{8}$/.test(code.value)))
      throw Error('请先获取并输入 8 位邮箱验证码')
    if (['migrate', 'password'].includes(mode.value) && [...newPassword.value].length < 15)
      throw Error('请设置至少 15 个字符的新密码')
    if (mode.value === 'disable' || mode.value === 'restore') {
      if(mode.value==='disable' && confirmed!==true){confirming.value=true;return}
      confirming.value=false
      const action=mode.value
      const result=await protectAccount({...identity(),purpose:action,challenge:challenge.value,code:code.value,
        ...(action==='restore'?{password:password.value,authenticatorCode:otp.value}:{})})
      if(id===version){completed.value=result;reset();password.value='';newPassword.value='';code.value=''}
      return
    }
    if (mode.value === 'password') {
      if (newPassword.value === password.value) throw Error('新密码须与当前密码不同')
      const changed = await changePassword({ ...identity(), password: password.value, newPassword: newPassword.value,
        challenge: challenge.value, code: code.value, authenticatorCode:otp.value })
      password.value = ''; newPassword.value = ''; code.value = ''
      if (changed) uni.showToast({ title: '密码已更换，请重新登录', icon: 'none' })
      return
    }
    if(identity().inviteCode && invitation.value?.code!==identity().inviteCode)throw Error('请先用当前邀请码获取验证码')
    const dest = {
      login: 'login',
      device: 'login',
      register: 'register',
      migrate: 'auth/migrate',
      recover: 'auth/recover'
    }[mode.value]
    const result = await signIn(dest, {
      ...identity(),
      password: password.value,
      ...(mode.value === 'migrate' ? { newPassword: newPassword.value } : {}),
      nick: nick.value.trim(),
      challenge: challenge.value,
      code: code.value, authenticatorCode:otp.value
    })
    if (id !== version) return
    if (result.step === 'verify_device') {
      reset()
      mode.value = 'device'
      factorNeeded.value=result.authenticatorRequired===true
      return
    }
    if(result.step==='verify_authenticator'){factorNeeded.value=true;otp.value='';return}
    password.value = ''
    newPassword.value = ''
    code.value = '';otp.value=''
    emit('authenticated')
  } catch (e) {
    if (id === version) {if(e.status===428)factorNeeded.value=true;showFailure(e, 'submit')}
  } finally {
    if (id === version) busy.value = false
  }
}
</script>
<style scoped>
.help-note { box-sizing: border-box; width: 100%; height: 74px; padding: 9px; border: 1px solid #dfe3e8; border-radius: 8px; }

.auth-panel {
  width: 100%;
  max-width: 470px;
  margin: 12px auto;
}
.auth-panel .screen-note {
  display: block;
  margin-top: 5px;
}
.email-label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 7px;
}
.email-label .label { margin: 0; }
.fill-test-login {
  margin: 0;
  padding: 3px 9px;
  min-height: 28px;
  background: #fff;
  border: 1px solid #dce1e5;
  border-radius: 5px;
  color: #46525d;
  font-size: 12px;
  line-height: 1.5;
}
.fill-test-login::after { border: 0; }
.auth-links {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  margin-top: 11px;
}
.code-field input {
  flex: 1;
  min-width: 0;
}
.code-field .email-code {
  flex: none;
}
.auth-panel .auth-waiting[disabled] {
  color: #464f5a;
  opacity: 1;
}
.auth-panel .btn.primary.auth-waiting[disabled] {
  background: #f2f4f6;
  border-color: #d8dde2;
}
</style>
