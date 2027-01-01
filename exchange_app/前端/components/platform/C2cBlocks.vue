<template>
  <view class="block-manager">
    <template v-if="selected">
      <button class="text-btn back-block-list" :disabled="busy" @click="showList">‹ 我的屏蔽名单</button>
      <text class="h3 block">{{ selected.nick }}</text>
      <text selectable class="tiny muted block">{{ selected.peer }}</text>
      <view v-if="selected.blocked" class="block-record">
        <text class="strong">已屏蔽</text>
        <text class="small block">{{ blockReasons[selected.reason] }} · {{ when(selected.changedMs / 1000) }}</text>
        <text v-if="selected.detail" class="small block">{{ selected.detail }}</text>
      </view>
      <text class="small muted block">{{ selected.blocked ? '解除后，双方交易条件均满足时可重新下单。' : '屏蔽后双方将无法新建 C2C 订单。已有订单可继续付款、放币、聊天及申诉。' }}</text>
      <template v-if="!selected.blocked && !confirming">
        <text class="strong small">屏蔽原因</text>
        <view class="block-reasons"><button v-for="(label,key) in blockReasons" :key="key" class="chip" :class="{on:reason===key}" :aria-pressed="reason===key" @click="reason=key">{{ label }}</button></view>
        <textarea v-model="detail" class="block-note" maxlength="160" :placeholder="reason==='other'?'请填写原因，仅本人可见':'补充说明（选填，仅本人可见）'" />
      </template>
      <template v-if="confirming">
        <text class="small strong">{{ selected.blocked ? '确认解除对该用户的屏蔽？' : '确认屏蔽该交易对手？' }}</text>
        <text v-if="!selected.blocked" class="small">{{ blockReasons[reason] }}{{ detail.trim() ? ' · '+detail.trim() : '' }}</text>
        <button class="btn primary block-confirm" :disabled="busy" @click="save">{{ pending ? '重试原操作' : selected.blocked ? '确认解除' : '确认屏蔽' }}</button>
        <button class="text-btn" :disabled="busy" @click="inspect(selected.peer)">重新核对</button>
      </template>
      <button v-else class="btn outline block-action" :disabled="busy || !ready" @click="confirming=true">{{ selected.blocked ? '解除屏蔽' : '屏蔽交易对手' }}</button>
    </template>
    <template v-else>
      <view class="block-search"><view class="field"><input v-model="number" maxlength="64" placeholder="交易对手编号" confirm-type="search" @confirm="inspect(number.trim())" /></view>
        <button class="chip" :disabled="busy || !validPeer(number.trim())" @click="inspect(number.trim())">查询用户</button></view>
      <text v-if="!busy && !error && !items.length" class="small muted">暂无已屏蔽的交易对手</text>
      <button v-for="item in items" :key="item.peer" class="list-row block-option" @click="inspect(item.peer)">
        <view><text class="strong">{{ item.nick }}</text><text class="tiny muted block">{{ blockReasons[item.reason] }} · {{ when(item.changedMs / 1000) }}</text></view><text class="small">管理 ›</text>
      </button>
      <view class="block-reasons">
        <button v-if="pages.length" class="chip" :disabled="busy" @click="list(pages.slice(0,-1))">上一页</button>
        <button v-if="next" class="chip" :disabled="busy" @click="list([...pages,next])">下一页</button>
      </view>
    </template>
    <text v-if="busy" class="small muted" role="status">正在核对交易对手…</text>
    <view v-if="error" class="small down" role="alert">{{ error }} <button v-if="!pending" class="text-btn" @click="desired ? inspect(desired) : list(pages)">重读</button></view>
    <text v-if="message" class="small up" role="status">{{ message }}</text>
  </view>
</template>
<script setup>
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { token, profile, request, newKey, when } from '../../services/platform.js'
import { blockReasons, validPeer, validBlockEntry, blockRequest, matchesBlockChange } from '../../utils/c2cBlocks.js'
const p = defineProps({owner:String,peer:String})
const emit = defineEmits(['changed'])
const selected=shallowRef(null), items=shallowRef([]), pages=ref([]), next=ref(null), number=ref(''), desired=ref('')
const reason=ref(''), detail=ref(''), confirming=ref(false), pending=shallowRef(null), busy=ref(false), error=ref(''), message=ref('')
let version=0
function current(n,session){return version===n && session===token.value && !!session && profile.value?.user?.id===p.owner}
const ready=computed(()=>{try{blockRequest(selected.value,reason.value,detail.value);return true}catch{return false}})
function resetEditor(){confirming.value=false;pending.value=null;reason.value='';detail.value=''}
async function inspect(peer, success='') {
  if(!validPeer(peer)||peer===p.owner){error.value='请输入其他交易对手的完整编号';return}
  const n=++version,session=token.value
  desired.value=peer;selected.value=null;items.value=[];next.value=null;resetEditor();error.value='';message.value='';busy.value=true
  try{
    const r=await request('/c2c/blocks?peer='+encodeURIComponent(peer))
    if(!current(n,session))return
    if(r.owner!==p.owner || !validBlockEntry(r.item,peer))throw Error('交易对手资料与当前账户不符')
    selected.value=r.item;message.value=success
  }catch(e){if(current(n,session))error.value=e.message}
  finally{if(current(n,session))busy.value=false}
}
async function list(trail=[]) {
  const n=++version,session=token.value
  desired.value='';selected.value=null;resetEditor();items.value=[];pages.value=trail;next.value=null;busy.value=true;error.value='';message.value=''
  try{
    const before=trail[trail.length-1],r=await request('/c2c/blocks?limit=20'+(before?'&before='+encodeURIComponent(before):''))
    if(!current(n,session))return
    if(r.owner!==p.owner || !Array.isArray(r.items) || r.items.some(i=>!validBlockEntry(i)||!i.blocked||i.peer===p.owner) ||
       (r.next!==null && (r.next!==r.items[r.items.length-1]?.revision || !/^[1-9]\d*$/.test(r.next))))throw Error('屏蔽名单与当前账户不符')
    items.value=r.items;next.value=r.next
  }catch(e){if(current(n,session))error.value=e.message}
  finally{if(current(n,session))busy.value=false}
}
function showList(){number.value='';list()}
async function save(){
  if(busy.value||!selected.value||!confirming.value)return
  const n=++version,session=token.value
  busy.value=true;error.value='';message.value=''
  try{
    const op=pending.value || {nonce:newKey(),body:blockRequest(selected.value,reason.value,detail.value)}
    pending.value=op
    const r=await request('/command','POST',op.body,op.nonce)
    if(!current(n,session))return
    if(!matchesBlockChange(r,p.owner,op.body))throw Error('回执与本次设置不符，请重新核对')
    emit('changed')
    await inspect(op.body.peer,op.body.blocked?'已屏蔽此交易对手':'已解除本人的屏蔽')
  }catch(e){
    if(current(n,session)){
      if(e.status>=400 && e.status<500){confirming.value=false;pending.value=null}
      error.value=e.message
    }
  }finally{if(current(n,session))busy.value=false}
}
watch([()=>p.owner,()=>p.peer,token],()=>{number.value='';p.peer?inspect(p.peer):list()},{immediate:true})
onScopeDispose(()=>version++)
</script>
<style scoped>
.block-manager{display:grid;gap:12px}.block-search,.block-reasons{display:flex;align-items:center;gap:8px;flex-wrap:wrap}.block-search .field{flex:1;min-width:150px;margin:0}.block-manager .text-btn{justify-self:start}.block-option{text-align:left;width:100%;background:white}.block-note{box-sizing:border-box;width:100%;height:62px;padding:10px;background:#f6f7f8;border-radius:8px;font-size:14px}.block-record{padding:10px 12px;background:#f7f8f9;border-radius:8px}.block-record text{overflow-wrap:anywhere}
</style>
