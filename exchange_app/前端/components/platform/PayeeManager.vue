<template>
  <view class="payee-manager">
    <view class="section-head"
      ><text class="h3">我的收款方式</text
      ><button
        class="chip add-payee"
        :disabled="busy || !!pending || frozen || items.length >= 20"
        @click="start"
      >
        添加收款方式
      </button></view
    >
    <view v-if="pending" class="payee-pending"
      ><text class="strong">核对上次收款资料变更</text>
      <button class="chip" :disabled="busy" @click="resolve(false)">查询操作回执</button>
      <button v-if="missing" class="chip" :disabled="busy" @click="resolve(true)">结束未提交操作</button>
    </view>
    <view v-for="r in items" :key="r.id" class="list-row payee-row">
      <view
        ><text class="strong">{{ r.label || channelNames[r.channel] }}</text>
        <text class="small muted block"
          >{{ channelNames[r.channel] }} · {{ r.masked }} · 第 {{ r.revision }} 版</text
        ></view
      >
      <view class="row-actions"
        ><button class="text-btn" :disabled="busy || !!pending" @click="open(r, 'edit')">
          查看 / 修改
        </button>
        <button class="text-btn" :disabled="busy || frozen || !!pending" @click="open(r, 'remove')">
          移除
        </button></view
      >
    </view>
    <text v-if="ready && !items.length" class="small muted block">尚未添加收款方式</text>
    <text v-if="notice" class="small block" role="status">{{ notice }}</text>
    <button v-if="listError" class="chip" @click="load">重新读取</button>
    <Sheet v-if="action" :title="titles[action]" @close="close">
      <view class="payee-form">
        <template v-if="!review && action !== 'remove'">
          <view v-if="action === 'add'" class="payee-rails"
            ><button
              v-for="(name, k) in channelNames"
              :key="k"
              :class="['chip', { on: k === channel }]"
              :disabled="busy"
              @click="chooseRail(k)"
            >
              {{ name }}
            </button></view
          >
          <text v-else class="strong">{{ channelNames[channel] }} · 第 {{ revision }} 版</text>
          <label class="label">备注名称（仅自己可见）</label
          ><view class="field"
            ><input
              v-model="fields.label"
              maxlength="40"
              placeholder="例如 常用收款"
              :disabled="busy || frozen"
          /></view>
          <template v-if="channel === 'bank'"
            ><label class="label">银行名称</label
            ><view class="field"
              ><input
                v-model="fields.bank"
                maxlength="80"
                placeholder="输入开户银行"
                :disabled="busy || frozen" /></view
          ></template>
          <label class="label">{{ channel === 'bank' ? '银行账号' : '收款账号' }}</label
          ><view class="field"
            ><input
              v-model="fields.account"
              maxlength="96"
              :placeholder="channel === 'bank' ? '输入银行账号' : '可填写账号或选用收款码'"
              :disabled="busy || frozen"
          /></view>
          <template v-if="channel !== 'bank'">
            <view class="row-between"
              ><text class="label">收款码</text
              ><button class="chip upload-payee-qr" :disabled="busy || frozen" @click="scan">
                {{ fields.qr ? '更换图片' : '从相册选择' }}
              </button></view
            >
            <image v-if="preview" class="qr" :src="preview" mode="aspectFit" aria-label="已识别的收款码" />
            <button
              v-if="fields.qr"
              class="text-btn"
              :disabled="busy || frozen"
              @click="clearQr"
            >
              移除收款码
            </button>
          </template>
          <button class="btn primary wide" :disabled="busy || frozen" @click="prepare">核对收款资料</button>
        </template>
        <template v-else>
          <text class="strong">{{ channelNames[channel] }} · {{ fields.label || titles[action] }}</text>
          <text v-if="fields.bank" class="block">{{ fields.bank }}</text>
          <text v-if="fields.account" class="block numeric" selectable>{{ fields.account }}</text>
          <image v-if="preview" class="qr" :src="preview" mode="aspectFit" aria-label="待确认的收款码" />
          <text v-if="action === 'edit'" class="small muted block"
            >新订单将使用更新后的资料，在途订单沿用成交时的版本。</text
          >
          <text v-if="action === 'remove'" class="small muted block"
            >移除后停止用于新单，已有订单保留原收款资料。</text
          >
          <label class="label">邮箱验证码</label
          ><view class="field"
            ><input v-model="code" type="number" maxlength="8" placeholder="8 位验证码" :disabled="busy" />
            <button
              class="text-btn send-payee-code"
              :disabled="busy || frozen || waiting > 0"
              @click="send"
            >
              {{ waiting ? waiting + ' 秒后重发' : challenge ? '重发验证码' : '发送验证码' }}
            </button></view
          >
          <text v-if="challenge" class="small muted block">验证码已发送至 {{ challenge.email }}</text>
          <button
            class="btn primary wide confirm-payee"
            :disabled="
              busy || frozen || !challenge || !/^\d{8}$/.test(code) || now >= challenge.expires * 1000
            "
            @click="submit"
          >
            {{ action === 'remove' ? '确认移除' : '确认保存' }}
          </button>
          <button
            v-if="action !== 'remove'"
            class="text-btn"
            :disabled="busy"
            @click="editDraft"
          >
            返回修改
          </button>
        </template>
        <text v-if="error" class="small warning-text block" role="alert">{{ error }}</text>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import { channelNames } from '../../utils/p2pQuote.js'
import {
  methodId,
  payeeCommand,
  validCard,
  operationTerms,
  matchesOperation,
  qrImage
} from '../../utils/payees.js'
import { request, token, platformApiOrigin, newKey, scanPaymentCode } from '../../services/platform.js'
import { chooseEvidence } from '../../services/c2cEvidence.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ owner: String, frozen: Boolean })
const visible = useChartVisibility()
const empty = () => ({ label: '', account: '', bank: '', qr: '' })
const titles = { add: '添加收款方式', edit: '修改收款方式', remove: '移除收款方式' }
const items = shallowRef([]),
  ready = ref(false),
  listError = ref(false),
  notice = ref(''),
  pending = shallowRef(null),
  missing = ref(false)
const action = ref(''),
  channel = ref('bank'),
  id = ref(''),
  revision = ref(0),
  fields = ref(empty()),
  preview = ref(''),
  review = shallowRef(null)
const nonce = ref(''),
  challenge = shallowRef(null),
  code = ref(''),
  busy = ref(false),
  error = ref(''),
  now = ref(Date.now())
const waiting = computed(() =>
  challenge.value ? Math.max(0, Math.ceil((challenge.value.resendAt * 1000 - now.value) / 1000)) : 0
)
const slot = computed(() => 'exchange.c2c.payee.pending.v1.' + platformApiOrigin + '.' + p.owner)
let generation = 0,
  readSeq = 0,
  picking = false
const timer = setInterval(() => {
  if (challenge.value) now.value = Date.now()
}, 1000)
function clearForm() {
  action.value = ''
  fields.value = empty()
  preview.value = ''
  review.value = null
  challenge.value = null
  code.value = ''
  error.value = ''
  nonce.value = ''
}
function close() {
  if (!busy.value) {
    generation++
    clearForm()
  }
}
function clearQr() {
  fields.value.qr = ''
  preview.value = ''
}
function editDraft() {
  review.value = null
  challenge.value = null
  code.value = ''
}
function chooseRail(k) {
  if (channel.value !== k) {
    channel.value = k
    fields.value = empty()
    preview.value = ''
    error.value = ''
  }
}
function start() {
  if (pending.value || p.frozen) return
  close()
  notice.value = ''
  channel.value = 'bank'
  id.value = methodId(newKey() + p.owner)
  revision.value = 0
  action.value = 'add'
}
async function load() {
  const seq = ++readSeq,
    epoch = generation
  if (!visible.value || !p.owner || !token.value) return
  try {
    const r = await request('/c2c/payment-methods')
    if (epoch !== generation || seq !== readSeq) return
    if (r.owner !== p.owner || !Array.isArray(r.items) || !r.items.every(validCard))
      throw Error('收款方式列表无法核对')
    items.value = r.items
    ready.value = true
    listError.value = false
  } catch (e) {
    if (epoch === generation && seq === readSeq) {
      notice.value = e.message
      listError.value = true
    }
  }
}
async function open(r, mode) {
  if (busy.value || pending.value) return
  const g = ++generation
  busy.value = true
  notice.value = ''
  try {
    const d = await request('/c2c/payment-methods/' + r.id)
    if (g !== generation) return
    if (d.owner !== p.owner || !validCard(d.item) || d.item.id !== r.id) throw Error('收款资料无法核对')
    let img = ''
    if (d.item.hasQr) {
      const q = await request('/c2c/payment-methods/' + r.id + '/qr')
      if (g !== generation) return
      if (q.owner !== p.owner || q.method !== r.id || q.revision !== d.item.revision)
        throw Error('收款资料已变化')
      img = qrImage(q)
    }
    clearForm()
    id.value = r.id
    channel.value = d.item.channel
    revision.value = d.item.revision
    fields.value = Object.fromEntries(Object.keys(empty()).map((k) => [k, d.item[k] || '']))
    preview.value = img
    action.value = mode
    if (mode === 'remove') prepare()
  } catch (e) {
    if (g === generation) notice.value = e.message
  } finally {
    if (g === generation) busy.value = false
  }
}
async function scan() {
  if (busy.value) return
  const g = generation
  busy.value = true
  picking = true
  error.value = ''
  try {
    const path = await chooseEvidence()
    if (!path || g !== generation) return
    const q = await scanPaymentCode(channel.value, path)
    if (g !== generation) return
    if (q.owner !== p.owner || q.channel !== channel.value || typeof q.qr !== 'string' || !q.qr)
      throw Error('收款码与所选通道不符')
    preview.value = qrImage(q)
    fields.value.qr = q.qr
  } catch (e) {
    if (g === generation) error.value = e.message
  } finally {
    if (g === generation) {
      picking = false
      busy.value = false
    }
  }
}
function prepare() {
  try {
    review.value = payeeCommand(action.value, id.value, revision.value, channel.value, fields.value)
    nonce.value = newKey()
    challenge.value = null
    code.value = ''
    error.value = ''
  } catch (e) {
    error.value = e.message
  }
}
async function send() {
  if (busy.value || !review.value) return
  const g = generation
  busy.value = true
  error.value = ''
  try {
    const q = await request('/c2c/payment-methods/challenge', 'POST', review.value, nonce.value)
    if (g !== generation) return
    if (typeof q.challenge !== 'string' || !Number.isSafeInteger(q.expires)) throw Error('验证邮件回执无效')
    challenge.value = q
    now.value = Date.now()
    code.value = ''
  } catch (e) {
    if (g === generation) error.value = e.message
  } finally {
    if (g === generation) busy.value = false
  }
}
function forget() {
  uni.removeStorageSync(slot.value)
  pending.value = null
  missing.value = false
}
async function resolve(abandon) {
  const op = pending.value
  if (busy.value || !op) return
  const g = generation
  busy.value = true
  try {
    const r = await request(
      '/c2c/payment-methods/receipt',
      'POST',
      { ...operationTerms(op), abandon },
      op.nonce
    )
    if (g !== generation) return
    if (r.owner !== p.owner || (r.item && !matchesOperation(op, r.item))) throw Error('原操作回执不匹配')
    if (r.item) {
      forget()
      notice.value = r.item.abandoned ? '未提交操作已结束' : '收款资料变更已核实'
      await load()
    } else {
      missing.value = true
      notice.value = '服务器暂无这笔变更，可重新查询或结束未提交操作。'
    }
  } catch (e) {
    if (g === generation) notice.value = e.message
  } finally {
    if (g === generation) busy.value = false
  }
}
async function submit() {
  if (busy.value || !challenge.value || !review.value || pending.value) return
  const g = generation,
    body = review.value,
    op = { ...operationTerms(body), nonce: nonce.value }
  busy.value = true
  error.value = ''
  try {
    uni.setStorageSync(slot.value, op)
    pending.value = op
    const r = await request(
      '/command',
      'POST',
      { ...body, verification: { challenge: challenge.value.challenge, code: String(code.value) } },
      op.nonce
    )
    if (g !== generation) return
    if (!matchesOperation(op, r)) throw Error('收款方式回执待核对')
    forget()
    clearForm()
    notice.value = op.action === 'remove' ? '收款方式已移除' : '收款方式已保存'
    await load()
  } catch (e) {
    if (g !== generation) return
    if (e.status >= 400 && e.status < 500) {
      forget()
      error.value = e.message
    } else {
      clearForm()
      notice.value = '提交结果待核对'
    }
  } finally {
    if (g === generation) busy.value = false
  }
  if (g === generation && pending.value) await resolve(false)
}
function reset() {
  generation++
  picking = false
  busy.value = false
  clearForm()
  items.value = []
  ready.value = false
  missing.value = false
  notice.value = ''
  listError.value = false
  pending.value = p.owner && token.value ? uni.getStorageSync(slot.value) || null : null
  if (visible.value) {
    load()
    if (pending.value) resolve(false)
  }
}
watch([() => p.owner, token], reset, { immediate: true, flush: 'sync' })
watch(
  visible,
  () => {
    if (!picking) reset()
  },
  { flush: 'sync' }
)
onScopeDispose(() => {
  generation++
  clearInterval(timer)
})
</script>
<style scoped>
.payee-manager {
  padding-top: 12px;
}
.payee-form,
.payee-pending {
  display: flex;
  flex-direction: column;
  gap: 9px;
}
.payee-form .label {
  margin-top: 4px;
}
.payee-rails,
.row-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
}
.payee-rails .on {
  color: #784d00;
  background: #fff3c9;
}
.payee-form .qr {
  width: 180px;
  height: 180px;
  max-width: 100%;
  align-self: center;
}
.payee-row {
  gap: 10px;
  flex-wrap: wrap;
}
.payee-pending {
  padding: 10px;
  border: 1px solid #e7eaee;
  border-radius: 8px;
}
</style>
