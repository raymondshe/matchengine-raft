<template>
  <picker :range="labels" @change="$emit('update:modelValue', options[Number($event.detail.value)])">
    <view class="pick">
      <text>{{ display(modelValue) }}</text>
      <Icon name="down" :size="14" />
    </view>
  </picker>
</template>
<script setup>
import { computed } from 'vue'
import Icon from '../Icon.vue'
const p = defineProps({ modelValue: String, options: Array, names: Object })
defineEmits(['update:modelValue'])
const display = (v) => p.names?.[v] || v
const labels = computed(() => p.options.map(display))
</script>
