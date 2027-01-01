<template>
  <view class="session-presets">
    <view class="row-between"><text class="strong small">常用时段</text>
      <button class="text-btn save-session" :disabled="!draft" @click="save">收藏此时段</button></view>
    <view v-for="p in items" :key="sessionKey(p)" class="session-preset-row">
      <button class="use-session" :disabled="p.frame==='1s' && !allowSeconds" @click="select(p)">
        <text class="small">{{ sessionClockLabel(p) }}</text>
        <text class="tiny muted block">{{ sessionRuleLabel(p) }}{{ p.frame==='1s' && !allowSeconds?' · 当前行情源不提供秒线':'' }}</text></button>
      <button class="text-btn remove-session" aria-label="移除常用时段" @click="remove(p)">移除</button>
    </view>
    <text v-if="notice" class="tiny muted block" role="status">{{ notice }}</text>
  </view>
</template>
<script setup>
import {ref,computed} from 'vue'
import {sessionStorageKey,readSessions,saveSession,sessionKey,sessionPreset,sessionClockLabel,sessionRuleLabel} from '../../utils/chartSessions.js'
const props=defineProps({from:String,to:String,fromFold:String,toFold:String,zone:String,frame:{type:String,default:null},allowSeconds:Boolean})
const emit=defineEmits(['choose'])
const items=ref([]),notice=ref('')
const draft=computed(()=>sessionPreset(props.from,props.to,props.zone,props.frame,props.fromFold,props.toFold))
try{items.value=readSessions(uni.getStorageSync(sessionStorageKey))}catch{notice.value='无法读取本机常用时段'}
function update(fn,message){
  try{
    const list=fn(uni.getStorageSync(sessionStorageKey))
    uni.setStorageSync(sessionStorageKey,list);items.value=list;notice.value=message
  }catch(e){notice.value=e.message || '无法保存本机常用时段'}
}
function save(){if(draft.value)update(raw=>saveSession(raw,draft.value),'时段已保存在本机，可在其他交易对使用')}
function remove(p){update(raw=>readSessions(raw).filter(v=>sessionKey(v)!==sessionKey(p)),'已移除该时段')}
function select(p){emit('choose',p);notice.value='已填入时段、时区和周期，可选择起始日期'}
</script>
<style scoped>
.session-presets{border-top:1px solid #e5e8eb;padding-top:9px}
.session-preset-row{display:flex;align-items:center;gap:10px;border-bottom:1px solid #eef0f2}
.use-session{flex:1;min-width:0;margin:0;text-align:left;background:#fff;padding:7px 0;line-height:1.5}
.use-session::after{border:0}.use-session[disabled]{opacity:.55}
</style>
