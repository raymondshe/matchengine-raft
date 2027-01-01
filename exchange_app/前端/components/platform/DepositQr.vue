<template>
  <Sheet :title="asset+' 充值二维码'" @close="$emit('close')">
    <view class="deposit-qr">
      <text class="strong">{{ networkName }}</text>
      <image v-if="picture" class="deposit-qr-image" :src="picture" mode="aspectFit" aria-label="专属充值地址二维码" />
      <text v-else class="small muted" role="status">{{ error || '正在读取二维码' }}</text>
      <text class="address" selectable>{{ address }}</text>
      <button v-if="picture" class="btn outline" :disabled="saving" @click="save">保存二维码</button>
      <button v-else-if="error" class="chip" @click="load">重新读取</button>
      <text v-if="message" class="small muted" role="status">{{ message }}</text>
    </view>
  </Sheet>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import { request, token, profile } from '../../services/platform.js'
import { depositNetworks } from '../../utils/venueMarkets.js'
import { qrImage } from '../../utils/payees.js'
import { saveQrPng } from '../../services/savePaymentCode.js'

const props=defineProps({owner:String,address:String,asset:String,network:String})
defineEmits(['close'])
const networkName=computed(()=>depositNetworks[props.network]?.name)
const picture=ref(''),error=ref(''),message=ref(''),saving=ref(false)
let generation=0
function current(version) {
  return version===generation && !!token.value && profile.value?.user.id===props.owner &&
    profile.value?.networkHolds?.[props.network]==null && profile.value?.addresses.some(a=>a.network===props.network && a.address===props.address)
}
async function load() {
  const v=++generation
  picture.value=''; error.value=''; message.value=''; saving.value=false
  if(!current(v))return
  try {
    const result=await request('/deposits/address-qr?network='+encodeURIComponent(props.network)+'&asset='+encodeURIComponent(props.asset))
    if(!current(v))return
    if(result.owner!==props.owner || result.network!==props.network || result.asset!==props.asset || result.address!==props.address)
      throw Error('收款码与当前账户的充值地址不符')
    picture.value=qrImage(result)
  } catch(e) { if(current(v))error.value=e.message }
}
async function save() {
  const v=generation
  if(!current(v)||!picture.value||saving.value)return
  saving.value=true
  try {
    await saveQrPng(picture.value,'Deposit-'+props.asset+'-'+props.network+'-'+props.address,()=>current(v))
    if(current(v))message.value='二维码已保存'
  } catch(e) {if(current(v))message.value=e.message||'保存失败'}
  finally {if(current(v))saving.value=false}
}
watch([token,()=>props.owner,()=>props.address,()=>props.asset,()=>props.network],load,{immediate:true})
onScopeDispose(()=>{generation++})
</script>
<style scoped>
.deposit-qr {display:grid;justify-items:center;gap:12px;text-align:center;}
.deposit-qr-image {width:min(60vw,222px);height:min(60vw,222px);image-rendering:pixelated;}
.deposit-qr .address {overflow-wrap:anywhere;font:13px/1.5 monospace;user-select:all;}
</style>
