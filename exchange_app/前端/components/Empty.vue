<template>
  <view class="empty">
    <view class="empty-icon"><Icon :name="icon" :size="25" color="#99a0aa" /></view>
    <text>{{ title }}</text>
    <text v-if="note" class="small muted">{{ note }}</text>
  </view>
</template>
<script setup>
import Icon from './Icon.vue'
defineProps({ title: String, note: String, icon: { type: String, default: 'orders' } })
</script>
