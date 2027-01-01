<template>
  <view class="protection-chat">
    <view class="section-head"><view><text class="h2">停用账户专属客服</text>
      <text class="small muted block">保护记录 #{{ grant.case }} · {{ state==='closed'?'会话已结束':agent?'客服 '+agent:'等待客服接入' }}</text></view>
      <button class="chip" :disabled="sending" @click="leave">退出咨询</button></view>
    <text class="tiny muted block">本设备的咨询授权至 {{ when(grant.expiresMs/1000) }}。</text>
    <button v-if="earlier" class="text-btn" :disabled="reading" @click="collect(true)">更早消息</button>
    <scroll-view class="help-scroll" scroll-y :scroll-into-view="anchor">
      <view v-for="m in messages" :id="'help-'+m.seq" :key="m.seq" :class="['help-message',{own:m.mine}]">
        <text class="tiny muted">{{ m.mine?'我':m.nick }} · {{ when(m.at) }}</text>
        <text class="help-bubble" selectable>{{ m.body }}</text>
        <text v-if="m.mine" class="tiny muted">{{ reached(m.seq,seen)?'客服已读':'已送达' }}</text>
      </view>
    </scroll-view>
    <text v-if="error" class="small warning-text block" role="alert">{{ error }}</text>
    <view v-if="!expired && state!=='closed'" class="help-compose">
      <textarea v-model="draft" class="support-note" :disabled="!!pending || sending" maxlength="3000" placeholder="输入要发给客服的消息" />
      <button class="btn primary" :disabled="sending || (!pending && !draft.trim())" @click="send">{{ pending && !sending?'重试发送':'发送' }}</button>
    </view>
    <button v-if="expired || state==='closed'" class="text-btn" @click="$emit('leave')">返回登录</button>
  </view>
</template>
<script setup>
import { ref, watch, onScopeDispose } from 'vue'
import { protectionChat, newKey, when } from '../../services/platform.js'
import { useChartVisibility } from '../chart/navigation.js'
const props=defineProps({grant:{type:Object,required:true}})
const emit=defineEmits(['leave'])
const visible=useChartVisibility()
const messages=ref([]),agent=ref(''),state=ref('open'),seen=ref('0'),earlier=ref(false),expired=ref(false)
const reading=ref(false),sending=ref(false),draft=ref(''),pending=ref(null),anchor=ref(''),error=ref('')
let timer,live=true,acknowledged='0'
function reached(seq,last){return seq.length<last.length || (seq.length===last.length && seq<=last)}
function schedule(ms=2200){
  clearTimeout(timer)
  if(live && visible.value && !expired.value)timer=setTimeout(()=>collect(),ms)
}
function failure(e){
  if(e.status===403 || e.status===401)expired.value=true
  error.value=e.message
}
async function collect(older=false){
  if(!live || !visible.value || reading.value || expired.value)return
  clearTimeout(timer);reading.value=true
  let delay=2200
  try {
    const rows=messages.value
    const query=rows.length?(older?'?before='+rows[0].seq:'?after='+rows[rows.length-1].seq):''
    const r=await protectionChat(props.grant.access,{query})
    if(!live || r.ticket!==props.grant.ticket)return
    if(!rows.length || older)earlier.value=r.more
    const fresh=r.items
    messages.value=older?[...fresh,...rows]:[...rows,...fresh]
    if(fresh.length){
      anchor.value='help-'+(older?(rows[0]?.seq||fresh[0].seq):fresh[fresh.length-1].seq)
    }
    agent.value=r.agent||'';state.value=r.state;seen.value=r.staffRead
    const last=messages.value[messages.value.length-1]
    if(last && !older && !reached(last.seq,acknowledged)) {
      await protectionChat(props.grant.access,{data:{action:'read',seq:last.seq}})
      acknowledged=last.seq
    }
    if(!older && query && r.more)delay=80
    if(!pending.value)error.value=''
  }catch(e){if(live)failure(e)}finally{reading.value=false;schedule(delay)}
}
async function send(){
  if(sending.value || expired.value)return
  const entry=pending.value || {nonce:newKey(),body:draft.value.trim()}
  if(!entry.body)return
  pending.value=entry;sending.value=true;error.value=''
  try{
    const r=await protectionChat(props.grant.access,{nonce:entry.nonce,data:{action:'send',body:entry.body}})
    if(!live || r.ticket!==props.grant.ticket)return
    pending.value=null;draft.value='';await collect()
  }catch(e){if(live)failure(e)}finally{sending.value=false}
}
async function leave(){
  sending.value=true
  try{if(!expired.value)await protectionChat(props.grant.access,{data:{action:'leave'}});emit('leave')}
  catch(e){failure(e)}finally{sending.value=false}
}
watch(visible,on=>{if(on)collect();else clearTimeout(timer)},{immediate:true})
onScopeDispose(()=>{live=false;clearTimeout(timer)})
</script>
<style scoped>
.help-scroll { height: 330px; margin: 12px 0; background: #f7f8fa; border-radius: 10px; }
.help-message { display: flex; flex-direction: column; align-items: flex-start; gap: 4px; padding: 8px 12px; }
.help-message.own { align-items: flex-end; }
.help-bubble { max-width: 84%; padding: 9px 12px; color: #202831; background: #fff; border: 1px solid #e6e8eb; border-radius: 12px; white-space: pre-wrap; overflow-wrap: anywhere; }
.own .help-bubble { background: #fff4cb; border-color: #f2dfa0; }
.help-compose { display: flex; align-items: flex-end; gap: 8px; }
.support-note { flex: 1; min-width: 0; height: 60px; padding: 8px; border: 1px solid #dfe3e8; border-radius: 8px; }
</style>
