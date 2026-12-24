<template>
  <view class="fast-record">
    <view class="row-between"
      ><text class="h3">三天保证金保障</text
      ><text class="small strong">{{ fastStates[item.state] }}</text></view
    >
    <text class="small">{{ fastActions[item.action] }} · 原单 {{ item.quantity }} USDT</text>
    <text class="small">仍占用 {{ item.held }} USDT · 已赔付 {{ item.paid }} USDT</text>
    <text class="tiny muted"
      >生效 {{ when(item.startedMs / 1000) }} · 保障截止 {{ when(item.dueMs / 1000) }}</text
    >
    <text v-if="item.endedMs" class="tiny muted">解除时间 {{ when(item.endedMs / 1000) }}</text>
    <text v-else class="tiny muted"
      >如有收付款争议，可从本单申请售后。期限内已受理的案件将继续保留担保。</text
    >
    <button v-if="item.proof" class="chip" :disabled="busy" @click="preview">
      {{ picture ? '收起' : '查看' }}共享付款凭证
    </button>
    <image v-if="picture" :src="picture" class="proof" mode="widthFix" />
    <text v-if="error" class="down small" role="alert">{{ error }}</text>
  </view>
</template>
<script setup>
import { ref, watch, onScopeDispose } from 'vue'
import { when, request, token } from '../../services/platform.js'
import { fastStates, fastActions } from '../../utils/c2cFast.js'
const p = defineProps({ item: Object }),
  picture = ref(''),
  busy = ref(false),
  error = ref('')
let generation = 0
function reset() {
  generation++
  picture.value = ''
  error.value = ''
  busy.value = false
}
watch([token, () => p.item.order, () => p.item.proof], reset, { flush: 'sync' })
onScopeDispose(reset)
async function preview() {
  if (picture.value) {
    picture.value = ''
    return
  }
  if (busy.value) return
  const v = generation,
    proof = p.item.proof
  busy.value = true
  error.value = ''
  try {
    const r = await request(
      '/c2c/reviews/' + encodeURIComponent(p.item.review) + '/evidence/' + encodeURIComponent(proof)
    )
    if (v !== generation) return
    if (r.id !== proof || r.mime !== 'image/jpeg' || !r.base64) throw Error('凭证与本单不匹配')
    picture.value = 'data:image/jpeg;base64,' + r.base64
  } catch (e) {
    if (v === generation) error.value = e.message
  } finally {
    if (v === generation) busy.value = false
  }
}
</script>
<style scoped>
.fast-record {
  display: grid;
  gap: 6px;
  padding: 12px;
  border: 1px solid var(--line);
  border-radius: 10px;
  background: #fff;
}
.fast-record .chip {
  justify-self: start;
}
.proof {
  width: 100%;
  max-width: 500px;
}
</style>
