<template>
  <view class="stack">
    <AuthenticatorSettings v-if="changing==='authenticator' && details" :owner="data.user.id" :email="details.email" :enabled="details.authenticator.enabled" @close="changing=false" @changed="changing=false;read()" />
    <MailCodeSettings v-else-if="changing==='mailCode' && details" :owner="data.user.id" :email="details.email"
      :status="details.mailCode" @close="changing=false" @changed="mailChanged" />
    <AuthBox v-else-if="changing" :authenticator-enabled="details?.authenticator?.enabled===true" :initial="changing" :initial-email="data.user.login" @cancel="changing = false" />
    <view v-else class="panel pad">
      <view class="section-head"
        ><text class="h2">邮箱与登录设备</text><button class="text-btn" :disabled="loading" @click="read()">刷新</button></view>
      <template v-if="details">
        <view
          v-for="r in [
            ['登录邮箱', details.email],
            ['当前设备', details.label],
            ['设备验证', details.deviceSignature ? signatureLabel : '安装凭据'],
            ['绑定时间', date(details.boundMs)],
            ['最近登录', date(details.loginMs)],
            ['本次登录到期', date(details.sessionExpires * 1000)]
          ]"
          :key="r[0]"
          class="list-row security-detail"
          ><text class="muted">{{ r[0] }}</text
          ><text selectable>{{ r[1] }}</text></view
        >
        <text v-if="details.withdrawalCooldownUntil > (details.restorationHoldUntil || 0)" class="small block warning-text section-gap">账户安全信息已变更，提币保护至 {{ date(details.withdrawalCooldownUntil * 1000) }}。</text>
        <text v-if="details.restorationHoldUntil" class="small warning-text block">账户安全保护至 {{ date(details.restorationHoldUntil * 1000) }}，期间暂停提币和 C2C 交易。</text>
        <view class="device-actions">
          <button v-if="details.mailCode" class="btn outline open-mail-code" @click="mailNotice='';changing='mailCode'">
            {{ details.mailCode.enabled ? '管理邮件防钓鱼码' : '设置邮件防钓鱼码' }}</button>
          <button v-if="details.authenticator" class="btn outline open-authenticator" @click="changing='authenticator'">{{ details.authenticator.enabled ? '管理验证器' : '绑定验证器' }}</button>
          <button class="btn outline" @click="changing='password'">更换密码</button>
          <button class="btn outline" :disabled="removing" @click="confirmRemoval">移除本机信任并退出</button>
          <button class="btn outline" @click="livePage('withdrawalBook')">提币地址与白名单</button>
          <button class="btn outline open-outbound" @click="livePage('outbound')">转出保护与限额</button>
          <button class="btn outline protect-action" @click="changing='disable'">紧急停用账户</button>
        </view>
      </template>
      <text v-if="mailNotice" class="small block section-gap" role="status">{{ mailNotice }}</text>
      <text v-if="error" class="warning-text block">{{ error }}</text>
    </view>
    <AndroidHardware v-if="!changing && android && details?.androidHardware" :owner="data.user.id" :binding="details.androidHardware" @changed="read()" />
    <DeviceRequests v-if="!changing && details?.deviceActivity" :owner="data.user.id" @changed="read()" />
    <view v-if="!changing && details?.lastProtection" class="panel pad">
      <AccountProtectionReceipt :receipt="details.lastProtection" owned />
    </view>
    <view v-if="!changing && details" class="panel pad">
      <text class="h3">安全记录</text>
      <text v-if="details.deviceActivity" class="tiny muted block">时间按北京时间显示。连接 IP 由服务端记录，经网关连接时显示网关地址。</text>
      <view v-for="(e, i) in details.events" :key="e.id || i" class="list-row activity-event"
        ><view
          ><text>{{ actions[e.action] || '登录' }}</text
          ><text class="tiny muted block">{{ e.label }}{{ e.connection ? (e.connection.thisInstallation?' · 本机':' · 其他安装') : '' }}</text>
          <text v-if="e.connection" class="tiny muted block" selectable>连接 IP　{{ e.connection.ip }}</text>
          <text v-if="e.request" class="tiny muted block" selectable>原换机申请　{{ e.request.label || '名称未记录' }} · {{ e.request.peerIp || 'IP 未记录' }} · {{ date(e.request.requestedAtMs) }}</text>
          <text v-if="e.notice" class="tiny muted block">{{ noticeText(e.notice) }}</text>
        </view
        ><text class="small">{{ date(e.at_ms) }}</text></view
      >
      <button v-if="details.next" class="text-btn section-gap" :disabled="loading" @click="read(details.next)">查看更早的安全记录</button>
    </view>
  </view>
</template>
<script setup>
import AccountProtectionReceipt from './AccountProtectionReceipt.vue'
import DeviceRequests from './DeviceRequests.vue'
import {noticeText} from '../../utils/deviceActivity.js'
import { ref, watch, onBeforeUnmount } from 'vue'
import AuthBox from './AuthBox.vue'
import AuthenticatorSettings from './AuthenticatorSettings.vue'
import MailCodeSettings from './MailCodeSettings.vue'
import AndroidHardware from './AndroidHardware.vue'
import { appSystem } from '../../services/androidKeyStore.js'
import { forgetThisDevice, livePage, request, signatureLabel, token } from '../../services/platform.js'
import { chartDate } from '../../utils/chart.js'
const android=appSystem()==='android'
const p = defineProps({ data: Object }),
  details = ref(null),
  mailNotice = ref(''),
  error = ref(''),
  changing = ref(false),
  removing = ref(false),
  loading = ref(false)
function mailChanged(status) {
  if (details.value && status.revision >= details.value.mailCode.revision)
    details.value={...details.value,mailCode:status}
  changing.value=false
  mailNotice.value='邮件防钓鱼码已生效'
  void read()
}
const actions = {
  mail_code_enable:'设置邮件防钓鱼码',mail_code_change:'更换邮件防钓鱼码',
  authenticator_enable:'绑定验证器',authenticator_remove:'解除验证器绑定',authenticator_reset:'用恢复凭据解除验证器',
  register: '注册并绑定设备',
  disaster_recovery: '灾后接管并撤销原设备授权',
  login: '受信设备登录',
  device: '授权更换设备',
  android_hardware_bind: '核验并绑定 Android 硬件密钥',
  device_declined:'已拒绝换机申请',
  disable:'账户紧急停用',restore:'恢复账户并信任设备',
  forget: '移除登录设备',
  recover: '重置密码并换发会话',
  password: '当前设备更换密码并退出',
  migrate: '旧账号绑定邮箱'
}
const date = (t) => chartDate(Number(t), 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
let version = 0
async function read(before = null) {
  const v = ++version,
    uid = p.data.user.id
  loading.value = true
  try {
    const r = await request('/auth/security' + (before ? '?before=' + encodeURIComponent(before) : ''))
    if (v === version && r.owner === uid) {
      details.value = before ? { ...r, events: [...details.value.events, ...r.events] } : r
      error.value = ''
    }
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    if (v === version) loading.value = false
  }
}
function confirmRemoval() {
  const original = token.value
  uni.showModal({
    title: '移除本机信任',
    content: '当前会话会立即退出。下次使用本机登录时，需要密码和新的邮箱验证码。',
    confirmText: '移除并退出',
    success: async ({ confirm }) => {
      if (!confirm || removing.value || !original || original !== token.value) return
      removing.value = true
      try {
        await forgetThisDevice()
      } catch (e) {
        if (original === token.value) error.value = e.message
      } finally {
        removing.value = false
      }
    }
  })
}
watch(
  [() => p.data.user.id, token],
  () => {
    version++
    details.value = null
    mailNotice.value = ''
    loading.value = false
    error.value = ''
    changing.value = false
    if (p.data?.user && token.value) read()
  },
  { immediate: true, flush:'sync' }
)
onBeforeUnmount(() => version++)
</script>
<style scoped>
.device-actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 14px; }
.device-actions .btn { margin: 0; }
.protect-action { color: #a52a42; }
.activity-event{gap:12px;align-items:flex-start}.activity-event>view{min-width:0;overflow-wrap:anywhere}.activity-event>text{flex:none;max-width:35%;text-align:right;font-size:11px}

.security-detail { align-items: flex-start; gap: 12px; }
.security-detail > :first-child { flex: none; white-space: nowrap; }
.security-detail > :last-child { min-width: 0; text-align: right; overflow-wrap: anywhere; word-break: break-word; }
</style>
