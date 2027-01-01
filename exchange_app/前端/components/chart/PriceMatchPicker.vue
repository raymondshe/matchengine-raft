<template>
  <view class="bbo-picker">
    <view class="bbo-group" aria-label="限价取价方式">
      <button v-for="[key,name] in groups" :key="name" :aria-pressed="group===key" :class="{active: group===key}" @click="select(key)">{{ name }}</button>
    </view>
    <view v-if="group" class="bbo-ranks" aria-label="盘口取价档位">
      <button v-for="n in priceMatchLevels" :key="n" :aria-pressed="rank===n" :class="{active:rank===n}" @click="$emit('update:modelValue',priceMatchMode(group,n))">{{ n }} 档</button>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { priceMatchMode, priceMatchTerms, priceMatchLevels } from '../../utils/priceMatch.js'
const props = defineProps({ modelValue:{type:String,default:''} })
const emit = defineEmits(['update:modelValue'])
const groups = [['','手动限价'],['OPPONENT','对手价'],['QUEUE','排队价']]
const group = computed(()=>priceMatchTerms(props.modelValue)?.group || '')
const rank = computed(()=>priceMatchTerms(props.modelValue)?.level || 1)
function select(key) { emit('update:modelValue',key ? priceMatchMode(key,rank.value) : '') }
</script>
<style scoped>
.bbo-picker { display:flex; flex-direction:column; gap:6px; margin:5px 0 9px; }
.bbo-group,.bbo-ranks { display:flex; flex-wrap:wrap; gap:4px; }
.bbo-picker button { text-align:center; flex:1; margin:0; padding:5px 2px; border:1px solid #e5e9ed; border-radius:5px; background:#fff; color:#586570; font-size:12px; line-height:1.45; min-width:34px; }
.bbo-picker button::after { border:0; }
.bbo-picker button.active { border-color:#263440; color:#18212a; font-weight:650; }
</style>
