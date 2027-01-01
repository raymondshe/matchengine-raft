<template>
  <Sheet title="就这笔业务联系客服" @close="$emit('close')">
    <text v-if="error" class="warning-text block">{{ error }}</text>
    <template v-if="card">
      <SupportReceipt :card="card" />
      <text v-if="card.key.type==='deposit_check'" class="small muted block section-gap">发送后，接待客服和管理员可查看交易哈希和本账户的入账结果。请勿提供私钥、助记词或验证码。</text>
      <text v-else class="small muted block section-gap">接待客服和管理员可核对这笔业务的账本记录。</text>
      <button v-if="card.ticket" class="chip resume-support" @click="$emit('open', card.ticket)">
        进入已有会话
      </button>
      <textarea v-model="note" class="support-note" maxlength="3000" placeholder="描述需要客服核对的问题" />
      <button class="btn primary wide submit-support-case" :disabled="busy || !note.trim()" @click="submit">
        {{ card.ticket ? '补充说明并进入会话' : '发送并进入会话' }}
      </button>
    </template>
    <text v-else-if="busy" class="small muted">正在核对本人凭证…</text>
    <button v-else class="chip" @click="load">重新读取</button>
  </Sheet>
</template>
<script setup>
import { ref, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import SupportReceipt from './SupportReceipt.vue'
import { request, token, profile, supportCommand } from '../../services/platform.js'
import {validDepositCheck} from '../../../shared/security/deposit-check.js'
import { sameReceipt } from '../../utils/support.js'
const p = defineProps({ receipt: { type: Object, required: true } }),
  emit = defineEmits(['close', 'open'])
const note = ref(''),
  card = ref(null),
  error = ref(''),
  busy = ref(false)
let version = 0
async function load() {
  const v = ++version,
    owner = profile.value?.user.id
  card.value = null
  error.value = ''
  if (!owner || !token.value) return
  busy.value = true
  try {
    const r = await request('/tickets/receipt', 'POST', p.receipt)
    if (v !== version) return
    if (r.owner !== owner || !sameReceipt(r.key, p.receipt) || !(r.current || r.initial))
      throw Error('凭证与当前账户不符')
    if(r.key.type==='deposit_check' && (!validDepositCheck(r.key,r.current) || (r.initial && !validDepositCheck(r.key,r.initial))))
      throw Error('入账记录与查询条件不符，请重新读取')
    card.value = r
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    if (v === version) busy.value = false
  }
}
async function submit() {
  const v = version,
    body = note.value.trim()
  if (busy.value || !card.value || !body) return
  busy.value = true
  error.value = ''
  try {
    const r = await supportCommand({ kind: 'ticket', receipt: p.receipt, body })
    if (v === version && r.id) emit('open', r.id)
  } catch (e) {
    if (v === version) error.value = e.message
  } finally {
    if (v === version) busy.value = false
  }
}
watch([token, () => p.receipt, () => profile.value?.user.id], load, { immediate: true, flush: 'sync' })
onScopeDispose(() => {
  version++
})
</script>
<style scoped>
.support-note {
  box-sizing: border-box;
  width: 100%;
  height: 78px;
  margin: 12px 0;
  padding: 9px;
  background: var(--soft);
  border-radius: 7px;
}
</style>
