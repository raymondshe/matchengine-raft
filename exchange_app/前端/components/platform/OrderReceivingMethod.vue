<template>
  <view class="receiving-method">
    <view class="row-between"
      ><text class="strong">本单收款资料</text
      ><text class="tiny muted">第 {{ method.revision }} 版</text></view
    >
    <text v-if="method.bank" selectable class="small block">{{ method.bank }}</text>
    <view v-if="method.account" class="row-between"
      ><text selectable class="numeric">{{ method.account }}</text>
      <button class="text-btn" @click="copy">复制账号</button></view
    >
    <text v-else-if="method.masked" class="small block">{{ method.masked }}</text>
    <button
      v-if="method.hasQr && !picture"
      class="chip open-payment-qr"
      :disabled="busy"
      @click="load(false)"
    >
      查看本单收款码
    </button>
    <view v-if="picture && method.hasQr" class="code-panel">
      <image class="payment-qr" mode="aspectFit" :src="picture" :aria-label="receipt.method + '收款码'" />
      <button class="chip save-payment-qr" :disabled="busy" @click="load(true)">保存收款码</button>
    </view>
    <text v-if="message" class="small block" role="status">{{ message }}</text>
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import { request, token } from '../../services/platform.js'
import { qrImage } from '../../utils/payees.js'
import { savePaymentCode } from '../../services/savePaymentCode.js'
import { useChartVisibility } from '../chart/navigation.js'
const p = defineProps({ receipt: { type: Object, required: true }, canUse: {type:Function,required:true} })
const method = computed(() => p.receipt.receivingMethod)
const picture = ref(''),
  message = ref(''),
  busy = ref(false),
  visible = useChartVisibility()
let version = 0
function clear() {
  version++
  picture.value = ''
  message.value = ''
  busy.value = false
}
watch(
  [
    () => p.receipt.id,
    () => p.receipt.owner,
    () => method.value.revision,
    () => method.value.hasQr,
    visible,
    token
  ],
  clear,
  { flush: 'sync' }
)
function copy() {
  if (method.value.account && visible.value && p.canUse()) uni.setClipboardData({ data: method.value.account })
}
async function load(save) {
  if (busy.value || !visible.value || !token.value || !method.value.hasQr || !p.canUse()) return
  const v = ++version
  busy.value = true
  message.value = ''
  try {
    const r = await request('/c2c/orders/' + encodeURIComponent(p.receipt.id) + '/payment-qr')
    if (v !== version || !p.canUse()) return
    if (
      r.order !== p.receipt.id ||
      r.owner !== p.receipt.owner ||
      r.revision !== method.value.revision ||
      r.channel !== method.value.channel
    )
      throw Error('收款资料与本单不匹配')
    picture.value = qrImage(r)
    if (save) {
      await savePaymentCode(picture.value, r.order,()=>v===version && p.canUse())
      if (v === version) message.value = '收款码已保存'
    }
  } catch (e) {
    if (v === version) {
      picture.value = ''
      message.value = e.message
    }
  } finally {
    if (v === version) busy.value = false
  }
}
onScopeDispose(clear)
</script>
<style scoped>
.receiving-method {
  display: grid;
  gap: 6px;
  padding: 12px;
  background: #fafafa;
  border: 1px solid #e4e7eb;
  border-radius: 9px;
}
.receiving-method .chip {
  justify-self: start;
}
.code-panel {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}
.payment-qr {
  width: 192px;
  height: 192px;
  max-width: 100%;
  background: #fff;
}
</style>
